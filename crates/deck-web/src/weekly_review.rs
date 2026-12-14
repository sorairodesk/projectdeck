//! 週ごとの振り返り（#230）の文と並べ方。画面は `view/weekly_review.rs`。
//!
//! サービスが集めた1週間分（`GET /v2/weekly-review`）を、見出しの数と、節ごとの行の文に直す。

use deck_api::{
    CostLedger, CostTally, ProjectId, StateSnapshot, TrackId, WeeklyIncidentKind, WeeklyReview,
    percent_encode, weekly_review_paths,
};

use crate::claude_usage::usd;
use crate::cost_ledger::share;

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

/// 費用の節に並べる Track の数。
pub const COST_TRACKS_SHOWN: usize = 5;

/// 振り返りの費用の節（#229）。振り返りと同じ期間で読んだ費用の台帳から作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyLedger {
    /// 「$12.30・ターン 48・セッション 9」。この期間に Deck が動かした分がなければ `None`。
    pub total: Option<String>,
    /// 費用の多い Track（[`COST_TRACKS_SHOWN`] 件まで）。
    pub tracks: Vec<WeeklyTrackCost>,
    /// 出さなかった Track の数。
    pub more: usize,
}

/// 費用の節の Track 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyTrackCost {
    pub track: Option<TrackId>,
    pub project: Option<ProjectId>,
    pub label: String,
    /// 「$1.23・ターン 5（12.5%）」。割合は合計（企画で絞ったときはその企画の合計）に占めるもの。
    pub line: String,
}

/// 台帳から費用の節を作る。企画で絞ったときは、その企画の行と、その企画の Track だけを使う。
pub fn weekly_ledger(ledger: &CostLedger, project: Option<&ProjectId>) -> WeeklyLedger {
    let total = match project {
        None => ledger.total,
        Some(project) => ledger
            .by_project
            .iter()
            .find(|row| row.project.as_ref() == Some(project))
            .map(|row| row.tally)
            .unwrap_or_default(),
    };
    let mut tracks: Vec<_> = ledger
        .by_track
        .iter()
        .filter(|row| row.tally.turns > 0)
        .filter(|row| project.is_none_or(|p| row.project.as_ref() == Some(p)))
        .collect();
    tracks.sort_by_key(|row| std::cmp::Reverse(row.tally.cost_micro_usd));
    let more = tracks.len().saturating_sub(COST_TRACKS_SHOWN);
    let tracks = tracks
        .into_iter()
        .take(COST_TRACKS_SHOWN)
        .map(|row| {
            let share = share(&row.tally, &total);
            WeeklyTrackCost {
                track: row.track.clone(),
                project: row.project.clone(),
                label: row.label.clone(),
                line: format!(
                    "{}・ターン {}（{}.{}%）",
                    usd(row.tally.cost_micro_usd),
                    row.tally.turns,
                    share / 10,
                    share % 10
                ),
            }
        })
        .collect();
    WeeklyLedger {
        total: (total.turns > 0).then(|| tally_line(&total)),
        tracks,
        more,
    }
}

fn tally_line(tally: &CostTally) -> String {
    format!(
        "{}・ターン {}・セッション {}",
        usd(tally.cost_micro_usd),
        tally.turns,
        tally.sessions
    )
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
        Column, CostLedgerRow, CostLedgerRowKind, IssueNumber, RepoRef, Timestamp, WeeklyIncident,
        WeeklyTrack,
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
            time_use: vec![],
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

    fn track_row(project: &str, track: &str, cost: i64, turns: u32) -> CostLedgerRow {
        CostLedgerRow {
            kind: CostLedgerRowKind::Track,
            label: format!("Track {track}"),
            project: Some(ProjectId(project.into())),
            track: Some(TrackId(track.into())),
            role: None,
            model: None,
            tally: tally(cost, turns),
        }
    }

    fn tally(cost: i64, turns: u32) -> CostTally {
        CostTally {
            cost_micro_usd: cost,
            turns,
            sessions: turns.min(2),
            ..CostTally::default()
        }
    }

    fn ledger() -> CostLedger {
        let mut by_track: Vec<CostLedgerRow> = (1..=6)
            .map(|n| track_row("a", &format!("a{n}"), i64::from(n) * 1_000_000, 2))
            .collect();
        by_track.push(track_row("b", "b1", 50_000_000, 4));
        by_track.push(track_row("a", "idle", 0, 0));
        CostLedger {
            generated_at: at(7 * 86_400),
            since: at(0),
            until: at(7 * 86_400),
            total: tally(100_000_000, 20),
            by_project: vec![CostLedgerRow {
                kind: CostLedgerRowKind::Project,
                label: "A".into(),
                project: Some(ProjectId("a".into())),
                track: None,
                role: None,
                model: None,
                tally: tally(40_000_000, 12),
            }],
            by_track,
            by_executor: vec![],
        }
    }

    #[test]
    fn the_cost_section_lists_the_costliest_tracks_of_the_scope() {
        let all = weekly_ledger(&ledger(), None);
        assert_eq!(
            all.total.as_deref(),
            Some("$100.00・ターン 20・セッション 2")
        );
        assert_eq!(all.tracks[0].label, "Track b1");
        assert_eq!(all.tracks[0].line, "$50.00・ターン 4（50.0%）");
        assert_eq!(all.tracks.len(), COST_TRACKS_SHOWN);
        assert_eq!(all.more, 2);

        let a = weekly_ledger(&ledger(), Some(&ProjectId("a".into())));
        assert_eq!(a.total.as_deref(), Some("$40.00・ターン 12・セッション 2"));
        assert!(
            a.tracks
                .iter()
                .all(|t| t.project == Some(ProjectId("a".into())))
        );
        assert_eq!(a.tracks[0].line, "$6.00・ターン 2（15.0%）");
        assert_eq!(a.more, 1);

        let none = weekly_ledger(&ledger(), Some(&ProjectId("z".into())));
        assert_eq!(none.total, None);
        assert!(none.tracks.is_empty());
    }
}
