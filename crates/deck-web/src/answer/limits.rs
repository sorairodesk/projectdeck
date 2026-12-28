//! 企画の設定の「判断待ちの上限」（#272）。ブラウザなしで試せる部分（画面は `view/project_settings.rs`）。
//!
//! 企画の開いている判断待ちが上限に届くと、Deck はその企画の新しい作業の始まり（Todo の Track の
//! 知らせと、前の Track を待つ Track の自動の開始）を止める。上限と1日に答える数の目安は、選ぶとすぐ
//! 保存する（`POST /v2/attention-limits`）。目安は今は表示と記録だけで、何も止めない。

use crate::sort::SmallSort;
use deck_api::{AttentionLimits, HeldProject, ProjectAttentionLimit, ProjectId};

/// 上限の選択肢（既定のほか）。今の値がここになければ、その値も並べる。
pub const HOLD_CHOICES: [u32; 8] = [3, 5, 8, 10, 15, 20, 30, 50];
/// 1日の目安の選択肢（目安なしのほか）。
pub const TARGET_CHOICES: [u32; 6] = [5, 10, 20, 30, 50, 100];
/// 既定（設定を省く）を表す選択肢の値。
pub const UNSET: &str = "unset";

/// 企画の設定。決めていなければ `None`。
pub fn limit_of<'a>(
    limits: &'a AttentionLimits,
    project: &ProjectId,
) -> Option<&'a ProjectAttentionLimit> {
    limits.limits.iter().find(|limit| &limit.project == project)
}

/// 企画を止めているか。止めていればその記録。
pub fn held_of<'a>(limits: &'a AttentionLimits, project: &ProjectId) -> Option<&'a HeldProject> {
    limits.held.iter().find(|held| &held.project == project)
}

fn choices(list: &[u32], current: Option<u32>) -> Vec<u32> {
    let mut values = list.to_vec();
    if let Some(current) = current
        && !values.contains(&current)
    {
        values.push(current);
        values.small_sort();
    }
    values
}

/// 上限の選択肢（値、表示）。先頭は既定。
pub fn hold_options(current: Option<u32>, default: u32) -> Vec<(String, String)> {
    let mut options = vec![(UNSET.to_owned(), format!("既定（{default} 件）"))];
    options.extend(
        choices(&HOLD_CHOICES, current)
            .into_iter()
            .map(|n| (n.to_string(), format!("{n} 件"))),
    );
    options
}

/// 1日の目安の選択肢（値、表示）。先頭は目安なし。
pub fn target_options(current: Option<u32>) -> Vec<(String, String)> {
    let mut options = vec![(UNSET.to_owned(), "目安なし".to_owned())];
    options.extend(
        choices(&TARGET_CHOICES, current)
            .into_iter()
            .map(|n| (n.to_string(), format!("1日 {n} 件"))),
    );
    options
}

/// 選んだ値を読む。既定・目安なし（と読めない値）は `None`。
pub fn parse_choice(value: &str) -> Option<u32> {
    value.parse().ok().filter(|n| *n > 0)
}

/// 止めているときに出す説明。
pub fn held_text(held: &HeldProject) -> String {
    format!(
        "開いている判断待ちが {} 件で、上限の {} 件に届いているので、新しい作業の始まり（Todo の知らせと、前の Track を待つ Track の自動の開始）を止めています。{} 件を下回れば戻ります。",
        held.open, held.limit, held.limit
    )
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn limits() -> AttentionLimits {
        AttentionLimits {
            default_hold_limit: 10,
            limits: vec![ProjectAttentionLimit {
                project: ProjectId("p".into()),
                hold_limit: 7,
                daily_target: Some(12),
                updated_at: Timestamp::from_unix_secs(0).unwrap(),
            }],
            held: vec![HeldProject {
                project: ProjectId("p".into()),
                open: 8,
                limit: 7,
                since: None,
            }],
        }
    }

    #[test]
    fn options_start_with_the_default_and_keep_the_current_value() {
        let options = hold_options(Some(7), 10);
        assert_eq!(options[0], (UNSET.to_owned(), "既定（10 件）".to_owned()));
        assert!(options.contains(&("7".to_owned(), "7 件".to_owned())));
        assert_eq!(options.len(), HOLD_CHOICES.len() + 2);
        assert_eq!(hold_options(Some(10), 10).len(), HOLD_CHOICES.len() + 1);
        let options = target_options(Some(12));
        assert_eq!(options[0].1, "目安なし");
        assert!(options.contains(&("12".to_owned(), "1日 12 件".to_owned())));
    }

    #[test]
    fn choices_are_read_back() {
        assert_eq!(parse_choice("15"), Some(15));
        assert_eq!(parse_choice(UNSET), None);
        assert_eq!(parse_choice("0"), None);
    }

    #[test]
    fn the_project_and_its_hold_are_found() {
        let limits = limits();
        let p = ProjectId("p".into());
        assert_eq!(limit_of(&limits, &p).map(|l| l.hold_limit), Some(7));
        assert!(limit_of(&limits, &ProjectId("q".into())).is_none());
        let held = held_of(&limits, &p).unwrap();
        assert_eq!(
            held_text(held),
            "開いている判断待ちが 8 件で、上限の 7 件に届いているので、新しい作業の始まり（Todo の知らせと、前の Track を待つ Track の自動の開始）を止めています。7 件を下回れば戻ります。"
        );
    }
}
