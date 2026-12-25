//! Service の起動の記録（`bot_service_boots`）と、前の Service の実行が残っていないかの判定（#773）。
//!
//! 停止の証拠は、今の Service が起こした実行にしか出せない。前の Service の実行については、起動の記録と、
//! プロセス・cgroup の観測から、終わったと言えるかを起動ごとに決める。前の Service の子孫を止めることはしない。

use std::collections::{BTreeMap, BTreeSet};

use deck_agent::{ExecMode, OutsideNote, ProcessState, TreeState};
use deck_api::{SessionId, Timestamp};
use deck_store::{BootRewrite, BotTable, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::machine::Audit;
use super::ops::random_hex;
use super::ports::HostObserver;
use super::state::Item;
use crate::service::{Service, lock};

/// 前の起動の実行を表す項目の参照の前半。後ろに起動の番号が付く。停止ポートへは照会しない。
pub(super) const PRIOR_BOOT: &str = "service-boot:";

/// `service-boot:<番号>` の番号。
pub(super) fn prior_boot(reference: &str) -> Option<u64> {
    reference.strip_prefix(PRIOR_BOOT)?.parse().ok()
}

/// 起動の記録。この版より前の記録には、`host_id`・`boot_id`・`started_at` のほかの欄がない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct BootRecord {
    pub boot_generation: u64,
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub boot_id: Option<String>,
    /// `off`・`broken`・`ready`。
    #[serde(default)]
    pub exec_mode: Option<String>,
    /// Service 自身の cgroup の道のり。
    #[serde(default)]
    pub unit_cgroup: Option<String>,
    /// `ready` のときの、実行の親の cgroup の道のり。
    #[serde(default)]
    pub exec_root: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub start_time: Option<u64>,
    #[serde(default)]
    pub cgroup_namespace: Option<String>,
    #[serde(default)]
    pub pid_namespace: Option<String>,
    /// この起動で、実行を1つでも予約したか。欄がないのは「分からない」で、`false` と同じに扱わない。
    #[serde(default)]
    pub exec_started: Option<bool>,
    /// 起動ごとの乱数。番号が同じでも別の起動だと分かる。
    #[serde(default)]
    pub boot_nonce: Option<String>,
    /// この起動の実行が残っていないと確かめた。次からは見ない。
    #[serde(default)]
    pub exec_cleared: bool,
    /// 別の端末（ssh）で動かした実行の世代と、bot の実行か。接続先のことは、ここから観測しても分からない。起こさなかった
    /// と確定した世代と、所有者が接続先で終わりを確かめた世代は外す。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outside_runs: BTreeMap<String, BTreeMap<u64, bool>>,
    /// あとの版が足した欄と `started_at`。書き直すときに落とさない。
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl BootRecord {
    fn new(boot: u64, host: &dyn HostObserver, nonce: &str, now: Timestamp) -> Self {
        let setup = host.run_setup();
        let process = setup.process;
        Self {
            boot_generation: boot,
            host_id: Some(host.host_id()),
            boot_id: host.current_boot_id().ok(),
            exec_mode: setup.mode.map(|mode| mode.as_str().to_string()),
            unit_cgroup: setup.unit_cgroup,
            exec_root: setup.exec_root,
            pid: process.as_ref().map(|p| p.pid),
            start_time: process.as_ref().map(|p| p.start_time),
            cgroup_namespace: process.as_ref().map(|p| p.cgroup_namespace.clone()),
            pid_namespace: process.map(|p| p.pid_namespace),
            exec_started: Some(false),
            boot_nonce: Some(nonce.to_string()),
            exec_cleared: false,
            outside_runs: BTreeMap::new(),
            rest: Map::from_iter([("started_at".to_string(), json!(now.unix_secs()))]),
        }
    }

    /// ホストの名前も起動の番号も、分かっていて、`now` と違うか。
    fn runs_elsewhere(&self, now: &Self) -> bool {
        let differs = |a: &Option<String>, b: &Option<String>| a.is_some() && b.is_some() && a != b;
        differs(&self.host_id, &now.host_id) && differs(&self.boot_id, &now.boot_id)
    }

    fn body(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// 別の端末の実行 `run` の世代のうち、`gone` に当たるものを外す。
    fn drop_outside(&mut self, run: &str, gone: impl Fn(u64) -> bool) {
        if let Some(generations) = self.outside_runs.get_mut(run) {
            generations.retain(|generation, _| !gone(*generation));
            if generations.is_empty() {
                self.outside_runs.remove(run);
            }
        }
    }
}

/// 前の起動の実行が終わったと言える根拠。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    /// 実行を1つも予約していない。あとからも起こせない。
    NeverStarted,
    /// 前の Service のプロセスが終わり、そのあとで見た範囲に生きたプロセスがいない。
    Observed,
    /// ホストが再起動した。
    Rebooted,
}

impl Ended {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Ended::NeverStarted => "never_started",
            Ended::Observed => "observed",
            Ended::Rebooted => "host_rebooted",
        }
    }
}

/// 前の起動1件の判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Verdict {
    Ended(Ended),
    /// 別の端末で動かした bot の実行（`runs`）が、接続先で終わったかは分からない。
    Outside {
        runs: Vec<String>,
        /// その起動の、サービスの PC の実行は終わった。偽なら、出所が分からず確かめていない。
        local_ended: bool,
    },
    /// 残っている（残っていないと言えない）。
    Alive(String),
    /// 確かめる手段がない。
    Unverified(String),
    /// 出所が分からない（この版より前の記録、別のホストの記録）。項目にせず、件数だけを見せる。
    Unknown,
}

/// 前の起動の記録1件を判定する。上から順に当てる。
pub(super) fn judge(prior: &BootRecord, now: &BootRecord, host: &dyn HostObserver) -> Verdict {
    if prior.exec_started == Some(false) {
        return Verdict::Ended(Ended::NeverStarted);
    }
    let same_host = prior.host_id.is_some() && prior.host_id == now.host_id;
    match (&prior.boot_id, &now.boot_id) {
        (Some(before), Some(after)) if before == after => observe(prior, now, host),
        (Some(_), Some(_)) if same_host => Verdict::Ended(Ended::Rebooted),
        (Some(_), Some(_)) => Verdict::Unknown,
        _ if prior.exec_mode.is_some() && same_host => Verdict::Unverified(
            "ホストの起動の番号（boot_id）が分からず、同じ起動の間の記録かを確かめられない".into(),
        ),
        _ => Verdict::Unknown,
    }
}

/// 同じ OS の起動の中で観測する。前の Service のプロセスが終わったことを先に確かめる。逆にすると、空を見たあとに
/// 新しい実行が入り得る。
fn observe(prior: &BootRecord, now: &BootRecord, host: &dyn HostObserver) -> Verdict {
    let unverified = |why: &str| Verdict::Unverified(why.into());
    let (Some(mode), Some(pid), Some(start), Some(cgroups), Some(pids)) = (
        prior.exec_mode.as_deref(),
        prior.pid,
        prior.start_time,
        &prior.cgroup_namespace,
        &prior.pid_namespace,
    ) else {
        return unverified("起動の記録に、実行の動かし方か Service の識別がない");
    };
    if Some(cgroups) != now.cgroup_namespace.as_ref() || Some(pids) != now.pid_namespace.as_ref() {
        return unverified("前の Service と名前空間が違うので、プロセスと cgroup を見られない");
    }
    match host.process_state(pid, start) {
        ProcessState::Ended => {}
        ProcessState::Alive => return Verdict::Alive("前の Service のプロセスが残っている".into()),
        ProcessState::Unreadable => {
            return Verdict::Alive("前の Service のプロセスが終わったかを読めない".into());
        }
    }
    let tree = if mode == ExecMode::Ready.as_str() {
        match &prior.exec_root {
            Some(root) => root,
            None => return unverified("起動の記録に、実行の親の cgroup がない"),
        }
    } else if mode == ExecMode::Off.as_str() || mode == ExecMode::Broken.as_str() {
        match (&prior.unit_cgroup, &now.unit_cgroup) {
            (Some(before), Some(after)) if before != after => before,
            // 今の Service が同じ部分木にいるので、空かどうかを見ても前の実行のことは分からない。
            _ => {
                return unverified(
                    "実行ごとの cgroup を使わない起動で、前と同じユニットなので、残りを区別できない",
                );
            }
        }
    } else {
        return unverified("起動の記録の、実行の動かし方が分からない");
    };
    match host.tree_state(tree) {
        TreeState::Gone | TreeState::Empty => Verdict::Ended(Ended::Observed),
        TreeState::Populated => {
            Verdict::Alive("前の Service の cgroup に、生きたプロセスが残っている".into())
        }
        TreeState::Unreadable => Verdict::Alive("前の Service の cgroup が空かを読めない".into()),
    }
}

/// 前の起動の、サービスの PC の実行が残っているか。別の端末の実行は数えない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::service) enum LeftBehind {
    Nothing,
    /// 別の PC で動いていた。この PC には残っていない。
    Elsewhere,
    /// 残っているか、残っていないと言えない。
    Maybe,
}

/// 今より前の起動の全部の判定。
#[derive(Debug, Default)]
pub(in crate::service) struct PriorBoots {
    /// 起動の番号と判定。前に確かめたもの（`exec_cleared`）は `None`。
    pub(super) verdicts: BTreeMap<u64, Option<Verdict>>,
    /// ホストの名前も起動の番号（`boot_id`）も、今と違うと分かっている起動。別の PC で動いていたか、この PC の OS が
    /// 起こし直されている。
    elsewhere: BTreeSet<u64>,
    /// 今回「終わった」と分かった起動に付ける印と、その監査。
    pub(super) cleared: Vec<BootRewrite>,
    pub(super) audits: Vec<Audit>,
}

fn has(runs: &[String], run: &str) -> bool {
    runs.iter().any(|id| id == run)
}

impl PriorBoots {
    pub(in crate::service) fn left_behind(&self, boot: u64) -> LeftBehind {
        match self.verdicts.get(&boot) {
            Some(Some(Verdict::Outside {
                local_ended: true, ..
            })) => LeftBehind::Nothing,
            _ if self.ended(boot) => LeftBehind::Nothing,
            _ if self.elsewhere.contains(&boot) => LeftBehind::Elsewhere,
            _ => LeftBehind::Maybe,
        }
    }

    /// 実行 `run` が、`from` から今の1つ前までのどの起動にも残っていないか。記録が全部あることも要る。
    pub(super) fn run_ended(&self, run: &str, from: u64, current: u64) -> bool {
        (from..current).all(|boot| match self.verdicts.get(&boot) {
            Some(Some(Verdict::Outside { runs, local_ended })) => *local_ended && !has(runs, run),
            _ => self.ended(boot),
        })
    }

    /// `hold` の元が起動 `boot` に残っているとしても、別の端末だけか。出所が分からない起動では、項目を作ったときに
    /// 別の端末の実行だけだったものに限る（サービスの PC の実行の保留を、所有者の確認で外させない）。
    pub(super) fn only_outside(&self, hold: &Item, boot: u64) -> bool {
        match self.verdicts.get(&boot) {
            Some(Some(Verdict::Outside { local_ended, .. })) => *local_ended || hold.outside,
            // 記録に残る別の端末の実行がもうないのは、所有者が全部確かめたから。
            Some(Some(Verdict::Unknown)) => hold.outside,
            _ => self.ended(boot),
        }
    }

    /// 起動 `boot` の、接続先で終わったか分からない実行。
    pub(super) fn outside(&self, boot: u64) -> &[String] {
        match self.verdicts.get(&boot) {
            Some(Some(Verdict::Outside { runs, .. })) => runs,
            _ => &[],
        }
    }

    pub(super) fn ended(&self, boot: u64) -> bool {
        matches!(
            self.verdicts.get(&boot),
            Some(None | Some(Verdict::Ended(_)))
        )
    }

    /// 終わったと確かめた件数と、出所が分からない件数。
    pub(super) fn counts(&self) -> (u32, u32) {
        let ended = self.verdicts.keys().filter(|b| self.ended(**b)).count();
        (ended as u32, self.unknown().len() as u32)
    }

    pub(super) fn unknown(&self) -> Vec<u64> {
        self.verdicts
            .iter()
            .filter(|(_, v)| {
                matches!(
                    v,
                    Some(
                        Verdict::Unknown
                            | Verdict::Outside {
                                local_ended: false,
                                ..
                            }
                    )
                )
            })
            .map(|(boot, _)| *boot)
            .collect()
    }
}

impl Service {
    /// 前の起動 `from` から後に、セッション `run` の実行が残っていないと確かめる（#1237）。今の起動の実行のことは
    /// 言えない。
    pub(in crate::service) fn earlier_run_ended(&self, run: &SessionId, from: u64) -> bool {
        let current = self.bot_boot_generation();
        from < current
            && self
                .bot_judge_prior_boots()
                .is_ok_and(|prior| prior.run_ended(&run.0, from, current))
    }

    /// この起動の記録を足す。ほかの欄が最初の実行より前にそろうように、起動の途中で書く。Linux でホストの起動の番号を
    /// 読めなければ、次の起動が判定できないので起動しない。
    pub(super) fn bot_open_boot(&self) -> Result<u64, StoreError> {
        let host = lock(&self.bot.host).clone();
        if host.boot_id_required()
            && let Err(error) = host.current_boot_id()
        {
            return Err(StoreError::Io(format!(
                "ホストの起動の番号（boot_id）を読めないので起動しない: {error}"
            )));
        }
        let nonce = random_hex(16).map_err(|error| StoreError::Io(error.message))?;
        let now = self.clock.now();
        let record = |boot| BootRecord::new(boot, host.as_ref(), &nonce, now);
        let boot = lock(&self.inner)
            .store
            .bot_boot_open(now, &|boot| record(boot).body())?;
        *lock(&self.bot.record) = Some((boot, self.bot_boot_body(boot)?));
        Ok(boot)
    }

    fn bot_boot_body(&self, boot: u64) -> Result<String, StoreError> {
        lock(&self.inner)
            .store
            .bot_doc(BotTable::ServiceBoots, &deck_store::boot_id(boot))?
            .ok_or(StoreError::NotFound)
    }

    /// この起動で実行を起こすことを、最初の予約（手動を含む）の前に残す。自分より新しい起動の記録があれば断る。
    pub(super) fn bot_record_first_run(&self) -> Result<(), String> {
        self.bot_rewrite_boot(|record| record.exec_started = Some(true))
    }

    /// 別の端末で動かす実行の世代を、起こす前に残す。bot の実行だった印は消さない。起こさなかったと確定した世代は外す。
    pub(super) fn bot_record_outside(
        &self,
        run: &str,
        generation: u64,
        note: OutsideNote,
    ) -> Result<(), String> {
        self.bot_rewrite_boot(|record| match note {
            OutsideNote::Runs { bot } => {
                let generations = record.outside_runs.entry(run.to_string()).or_default();
                *generations.entry(generation).or_default() |= bot;
            }
            OutsideNote::NeverLaunched => record.drop_outside(run, |g| g == generation),
        })
    }

    /// 今の起動の、別の端末で動かした実行 `run` の `generations` を、所有者が接続先で終わりを確かめたものとする。
    /// 停止ポートの印は同じ起動の次の停止に、記録から外すのは起動し直したあとに効く。
    pub(super) fn bot_confirm_outside_now(&self, run: &str, generations: &[u64]) {
        if generations.is_empty() {
            return;
        }
        if let Some(port) = self.bot_port() {
            port.confirm_outside(run, generations);
        }
        let dropped =
            self.bot_rewrite_boot(|record| record.drop_outside(run, |g| generations.contains(&g)));
        // 書けなければ、起動し直したあとの停止でもう一度確認を求める。
        if let Err(error) = dropped {
            eprintln!("deck-service: 別の端末の実行の確認を残せない: {error}");
        }
    }

    /// 前の起動の、別の端末で動かした実行（`run` がなければその起動の全部）を、所有者が接続先で終わりを確かめた
    /// ものとして記録から外す。
    pub(super) fn bot_confirm_outside(&self, run: Option<&str>, from: u64, to: u64) {
        let Ok(rows) = lock(&self.inner).store.bot_docs(BotTable::ServiceBoots) else {
            return;
        };
        let mut boots = Vec::new();
        for (id, seen) in rows {
            let (Ok(boot), Ok(mut record)) =
                (id.parse::<u64>(), serde_json::from_str::<BootRecord>(&seen))
            else {
                continue;
            };
            if boot < from || boot >= to || record.outside_runs.is_empty() {
                continue;
            }
            record
                .outside_runs
                .retain(|id, _| run.is_some_and(|run| run != id));
            boots.push(BootRewrite {
                boot,
                seen,
                body: record.body(),
                newest_only: false,
            });
        }
        // 書けなければ、次の停止でもう一度確認を求める。
        if let Err(error) = self.bot_write_boots(&[], boots) {
            eprintln!(
                "deck-service: 別の端末の実行の確認を残せない: {}",
                error.message
            );
        }
    }

    /// 今の起動の記録を書き直す。変わらなければ書かない。
    fn bot_rewrite_boot(&self, change: impl FnOnce(&mut BootRecord)) -> Result<(), String> {
        let mut record = lock(&self.bot.record);
        let (boot, seen) = record.as_mut().ok_or("起動の記録がまだない")?;
        let before: BootRecord =
            serde_json::from_str(seen).map_err(|error| format!("起動の記録を読めない: {error}"))?;
        let mut next = before.clone();
        change(&mut next);
        if next == before {
            return Ok(());
        }
        let body = next.body();
        self.bot_write_boots(
            &[],
            vec![BootRewrite {
                boot: *boot,
                seen: seen.clone(),
                body: body.clone(),
                newest_only: true,
            }],
        )
        .map_err(|error| error.message)?;
        *seen = body;
        Ok(())
    }

    /// 起動の記録 `record` に残る、別の端末で動かした bot の実行。
    fn bot_outside_runs(&self, record: &BootRecord) -> Vec<String> {
        let workers = lock(&self.dot_workers);
        let runs = record.outside_runs.iter();
        runs.filter(|(id, generations)| {
            generations.values().any(|bot| *bot)
                || workers.dot_of(&SessionId((*id).clone())).is_some()
        })
        .map(|(id, _)| id.clone())
        .collect()
    }

    /// 今より前の起動ごとの、別の端末で動かした bot の実行。記録を読むだけで、OS は見ない。読めない記録は飛ばす。
    pub(super) fn bot_outside_by_boot(&self) -> BTreeMap<u64, Vec<String>> {
        let current = self.bot_boot_generation();
        let rows = lock(&self.inner).store.bot_docs(BotTable::ServiceBoots);
        rows.unwrap_or_default()
            .into_iter()
            .filter_map(|(id, body)| {
                let boot = id.parse::<u64>().ok().filter(|boot| *boot < current)?;
                let record = serde_json::from_str::<BootRecord>(&body).ok()?;
                (!record.outside_runs.is_empty()).then(|| (boot, self.bot_outside_runs(&record)))
            })
            .collect()
    }

    /// 今より前の起動を全部判定する。保存はしない。OS の観測をするので、制御のロックを持たずに呼ぶ。
    pub(in crate::service) fn bot_judge_prior_boots(&self) -> Result<PriorBoots, StoreError> {
        let host = lock(&self.bot.host).clone();
        let Some((current, body)) = lock(&self.bot.record).clone() else {
            return Ok(PriorBoots::default());
        };
        let now: BootRecord = serde_json::from_str(&body)
            .map_err(|error| StoreError::Io(format!("起動の記録を読めない: {error}")))?;
        let rows = lock(&self.inner).store.bot_docs(BotTable::ServiceBoots)?;
        let mut found = PriorBoots::default();
        for (id, body) in rows {
            let Some(boot) = id.parse::<u64>().ok().filter(|boot| *boot < current) else {
                continue;
            };
            let Ok(mut record) = serde_json::from_str::<BootRecord>(&body) else {
                let why = Verdict::Unverified("起動の記録を読めない".into());
                found.verdicts.insert(boot, Some(why));
                continue;
            };
            if record.exec_cleared {
                found.verdicts.insert(boot, None);
                continue;
            }
            let mut verdict = judge(&record, &now, host.as_ref());
            if record.runs_elsewhere(&now) {
                found.elsewhere.insert(boot);
            }
            // 出所が分からない起動でも、接続先の実行は、この PC の名前や起動とは関係なく残り得る。
            if matches!(verdict, Verdict::Ended(_) | Verdict::Unknown) {
                let outside = self.bot_outside_runs(&record);
                if !outside.is_empty() {
                    verdict = Verdict::Outside {
                        runs: outside,
                        local_ended: matches!(verdict, Verdict::Ended(_)),
                    };
                }
            }
            if let Verdict::Ended(evidence) = verdict {
                let mut detail = json!({"service_boot": boot, "evidence": evidence.as_str()});
                if record.host_id != now.host_id {
                    detail["host_id"] = json!({"recorded": record.host_id, "now": now.host_id});
                }
                found.audits.push(Audit(json!({
                    "event": "prior_boot_ended",
                    "actor": "service",
                    "origin": "service",
                    "detail": detail,
                })));
                record.exec_cleared = true;
                found.cleared.push(BootRewrite {
                    boot,
                    seen: body,
                    body: record.body(),
                    newest_only: false,
                });
            }
            found.verdicts.insert(boot, Some(verdict));
        }
        Ok(found)
    }

    /// 前の起動を観測し、終わったと分かったものに印を付ける。起動時と定期に呼び、間に別の版が動いたあとでも、その版が
    /// 確かめた結果を使えるようにする。
    pub(super) fn bot_clear_prior_boots(&self) -> Result<PriorBoots, StoreError> {
        let found = self.bot_judge_prior_boots()?;
        if !found.cleared.is_empty() {
            self.bot_write_boots(&found.audits, found.cleared.clone())
                .map_err(|error| StoreError::Io(error.message))?;
        }
        Ok(found)
    }

    /// 1時間ごと：前の起動の観測、台帳の照合と終わった行の片づけ、時間がたつとなくなる理由での `min_reader` の計算し直し。
    pub fn bot_hourly(&self) -> Result<(), StoreError> {
        self.bot_clear_prior_boots()?;
        // マージキューの設定がなければ、`Running` の間に台帳の照合を進めるものがほかにない。
        for tidied in [
            self.bot_settle_ledger(),
            self.bot_forget_finished().map(|_| ()),
        ] {
            if let Err(error) = tidied {
                eprintln!(
                    "deck-service: 外部発行台帳を片づけられない: {}",
                    error.message
                );
            }
        }
        let now = self.clock.now();
        lock(&self.inner).store.refresh_min_reader(now)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::ports::RunSetup;
    use super::*;

    /// 決めた答えだけを返すホスト。観測した道のりを覚える。
    struct Host {
        process: ProcessState,
        tree: TreeState,
        looked: std::sync::Mutex<Vec<String>>,
    }

    impl HostObserver for Host {
        fn host_id(&self) -> String {
            "h1".into()
        }
        fn current_boot_id(&self) -> Result<String, String> {
            Ok("b1".into())
        }
        fn execution_bound_to_host(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn execution_not_continued(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn run_setup(&self) -> RunSetup {
            RunSetup::default()
        }
        fn process_state(&self, _: u32, _: u64) -> ProcessState {
            lock(&self.looked).push("process".into());
            self.process
        }
        fn tree_state(&self, path: &str) -> TreeState {
            lock(&self.looked).push(path.into());
            self.tree
        }
    }

    fn host(process: ProcessState, tree: TreeState) -> Host {
        Host {
            process,
            tree,
            looked: Default::default(),
        }
    }

    fn record(mode: &str, unit: &str) -> BootRecord {
        BootRecord {
            boot_generation: 1,
            host_id: Some("h1".into()),
            boot_id: Some("b1".into()),
            exec_mode: Some(mode.into()),
            unit_cgroup: Some(unit.into()),
            exec_root: (mode == "ready").then(|| format!("{unit}/deck-exec-1")),
            pid: Some(10),
            start_time: Some(20),
            cgroup_namespace: Some("cgroup:[1]".into()),
            pid_namespace: Some("pid:[1]".into()),
            exec_started: Some(true),
            boot_nonce: Some("n".into()),
            exec_cleared: false,
            outside_runs: BTreeMap::new(),
            rest: Map::new(),
        }
    }

    fn kind(verdict: Verdict) -> &'static str {
        match verdict {
            Verdict::Ended(evidence) => evidence.as_str(),
            Verdict::Outside { .. } => "outside",
            Verdict::Alive(_) => "alive",
            Verdict::Unverified(_) => "unverified",
            Verdict::Unknown => "unknown",
        }
    }

    /// 記録1件の判定の表。上から順に当てる。
    #[test]
    fn a_prior_boot_is_judged_row_by_row() {
        let now = record("ready", "/a.service");
        let empty = || host(ProcessState::Ended, TreeState::Empty);
        type Change = fn(&mut BootRecord);
        let rows: &[(&str, Change)] = &[
            ("never_started", |r| r.exec_started = Some(false)),
            // 欄がないのは「起こしていない」ではない。
            ("observed", |r| r.exec_started = None),
            ("observed", |_| {}),
            // boot_id が同じなら、ホストの名前が違っても観測に進む。
            ("observed", |r| r.host_id = Some("h2".into())),
            ("unverified", |r| r.exec_mode = None),
            ("unverified", |r| r.pid = None),
            ("unverified", |r| r.start_time = None),
            ("unverified", |r| {
                r.cgroup_namespace = Some("cgroup:[2]".into())
            }),
            ("unverified", |r| r.pid_namespace = Some("pid:[2]".into())),
            ("unverified", |r| r.pid_namespace = None),
            ("unverified", |r| r.exec_root = None),
            ("unverified", |r| r.exec_mode = Some("later".into())),
            ("host_rebooted", |r| r.boot_id = Some("b0".into())),
            ("unknown", |r| {
                r.boot_id = Some("b0".into());
                r.host_id = Some("h2".into());
            }),
            ("unverified", |r| r.boot_id = None),
            ("unknown", |r| {
                r.boot_id = None;
                r.host_id = Some("h2".into());
            }),
            ("unknown", |r| {
                r.boot_id = None;
                r.exec_mode = None;
            }),
        ];
        for (at, (expected, change)) in rows.iter().enumerate() {
            let mut prior = record("ready", "/a.service");
            change(&mut prior);
            assert_eq!(kind(judge(&prior, &now, &empty())), *expected, "{at} 行目");
        }
        let mut blind = now.clone();
        blind.boot_id = None;
        let prior = record("ready", "/a.service");
        assert_eq!(kind(judge(&prior, &blind, &empty())), "unverified");
    }

    /// プロセスの終わりを先に確かめ、生きていれば、cgroup が空でも残っていると判定する。
    #[test]
    fn the_prior_process_is_checked_before_its_cgroup() {
        let now = record("ready", "/b.service");
        for mode in ["ready", "off"] {
            let prior = record(mode, "/a.service");
            for process in [ProcessState::Alive, ProcessState::Unreadable] {
                let host = host(process, TreeState::Empty);
                assert_eq!(kind(judge(&prior, &now, &host)), "alive");
                assert_eq!(*lock(&host.looked), ["process"]);
            }
        }
    }

    /// `ready` は実行の親だけを見る。`off`・`broken` は前のユニットの cgroup を見るが、今と同じユニットなら区別できない。
    #[test]
    fn what_is_observed_depends_on_how_the_runs_were_started() {
        let states = [
            (TreeState::Gone, "observed"),
            (TreeState::Empty, "observed"),
            (TreeState::Populated, "alive"),
            (TreeState::Unreadable, "alive"),
        ];
        for (tree, expected) in states {
            for unit in ["/a.service", "/b.service"] {
                let host = host(ProcessState::Ended, tree);
                let prior = record("ready", "/a.service");
                assert_eq!(kind(judge(&prior, &record("off", unit), &host)), expected);
                assert_eq!(lock(&host.looked)[1], "/a.service/deck-exec-1");
            }
            for mode in ["off", "broken"] {
                let prior = record(mode, "/a.service");
                let host = host(ProcessState::Ended, tree);
                let other = record("ready", "/b.service");
                assert_eq!(kind(judge(&prior, &other, &host)), expected);
                assert_eq!(lock(&host.looked)[1], "/a.service");
                let same = record("ready", "/a.service");
                assert_eq!(kind(judge(&prior, &same, &host)), "unverified");
                let mut unrecorded = prior.clone();
                unrecorded.unit_cgroup = None;
                assert_eq!(kind(judge(&unrecorded, &other, &host)), "unverified");
            }
        }
    }

    /// 別の端末の実行は、世代ごとに残して外す。
    #[test]
    fn runs_elsewhere_are_kept_and_dropped_by_generation() {
        let mut saved = record("ready", "/a.service");
        for (run, generation) in [("a", 1), ("a", 2), ("b", 1)] {
            let runs = saved.outside_runs.entry(run.into()).or_default();
            runs.insert(generation, true);
        }
        let mut read: BootRecord = serde_json::from_str(&saved.body()).unwrap();
        assert_eq!(read, saved);
        read.drop_outside("a", |g| g == 1);
        assert_eq!(read.outside_runs["a"], BTreeMap::from([(2, true)]));
        read.drop_outside("a", |g| g == 2);
        read.drop_outside("b", |g| g == 2);
        assert_eq!(read.outside_runs.keys().collect::<Vec<_>>(), ["b"]);
    }

    /// 知らない欄を、書き直しても落とさない。
    #[test]
    fn rewriting_a_record_keeps_fields_added_by_later_versions() {
        let body = r#"{"boot_generation":3,"started_at":5,"later":{"x":1}}"#;
        let mut record: BootRecord = serde_json::from_str(body).unwrap();
        assert_eq!(record.exec_started, None);
        record.exec_cleared = true;
        let saved: Value = serde_json::from_str(&record.body()).unwrap();
        assert_eq!(saved["later"]["x"], 1);
        assert_eq!(saved["started_at"], 5);
        assert_eq!(saved["exec_cleared"], true);
    }
}
