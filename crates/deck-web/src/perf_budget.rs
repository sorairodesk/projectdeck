//! 表示の速さの画面（#243 の②）。ブラウザなしで試せる部分。
//!
//! 操作ごとの p95 の目標（予算）と比べ、記録の p95 が目標を超えた操作に印を付ける。目標・表示名・
//! 判定に要る回数は deck-api の [`PerfOp::budget_ms`]・[`PerfOp::label`]・[`PERF_MIN_COUNT`] を読む
//! （サービスの週に1回の見張りと同じ表、#689）。決めた理由は deck-api の `perf.rs` の説明。

use crate::sort::SmallSort;
use deck_api::{PERF_MIN_COUNT, PERF_PATH, PerfOp, PerfOpStats, PerfReport};

/// 数える日数の選択肢。サービスの既定は 7、上限は 30。
pub const DAY_CHOICES: [u32; 3] = [1, 7, 30];
/// 開いたときに数える日数。
pub const DEFAULT_DAYS: u32 = 7;

/// 操作の p95 の目標（ミリ秒）。
pub fn budget_ms(op: PerfOp) -> u32 {
    op.budget_ms()
}

/// 操作の表示名。
pub fn label(op: PerfOp) -> &'static str {
    op.label()
}

/// 目標と比べた結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// p95 が目標を超えた。
    Over,
    /// 目標の中。
    Within,
    /// 回数が [`PERF_MIN_COUNT`] に足りず、判定しない。
    Few,
}

impl Verdict {
    pub fn text(self) -> &'static str {
        match self {
            Verdict::Over => "目標超え",
            Verdict::Within => "目標内",
            Verdict::Few => "回数が少ない",
        }
    }

    /// 表の行に付ける class。
    pub fn class(self) -> &'static str {
        match self {
            Verdict::Over => "perf-over",
            Verdict::Within => "perf-within",
            Verdict::Few => "perf-few",
        }
    }
}

/// 表の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerfRow {
    pub op: PerfOp,
    pub label: &'static str,
    pub count: u32,
    pub narrow: u32,
    pub p50_ms: u32,
    pub p95_ms: u32,
    pub max_ms: u32,
    pub budget_ms: u32,
    pub verdict: Verdict,
}

fn verdict(stats: &PerfOpStats, budget: u32) -> Verdict {
    if stats.count < PERF_MIN_COUNT {
        Verdict::Few
    } else if stats.p95_ms > budget {
        Verdict::Over
    } else {
        Verdict::Within
    }
}

/// 記録を表の行にする。目標を超えたものを先に、そのあとは記録の並び（[`PerfOp::ALL`] の順）のまま。
pub fn rows(report: &PerfReport) -> Vec<PerfRow> {
    let mut rows: Vec<PerfRow> = report
        .ops
        .iter()
        .map(|stats| {
            let budget = budget_ms(stats.op);
            PerfRow {
                op: stats.op,
                label: label(stats.op),
                count: stats.count,
                narrow: stats.narrow,
                p50_ms: stats.p50_ms,
                p95_ms: stats.p95_ms,
                max_ms: stats.max_ms,
                budget_ms: budget,
                verdict: verdict(stats, budget),
            }
        })
        .collect();
    rows.small_sort_by_key(|row| row.verdict != Verdict::Over);
    rows
}

/// 目標を超えた操作の数。
pub fn over_count(rows: &[PerfRow]) -> usize {
    rows.iter()
        .filter(|row| row.verdict == Verdict::Over)
        .count()
}

/// 表の上の一行。
pub fn summary(rows: &[PerfRow]) -> String {
    let over = over_count(rows);
    let judged = rows
        .iter()
        .filter(|row| row.verdict != Verdict::Few)
        .count();
    if rows.is_empty() {
        "まだ記録がありません。画面を開くと記録が貯まります。".to_owned()
    } else if over > 0 {
        format!("{over} 個の操作が目標を超えています。")
    } else if judged == 0 {
        format!(
            "記録の回数がまだ少なく、判定できません（操作ごとに {PERF_MIN_COUNT} 回から判定します）。"
        )
    } else {
        "判定できた操作は、すべて目標の中です。".to_owned()
    }
}

/// ミリ秒の表示。1 秒からは秒にする。
pub fn duration(ms: u32) -> String {
    if ms >= 1_000 {
        format!("{:.1} 秒", f64::from(ms) / 1_000.0)
    } else {
        format!("{ms} ms")
    }
}

/// 画面の説明に出す目標の一文。値は判定と同じ [`budget_ms`] から作る。
pub fn budget_hint() -> String {
    hint(
        budget_ms(PerfOp::Startup),
        budget_ms(PerfOp::SearchResults),
        budget_ms(PerfOp::Home),
    )
}

fn hint(startup: u32, search: u32, page: u32) -> String {
    // ちょうどの秒は、文の中では小数を付けない。
    let text = |ms: u32| {
        if ms >= 1_000 && ms.is_multiple_of(1_000) {
            format!("{} 秒", ms / 1_000)
        } else {
            duration(ms)
        }
    };
    format!(
        "目標は、起動 {}・探す {}・画面を開く {}です。",
        text(startup),
        text(search),
        text(page)
    )
}

/// 読み出しのパス。
pub fn api_path(days: u32) -> String {
    format!("{PERF_PATH}?days={days}")
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn stats(op: PerfOp, count: u32, p95_ms: u32) -> PerfOpStats {
        PerfOpStats {
            op,
            count,
            p50_ms: p95_ms / 2,
            p95_ms,
            max_ms: p95_ms * 2,
            narrow: count / 2,
        }
    }

    fn report(ops: Vec<PerfOpStats>) -> PerfReport {
        PerfReport {
            generated_at: Timestamp::from_unix_secs(0).expect("epoch"),
            days: 7,
            ops,
        }
    }

    #[test]
    fn budgets_follow_the_kind_of_operation() {
        assert_eq!(budget_ms(PerfOp::Startup), 2_000);
        assert_eq!(budget_ms(PerfOp::SearchResults), 200);
        for op in PerfOp::ALL {
            if !matches!(op, PerfOp::Startup | PerfOp::SearchResults) {
                assert_eq!(budget_ms(op), 1_000, "{op:?}");
            }
        }
    }

    #[test]
    fn every_operation_has_its_own_label() {
        let mut labels: Vec<&str> = PerfOp::ALL.into_iter().map(label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), PerfOp::ALL.len());
    }

    #[test]
    fn rows_mark_operations_over_budget_first() {
        let rows = rows(&report(vec![
            stats(PerfOp::Startup, 30, 1_500),
            stats(PerfOp::SearchResults, 40, 250),
            stats(PerfOp::Home, 5, 4_000),
            stats(PerfOp::Thread, 25, 1_000),
            stats(PerfOp::Session, 25, 1_001),
        ]));
        let got: Vec<(PerfOp, Verdict)> = rows.iter().map(|r| (r.op, r.verdict)).collect();
        assert_eq!(
            got,
            vec![
                (PerfOp::SearchResults, Verdict::Over),
                (PerfOp::Session, Verdict::Over),
                (PerfOp::Startup, Verdict::Within),
                (PerfOp::Home, Verdict::Few),
                (PerfOp::Thread, Verdict::Within),
            ]
        );
        assert_eq!(over_count(&rows), 2);
        assert_eq!(rows[0].budget_ms, 200);
        assert_eq!(rows[0].narrow, 20);
    }

    #[test]
    fn summary_says_what_needs_a_look() {
        assert!(summary(&[]).starts_with("まだ記録がありません"));
        let few = rows(&report(vec![stats(PerfOp::Home, 3, 5_000)]));
        assert!(summary(&few).contains("判定できません"));
        let fine = rows(&report(vec![stats(PerfOp::Home, 30, 300)]));
        assert!(summary(&fine).contains("すべて目標の中"));
        let over = rows(&report(vec![stats(PerfOp::Home, 30, 3_000)]));
        assert_eq!(summary(&over), "1 個の操作が目標を超えています。");
    }

    #[test]
    fn hint_shows_the_budgets() {
        assert_eq!(
            budget_hint(),
            "目標は、起動 2 秒・探す 200 ms・画面を開く 1 秒です。"
        );
        assert_eq!(
            hint(1_500, 300, 3_000),
            "目標は、起動 1.5 秒・探す 300 ms・画面を開く 3 秒です。"
        );
    }

    #[test]
    fn durations_and_path() {
        assert_eq!(duration(0), "0 ms");
        assert_eq!(duration(999), "999 ms");
        assert_eq!(duration(1_260), "1.3 秒");
        assert_eq!(api_path(7), "/v2/perf?days=7");
    }
}
