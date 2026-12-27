//! レビュー担当ごとの採点表（`review-scores`、#249）。独立レビューの指摘が採られたか（的中率）と、通した
//! PR が戻されたか（見落とし率）を、レビュー担当（モデル・指示の版・足した AI の構成）ごとに出す。PR を書いた側（実行役と
//! モデル、#851）ごとの内訳も並べる。

use deck_api::{ReviewScores, ReviewerScore, percent_encode, review_score_paths};

use crate::http::get_json;
use crate::{CliError, DEFAULT_SERVER, Endpoint, args};

pub const REVIEW_SCORES_USAGE: &str =
    "deck-cli review-scores [--project <企画のID>] [--days <日数>] [--server <URL>]
    日数は判断をさかのぼる日数（既定 30、上限 365）。";

/// `review-scores` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewScoresCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub days: Option<u32>,
}

pub fn parse_review_scores(
    args: &[String],
    server: Option<String>,
) -> Result<ReviewScoresCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{REVIEW_SCORES_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "review-scores" {
        return Err(usage("知らないコマンド"));
    }
    let (mut server, mut project, mut days, mut bad_days) = (server, None, None, None);
    args::split(rest, false, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--days" => match value.parse::<u32>() {
                Ok(n) => days = Some(n),
                Err(_) => bad_days = Some(value),
            },
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(value) = bad_days {
        return Err(usage(&format!("日数が数でない: {value}")));
    }
    Ok(ReviewScoresCommand {
        server: Endpoint {
            base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
        },
        project,
        days,
    })
}

pub fn fetch_review_scores(cmd: &ReviewScoresCommand) -> Result<ReviewScores, CliError> {
    let mut query = Vec::new();
    if let Some(project) = &cmd.project {
        query.push(format!("project={}", percent_encode(project)));
    }
    if let Some(days) = cmd.days {
        query.push(format!("days={days}"));
    }
    let path = match query.is_empty() {
        true => review_score_paths::REVIEW_SCORES.to_string(),
        false => format!("{}?{}", review_score_paths::REVIEW_SCORES, query.join("&")),
    };
    get_json(&cmd.server, &path)
}

fn rate(rate: Option<u32>) -> String {
    rate.map_or_else(|| "-".into(), |r| format!("{r}%"))
}

fn reviewer_lines(score: &ReviewerScore) -> Vec<String> {
    let mut lines = vec![
        score.reviewer.clone(),
        format!(
            "  的中率 {}（採用 {}・棄却 {}）　見落とし率 {}（戻された {}／通した PR {}）",
            rate(score.hit_rate),
            score.adopted,
            score.rejected,
            rate(score.miss_rate),
            score.reverted_after_pass,
            score.passed_prs
        ),
        format!(
            "  判断 {}・差し戻し {}（再現つき {}・閉じた {}・結果待ち {}）",
            score.verdicts, score.declined, score.with_repro, score.pr_closed, score.open
        ),
    ];
    for kind in &score.kinds {
        lines.push(format!(
            "  ・{}：差し戻し {}（採用 {}・棄却 {}）",
            kind.kind, kind.declined, kind.adopted, kind.rejected
        ));
    }
    // どれも分からなければ、上の数と同じなので出さない。
    let known = score.authors.iter().any(|a| a.author.is_some());
    for by in score.authors.iter().filter(|_| known) {
        lines.push(format!(
            "  書いた側 {}：判断 {}・差し戻し {}　的中率 {}（採用 {}・棄却 {}）　見落とし率 {}（戻された {}／通した PR {}）",
            by.author.as_deref().unwrap_or("不明"),
            by.verdicts,
            by.declined,
            rate(by.hit_rate),
            by.adopted,
            by.rejected,
            rate(by.miss_rate),
            by.reverted_after_pass,
            by.passed_prs
        ));
    }
    lines
}

/// 画面に出す行。
pub fn review_score_lines(scores: &ReviewScores) -> Vec<String> {
    let mut lines = vec![format!(
        "レビュー担当ごとの採点表（{} から {}）{}",
        scores.since,
        scores.until,
        scores
            .project
            .as_ref()
            .map(|p| format!("　企画 {}", p.0))
            .unwrap_or_default()
    )];
    if let Some(error) = &scores.error {
        lines.push(format!("記録を読めなかった: {error}"));
    }
    if scores.reviewers.is_empty() {
        lines.push("この期間のレビューの記録はない".into());
    }
    for score in &scores.reviewers {
        lines.extend(reviewer_lines(score));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{ReviewAuthorScore, ReviewKindScore, Timestamp};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_the_filters() {
        let cmd = parse_review_scores(
            &args(&["review-scores", "--project", "deck", "--days", "7"]),
            Some("http://h".into()),
        )
        .unwrap();
        assert_eq!(cmd.project.as_deref(), Some("deck"));
        assert_eq!(cmd.days, Some(7));
        assert_eq!(cmd.server.base_url, "http://h");
        assert!(parse_review_scores(&args(&["review-scores", "--days", "x"]), None).is_err());
        assert!(parse_review_scores(&args(&["review-scores", "--what", "1"]), None).is_err());
    }

    #[test]
    fn prints_one_block_per_reviewer() {
        let at = Timestamp::from_unix_secs(0).unwrap();
        let scores = ReviewScores {
            since: at,
            until: at,
            project: None,
            reviewers: vec![ReviewerScore {
                reviewer: "claude opus 指示 0a1b2c3d".into(),
                verdicts: 5,
                declined: 3,
                adopted: 2,
                rejected: 1,
                passed_prs: 2,
                hit_rate: Some(67),
                miss_rate: Some(0),
                kinds: vec![ReviewKindScore {
                    kind: "テスト".into(),
                    declined: 2,
                    adopted: 2,
                    rejected: 0,
                }],
                ..ReviewerScore::default()
            }],
            error: None,
        };
        let lines = review_score_lines(&scores);
        assert_eq!(lines[1], "claude opus 指示 0a1b2c3d");
        assert!(
            lines[2].contains("的中率 67%（採用 2・棄却 1）"),
            "{lines:?}"
        );
        assert!(lines[2].contains("見落とし率 0%"), "{lines:?}");
        assert_eq!(lines[4], "  ・テスト：差し戻し 2（採用 2・棄却 0）");
        assert_eq!(lines.len(), 5, "書いた側が1つも分からなければ出さない");
        let mut split = scores.clone();
        split.reviewers[0].authors = vec![
            ReviewAuthorScore {
                author: Some("claude_code opus".into()),
                verdicts: 4,
                declined: 3,
                adopted: 2,
                rejected: 1,
                passed_prs: 1,
                hit_rate: Some(67),
                miss_rate: Some(0),
                ..ReviewAuthorScore::default()
            },
            ReviewAuthorScore {
                verdicts: 1,
                ..ReviewAuthorScore::default()
            },
        ];
        let lines = review_score_lines(&split);
        assert_eq!(
            lines[5],
            "  書いた側 claude_code opus：判断 4・差し戻し 3　的中率 67%（採用 2・棄却 1）　見落とし率 0%（戻された 0／通した PR 1）"
        );
        assert!(
            lines[6].starts_with("  書いた側 不明：判断 1・"),
            "{lines:?}"
        );
        let empty = ReviewScores {
            reviewers: vec![],
            ..scores
        };
        assert_eq!(
            review_score_lines(&empty)[1],
            "この期間のレビューの記録はない"
        );
    }
}
