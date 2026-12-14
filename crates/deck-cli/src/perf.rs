//! 表示の速さ（`perf`、#243③）。Web の画面の操作ごとの p50・p95・最大と、p95 の目標（予算）を超えた
//! 操作をターミナルで見る。`GET /v2/perf` をそのまま読む。
//!
//! 目標は Web の画面だけが持つ（deck-web の `src/perf_budget.rs`。API には載せない決め）ので、ここに
//! 同じ表を写す。変えるときは両方を変える。目標の決め方と出典は `perf_budget.rs` に書いてある。

use deck_api::{PERF_PATH, PerfOp, PerfOpStats, PerfReport};

use crate::http::get_json;
use crate::{CliError, Endpoint, args};

pub const PERF_USAGE: &str = "deck-cli perf [--days <日数>] [--json] [--server <URL>]
    Web の画面の表示の速さ（操作ごとの p50・p95・最大）を、p95 の目標を超えたものから出す。
    日数は既定 7、上限 30。--json は集計の JSON をそのまま出す（目標は入らない）。";

/// 起動の目標（ミリ秒）。
const STARTUP_BUDGET_MS: u32 = 2_000;
/// 探す（打ってから結果が描かれるまで）の目標（ミリ秒）。
const SEARCH_BUDGET_MS: u32 = 200;
/// 画面を開くときの目標（ミリ秒）。
const PAGE_BUDGET_MS: u32 = 1_000;
/// これより少ない回数しか記録がない操作は、p95 が当てにならないので判定しない。
const MIN_COUNT: u32 = 20;

/// `perf` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerfCommand {
    pub server: Endpoint,
    pub days: Option<u32>,
    pub json: bool,
}

pub fn parse_perf(args: &[String], server: Option<String>) -> Result<PerfCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{PERF_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "perf" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let (mut server, mut days, mut bad) = (server, None, None);
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--days" => match value.parse::<u32>() {
                Ok(n) if (1..=30).contains(&n) => days = Some(n),
                _ => bad = Some(format!("日数は 1 から 30: {value}")),
            },
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    Ok(PerfCommand {
        server: crate::board::endpoint(server),
        days,
        json,
    })
}

pub fn fetch_perf(cmd: &PerfCommand) -> Result<PerfReport, CliError> {
    let path = match cmd.days {
        Some(days) => format!("{PERF_PATH}?days={days}"),
        None => PERF_PATH.to_string(),
    };
    get_json(&cmd.server, &path)
}

/// 操作の p95 の目標（ミリ秒）。
pub fn perf_budget_ms(op: PerfOp) -> u32 {
    match op {
        PerfOp::Startup => STARTUP_BUDGET_MS,
        PerfOp::SearchResults => SEARCH_BUDGET_MS,
        _ => PAGE_BUDGET_MS,
    }
}

/// 操作の表示名（Web の表と同じ）。
pub fn perf_label(op: PerfOp) -> &'static str {
    match op {
        PerfOp::Startup => "起動",
        PerfOp::SearchResults => "探す（結果が出るまで）",
        PerfOp::Home => "企画の一覧",
        PerfOp::Attention => "判断待ち",
        PerfOp::AttentionItem => "判断待ち1件",
        PerfOp::Works => "作業の看板",
        PerfOp::Reading => "Issue と PR の一覧",
        PerfOp::Work => "Issue と PR",
        PerfOp::Threads => "スレッドの一覧",
        PerfOp::Thread => "スレッド",
        PerfOp::Agents => "Agent",
        PerfOp::Session => "セッションの会話",
        PerfOp::Ideas => "Idea",
        PerfOp::Timeline => "全体の流れ",
        PerfOp::ProjectSettings => "企画の設定",
        PerfOp::Dot => "dot との会話",
        PerfOp::Activity => "動き",
        PerfOp::History => "進捗",
        PerfOp::Load => "稼働状況",
        PerfOp::Models => "モデルと推論",
        PerfOp::Notifications => "通知",
        PerfOp::Docs => "書類",
        PerfOp::Search => "探す（画面を開く）",
        PerfOp::QuickReplies => "定型文",
    }
}

/// 目標と比べた結果。並べる順（超えたものが先）でもある。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    Over,
    Within,
    Few,
}

fn verdict(stats: &PerfOpStats) -> Verdict {
    if stats.count < MIN_COUNT {
        Verdict::Few
    } else if stats.p95_ms > perf_budget_ms(stats.op) {
        Verdict::Over
    } else {
        Verdict::Within
    }
}

fn ms(value: u32) -> String {
    if value >= 1000 {
        format!("{}.{:02}秒", value / 1000, value % 1000 / 10)
    } else {
        format!("{value}ms")
    }
}

/// 画面に出す行。目標を超えたものを先に、あとは記録の並びのまま。
pub fn perf_lines(report: &PerfReport) -> Vec<String> {
    let mut ops: Vec<&PerfOpStats> = report.ops.iter().collect();
    ops.sort_by_key(|stats| verdict(stats));
    let over = ops.iter().filter(|s| verdict(s) == Verdict::Over).count();
    let mut lines = vec![format!(
        "表示の速さ（{} 日、{} 時点）：p95 の目標超え {over} 件",
        report.days, report.generated_at
    )];
    if ops.is_empty() {
        lines.push("この期間の記録はない（Web の画面を開くと記録される）".into());
    }
    for stats in ops {
        let mark = match verdict(stats) {
            Verdict::Over => "目標超え",
            Verdict::Within => "目標内",
            Verdict::Few => "回数が少ない",
        };
        lines.push(format!(
            "{}　p95 {}（目標 {}）{mark}　p50 {}　最大 {}　{} 回（狭い画面 {}）",
            perf_label(stats.op),
            ms(stats.p95_ms),
            ms(perf_budget_ms(stats.op)),
            ms(stats.p50_ms),
            ms(stats.max_ms),
            stats.count,
            stats.narrow
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn op(op: PerfOp, count: u32, p95_ms: u32) -> PerfOpStats {
        PerfOpStats {
            op,
            count,
            p50_ms: p95_ms / 2,
            p95_ms,
            max_ms: p95_ms * 2,
            narrow: 1,
        }
    }

    #[test]
    fn parses_days_and_json() {
        let cmd = parse_perf(&args(&["perf", "--days", "30", "--json"]), None).unwrap();
        assert_eq!(cmd.days, Some(30));
        assert!(cmd.json);
        let cmd = parse_perf(&args(&["perf"]), Some("http://h".into())).unwrap();
        assert_eq!((cmd.days, cmd.json), (None, false));
        assert_eq!(cmd.server.base_url, "http://h");
        for bad in [
            &["perf", "--days", "0"][..],
            &["perf", "--days", "31"],
            &["perf", "--days", "x"],
            &["perf", "--what", "1"],
        ] {
            assert!(parse_perf(&args(bad), None).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn budgets_match_the_web_table() {
        assert_eq!(perf_budget_ms(PerfOp::Startup), 2_000);
        assert_eq!(perf_budget_ms(PerfOp::SearchResults), 200);
        for op in PerfOp::ALL {
            if !matches!(op, PerfOp::Startup | PerfOp::SearchResults) {
                assert_eq!(perf_budget_ms(op), 1_000, "{op:?}");
            }
        }
    }

    #[test]
    fn lines_put_operations_over_budget_first() {
        let report = PerfReport {
            generated_at: Timestamp::parse_rfc3339("2026-12-01T09:30:00Z").unwrap(),
            days: 7,
            ops: vec![
                op(PerfOp::Startup, 40, 1500),
                op(PerfOp::SearchResults, 5, 900),
                op(PerfOp::Attention, 30, 1240),
            ],
        };
        let lines = perf_lines(&report);
        assert_eq!(
            lines[0],
            "表示の速さ（7 日、2026-12-01T09:30:00Z 時点）：p95 の目標超え 1 件"
        );
        assert_eq!(
            lines[1],
            "判断待ち　p95 1.24秒（目標 1.00秒）目標超え　p50 620ms　最大 2.48秒　30 回（狭い画面 1）"
        );
        assert!(lines[2].starts_with("起動　p95 1.50秒（目標 2.00秒）目標内"));
        assert!(lines[3].contains("回数が少ない"));
    }

    #[test]
    fn empty_report_says_so() {
        let report = PerfReport {
            generated_at: Timestamp::parse_rfc3339("2026-12-01T09:30:00Z").unwrap(),
            days: 1,
            ops: Vec::new(),
        };
        assert!(perf_lines(&report)[1].contains("記録はない"));
    }
}
