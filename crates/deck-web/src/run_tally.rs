//! 「稼働状況」の実績表（`GET /v2/run-tally`、#247 の③）の、問い合わせと行の作り方。
//!
//! 数えるのはサービスで、件数だけが返る。ここは、企画と期間で絞る問い合わせを作ることと、1行を表の1行に
//! すること（決着の割合、費用と時間の中央値、件数の少ない行の印）だけを行う。ブラウザにも通信にも
//! 依存しないので、native の試験で確かめる。

use deck_api::{
    RUN_TALLY_PATH, RunTallyQuery, RunTallyRow, RunTallyTable, Timestamp, percent_encode,
};

use crate::cards::TRACK_KINDS;
use crate::claude_usage::usd;
use crate::sort::SmallSort;
use crate::trace::duration_text;

/// 実績表の期間。最後の決着の時刻で絞る。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TallyPeriod {
    /// 絞らない（台帳のすべて）。
    #[default]
    All,
    /// 直近7日。
    Week,
    /// 直近30日。
    Month,
}

impl TallyPeriod {
    /// 選ぶ欄に出す順。
    pub const ALL: [Self; 3] = [Self::All, Self::Week, Self::Month];

    /// 選ぶ欄の値。
    pub fn value(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Week => "7",
            Self::Month => "30",
        }
    }

    /// 選ぶ欄の値から。知らない値は絞らない。
    pub fn from_value(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|period| period.value() == value)
            .unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "すべての期間",
            Self::Week => "直近7日",
            Self::Month => "直近30日",
        }
    }

    fn days(self) -> Option<i64> {
        match self {
            Self::All => None,
            Self::Week => Some(7),
            Self::Month => Some(30),
        }
    }

    /// 期間の始まり（この時刻を含む）。今からちょうど日数の分だけ前で、`deck-cli run-tally --days` と
    /// 同じ数え方。終わりは決めない（今までの全部）。
    pub fn since(self, now: Timestamp) -> Option<Timestamp> {
        Timestamp::from_unix_secs(now.unix_secs() - self.days()? * 86_400)
    }
}

/// `GET /v2/run-tally` のパスと問い合わせ文字列。
pub fn api_path(query: &RunTallyQuery) -> String {
    let RunTallyQuery {
        project,
        since,
        until,
    } = query;
    let time = |at: &Option<Timestamp>| at.map(|at| at.to_string());
    let pairs: Vec<String> = [
        ("project", project.as_ref().map(|p| p.0.clone())),
        ("since", time(since)),
        ("until", time(until)),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some(format!("{name}={}", percent_encode(&value?))))
    .collect();
    if pairs.is_empty() {
        RUN_TALLY_PATH.to_owned()
    } else {
        format!("{RUN_TALLY_PATH}?{}", pairs.join("&"))
    }
}

/// 表の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TallyRow {
    pub key: String,
    /// 「実装」など。知らない種類は「種類なし」。
    pub kind: &'static str,
    /// 実行役の名前。記録がなければ「記録なし」。
    pub executor: String,
    /// 「claude-sonnet-5-5・high」。どちらも記録がなければ空。
    pub model: String,
    pub runs: String,
    /// 採用・差し戻し・取りやめ・失敗の割合（「60%（3）」）。
    pub adopted: String,
    pub reverted: String,
    pub abandoned: String,
    pub failed: String,
    /// 費用の中央値。
    pub cost: String,
    /// 人を待った長さを除いた所要時間の中央値。
    pub time: String,
    /// 件数が少なく、向き不向きの根拠にしない行。
    pub thin: bool,
}

/// 種類の名前と並びの順（作業の詳細の選ぶ欄と同じ順、知らない種類は最後）。
fn kind_of(kind: &str) -> (usize, &'static str) {
    TRACK_KINDS
        .iter()
        .position(|(value, _)| *value == kind)
        .map_or((TRACK_KINDS.len(), "種類なし"), |at| {
            (at, TRACK_KINDS[at].1)
        })
}

/// 「60%（3）」。件数が 0 なら「—」。
pub fn share(part: u32, whole: u32) -> String {
    if whole == 0 {
        return "—".to_owned();
    }
    let percent = (u64::from(part) * 100 + u64::from(whole) / 2) / u64::from(whole);
    format!("{percent}%（{part}）")
}

/// 測れない実行役の値は「不明」にする。
fn measured(row: &RunTallyRow, text: String) -> String {
    match row.measured() {
        true => text,
        false => "不明".to_owned(),
    }
}

/// 表の行。種類の順、同じ種類の中は件数の多い順。
pub fn rows(table: &RunTallyTable) -> Vec<TallyRow> {
    let mut rows: Vec<&RunTallyRow> = table.rows.iter().collect();
    rows.small_sort_by(|a, b| {
        kind_of(&a.kind)
            .0
            .cmp(&kind_of(&b.kind).0)
            .then(b.runs.cmp(&a.runs))
            .then(a.executor.cmp(&b.executor))
            .then(a.model.cmp(&b.model))
    });
    rows.into_iter()
        .map(|row| {
            let model = [row.model.clone(), row.effort.map(|e| e.as_str().to_owned())]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("・");
            TallyRow {
                key: format!(
                    "{}|{}|{}|{}",
                    row.kind,
                    row.executor.as_deref().unwrap_or_default(),
                    row.model.as_deref().unwrap_or_default(),
                    row.effort.map_or("", |e| e.as_str())
                ),
                kind: kind_of(&row.kind).1,
                executor: row
                    .executor
                    .clone()
                    .unwrap_or_else(|| "記録なし".to_owned()),
                model,
                runs: format!("{} 件", row.runs),
                adopted: share(row.adopted, row.runs),
                reverted: share(row.reverted, row.runs),
                abandoned: share(row.abandoned, row.runs),
                failed: share(row.failed, row.runs),
                cost: measured(row, usd(row.median_cost_micro_usd)),
                time: measured(row, duration_text(row.median_active_ms)),
                thin: row.thin,
            }
        })
        .collect()
}

/// 表の上の1文。記録を止めているときは、行が空でも実績がないとは限らないことを言う。期間で絞って
/// 空のときは、期間の外にはあるかもしれないことを言う。
pub fn status_line(table: &RunTallyTable, period: TallyPeriod) -> Option<String> {
    if !table.recording {
        Some(
            "実績の記録を止めています（読めない記録のファイルがあります）。表が空でも、実績がないとは限りません。"
                .to_owned(),
        )
    } else if !table.rows.is_empty() {
        None
    } else if period == TallyPeriod::All {
        Some("まだ決着した Track の実績はありません。".to_owned())
    } else {
        Some(format!(
            "{}に決着した Track の実績はありません。それより前の分があれば、「{}」で見られます。",
            period.label(),
            TallyPeriod::All.label()
        ))
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{Effort, ProjectId, RUN_TALLY_THIN_RUNS};

    use super::*;

    fn row(kind: &str, executor: Option<&str>, runs: u32) -> RunTallyRow {
        RunTallyRow {
            kind: kind.into(),
            executor: executor.map(Into::into),
            model: Some("claude-sonnet-5-5".into()),
            effort: Some(Effort::High),
            runs,
            adopted: runs.saturating_sub(1),
            reverted: u32::from(runs > 0),
            abandoned: 0,
            failed: 0,
            median_cost_micro_usd: 1_230_000,
            median_active_ms: 754_000,
            thin: runs < RUN_TALLY_THIN_RUNS,
        }
    }

    #[test]
    fn the_project_becomes_a_query_string() {
        assert_eq!(api_path(&RunTallyQuery::default()), "/v2/run-tally");
        let query = RunTallyQuery {
            project: Some(ProjectId("my deck".into())),
            ..RunTallyQuery::default()
        };
        assert_eq!(api_path(&query), "/v2/run-tally?project=my%20deck");
    }

    #[test]
    fn the_period_becomes_a_query_string() {
        let now = Timestamp::parse_rfc3339("2026-12-22T06:40:08Z").unwrap();
        let query = RunTallyQuery {
            since: TallyPeriod::Week.since(now),
            ..RunTallyQuery::default()
        };
        assert_eq!(
            api_path(&query),
            "/v2/run-tally?since=2026-12-15T06%3A40%3A08Z"
        );
        let query = RunTallyQuery {
            project: Some(ProjectId("deck".into())),
            since: TallyPeriod::Month.since(now),
            until: Some(now),
        };
        assert_eq!(
            api_path(&query),
            "/v2/run-tally?project=deck&since=2026-11-22T06%3A40%3A08Z&until=2026-12-22T06%3A40%3A08Z"
        );
    }

    #[test]
    fn the_period_starts_whole_days_before_now() {
        let now = Timestamp::from_unix_secs(1_800_000_000).unwrap();
        let start = |period: TallyPeriod| period.since(now).map(Timestamp::unix_secs);
        assert_eq!(start(TallyPeriod::All), None);
        assert_eq!(start(TallyPeriod::Week), Some(1_800_000_000 - 604_800));
        assert_eq!(start(TallyPeriod::Month), Some(1_800_000_000 - 2_592_000));
    }

    #[test]
    fn the_period_survives_the_select_value() {
        for period in TallyPeriod::ALL {
            assert_eq!(TallyPeriod::from_value(period.value()), period);
        }
        assert_eq!(TallyPeriod::from_value("365"), TallyPeriod::All);
    }

    #[test]
    fn shares_are_rounded_percentages_with_counts() {
        assert_eq!(share(2, 3), "67%（2）");
        assert_eq!(share(1, 3), "33%（1）");
        assert_eq!(share(0, 4), "0%（0）");
        assert_eq!(share(0, 0), "—");
    }

    #[test]
    fn rows_follow_the_kind_order_and_mark_thin_ones() {
        let table = RunTallyTable {
            recording: true,
            rows: vec![
                row("unknown", None, 9),
                row("research", Some("researcher"), 2),
                row("implement", Some("small"), 6),
                row("implement", Some("big"), 12),
            ],
        };
        let rows = rows(&table);
        let seen: Vec<_> = rows.iter().map(|r| (r.kind, r.executor.as_str())).collect();
        assert_eq!(
            seen,
            [
                ("実装", "big"),
                ("実装", "small"),
                ("調査", "researcher"),
                ("種類なし", "記録なし"),
            ]
        );
        assert_eq!(rows[0].runs, "12 件");
        assert_eq!(rows[0].adopted, "92%（11）");
        assert_eq!(rows[0].reverted, "8%（1）");
        assert_eq!(rows[0].model, "claude-sonnet-5-5・high");
        assert_eq!(rows[0].cost, "$1.23");
        assert_eq!(rows[0].time, "12分34秒");
        assert!(!rows[0].thin);
        assert!(rows[2].thin);
        assert_eq!(status_line(&table, TallyPeriod::All), None);
        assert_eq!(status_line(&table, TallyPeriod::Week), None);
    }

    #[test]
    fn an_unmeasured_executor_shows_no_cost_or_time() {
        let table = RunTallyTable {
            recording: true,
            rows: vec![row("implement", Some("codex_app_server"), 6)],
        };
        let rows = rows(&table);
        assert_eq!(
            (rows[0].cost.as_str(), rows[0].time.as_str()),
            ("不明", "不明")
        );
    }

    #[test]
    fn an_empty_table_says_whether_it_is_recording() {
        let mut table = RunTallyTable {
            recording: true,
            ..RunTallyTable::default()
        };
        let line = |table: &RunTallyTable, period| status_line(table, period).unwrap();
        assert!(line(&table, TallyPeriod::All).contains("まだ"));
        // 期間で絞って空のときは「まだない」と言わない（期間の外にはあるかもしれない）。
        let week = line(&table, TallyPeriod::Week);
        assert!(week.starts_with("直近7日に決着した Track の実績はありません。"));
        assert!(week.contains("「すべての期間」"));
        table.recording = false;
        for period in TallyPeriod::ALL {
            assert!(line(&table, period).contains("止めています"));
        }
    }
}
