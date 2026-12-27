//! 看板のカードに出す、bot の動きの様子。
//!
//! カードの更新は人の操作でも動くので、停滞の目安にはしない。基準は bot（エージェント）の観測で、
//! 次を分けて出す。分けないと、警告の意味が誤って伝わる。
//!
//! - 動いている：観測できていて、状態や発言が最近変わった。
//! - 人や順番を待っている：回答・許可・起こす順番か、利用枠の戻りを待っている。長く変わらなくても警告しない。
//! - 動きがない：観測はできている（`freshness` が新しい）が、状態や発言が長く変わっていない。
//! - 観測できていない：観測そのものが止まっている（セッションの異常終了、監視の失敗など）。
//! - 一時停止：Deck の更新のために止めた。更新のあと Deck が続きを頼むので、警告しない。
//! - 終わった：セッションが終わったか中断した。観測が止まるのは当たり前なので、観測できていないとは
//!   言わず、終わった時刻を出す。
//!
//! 時刻の文言は1分ごとに進む「今」で作り直す（カードごとにタイマーは持たない）。

use deck_api::{Column, PausedHold, SessionState, Timestamp};

use crate::cards::ago;
use crate::chat::state_label;
use crate::codex::ENDING_LABEL;

/// WIP のカードで、これだけ動きがなければ警告の色にする（3時間）。
///
/// 警告が点きっぱなしだと慣れて見なくなるので、長めにしてある。企画ごとに変えるのは次の段階。
pub const IDLE_WARN_SECS: i64 = 3 * 3600;

/// カードの元にした観測。セッションのないカードは持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pulse {
    /// カードに出しているセッションの状態（[`deck_api::TrackCard::activity`]）。
    pub activity: SessionState,
    /// `activity` の `Interrupted` が、終わる途中の Codex か（[`crate::cards::CardSessions::ending`]）。
    pub ending: bool,
    /// 表示の時点で観測が新しいか。利用枠の戻りを待つカードは、待っていることをサービスの記録で知るので、いつも真。
    pub observing: bool,
    /// 最後に観測した時刻。
    pub observed_at: Option<Timestamp>,
    /// 最後に動いた時刻（[`deck_api::TrackCard::moved_at`]）。この欄を返す前のサービスでは
    /// `None` で、そのときは観測の時刻で代える。
    pub moved_at: Option<Timestamp>,
    /// Deck の更新のために一時停止した時刻（[`crate::chat::paused_since`]）。
    pub paused_at: Option<Timestamp>,
    /// その続きを、更新が済んでもまだ頼めないわけ。
    pub paused_hold: Option<PausedHold>,
}

/// 動きの様子の分け方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PulseKind {
    /// 観測できていて、最近動いた。
    Moving,
    /// 人の回答・許可か、起こす順番か、利用枠の戻りを待っている。
    Waiting,
    /// 観測はできているが、[`IDLE_WARN_SECS`] 以上動いていない。
    Idle,
    /// 観測が止まっている。最後の状態を事実として扱わない。
    Unobserved,
    /// Deck の更新のために一時停止している。更新のあと Deck が続きを頼む。
    Paused,
    /// セッションが終わった（正常終了・失敗）か、中断した。
    Ended,
}

/// カードに出す1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulseLine {
    pub kind: PulseKind,
    /// いつも出す文言（`最後の動き 3分前` など）。
    pub text: String,
    /// ホバーで出す説明。
    pub note: &'static str,
    /// 警告の色にするか。WIP の列で動きがなく、判断待ちのチップも出ていないときだけ。
    pub warn: bool,
}

/// サービスの時計とブラウザの時計のずれ（秒、サービスが進んでいれば正）を、受けた応答から決め直す。
///
/// `server` は応答を作った時刻（`generated_at`）、`browser` は受けたときのブラウザの時刻、`known` は
/// 今使っているずれ。秒への切り捨てと通信の遅れで1秒ほどは揺れるので、2秒以上変わったときだけ新しい
/// 値を返す（返さなければ `known` のまま）。時刻を比べる所は、ブラウザの時刻にこれを足して使う。
pub fn clock_skew(server: Timestamp, browser: Timestamp, known: i64) -> Option<i64> {
    let skew = browser.secs_until(server);
    ((skew - known).abs() >= 2).then_some(skew)
}

/// ブラウザの時刻を、ずれ（[`clock_skew`]）の分だけサービスの時計に寄せる。
pub fn shift(at: Timestamp, skew: i64) -> Timestamp {
    Timestamp::from_unix_secs(at.unix_secs().saturating_add(skew)).unwrap_or(at)
}

/// 終わった（これ以上動かない）状態か。中断も、次の送信までは動かないのでここに入れる。
fn ended(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Done | SessionState::Failed | SessionState::Interrupted
    )
}

/// 人の操作か順番を待っている状態か。長く変わらなくても bot の停滞ではない。
fn waiting(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::WaitingInput | SessionState::WaitingPermission | SessionState::Queued
    )
}

impl Pulse {
    /// 最後に動いた時刻。動きの時刻を返さない古いサービスでは観測の時刻で代える。
    fn last_move(&self) -> Option<Timestamp> {
        self.moved_at.or(self.observed_at)
    }

    /// `now` の時点の分け方。
    pub fn kind(&self, now: Timestamp) -> PulseKind {
        if self.paused_at.is_some() {
            return PulseKind::Paused;
        }
        if ended(self.activity) {
            return PulseKind::Ended;
        }
        if !self.observing {
            return PulseKind::Unobserved;
        }
        if waiting(self.activity) {
            return PulseKind::Waiting;
        }
        match self.last_move() {
            Some(at) if at.secs_until(now) >= IDLE_WARN_SECS => PulseKind::Idle,
            _ => PulseKind::Moving,
        }
    }

    /// カードに出す1行。`waiting` は判断待ちのチップが出ているか（出ていれば重ねて警告しない）。
    pub fn line(&self, column: Column, waiting: bool, now: Timestamp) -> PulseLine {
        let kind = self.kind(now);
        let last_move = || match self.last_move() {
            Some(at) => format!("最後の動き {}", ago(at, now)),
            None => "最後の動き 不明".to_owned(),
        };
        let (text, note) = match kind {
            PulseKind::Moving => (last_move(), "観測できていて、最近動いています"),
            PulseKind::Waiting => (
                last_move(),
                "回答・許可か、起こす順番か、利用枠の戻りを待っています",
            ),
            PulseKind::Idle => (
                format!("{}から動きなし", ago(self.last_move().unwrap_or(now), now)),
                "観測はできていますが、状態や発言が長く変わっていません",
            ),
            PulseKind::Unobserved => (
                match self.observed_at {
                    Some(at) => format!("{}から観測できていない", ago(at, now)),
                    None => "観測できていない".to_owned(),
                },
                "観測が止まっています（セッションの異常終了や監視の失敗など）。今の状態は分かりません",
            ),
            PulseKind::Paused => (
                format!("一時停止 {}", ago(self.paused_at.unwrap_or(now), now)),
                match self.paused_hold {
                    None => {
                        "Deck の更新のために止めました。更新が済んで、続けられるようになったら、Deck が続きを頼みます"
                    }
                    Some(PausedHold::BotStopped) => {
                        "Deck の更新のために止めました。bot を再開したら Deck が続きを頼みます"
                    }
                    Some(PausedHold::RepoProtected) => {
                        "Deck の更新のために止めました。リポジトリの保護を解いたら Deck が続きを頼みます。保護は「bot の一時停止」の欄で解けます"
                    }
                },
            ),
            PulseKind::Ended if self.ending => (
                ENDING_LABEL.to_owned(),
                "Codex の会話を終わらせています。続きは送れません",
            ),
            PulseKind::Ended => (
                match self.last_move() {
                    Some(at) => format!("{} {}", state_label(self.activity), ago(at, now)),
                    None => state_label(self.activity).to_owned(),
                },
                "セッションは終わったか中断しています。これ以上の動きは待っていません",
            ),
        };
        PulseLine {
            kind,
            text,
            note,
            warn: kind == PulseKind::Idle && column == Column::InProgress && !waiting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + offset).unwrap()
    }

    fn pulse(observing: bool, observed: Option<i64>, moved: Option<i64>) -> Pulse {
        Pulse {
            activity: SessionState::Working,
            ending: false,
            observing,
            observed_at: observed.map(at),
            moved_at: moved.map(at),
            paused_at: None,
            paused_hold: None,
        }
    }

    #[test]
    fn a_session_paused_for_an_update_is_not_a_stalled_or_ended_one() {
        // 止めたセッションの観測は古くなるが、異常ではない。
        let paused = Pulse {
            activity: SessionState::Interrupted,
            paused_at: Some(at(0)),
            ..pulse(false, Some(0), Some(0))
        };
        let line = paused.line(Column::InProgress, false, at(4 * 3600));
        assert_eq!(line.kind, PulseKind::Paused);
        assert_eq!(line.text, "一時停止 4時間前");
        assert!(!line.warn);
        assert!(line.note.contains("続けられるようになったら"));
        for (hold, why) in [
            (PausedHold::BotStopped, "bot を再開したら"),
            (PausedHold::RepoProtected, "リポジトリの保護を解いたら"),
        ] {
            let held = Pulse {
                paused_hold: Some(hold),
                ..paused
            };
            let note = held.line(Column::InProgress, false, at(0)).note;
            assert!(note.contains(why), "{note}");
        }
    }

    #[test]
    fn relative_time_reads_in_minutes_hours_and_days() {
        let now = at(10 * 86_400);
        let ago = |secs: i64| {
            ago(
                Timestamp::from_unix_secs(now.unix_secs() - secs).unwrap(),
                now,
            )
        };
        assert_eq!(ago(20), "たった今");
        assert_eq!(ago(3 * 60 + 10), "3分前");
        assert_eq!(ago(2 * 3600 + 59), "2時間前");
        assert_eq!(ago(86_400 + 5), "1日前");
        // 時計のずれで未来になっても「たった今」にする。
        assert_eq!(ago(-30), "たった今");
    }

    #[test]
    fn idle_and_unobserved_are_told_apart() {
        let now = at(IDLE_WARN_SECS);
        // 観測は新しいが、動いたのは閾値ちょうど前：動きがない。
        assert_eq!(
            pulse(true, Some(IDLE_WARN_SECS - 10), Some(0)).kind(now),
            PulseKind::Idle
        );
        // 1秒足りなければ動いている。
        assert_eq!(
            pulse(true, Some(IDLE_WARN_SECS - 10), Some(1)).kind(now),
            PulseKind::Moving
        );
        // 観測が古い：最近動いていても、観測できていない。
        assert_eq!(
            pulse(
                false,
                Some(IDLE_WARN_SECS - 400),
                Some(IDLE_WARN_SECS - 400)
            )
            .kind(now),
            PulseKind::Unobserved
        );
        assert_eq!(pulse(false, None, None).kind(now), PulseKind::Unobserved);
        // 動きの時刻がない古いサービスでは、観測の時刻で代える。
        assert_eq!(pulse(true, Some(0), None).kind(now), PulseKind::Idle);
        assert_eq!(pulse(true, Some(60), None).kind(now), PulseKind::Moving);
        assert_eq!(pulse(true, None, None).kind(now), PulseKind::Moving);
    }

    #[test]
    fn line_says_which_case_it_is() {
        let now = at(5 * 3600);
        let moving = pulse(true, Some(5 * 3600 - 30), Some(5 * 3600 - 180)).line(
            Column::InProgress,
            false,
            now,
        );
        assert_eq!(moving.text, "最後の動き 3分前");
        assert!(!moving.warn);

        let idle = pulse(true, Some(5 * 3600 - 30), Some(0)).line(Column::InProgress, false, now);
        assert_eq!(idle.kind, PulseKind::Idle);
        assert_eq!(idle.text, "5時間前から動きなし");
        assert!(idle.warn);

        let unobserved = pulse(false, Some(3 * 3600), Some(0)).line(Column::InProgress, false, now);
        assert_eq!(unobserved.text, "2時間前から観測できていない");
        assert!(
            !unobserved.warn,
            "観測できていないものは、動きがないとは言わない"
        );
        assert_eq!(
            pulse(false, None, None)
                .line(Column::InProgress, false, now)
                .text,
            "観測できていない"
        );
    }

    #[test]
    fn warning_only_on_wip_without_a_waiting_chip() {
        let now = at(86_400);
        let idle = pulse(true, Some(86_400 - 30), Some(0));
        assert!(idle.line(Column::InProgress, false, now).warn);
        // 判断待ちのチップが出ていれば、重ねて警告しない。
        assert!(!idle.line(Column::InProgress, true, now).warn);
        // WIP でない列では警告しない（文言は出す）。
        for column in [Column::Idea, Column::Todo, Column::Preview, Column::Done] {
            let line = idle.line(column, false, now);
            assert!(!line.warn);
            assert_eq!(line.text, "1日前から動きなし");
        }
    }

    #[test]
    fn ended_sessions_say_when_they_ended() {
        let now = at(86_400);
        for (state, label) in [
            (SessionState::Done, "終了"),
            (SessionState::Failed, "失敗"),
            (SessionState::Interrupted, "中断"),
        ] {
            // 終わったセッションは観測が止まるが、観測できていないとは言わない。
            let ended = Pulse {
                activity: state,
                ..pulse(false, Some(600), Some(0))
            };
            assert_eq!(ended.kind(now), PulseKind::Ended);
            let line = ended.line(Column::InProgress, false, now);
            assert_eq!(line.text, format!("{label} 1日前"));
            assert!(!line.warn);
            // 動きの時刻がなければ観測の時刻、どちらもなければ状態だけ。
            let older = Pulse {
                moved_at: None,
                ..ended
            };
            assert_eq!(
                older.line(Column::InProgress, false, now).text,
                format!("{label} 23時間前")
            );
            let unknown = Pulse {
                observed_at: None,
                ..older
            };
            assert_eq!(unknown.line(Column::InProgress, false, now).text, label);
        }
    }

    /// 終わる途中の Codex は、続きを送れる中断と言わない。
    #[test]
    fn an_ending_codex_is_not_called_interrupted() {
        let ending = Pulse {
            activity: SessionState::Interrupted,
            ending: true,
            ..pulse(true, Some(0), Some(0))
        };
        let line = ending.line(Column::InProgress, false, at(60));
        assert_eq!(line.text, ENDING_LABEL);
        assert!(!line.note.contains("中断") && !line.warn);
    }

    #[test]
    fn waiting_for_a_person_or_a_turn_is_not_a_stall() {
        let now = at(86_400);
        for state in [
            SessionState::WaitingInput,
            SessionState::WaitingPermission,
            SessionState::Queued,
        ] {
            let waiting = Pulse {
                activity: state,
                ..pulse(true, Some(86_400 - 30), Some(0))
            };
            assert_eq!(waiting.kind(now), PulseKind::Waiting);
            let line = waiting.line(Column::InProgress, false, now);
            assert_eq!(line.text, "最後の動き 1日前");
            assert!(!line.warn, "{state:?} は人か順番を待っているので警告しない");
            // 観測が止まっていれば、待っていても観測できていないとして出す。
            let lost = Pulse {
                observing: false,
                ..waiting
            };
            assert_eq!(lost.kind(now), PulseKind::Unobserved);
        }
        // 次の送信待ち（idle）は bot が止まっているので、長ければ警告する。
        let idle = Pulse {
            activity: SessionState::Idle,
            ..pulse(true, Some(86_400 - 30), Some(0))
        };
        assert!(idle.line(Column::InProgress, false, now).warn);
    }

    #[test]
    fn clock_skew_moves_only_on_a_real_change() {
        // サービスが90秒進んでいる。
        assert_eq!(clock_skew(at(90), at(0), 0), Some(90));
        // 1秒の揺れでは変えない。
        assert_eq!(clock_skew(at(91), at(0), 90), None);
        assert_eq!(clock_skew(at(89), at(0), 90), None);
        // 遅れているときは負。
        assert_eq!(clock_skew(at(0), at(120), 90), Some(-120));
        assert_eq!(shift(at(0), -120), at(-120));
        assert_eq!(shift(at(0), 0), at(0));
    }
}
