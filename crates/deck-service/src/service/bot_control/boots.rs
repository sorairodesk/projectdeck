//! Service の起動の記録（`bot_service_boots`）と、前の Service の実行が残っていないかの判定（#773）。
//!
//! 停止の証拠は、今の Service が起こした実行にしか出せない。前の Service の実行については、起動の記録と、
//! プロセス・cgroup の観測から、終わったと言えるかを起動ごとに決める。前の Service の子孫を止めることはしない。

use std::collections::BTreeMap;

use deck_agent::{ExecMode, ProcessState, TreeState};
use deck_api::Timestamp;
use deck_store::{BootRewrite, BotTable, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::machine::Audit;
use super::ops::random_hex;
use super::ports::HostObserver;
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
            rest: Map::from_iter([("started_at".to_string(), json!(now.unix_secs()))]),
        }
    }

    fn body(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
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

/// 今より前の起動の全部の判定。
#[derive(Debug, Default)]
pub(super) struct PriorBoots {
    /// 起動の番号と判定。前に確かめたもの（`exec_cleared`）は `None`。
    pub verdicts: BTreeMap<u64, Option<Verdict>>,
    /// 今回「終わった」と分かった起動に付ける印と、その監査。
    pub cleared: Vec<BootRewrite>,
    pub audits: Vec<Audit>,
}

impl PriorBoots {
    /// `from` から今の1つ前まで、記録が全部あり、全部終わったか。
    pub(super) fn all_ended(&self, from: u64, current: u64) -> bool {
        (from..current).all(|boot| self.ended(boot))
    }

    pub(super) fn ended(&self, boot: u64) -> bool {
        matches!(
            self.verdicts.get(&boot),
            Some(None | Some(Verdict::Ended(_)))
        )
    }

    /// 終わったと確かめた件数と、出所が分からない件数。
    pub(super) fn counts(&self) -> (u32, u32) {
        let unknown = self
            .verdicts
            .values()
            .filter(|v| **v == Some(Verdict::Unknown))
            .count();
        let ended = self.verdicts.keys().filter(|b| self.ended(**b)).count();
        (ended as u32, unknown as u32)
    }

    pub(super) fn unknown(&self) -> Vec<u64> {
        self.verdicts
            .iter()
            .filter(|(_, v)| **v == Some(Verdict::Unknown))
            .map(|(boot, _)| *boot)
            .collect()
    }
}

impl Service {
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
        let mut record = lock(&self.bot.record);
        let (boot, seen) = record.as_mut().ok_or("起動の記録がまだない")?;
        let mut next: BootRecord =
            serde_json::from_str(seen).map_err(|error| format!("起動の記録を読めない: {error}"))?;
        next.exec_started = Some(true);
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

    /// 今より前の起動を全部判定する。保存はしない。OS の観測をするので、制御のロックを持たずに呼ぶ。
    pub(super) fn bot_judge_prior_boots(&self) -> Result<PriorBoots, StoreError> {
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
            let verdict = judge(&record, &now, host.as_ref());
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

    /// 1時間ごと：前の起動の観測と、時間がたつとなくなる理由での `min_reader` の計算し直し。
    pub fn bot_hourly(&self) -> Result<(), StoreError> {
        self.bot_clear_prior_boots()?;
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
            rest: Map::new(),
        }
    }

    fn kind(verdict: Verdict) -> &'static str {
        match verdict {
            Verdict::Ended(evidence) => evidence.as_str(),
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
