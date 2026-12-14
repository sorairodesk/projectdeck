//! 知らせ直しても答えのない判断待ちを、判断待ちの帯の先頭に固定する（#237）。ブラウザなしで試せる部分
//! （画面は `view/attention/decision_band.rs`）。
//!
//! 知らせ直しの履歴（`GET /v2/renotify-log`）を判断待ちごとにまとめ、知らせ直した回があるものを今の並びの
//! 前に寄せ、「知らせ直し n 回・○時間待ち」を添える。送れずに諦めた回も数え、文で分かるようにする。

use std::collections::HashMap;

use deck_api::{AttentionId, RenotifyLog};

/// 1つの判断待ちを知らせ直した記録のまとめ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Renotified {
    /// いちばん新しい回の番号（何回目まで知らせ直したか）。
    pub round: u32,
    /// そのうち送れずに諦めた回の数。
    pub gave_up: u32,
}

/// 知らせ直しの履歴を、判断待ちごとのまとめにする。開いているかは見ない（帯に出るのは開いているものだけ）。
pub fn renotified(log: &RenotifyLog) -> HashMap<AttentionId, Renotified> {
    let mut map = HashMap::<AttentionId, Renotified>::new();
    for entry in &log.entries {
        let seen = map.entry(entry.attention.clone()).or_default();
        seen.round = seen.round.max(entry.round);
        seen.gave_up += u32::from(!entry.sent);
    }
    map
}

/// `pinned` に当たるものを、それぞれの今の並びを保ったまま前に寄せる。
pub fn pin_first<T>(items: Vec<T>, pinned: impl Fn(&T) -> bool) -> Vec<T> {
    let (mut first, rest): (Vec<T>, Vec<T>) = items.into_iter().partition(|item| pinned(item));
    first.extend(rest);
    first
}

/// 待った時間（「45分」「5時間」「2日3時間」）。
pub fn waited(secs: i64) -> String {
    let secs = secs.max(0);
    match (secs / 86_400, secs % 86_400 / 3_600) {
        (0, 0) => format!("{}分", secs / 60),
        (0, h) => format!("{h}時間"),
        (d, 0) => format!("{d}日"),
        (d, h) => format!("{d}日{h}時間"),
    }
}

/// 固定した行に添える文。
pub fn renotified_text(seen: Renotified, waited_secs: i64) -> String {
    let gave_up = if seen.gave_up == 0 {
        String::new()
    } else if seen.gave_up == seen.round {
        "（どれも送れずに諦めた）".into()
    } else {
        format!("（うち {} 回は送れずに諦めた）", seen.gave_up)
    };
    format!(
        "知らせ直し {} 回{gave_up}・{}待ち",
        seen.round,
        waited(waited_secs)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{RenotifyLogEntry, Timestamp};

    fn entry(id: &str, round: u32, sent: bool) -> RenotifyLogEntry {
        RenotifyLogEntry {
            attention: AttentionId(id.into()),
            round,
            at: Timestamp::from_unix_secs(i64::from(round) * 3_600).unwrap(),
            sent,
            title: None,
            status: None,
            resolved_at: None,
        }
    }

    #[test]
    fn the_log_counts_the_latest_round_and_the_rounds_given_up() {
        let log = RenotifyLog {
            entries: vec![
                entry("a", 2, false),
                entry("b", 1, true),
                entry("a", 1, true),
            ],
        };
        let seen = renotified(&log);
        assert_eq!(
            seen[&AttentionId("a".into())],
            Renotified {
                round: 2,
                gave_up: 1
            }
        );
        assert_eq!(
            seen[&AttentionId("b".into())],
            Renotified {
                round: 1,
                gave_up: 0
            }
        );
        assert!(
            renotified(&RenotifyLog {
                entries: Vec::new()
            })
            .is_empty()
        );
    }

    #[test]
    fn renotified_items_move_ahead_and_keep_their_order() {
        let order = vec!["urgent", "pin1", "new", "pin2"];
        assert_eq!(
            pin_first(order, |id| id.starts_with("pin")),
            ["pin1", "pin2", "urgent", "new"]
        );
        assert_eq!(pin_first(vec!["a", "b"], |_| false), ["a", "b"]);
    }

    #[test]
    fn the_text_says_rounds_gave_ups_and_waiting() {
        let seen = |round, gave_up| Renotified { round, gave_up };
        assert_eq!(
            renotified_text(seen(2, 0), 5 * 3_600 + 59),
            "知らせ直し 2 回・5時間待ち"
        );
        assert_eq!(
            renotified_text(seen(2, 1), 26 * 3_600),
            "知らせ直し 2 回（うち 1 回は送れずに諦めた）・1日2時間待ち"
        );
        assert_eq!(
            renotified_text(seen(1, 1), 45 * 60),
            "知らせ直し 1 回（どれも送れずに諦めた）・45分待ち"
        );
        assert_eq!(waited(2 * 86_400), "2日");
        assert_eq!(waited(-5), "0分");
    }
}
