//! 費用の台帳（#229 の②）を、稼働状況の画面の表にする。台帳は `GET /v2/cost-ledger` が数えた
//! Deck が動かしたセッションの分で、企画・Track・実行役ごとの3つの表に分けて出す。

use std::collections::HashMap;

use deck_api::{
    CostLedger, CostLedgerRow, CostLedgerRowKind, CostTally, DeviceRoute, ProjectId, Timestamp,
    TrackId, percent_encode,
};

use crate::claude_usage::{ShareRow, month_day, tokens, usd};

/// 期間を決めて台帳を読むパス（`GET /v2/cost-ledger?since=…&until=…`）。
pub fn api_path(since: Timestamp, until: Timestamp) -> String {
    format!(
        "{}?since={}&until={}",
        DeviceRoute::GetCostLedger.path(),
        percent_encode(&since.to_string()),
        percent_encode(&until.to_string())
    )
}

/// 稼働状況の画面に出す費用の台帳。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerTables {
    /// 「12/7〜12/13」。
    pub period: String,
    /// 「$12.30・ターン 48・セッション 9」。
    pub total: String,
    pub by_project: Vec<ShareRow>,
    pub by_track: Vec<ShareRow>,
    pub by_executor: Vec<ShareRow>,
}

/// 台帳を表にする。数えたターンがなければ `None`（画面は「この期間に Deck が動かした分はない」と出す）。
/// `projects` は Track の行に企画の名前を添えるのに使う。
pub fn ledger_tables(
    ledger: &CostLedger,
    projects: &HashMap<ProjectId, String>,
    offset_secs: i64,
) -> Option<LedgerTables> {
    if ledger.total.turns == 0 {
        return None;
    }
    let last_day = Timestamp::from_unix_secs(ledger.until.unix_secs() - 1).unwrap_or(ledger.until);
    let period = format!(
        "{}〜{}",
        month_day(ledger.since, offset_secs),
        month_day(last_day, offset_secs)
    );
    let total = format!(
        "{}・ターン {}・セッション {}",
        usd(ledger.total.cost_micro_usd),
        ledger.total.turns,
        ledger.total.sessions
    );
    let rows = |list: &[CostLedgerRow]| {
        list.iter()
            .map(|row| share_row(row, &ledger.total, projects))
            .collect()
    };
    Some(LedgerTables {
        period,
        total,
        by_project: rows(&ledger.by_project),
        by_track: rows(&ledger.by_track),
        by_executor: rows(&ledger.by_executor),
    })
}

fn share_row(
    row: &CostLedgerRow,
    total: &CostTally,
    projects: &HashMap<ProjectId, String>,
) -> ShareRow {
    let key = match row.kind {
        CostLedgerRowKind::Project => row.project.as_ref().map(|p| p.0.clone()),
        CostLedgerRowKind::Track => row.track.as_ref().map(|t| t.0.clone()),
        _ => None,
    }
    .unwrap_or_else(|| row.label.clone());
    // Track の行には、どの企画のものかを小さく添える。
    let sub = (row.kind == CostLedgerRowKind::Track)
        .then(|| row.project.as_ref().and_then(|p| projects.get(p)).cloned())
        .flatten();
    ShareRow {
        key,
        label: row.label.clone(),
        sub,
        cost: usd(row.tally.cost_micro_usd),
        tokens: tokens(tally_tokens(&row.tally)),
        requests: row.tally.turns.to_string(),
        share: share(&row.tally, total),
        muted: matches!(
            row.kind,
            CostLedgerRowKind::Unbound | CostLedgerRowKind::Shared
        ),
    }
}

/// 作業の詳細に出す、その Track の期間の費用（#229 の③）。台帳の Track の行から作る。
/// 「12/7〜12/13：$1.23・ターン 5・セッション 2（Deck の費用の 12.5%）」。この期間に動いて
/// いなければ「12/7〜12/13：この Track で Deck が動かした分はない」。
pub fn track_cost_line(ledger: &CostLedger, track: &TrackId, offset_secs: i64) -> String {
    let last_day = Timestamp::from_unix_secs(ledger.until.unix_secs() - 1).unwrap_or(ledger.until);
    let period = format!(
        "{}〜{}",
        month_day(ledger.since, offset_secs),
        month_day(last_day, offset_secs)
    );
    let row = ledger
        .by_track
        .iter()
        .find(|row| row.track.as_ref() == Some(track) && row.tally.turns > 0);
    match row {
        None => format!("{period}：この Track で Deck が動かした分はない"),
        Some(row) => {
            let share = share(&row.tally, &ledger.total);
            format!(
                "{period}：{}・ターン {}・セッション {}（Deck の費用の {}.{}%）",
                usd(row.tally.cost_micro_usd),
                row.tally.turns,
                row.tally.sessions,
                share / 10,
                share % 10
            )
        }
    }
}

/// 読んだ分も含めたトークン（入力・出力・キャッシュの読み出し）。
fn tally_tokens(tally: &CostTally) -> i64 {
    tally.input_tokens + tally.output_tokens + tally.cache_read_tokens
}

/// 合計に占める割合（千分率）。金額がなければトークンで比べる。
pub fn share(part: &CostTally, total: &CostTally) -> u32 {
    let (part, whole) = if total.cost_micro_usd > 0 {
        (part.cost_micro_usd, total.cost_micro_usd)
    } else {
        (tally_tokens(part), tally_tokens(total))
    };
    if whole <= 0 {
        return 0;
    }
    u32::try_from((part.max(0) * 1000 / whole).min(1000)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use deck_api::{SessionRole, TrackId};

    use super::*;

    fn tally(cost: i64, turns: u32) -> CostTally {
        CostTally {
            cost_micro_usd: cost,
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 20_000,
            turns,
            sessions: 1,
        }
    }

    fn row(kind: CostLedgerRowKind, label: &str, cost: i64) -> CostLedgerRow {
        CostLedgerRow {
            kind,
            label: label.into(),
            project: Some(ProjectId("deck".into())),
            track: (kind == CostLedgerRowKind::Track).then(|| TrackId("t1".into())),
            role: (kind == CostLedgerRowKind::Executor).then_some(SessionRole::Work),
            model: None,
            tally: tally(cost, 3),
        }
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    fn ledger(turns: u32) -> CostLedger {
        CostLedger {
            generated_at: at("2026-12-14T00:00:00Z"),
            since: at("2026-12-06T15:00:00Z"),
            until: at("2026-12-13T15:00:00Z"),
            total: CostTally {
                cost_micro_usd: 12_300_000,
                turns,
                sessions: 9,
                ..tally(0, 0)
            },
            by_project: vec![
                row(CostLedgerRowKind::Project, "ProjectDeck", 9_225_000),
                row(CostLedgerRowKind::Unbound, "紐づけなし", 3_075_000),
            ],
            by_track: vec![row(CostLedgerRowKind::Track, "看板の札", 6_150_000)],
            by_executor: vec![row(CostLedgerRowKind::Executor, "作業 / opus", 12_300_000)],
        }
    }

    #[test]
    fn nothing_counted_shows_no_tables() {
        assert_eq!(ledger_tables(&ledger(0), &HashMap::new(), 9 * 3600), None);
    }

    #[test]
    fn ledger_becomes_three_tables() {
        let names = HashMap::from([(ProjectId("deck".into()), "ProjectDeck".to_owned())]);
        let tables = ledger_tables(&ledger(48), &names, 9 * 3600).unwrap();
        // 日本時間で 12/7 0時から 12/14 0時の前まで。
        assert_eq!(tables.period, "12/7〜12/13");
        assert_eq!(tables.total, "$12.30・ターン 48・セッション 9");

        let project = &tables.by_project[0];
        assert_eq!(
            (project.key.as_str(), project.share, project.muted),
            ("deck", 750, false)
        );
        assert_eq!(project.cost, "$9.23");
        assert_eq!(project.tokens, "2万");
        assert_eq!(project.requests, "3");
        let unbound = &tables.by_project[1];
        assert_eq!((unbound.share, unbound.muted), (250, true));

        let track = &tables.by_track[0];
        assert_eq!(track.key, "t1");
        assert_eq!(track.sub.as_deref(), Some("ProjectDeck"));
        assert_eq!(tables.by_executor[0].share, 1000);
        assert_eq!(tables.by_executor[0].sub, None);
    }

    #[test]
    fn share_falls_back_to_tokens_without_cost() {
        let mut free = ledger(4);
        free.total = CostTally {
            turns: 4,
            ..tally(0, 4)
        };
        free.by_project = vec![row(CostLedgerRowKind::Project, "ProjectDeck", 0)];
        let tables = ledger_tables(&free, &HashMap::new(), 0).unwrap();
        assert_eq!(tables.by_project[0].share, 1000);
        assert_eq!(tables.by_project[0].cost, "$0");
    }

    #[test]
    fn track_cost_line_finds_the_track_or_says_it_did_not_run() {
        let ledger = ledger(12);
        assert_eq!(
            track_cost_line(&ledger, &TrackId("t1".into()), 0),
            format!(
                "{}〜{}：$6.15・ターン 3・セッション 1（Deck の費用の 50.0%）",
                month_day(ledger.since, 0),
                month_day(
                    Timestamp::from_unix_secs(ledger.until.unix_secs() - 1).unwrap(),
                    0
                )
            )
        );
        assert!(
            track_cost_line(&ledger, &TrackId("other".into()), 0)
                .ends_with("この Track で Deck が動かした分はない")
        );
    }
}
