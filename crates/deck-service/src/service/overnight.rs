//! おやすみモード（#412）の ON・OFF と、終わる時刻。種類ごとの扱いは `docs/overnight-mode.md`。
//!
//! 状態は `<data_dir>/overnight.json` に残し、サービスを入れ替えても続く。前の版はこのファイルを読まない
//! ので、前の版に戻すとおやすみモードは OFF として動く（利用者に聞く側に倒れる）。ファイルを読み込む
//! 前（試験など）は、メモリの中だけで持つ。
//!
//! 夜が終わると、朝のまとめ（[`Service::overnight_summary`]）の件数を携帯の通知（ntfy）で1通送る
//! （[`Service::overnight_tick`]）。送った夜はファイルに残し、入れ替えのあとに二度送らない。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use deck_api::*;
use serde::{Deserialize, Serialize};

use super::attention_stats::STATS_CLOSED_LIMIT;
use super::overlap_watch::OVERLAP_PREFIX;
use super::schedules::FAILED_PREFIX as SCHEDULE_FAILED_PREFIX;
use super::stall_watch::STALL_PREFIX;
use super::{Service, invalid, lock, not_found};
use crate::attention;

/// 終わってからこの時間より後に気づいた夜は、まとめの通知を送らない（止まっていた間の古い夜で
/// 起こさない）。まとめは画面でいつでも読める。
const SUMMARY_PUSH_HOURS: i64 = 12;

/// まとめの通知が送れなかったときに、同じ夜で送り直す回数の上限（1分ごとの見回りで送り直す）。
const SUMMARY_PUSH_TRIES: u32 = 5;

/// `overnight.json` の中身。API の [`OvernightMode`] に、まとめを送った夜を添える。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    mode: OvernightMode,
    /// まとめの通知を済ませた夜の終わる時刻（[`OvernightMode::last`] の `until`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary_done: Option<Timestamp>,
    /// おやすみモードで Deck が答えた判断待ち（今の夜と最後に終わった夜の分だけ）。朝のまとめの
    /// `decided` と、答えたあとの知らせの文に使う（`overnight_decide.rs`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decided: Vec<Decided>,
}

/// おやすみモードで Deck が答えた判断待ち1件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Decided {
    pub(super) id: AttentionId,
    pub(super) at: Timestamp,
}

/// おやすみモードの状態と、残す先のファイル。
#[derive(Debug, Default)]
pub(super) struct Overnight {
    file: Option<PathBuf>,
    stored: Stored,
    /// まとめの通知が送れなかった回数（夜の終わる時刻ごと）。この起動の間だけ数える。
    failed_pushes: Option<(Timestamp, u32)>,
    /// 今の夜に答えようとして答えられなかった判断待ち。同じ夜には答え直さない（見回りのたびに dot を
    /// 起こし続けないように）。この起動の間だけ持ち、新しい夜で空にする。
    tried: HashSet<AttentionId>,
}

impl Overnight {
    /// 終わる時刻を過ぎた夜を、最後に終わった夜へ移す。移したら `true`。
    fn settle(&mut self, now: Timestamp) -> bool {
        match self.stored.mode.active {
            Some(active) if active.until <= now => {
                self.stored.mode.last = Some(active);
                self.stored.mode.active = None;
                true
            }
            _ => false,
        }
    }

    /// `stored` をファイルに残す。残せたら、メモリの状態も `stored` にする（残せなければ何も変えない）。
    fn store(&mut self, stored: Stored) -> Result<(), String> {
        if let Some(file) = &self.file {
            let text = serde_json::to_string_pretty(&stored).map_err(|e| e.to_string())?;
            // 書きかけのファイルを読まないよう、隣に書いてから置き換える。
            let tmp = file.with_extension("json.tmp");
            fs::write(&tmp, text)
                .and_then(|()| fs::rename(&tmp, file))
                .map_err(|e| {
                    format!("おやすみモードの状態を {} に書けない: {e}", file.display())
                })?;
        }
        self.stored = stored;
        Ok(())
    }
}

impl Service {
    /// おやすみモードの状態を `file` から読み、以後の変更をそこへ残す。ファイルがなければ OFF で始める。
    pub fn load_overnight(&self, file: PathBuf) -> Result<(), String> {
        let stored = match fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str::<Stored>(&text)
                .map_err(|e| format!("おやすみモードの状態 {} を読めない: {e}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::default(),
            Err(e) => {
                return Err(format!(
                    "おやすみモードの状態 {} を読めない: {e}",
                    file.display()
                ));
            }
        };
        let mut overnight = lock(&self.overnight);
        overnight.file = Some(file);
        overnight.stored = stored;
        Ok(())
    }

    /// おやすみモードの今の状態。終わる時刻を過ぎていれば、ここで終わった夜にする。ファイルには書かない
    /// （読むだけの起動でも使えるように）。ファイルに残る終わった夜は、読み直したときに同じように片付く。
    pub fn overnight(&self) -> OvernightMode {
        let now = self.clock.now();
        let mut overnight = lock(&self.overnight);
        overnight.settle(now);
        overnight.stored.mode.clone()
    }

    /// 判断待ち `id` を今、携帯に知らせるか。おやすみモードの夜は、MCP 窓口の接続の許可だけを知らせ、
    /// ほかは朝のまとめに回す（利用者が決めた扱い、`docs/overnight-mode.md`）。
    pub fn pushes_now(&self, id: &AttentionId) -> bool {
        !self.is_overnight() || super::cloud::is_connect_ask(id)
    }

    /// 今がおやすみモードの夜の中か。
    pub fn is_overnight(&self) -> bool {
        self.overnight().active.is_some()
    }

    /// おやすみモードを ON・OFF にする。利用者の操作だけで、bot の道具には出さない。
    pub fn set_overnight(&self, request: SetOvernightRequest) -> Result<OvernightMode, ApiError> {
        let now = self.clock.now();
        let mut overnight = lock(&self.overnight);
        overnight.settle(now);
        let mut next = overnight.stored.clone();
        if request.on {
            let until = request
                .until
                .ok_or_else(|| invalid("ON にするときは終わる時刻（until）が要る"))?;
            if until <= now {
                return Err(invalid("終わる時刻（until）は今より後にする"));
            }
            if now.secs_until(until) > MAX_OVERNIGHT_HOURS * 3600 {
                return Err(invalid(format!(
                    "終わる時刻（until）は今から {MAX_OVERNIGHT_HOURS} 時間までにする"
                )));
            }
            if next.mode.active.is_none() {
                overnight.tried.clear();
                // 新しい夜。前の夜（朝のまとめに使う最後の夜）より古い記録は捨てる。
                let last = next.mode.last;
                next.decided
                    .retain(|d| last.is_some_and(|night| night.contains(d.at)));
            }
            let since = next.mode.active.map_or(now, |active| active.since);
            next.mode.active = Some(OvernightSpan { since, until });
        } else {
            if request.until.is_some() {
                return Err(invalid("OFF にするときは終わる時刻（until）を省く"));
            }
            if let Some(active) = next.mode.active.take() {
                // 時計が戻っていても、範囲が逆さにならないようにする。
                let until = if now < active.since {
                    active.since
                } else {
                    now
                };
                next.mode.last = Some(OvernightSpan {
                    since: active.since,
                    until,
                });
            }
        }
        overnight.store(next).map_err(invalid)?;
        Ok(overnight.stored.mode.clone())
    }

    /// 最後に終わった夜のまとめ。まだ一度も終わっていなければ `not_found`。
    pub fn overnight_summary(&self) -> Result<OvernightSummary, ApiError> {
        let night = self
            .overnight()
            .last
            .ok_or_else(|| not_found("終わったおやすみモードの夜"))?;
        self.summarize_night(night)
    }

    fn summarize_night(&self, night: OvernightSpan) -> Result<OvernightSummary, ApiError> {
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        let shown =
            |item: &AttentionItem| item.session.as_ref().is_none_or(|id| !hidden.contains(id));
        let is_notice = |item: &AttentionItem| {
            [STALL_PREFIX, OVERLAP_PREFIX, SCHEDULE_FAILED_PREFIX]
                .iter()
                .any(|prefix| item.id.0.starts_with(prefix))
        };
        // 自動の答えが多くても押し出されないよう、利用者の側の閉じた判断待ちだけを読む。
        let closed = inner
            .store
            .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)?;
        drop(inner);

        // この夜に Deck が答えた判断待ちと、答えた時刻。
        let decided_at: HashMap<AttentionId, Timestamp> = lock(&self.overnight)
            .stored
            .decided
            .iter()
            .filter(|d| night.contains(d.at))
            .map(|d| (d.id.clone(), d.at))
            .collect();
        let mut waiting = Vec::new();
        let mut decided = Vec::new();
        let mut notices = Vec::new();
        for item in state.open_attention.iter().filter(|item| shown(item)) {
            // 答えたが、閉じる出来事がまだ届いていないもの。
            if decided_at.contains_key(&item.id) {
                decided.push(item.clone());
                continue;
            }
            // 前から開いていて、期限が来たのに、推す案で進めずに待たせているもの（#829・#844）。頼んだ bot は
            // 進むつもりでいるので、答えるまで朝に知らせる。
            let held = item.on_timeout == TimeoutDefault::Proceed
                && item.deadline.is_some_and(|at| at < night.until);
            if !night.contains(item.created_at) && !held {
                continue;
            }
            match is_notice(item) {
                true => notices.push(item.clone()),
                false => waiting.push(item.clone()),
            }
        }
        // 期限で断って保留にしたもの（#841）は、保留のほうを「待っているもの」に出す。
        let held: Vec<&AttentionItem> = state
            .open_attention
            .iter()
            .chain(&closed)
            .filter(|item| is_held_permission(&item.id))
            // 前の夜までに答えた保留は、今夜断ったものと関係がない。
            .filter(|item| item.resolved_at.is_none_or(|at| at >= night.since))
            .collect();
        let is_held = |item: &AttentionItem| {
            held.iter().any(|held| {
                held.replaces.as_ref() == Some(&item.id)
                    || super::held_permission::same_step(held, item)
            })
        };
        let mut declined = Vec::new();
        let mut timed_out = Vec::new();
        for item in closed.iter().filter(|item| shown(item)) {
            if decided_at
                .get(&item.id)
                .is_some_and(|at| closed_by_our_answer(item, *at))
            {
                decided.push(item.clone());
                continue;
            }
            if is_notice(item) {
                if night.contains(item.created_at) {
                    notices.push(item.clone());
                }
                continue;
            }
            let expired_at_night = item.resolution == Some(AttentionResolution::Expired)
                && item.resolved_at.is_some_and(|at| night.contains(at));
            if !expired_at_night {
                continue;
            }
            match item.kind {
                AttentionKind::Permission if is_held(item) => {}
                AttentionKind::Permission => declined.push(item.clone()),
                _ => timed_out.push(item.clone()),
            }
        }
        let mut lists = [waiting, decided, declined, timed_out, notices];
        for list in &mut lists {
            list.sort_by_key(|item| item.created_at);
            list.iter_mut().for_each(attention::decorate);
            self.mark_explained(list)?;
        }
        let [waiting, decided, declined, timed_out, notices] = lists;
        let undo = decided
            .iter()
            .filter_map(|item| {
                Some(OvernightUndo {
                    attention: item.id.clone(),
                    how: super::overnight_decide::undo_hint(item, &state)?,
                })
            })
            .collect();
        Ok(OvernightSummary {
            night,
            waiting,
            decided,
            undo,
            declined,
            timed_out,
            notices,
        })
    }

    /// 今の夜に Deck が答えた判断待ちとして残す。残せなくても、この起動の間はメモリに持つ。
    pub(super) fn record_overnight_decision(&self, id: &AttentionId, at: Timestamp) {
        let mut overnight = lock(&self.overnight);
        let mut next = overnight.stored.clone();
        next.decided.push(Decided { id: id.clone(), at });
        if let Err(e) = overnight.store(next) {
            eprintln!("deck-service: {e}");
            overnight
                .stored
                .decided
                .push(Decided { id: id.clone(), at });
        }
    }

    /// 答えられなかったので、記録を取り消す。
    pub(super) fn forget_overnight_decision(&self, id: &AttentionId) {
        let mut overnight = lock(&self.overnight);
        let mut next = overnight.stored.clone();
        next.decided.retain(|d| &d.id != id);
        if let Err(e) = overnight.store(next) {
            eprintln!("deck-service: {e}");
            overnight.stored.decided.retain(|d| &d.id != id);
        }
    }

    /// 今の夜に答えようとして答えられなかったので、同じ夜には答え直さない。
    pub(super) fn mark_overnight_tried(&self, id: &AttentionId) {
        lock(&self.overnight).tried.insert(id.clone());
    }

    /// 今の夜に `id` へ答えようとして答えられなかったか。
    pub(super) fn tried_overnight(&self, id: &AttentionId) -> bool {
        lock(&self.overnight).tried.contains(id)
    }

    /// おやすみモードで Deck が答えた判断待ち（今の夜と最後の夜の分）。
    pub(super) fn overnight_decided_ids(&self) -> HashSet<AttentionId> {
        lock(&self.overnight)
            .stored
            .decided
            .iter()
            .map(|d| d.id.clone())
            .collect()
    }

    /// `id` をおやすみモードで Deck が答えたか。
    pub(super) fn decided_overnight(&self, id: &AttentionId) -> bool {
        lock(&self.overnight)
            .stored
            .decided
            .iter()
            .any(|d| &d.id == id)
    }

    /// 夜が終わっていて、まとめの通知をまだ済ませていなければ、件数を ntfy で1通送って済ませる。
    /// 通知を切っているときや、終わってから [`SUMMARY_PUSH_HOURS`] より後に気づいたときは、送らずに
    /// 済ませる。送れなければ、次の見回りで [`SUMMARY_PUSH_TRIES`] 回まで送り直す。見回りから1分ごとに
    /// 呼ぶ。
    pub fn overnight_tick(&self) {
        let now = self.clock.now();
        let night = {
            let mut overnight = lock(&self.overnight);
            overnight.settle(now);
            match overnight.stored.mode.last {
                Some(last) if overnight.stored.summary_done != Some(last.until) => last,
                _ => return,
            }
        };
        let fresh = night.until.secs_until(now) <= SUMMARY_PUSH_HOURS * 3600;
        let sender = self.notifications.get().and_then(|n| n.sender());
        if fresh && let Some(ntfy) = sender {
            match self.summarize_night(night) {
                Ok(summary) => {
                    let result = ntfy.send(&ntfy.overnight_message(&summary));
                    if let Err(e) = &result {
                        eprintln!(
                            "deck-service: おやすみモードのまとめを ntfy に送れなかった: {e}"
                        );
                    }
                    let failed = result.is_err();
                    if let Some(notifications) = self.notifications.get() {
                        notifications.record(now, false, result);
                    }
                    if failed {
                        let mut overnight = lock(&self.overnight);
                        let tries = match overnight.failed_pushes {
                            Some((until, tries)) if until == night.until => tries + 1,
                            _ => 1,
                        };
                        overnight.failed_pushes = Some((night.until, tries));
                        if tries < SUMMARY_PUSH_TRIES {
                            return;
                        }
                    }
                }
                Err(e) => {
                    // 読めなければ、次の見回りでもう一度。
                    eprintln!(
                        "deck-service: おやすみモードのまとめを作れない: {}",
                        e.message
                    );
                    return;
                }
            }
        }
        let mut overnight = lock(&self.overnight);
        // 見回りの間に夜が変わっていたら、その夜は次の見回りで扱う。
        if overnight.stored.mode.last != Some(night) {
            return;
        }
        let mut next = overnight.stored.clone();
        next.summary_done = Some(night.until);
        if let Err(e) = overnight.store(next) {
            // 残せなくても、この起動の間は二度送らない。
            eprintln!("deck-service: {e}");
            overnight.stored.summary_done = Some(night.until);
        }
    }
}

/// Deck が `at` に答えたあとに閉じる出来事が届くまでの、ふつうの長さの上限。これより後に閉じたもの
/// （閉じる出来事が届かずに朝に利用者が答えた、など）は、Deck が決めたものとしてまとめに載せない。
const DECIDED_CLOSE_SECS: i64 = 10 * 60;

/// 閉じた判断待ち `item` が、Deck が `at` に答えたことで閉じたものか。
fn closed_by_our_answer(item: &AttentionItem, at: Timestamp) -> bool {
    item.resolved_at
        .is_some_and(|resolved| (0..=DECIDED_CLOSE_SECS).contains(&at.secs_until(resolved)))
}
