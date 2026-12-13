//! おやすみモード（#412）の ON・OFF と、終わる時刻。種類ごとの扱いは `docs/overnight-mode.md`。
//!
//! 状態は `<data_dir>/overnight.json` に残し、サービスを入れ替えても続く。前の版はこのファイルを読まない
//! ので、前の版に戻すとおやすみモードは OFF として動く（利用者に聞く側に倒れる）。ファイルを読み込む
//! 前（試験など）は、メモリの中だけで持つ。
//!
//! 夜が終わると、朝のまとめ（[`Service::overnight_summary`]）の件数を携帯の通知（ntfy）で1通送る
//! （[`Service::overnight_tick`]）。送った夜はファイルに残し、入れ替えのあとに二度送らない。

use std::fs;
use std::path::PathBuf;

use deck_api::*;
use serde::{Deserialize, Serialize};

use super::attention_stats::STATS_CLOSED_LIMIT;
use super::overlap_watch::OVERLAP_PREFIX;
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
}

/// おやすみモードの状態と、残す先のファイル。
#[derive(Debug, Default)]
pub(super) struct Overnight {
    file: Option<PathBuf>,
    stored: Stored,
    /// まとめの通知が送れなかった回数（夜の終わる時刻ごと）。この起動の間だけ数える。
    failed_pushes: Option<(Timestamp, u32)>,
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
            item.id.0.starts_with(STALL_PREFIX) || item.id.0.starts_with(OVERLAP_PREFIX)
        };
        // 自動の答えが多くても押し出されないよう、利用者の側の閉じた判断待ちだけを読む。
        let closed = inner
            .store
            .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)?;
        drop(inner);

        let mut waiting = Vec::new();
        let mut notices = Vec::new();
        for item in state.open_attention.iter().filter(|item| shown(item)) {
            if !night.contains(item.created_at) {
                continue;
            }
            match is_notice(item) {
                true => notices.push(item.clone()),
                false => waiting.push(item.clone()),
            }
        }
        let mut declined = Vec::new();
        let mut timed_out = Vec::new();
        for item in closed.iter().filter(|item| shown(item)) {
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
                AttentionKind::Permission => declined.push(item.clone()),
                _ => timed_out.push(item.clone()),
            }
        }
        let mut lists = [waiting, declined, timed_out, notices];
        for list in &mut lists {
            list.sort_by_key(|item| item.created_at);
            list.iter_mut().for_each(attention::decorate);
        }
        let [waiting, declined, timed_out, notices] = lists;
        Ok(OvernightSummary {
            night,
            waiting,
            declined,
            timed_out,
            notices,
        })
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
