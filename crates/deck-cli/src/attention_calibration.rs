//! 答え合わせの集計（`attention calibration`、#216 の②）。採用と見送りの判断が当たっていたかを、
//! 期間と企画ごとにターミナルで見る。`GET /v2/calibration-stats` をそのまま読む。

use deck_api::{
    CALIBRATION_STATS_MAX_WEEKS, CALIBRATION_STATS_PATH, CalibrationCounts, CalibrationStats,
    CalibrationTally, percent_encode,
};

use crate::board::endpoint;
use crate::http::get_json;
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

/// `attention calibration` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibrationCommand {
    pub server: Endpoint,
    /// 何週さかのぼるか。`None` なら API の既定（4週）。
    pub weeks: Option<u32>,
    pub project: Option<String>,
    pub json: bool,
}

pub(crate) fn parse_calibration(
    rest: &[String],
    json: bool,
    mut server: Option<String>,
    usage: &impl Fn(&str) -> CliError,
) -> Result<crate::AttentionCommand, CliError> {
    let (mut weeks, mut project, mut bad) = (None, None, None);
    args::split(rest, false, usage, |name, value| {
        match name {
            "--weeks" => match value.parse::<u32>() {
                Ok(n) if (1..=CALIBRATION_STATS_MAX_WEEKS).contains(&n) => weeks = Some(n),
                _ => {
                    bad = Some(format!(
                        "--weeks は 1〜{CALIBRATION_STATS_MAX_WEEKS} の数にする: {value}"
                    ))
                }
            },
            "--project" => project = Some(value),
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    Ok(crate::AttentionCommand::Calibration(CalibrationCommand {
        server: endpoint(server),
        weeks,
        project,
        json,
    }))
}

/// 問い合わせのパス。
pub fn calibration_path(cmd: &CalibrationCommand) -> String {
    let mut query = Vec::new();
    if let Some(weeks) = cmd.weeks {
        query.push(format!("weeks={weeks}"));
    }
    if let Some(project) = &cmd.project {
        query.push(format!("project={}", percent_encode(project)));
    }
    match query.is_empty() {
        true => CALIBRATION_STATS_PATH.to_owned(),
        false => format!("{CALIBRATION_STATS_PATH}?{}", query.join("&")),
    }
}

pub fn fetch_calibration(cmd: &CalibrationCommand) -> Result<CalibrationStats, CliError> {
    get_json(&cmd.server, &calibration_path(cmd))
}

/// 「採用 4 件：当たり 1・外れ 2・答えなし 0・待ち 1（的中率 33%）」の形。待ちは 0 なら省く。
fn counts_text(
    label: &str,
    counts: &CalibrationCounts,
    rate: &str,
    percent: Option<u32>,
) -> String {
    let mut text = format!(
        "{label} {} 件：当たり {}・外れ {}・答えなし {}",
        counts.asked, counts.hits, counts.misses, counts.unanswered
    );
    if counts.open > 0 {
        text.push_str(&format!("・待ち {}", counts.open));
    }
    match percent {
        Some(p) => text.push_str(&format!("（{rate} {p}%）")),
        None if counts.asked > 0 => text.push_str(&format!("（{rate}は答えがまだない）")),
        None => {}
    }
    text
}

fn tally_text(tally: &CalibrationTally) -> String {
    if tally.adopted.asked + tally.declined.asked == 0 {
        return "聞いたものなし".into();
    }
    [
        counts_text("採用", &tally.adopted, "的中率", tally.adopted_hit_percent),
        counts_text(
            "見送り",
            &tally.declined,
            "取りこぼし率",
            tally.declined_miss_percent,
        ),
    ]
    .join(" ／ ")
}

/// 画面に出す行。時刻は時差 `offset_secs` の時間帯で書く。
pub fn calibration_lines(stats: &CalibrationStats, offset_secs: i32) -> Vec<String> {
    let project = stats
        .project
        .as_ref()
        .map(|p| format!("［{}］", p.0))
        .unwrap_or_default();
    let mut lines = vec![
        format!(
            "答え合わせ{project}：直近 {} 週（{} 〜 {}）",
            stats.weeks,
            short(stats.since, offset_secs),
            short(stats.until, offset_secs)
        ),
        format!("  {}", tally_text(&stats.total)),
        "  的中率は採用して答えたうちの当たり、取りこぼし率は見送って答えたうちの外れ（「どれも当たりではなかった」は外れ、期限で取り下げた回は答えなし）".into(),
    ];
    if stats.weeks > 1 {
        lines.push(String::new());
        lines.push("■ 週ごと".into());
        lines.extend(stats.by_week.iter().map(|week| {
            format!(
                "  {} 〜 {}  {}",
                short(week.since, offset_secs),
                short(week.until, offset_secs),
                tally_text(&week.tally)
            )
        }));
    }
    if stats.project.is_none() && stats.by_project.len() > 1 {
        lines.push(String::new());
        lines.push("■ 企画ごと".into());
        lines.extend(
            stats
                .by_project
                .iter()
                .map(|p| format!("  {}  {}", p.project.0, tally_text(&p.tally))),
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{CalibrationProject, CalibrationWeek, ProjectId, Timestamp};

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    fn command(rest: &[&str]) -> Result<crate::AttentionCommand, CliError> {
        let mut args = vec!["attention".to_owned(), "calibration".to_owned()];
        args.extend(rest.iter().map(|s| s.to_string()));
        crate::parse_attention(&args, None, || "k".into())
    }

    fn parsed(rest: &[&str]) -> CalibrationCommand {
        match command(rest) {
            Ok(crate::AttentionCommand::Calibration(cmd)) => cmd,
            _ => panic!("calibration ではない: {rest:?}"),
        }
    }

    #[test]
    fn weeks_and_project_go_into_the_query() {
        let cmd = parsed(&[]);
        assert_eq!(
            (cmd.weeks, cmd.project.as_deref(), cmd.json),
            (None, None, false)
        );
        assert_eq!(calibration_path(&cmd), "/v2/calibration-stats");
        let cmd = parsed(&["--weeks", "8", "--project", "project deck", "--json"]);
        assert!(cmd.json);
        assert_eq!(
            calibration_path(&cmd),
            "/v2/calibration-stats?weeks=8&project=project%20deck"
        );
        for bad in ["0", "105", "x"] {
            assert!(command(&["--weeks", bad]).is_err(), "{bad}");
        }
        assert!(command(&["--since", "x"]).is_err());
    }

    fn counts(asked: u32, hits: u32, misses: u32, unanswered: u32, open: u32) -> CalibrationCounts {
        CalibrationCounts {
            asked,
            hits,
            misses,
            unanswered,
            open,
        }
    }

    #[test]
    fn lines_show_rates_per_week_and_project() {
        let tally = CalibrationTally {
            adopted: counts(4, 1, 2, 0, 1),
            declined: counts(3, 1, 1, 1, 0),
            adopted_hit_percent: Some(33),
            declined_miss_percent: Some(50),
        };
        let empty = CalibrationTally::default();
        let stats = CalibrationStats {
            weeks: 2,
            since: at("2026-12-01T00:00:00Z"),
            until: at("2026-12-15T00:00:00Z"),
            project: None,
            total: tally.clone(),
            by_week: vec![
                CalibrationWeek {
                    since: at("2026-12-01T00:00:00Z"),
                    until: at("2026-12-08T00:00:00Z"),
                    tally: empty.clone(),
                },
                CalibrationWeek {
                    since: at("2026-12-08T00:00:00Z"),
                    until: at("2026-12-15T00:00:00Z"),
                    tally: tally.clone(),
                },
            ],
            by_project: ["a", "b"]
                .map(|p| CalibrationProject {
                    project: ProjectId(p.into()),
                    tally: tally.clone(),
                })
                .to_vec(),
        };
        let lines = calibration_lines(&stats, 9 * 3600);
        assert_eq!(
            lines[0],
            "答え合わせ：直近 2 週（12/01 09:00 〜 12/15 09:00）"
        );
        assert_eq!(
            lines[1],
            "  採用 4 件：当たり 1・外れ 2・答えなし 0・待ち 1（的中率 33%） ／ 見送り 3 件：当たり 1・外れ 1・答えなし 1（取りこぼし率 50%）"
        );
        assert!(lines.contains(&"  12/01 09:00 〜 12/08 09:00  聞いたものなし".to_owned()));
        assert!(lines.iter().any(|l| l.starts_with("  b  採用 4 件")));

        // 答えがまだない側は率の代わりにそう書く。1週だけ・企画で絞ったときは内訳を出さない。
        let waiting = CalibrationTally {
            adopted: counts(1, 0, 0, 0, 1),
            ..CalibrationTally::default()
        };
        let one = CalibrationStats {
            weeks: 1,
            project: Some(ProjectId("a".into())),
            total: waiting,
            ..stats
        };
        let lines = calibration_lines(&one, 0);
        assert!(lines[0].starts_with("答え合わせ［a］：直近 1 週"));
        assert!(
            lines[1].contains("待ち 1（的中率は答えがまだない）"),
            "{}",
            lines[1]
        );
        assert!(!lines.iter().any(|l| l.starts_with("■")));
    }
}
