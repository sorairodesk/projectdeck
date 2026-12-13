//! 週ごとの振り返り（#230）の文と並べ方。画面は `view/weekly_review.rs`。
//!
//! サービスが集めた1週間分（`GET /v2/weekly-review`）を、見出しの数と、節ごとの行の文に直す。

use deck_api::{
    ProjectId, StateSnapshot, Timestamp, WeeklyCost, WeeklyIncidentKind, WeeklyReview,
    percent_encode, weekly_review_paths,
};

use crate::claude_usage::usd;

/// 問い合わせのパス。企画を省くと全部の企画。
pub fn api_path(project: Option<&ProjectId>, days: u32) -> String {
    let base = weekly_review_paths::WEEKLY_REVIEW;
    match project {
        Some(project) => format!("{base}?days={days}&project={}", percent_encode(&project.0)),
        None => format!("{base}?days={days}"),
    }
}

/// 見出しの下に並べる数の1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Count {
    pub label: &'static str,
    pub value: usize,
    /// 目を引かせたい数（止まった Track・失敗・判断待ち）で、1つ以上あるか。
    pub warn: bool,
}

/// 見出しの数。
pub fn counts(review: &WeeklyReview) -> Vec<Count> {
    let count = |label, value: usize, warn| Count {
        label,
        value,
        warn: warn && value > 0,
    };
    vec![
        count("決めた判断", review.decisions.len(), false),
        count("終わった Track", review.tracks_done.len(), false),
        count("止まった Track", review.tracks_stalled.len(), true),
        count("失敗", review.incidents.len(), true),
        count("答えていない判断待ち", review.pending.len(), true),
    ]
}

/// 失敗を種類ごとに数えた1行（「CI の失敗 3・レビューの差し戻し 1」）。失敗がなければ `None`。
pub fn incident_breakdown(review: &WeeklyReview) -> Option<String> {
    let kinds = [
        WeeklyIncidentKind::CiFailed,
        WeeklyIncidentKind::ReviewDeclined,
        WeeklyIncidentKind::QueueFailed,
        WeeklyIncidentKind::MergeConflict,
        WeeklyIncidentKind::Other,
    ];
    let parts: Vec<String> = kinds
        .iter()
        .filter_map(|kind| {
            let n = review.incidents.iter().filter(|i| i.kind == *kind).count();
            (n > 0).then(|| format!("{} {n}", kind.label()))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("・"))
}

/// 費用の1行。数えた範囲が振り返りの期間より短ければ、そのことを書く。
pub fn cost_line(cost: &WeeklyCost, since: Timestamp, now: Timestamp) -> String {
    let usage = &cost.usage;
    let mut line = format!(
        "金額の目安 {}（応答 {} 回）",
        usd(usage.cost_micro_usd),
        usage.requests
    );
    if cost.counted_since > since {
        let days = (now.unix_secs() - cost.counted_since.unix_secs()).max(0) / (24 * 60 * 60);
        line.push_str(&format!(
            "。数えたのは直近 {} 日分だけで、振り返りの期間より短い",
            days.max(1)
        ));
    }
    if usage.unpriced_requests > 0 {
        line.push_str(&format!(
            "。単価の分からない応答 {} 回は金額に入っていない",
            usage.unpriced_requests
        ));
    }
    line
}

/// 企画の名前。分からなければ ID のまま。
pub fn project_name(snapshot: Option<&StateSnapshot>, project: &ProjectId) -> String {
    snapshot
        .and_then(|s| s.projects.iter().find(|p| &p.id == project))
        .map_or_else(|| project.0.clone(), |p| p.name.clone())
}

/// 日数の札の文。
pub fn days_label(days: u32) -> String {
    format!("直近 {days} 日")
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        ClaudeUsageBreakdown, Column, IssueNumber, RepoRef, TrackId, WeeklyIncident, WeeklyTrack,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn incident(kind: WeeklyIncidentKind) -> WeeklyIncident {
        WeeklyIncident {
            at: at(0),
            kind,
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            pr: IssueNumber(1),
            title: "題".into(),
            reason: None,
            failed_checks: vec![],
            issues: vec![],
        }
    }

    fn review() -> WeeklyReview {
        WeeklyReview {
            since: at(0),
            until: at(7 * 86_400),
            project: None,
            decisions: vec![],
            pending: vec![],
            tracks_done: vec![],
            tracks_stalled: vec![WeeklyTrack {
                id: TrackId("t".into()),
                project: ProjectId("p".into()),
                title: "止まった".into(),
                column: Column::InProgress,
                updated_at: at(0),
            }],
            incidents: vec![
                incident(WeeklyIncidentKind::CiFailed),
                incident(WeeklyIncidentKind::ReviewDeclined),
                incident(WeeklyIncidentKind::CiFailed),
            ],
            incidents_error: None,
            cost: None,
        }
    }

    #[test]
    fn paths_encode_the_project() {
        assert_eq!(api_path(None, 7), "/v2/weekly-review?days=7");
        assert_eq!(
            api_path(Some(&ProjectId("a b".into())), 3),
            "/v2/weekly-review?days=3&project=a%20b"
        );
    }

    #[test]
    fn counts_mark_only_the_worrying_ones_that_are_there() {
        let counts = counts(&review());
        let warned: Vec<&str> = counts.iter().filter(|c| c.warn).map(|c| c.label).collect();
        assert_eq!(warned, ["止まった Track", "失敗"]);
        assert_eq!(counts[3].value, 3);
    }

    #[test]
    fn incidents_are_counted_by_kind() {
        assert_eq!(
            incident_breakdown(&review()).as_deref(),
            Some("CI の失敗 2・レビューの差し戻し 1")
        );
        let mut empty = review();
        empty.incidents.clear();
        assert_eq!(incident_breakdown(&empty), None);
    }

    #[test]
    fn the_cost_line_says_when_it_covers_less_than_the_week() {
        let cost = WeeklyCost {
            counted_since: at(4 * 86_400),
            usage: ClaudeUsageBreakdown {
                cost_micro_usd: 12_340_000,
                requests: 42,
                unpriced_requests: 2,
                ..ClaudeUsageBreakdown::default()
            },
        };
        assert_eq!(
            cost_line(&cost, at(0), at(7 * 86_400)),
            "金額の目安 $12.34（応答 42 回）。数えたのは直近 3 日分だけで、振り返りの期間より短い。単価の分からない応答 2 回は金額に入っていない"
        );
        let whole = WeeklyCost {
            counted_since: at(0),
            usage: ClaudeUsageBreakdown::default(),
        };
        assert_eq!(
            cost_line(&whole, at(0), at(7 * 86_400)),
            "金額の目安 $0（応答 0 回）"
        );
    }
}
