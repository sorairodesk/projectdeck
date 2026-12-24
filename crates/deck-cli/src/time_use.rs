//! 時間の使い方（`time-use`、#254 の②をターミナルから読む）。`GET /v2/time-use` を、Track ごとに
//! どの列に何時間いたかの行で出す。行は週の振り返りの「Track ごとの時間の使い方」と同じ形。
//!
//! この数字は仕組みを見直すためのもので、人の評価には使わない（API の型と同じ約束）。

use deck_api::{TIME_USE_MAX_DAYS, TIME_USE_PATH, TimeUseReport, Timestamp, percent_encode};

use crate::http::get_json;
use crate::weekly::{project_tag, section, short, span, time_use_row};
use crate::{CliError, Endpoint, args};

pub const TIME_USE_USAGE: &str =
    "deck-cli time-use [--days <日数>] [--project <企画のID>] [--json] [--server <URL>]
    Track ごとに、着手待ち・作業中・Preview・止まり・ほかの判断待ちにいた時間と、開いた判断待ちの数を
    出す。判断ごとに、最初に見てから答えるまでの人の時間も出す（利用者が答えた判断だけで、権限の確認と、
    Deck が閉じたものは数えない）。日数は既定 7、上限 31。仕組みを見直すための数字で、人の評価には
    使わない。--json は API の型をそのまま出す。";

/// `time-use` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeUseCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub days: Option<u32>,
    pub json: bool,
}

pub fn parse_time_use(args: &[String], server: Option<String>) -> Result<TimeUseCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{TIME_USE_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "time-use" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let (mut server, mut project, mut days, mut bad) = (server, None, None, None);
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--days" => match value.parse::<u32>() {
                Ok(n) if (1..=TIME_USE_MAX_DAYS).contains(&n) => days = Some(n),
                _ => bad = Some(format!("日数は 1 から {TIME_USE_MAX_DAYS}: {value}")),
            },
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    Ok(TimeUseCommand {
        server: crate::board::endpoint(server),
        project,
        days,
        json,
    })
}

/// 時間の使い方の道のり。日数を省けば API の既定（7 日）に任せる。
pub fn time_use_path(project: Option<&str>, days: Option<u32>, now: Timestamp) -> String {
    let mut query = Vec::new();
    if let Some(project) = project {
        query.push(format!("project={}", percent_encode(project)));
    }
    if let Some(since) =
        days.and_then(|d| Timestamp::from_unix_secs(now.unix_secs() - i64::from(d) * 86_400))
    {
        query.push(format!("since={}", percent_encode(&since.to_string())));
    }
    if query.is_empty() {
        TIME_USE_PATH.to_string()
    } else {
        format!("{TIME_USE_PATH}?{}", query.join("&"))
    }
}

pub fn fetch_time_use(cmd: &TimeUseCommand, now: Timestamp) -> Result<TimeUseReport, CliError> {
    get_json(
        &cmd.server,
        &time_use_path(cmd.project.as_deref(), cmd.days, now),
    )
}

/// 時間の使い方の行。期間の見出し、数字の約束、Track ごとの節（API の順のまま）。
pub fn time_use_lines(report: &TimeUseReport, offset_secs: i32) -> Vec<String> {
    let filtered = report.project.is_some();
    let mut lines = vec![
        format!(
            "時間の使い方（{}〜{}{}）",
            short(report.since, offset_secs),
            short(report.until, offset_secs),
            report
                .project
                .as_ref()
                .map(|p| format!("・企画 {}", p.0))
                .unwrap_or_default()
        ),
        "仕組み（判断の流れ・任せる範囲・確認の待ち）を見直すための数字で、人の評価には使わない。"
            .into(),
    ];
    section(
        &mut lines,
        "Track ごと",
        report
            .rows
            .iter()
            .map(|row| time_use_row(row, filtered))
            .collect(),
    );
    section(
        &mut lines,
        "判断ごとの人の時間（最初に見てから答えるまで）",
        report
            .decisions
            .iter()
            .map(|d| {
                format!(
                    "{}{}：{}（{}）",
                    project_tag(d.project.as_ref(), filtered),
                    d.ask,
                    span(d.human_secs),
                    d.attention.0
                )
            })
            .collect(),
    );
    if report.decisions_unknown > 0 {
        lines.push(format!(
            "  答えたが、見た記録がなくて時間の分からない判断 {} 件",
            report.decisions_unknown
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{AttentionId, DecisionTime, ProjectId, TrackId, WeeklyTimeUse};

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn parse_reads_days_and_project() {
        let cmd = parse_time_use(
            &strings(&["time-use", "--days", "14", "--project", "deck", "--json"]),
            None,
        )
        .unwrap();
        assert_eq!(cmd.days, Some(14));
        assert_eq!(cmd.project.as_deref(), Some("deck"));
        assert!(cmd.json);
        assert!(parse_time_use(&strings(&["time-use", "--days", "0"]), None).is_err());
        assert!(parse_time_use(&strings(&["time-use", "--days", "32"]), None).is_err());
        assert!(parse_time_use(&strings(&["time-use", "--track", "t"]), None).is_err());
    }

    #[test]
    fn path_carries_project_and_since() {
        let now = Timestamp::from_unix_secs(10 * 86_400).unwrap();
        assert_eq!(time_use_path(None, None, now), "/v2/time-use");
        assert_eq!(
            time_use_path(Some("deck"), Some(3), now),
            "/v2/time-use?project=deck&since=1970-01-08T00%3A00%3A00Z"
        );
    }

    #[test]
    fn lines_show_period_and_rows() {
        let report = TimeUseReport {
            since: Timestamp::from_unix_secs(0).unwrap(),
            until: Timestamp::from_unix_secs(7 * 86_400).unwrap(),
            project: None,
            rows: vec![WeeklyTimeUse {
                track: TrackId("t1".into()),
                project: ProjectId("deck".into()),
                title: Some("一覧を速く".into()),
                todo_secs: 0,
                in_progress_secs: 3 * 3_600,
                preview_secs: 0,
                blocked_secs: 0,
                waiting_secs: 600,
                attention_opened: 1,
            }],
            decisions: Vec::new(),
            decisions_unknown: 0,
        };
        assert_eq!(
            time_use_lines(&report, 0),
            [
                "時間の使い方（01/01 00:00〜01/08 00:00）",
                "仕組み（判断の流れ・任せる範囲・確認の待ち）を見直すための数字で、人の評価には使わない。",
                "",
                "■ Track ごと（1）",
                "  ［deck］一覧を速く：作業中 3時間・ほかの判断待ち 10分・開いた判断待ち 1（t1）",
                "",
                "■ 判断ごとの人の時間（最初に見てから答えるまで）（0）",
                "  なし",
            ]
        );
        let empty = TimeUseReport {
            project: Some(ProjectId("deck".into())),
            rows: Vec::new(),
            ..report
        };
        let lines = time_use_lines(&empty, 0);
        assert_eq!(
            lines[0],
            "時間の使い方（01/01 00:00〜01/08 00:00・企画 deck）"
        );
        assert_eq!(lines.last().unwrap(), "  なし");
    }

    #[test]
    fn lines_show_human_time_per_decision_and_the_unknown_count() {
        let report = TimeUseReport {
            since: Timestamp::from_unix_secs(0).unwrap(),
            until: Timestamp::from_unix_secs(7 * 86_400).unwrap(),
            project: None,
            rows: Vec::new(),
            decisions: vec![DecisionTime {
                attention: AttentionId("a1".into()),
                project: Some(ProjectId("deck".into())),
                track: None,
                ask: "どちらの案で進めますか".into(),
                first_seen_at: Timestamp::from_unix_secs(100).unwrap(),
                answered_at: Timestamp::from_unix_secs(100 + 720).unwrap(),
                human_secs: 720,
            }],
            decisions_unknown: 2,
        };
        let lines = time_use_lines(&report, 0);
        assert_eq!(
            lines[lines.len() - 3..],
            [
                "■ 判断ごとの人の時間（最初に見てから答えるまで）（1）",
                "  ［deck］どちらの案で進めますか：12分（a1）",
                "  答えたが、見た記録がなくて時間の分からない判断 2 件",
            ]
        );
    }
}
