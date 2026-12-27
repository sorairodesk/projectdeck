//! レビュー担当ごとの採点表（#249 の次の段、[`deck_api::review_score_paths`]）。
//!
//! 呼ばれたときに、当たり外れの記録（[`super::review_findings`]）を読んで数える。何も書かない。
//!
//! - 判断の時刻が期間の中の行だけを数える。結果の行（採用・棄却・閉じた）は、判断が期間の中なら、
//!   いつ書いたものでも数える。
//! - 見落とし：戻された PR（`reverted`）ごとに、戻されたときより前の、その PR の最後の「通した」判断の
//!   担当に1つ数える。その判断が期間の中のときだけ。
//! - 企画は判断の行の `project` で絞る。
//! - 担当ごとの数を、PR を書いた側（実行役とモデル）でも分ける（#851）。同じ組でも、どちらが書いてどちらが読むかで効きが
//!   変わることがあるため。

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use deck_api::*;

use super::super::{Service, invalid, lock};
use super::review_findings::{FindingLine, FindingOutcome};

const DAY_SECS: i64 = 24 * 60 * 60;

/// 読み取った判断1件。
struct Judged {
    at: Timestamp,
    project: String,
    repo: String,
    pr: u32,
    reviewer: String,
    author: Option<String>,
    pass: bool,
    kind: Option<String>,
    repro: bool,
}

impl Judged {
    /// レビュー担当と、書いた側。
    fn pair(&self) -> (String, Option<String>) {
        (self.reviewer.clone(), self.author.clone())
    }
}

/// 記録の文から、期間（`since` から）と企画で絞った採点表を数える。
pub(super) fn count(text: &str, since: Timestamp, project: Option<&str>) -> Vec<ReviewerScore> {
    let mut verdicts: Vec<(String, Judged)> = Vec::new();
    let mut outcomes: HashMap<String, FindingOutcome> = HashMap::new();
    let mut reverts: Vec<(String, u32, Timestamp)> = Vec::new();
    for line in text.lines() {
        let Ok(line) = serde_json::from_str::<FindingLine>(line) else {
            continue;
        };
        match line {
            FindingLine::Verdict {
                review,
                at,
                project,
                repo,
                pr,
                reviewer,
                author,
                pass,
                kind,
                repro,
                ..
            } => {
                let Ok(at) = Timestamp::parse_rfc3339(&at) else {
                    continue;
                };
                verdicts.push((
                    review,
                    Judged {
                        at,
                        project,
                        repo,
                        pr,
                        reviewer,
                        author,
                        pass,
                        kind,
                        repro,
                    },
                ));
            }
            FindingLine::Outcome {
                review,
                at,
                repo,
                pr,
                outcome,
                ..
            } => match (outcome, review) {
                (FindingOutcome::Reverted, _) => {
                    if let Ok(at) = Timestamp::parse_rfc3339(&at) {
                        reverts.push((repo, pr, at));
                    }
                }
                (_, Some(review)) => {
                    outcomes.entry(review).or_insert(outcome);
                }
                (_, None) => {}
            },
        }
    }
    // PR ごとの、最後の判断のレビュー。差し戻しの結果が書かれないまま、あとで同じ PR を判断していれば、もう
    // 結果は書かれないので「結果待ち」に数えない（題・本文だけを直して読み直した件、#892）。
    let last: HashMap<(&str, u32), &str> = verdicts
        .iter()
        .map(|(review, j)| ((j.repo.as_str(), j.pr), review.as_str()))
        .collect();
    let shown = |j: &Judged| j.at >= since && project.is_none_or(|p| j.project == p);
    let mut scores: HashMap<String, ReviewerScore> = HashMap::new();
    let mut kinds: HashMap<(String, String), ReviewKindScore> = HashMap::new();
    let mut passed: HashSet<(String, String, u32)> = HashSet::new();
    // 担当と、書いた側（#851）の組ごとの数。
    let mut pairs: HashMap<(String, Option<String>), ReviewAuthorScore> = HashMap::new();
    let mut passed_by: HashSet<(String, Option<String>, String, u32)> = HashSet::new();
    for (review, judged) in verdicts.iter().filter(|(_, j)| shown(j)) {
        let score = scores
            .entry(judged.reviewer.clone())
            .or_insert_with(|| ReviewerScore {
                reviewer: judged.reviewer.clone(),
                ..ReviewerScore::default()
            });
        score.verdicts += 1;
        let pair = pairs.entry(judged.pair()).or_default();
        pair.verdicts += 1;
        if judged.pass {
            let (reviewer, author) = judged.pair();
            if passed_by.insert((reviewer, author, judged.repo.clone(), judged.pr)) {
                pair.passed_prs += 1;
            }
            if passed.insert((judged.reviewer.clone(), judged.repo.clone(), judged.pr)) {
                score.passed_prs += 1;
            }
            continue;
        }
        score.declined += 1;
        pair.declined += 1;
        score.with_repro += u32::from(judged.repro);
        let outcome = outcomes.get(review).copied();
        match outcome {
            Some(FindingOutcome::Adopted) => {
                score.adopted += 1;
                pair.adopted += 1;
            }
            Some(FindingOutcome::Rejected) => {
                score.rejected += 1;
                pair.rejected += 1;
            }
            Some(FindingOutcome::PrClosed) => score.pr_closed += 1,
            Some(FindingOutcome::Reverted) | None => {
                let latest = last.get(&(judged.repo.as_str(), judged.pr));
                score.open += u32::from(latest == Some(&review.as_str()));
            }
        }
        if let Some(kind) = &judged.kind {
            let row = kinds
                .entry((judged.reviewer.clone(), kind.clone()))
                .or_insert_with(|| ReviewKindScore {
                    kind: kind.clone(),
                    ..ReviewKindScore::default()
                });
            row.declined += 1;
            match outcome {
                Some(FindingOutcome::Adopted) => row.adopted += 1,
                Some(FindingOutcome::Rejected) => row.rejected += 1,
                _ => {}
            }
        }
    }
    // 見落とし：戻された PR の、戻されたときより前の最後の「通した」判断。
    let mut missed: HashSet<(String, u32)> = HashSet::new();
    for (repo, pr, at) in reverts {
        if !missed.insert((repo.clone(), pr)) {
            continue;
        }
        let last_pass = verdicts
            .iter()
            .map(|(_, j)| j)
            .filter(|j| j.pass && j.repo == repo && j.pr == pr && j.at <= at)
            .max_by_key(|j| j.at);
        if let Some(judged) = last_pass.filter(|j| shown(j))
            && let Some(score) = scores.get_mut(&judged.reviewer)
        {
            score.reverted_after_pass += 1;
            pairs.entry(judged.pair()).or_default().reverted_after_pass += 1;
        }
    }
    let mut kinds: Vec<((String, String), ReviewKindScore)> = kinds.into_iter().collect();
    kinds.sort_by(|a, b| b.1.declined.cmp(&a.1.declined).then(a.0.1.cmp(&b.0.1)));
    for ((reviewer, _), row) in kinds {
        if let Some(score) = scores.get_mut(&reviewer) {
            score.kinds.push(row);
        }
    }
    for ((reviewer, author), mut pair) in pairs {
        pair.author = author;
        pair.hit_rate = review_rate(pair.adopted, pair.adopted + pair.rejected);
        pair.miss_rate = review_rate(pair.reverted_after_pass, pair.passed_prs);
        if let Some(score) = scores.get_mut(&reviewer) {
            score.authors.push(pair);
        }
    }
    let mut scores: Vec<ReviewerScore> = scores.into_values().collect();
    for score in &mut scores {
        // 書いた側が分からないものは、同じ数なら後ろ。
        let order =
            |a: &ReviewAuthorScore| (Reverse(a.verdicts), a.author.is_none(), a.author.clone());
        score.authors.sort_by_key(order);
        score.hit_rate = review_rate(score.adopted, score.adopted + score.rejected);
        score.miss_rate = review_rate(score.reverted_after_pass, score.passed_prs);
    }
    scores.sort_by(|a, b| {
        b.verdicts
            .cmp(&a.verdicts)
            .then(a.reviewer.cmp(&b.reviewer))
    });
    scores
}

impl Service {
    /// レビュー担当ごとの採点表（`GET /v2/review-scores`）。
    pub fn review_scores(&self, query: &ReviewScoresQuery) -> Result<ReviewScores, ApiError> {
        let days = query.days.unwrap_or(REVIEW_SCORES_DAYS);
        if !(1..=REVIEW_SCORES_MAX_DAYS).contains(&days) {
            return Err(invalid(format!(
                "days は 1 から {REVIEW_SCORES_MAX_DAYS} までにしてください"
            )));
        }
        let until = self.clock.now();
        let since = Timestamp::from_unix_secs(until.unix_secs() - i64::from(days) * DAY_SECS)
            .ok_or_else(|| invalid("期間の始まりを計算できません"))?;
        let file = lock(&self.review_findings).path();
        let (text, error) = match file.map(std::fs::read_to_string) {
            None => (String::new(), None),
            Some(Ok(text)) => (text, None),
            Some(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                (String::new(), None)
            }
            Some(Err(error)) => (String::new(), Some(error.to_string())),
        };
        let project = query.project.as_ref().map(|p| p.0.as_str());
        Ok(ReviewScores {
            since,
            until,
            project: query.project.clone(),
            reviewers: count(&text, since, project),
            error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(review: &str, at: &str, pr: u32, reviewer: &str, pass: bool) -> String {
        let kind = match pass {
            true => String::new(),
            false => r#","kind":"テスト""#.into(),
        };
        format!(
            r#"{{"type":"verdict","v":1,"review":"{review}","at":"{at}","project":"p","repo":"o/r","pr":{pr},"head":"h","reviewer":"{reviewer}","pass":{pass}{kind},"reason":"r"}}"#
        )
    }

    fn outcome(review: &str, pr: u32, outcome: &str) -> String {
        format!(
            r#"{{"type":"outcome","v":1,"review":"{review}","at":"2026-12-10T00:00:00Z","repo":"o/r","pr":{pr},"outcome":"{outcome}"}}"#
        )
    }

    fn revert(pr: u32, at: &str) -> String {
        format!(
            r#"{{"type":"outcome","v":1,"at":"{at}","repo":"o/r","pr":{pr},"outcome":"reverted","by_pr":99}}"#
        )
    }

    fn since() -> Timestamp {
        Timestamp::parse_rfc3339("2026-12-01T00:00:00Z").unwrap()
    }

    #[test]
    fn counts_hits_and_misses_per_reviewer() {
        let text = [
            verdict("a", "2026-12-02T00:00:00Z", 1, "claude 指示 1", false),
            outcome("a", 1, "adopted"),
            verdict("b", "2026-12-02T01:00:00Z", 1, "claude 指示 1", true),
            verdict("c", "2026-12-02T00:00:00Z", 2, "claude 指示 1", false),
            outcome("c", 2, "rejected"),
            verdict("d", "2026-12-02T00:00:00Z", 3, "claude 指示 1", false),
            outcome("d", 3, "adopted"),
            verdict("e", "2026-12-02T00:00:00Z", 4, "claude 指示 1", false),
            verdict("f", "2026-12-03T00:00:00Z", 5, "claude 指示 2", true),
            revert(5, "2026-12-04T00:00:00Z"),
            // 戻す前の最後の「通した」判断だけを数える。
            verdict("g", "2026-12-05T00:00:00Z", 5, "claude 指示 1", true),
            "壊れた行".into(),
        ]
        .join("\n");
        let scores = count(&text, since(), None);
        assert_eq!(scores.len(), 2);
        let first = &scores[0];
        assert_eq!(first.reviewer, "claude 指示 1");
        assert_eq!(first.verdicts, 6);
        assert_eq!(first.declined, 4);
        assert_eq!((first.adopted, first.rejected, first.open), (2, 1, 1));
        assert_eq!(first.hit_rate, Some(67));
        assert_eq!(first.passed_prs, 2);
        assert_eq!(first.reverted_after_pass, 0);
        assert_eq!(first.miss_rate, Some(0));
        assert_eq!(first.kinds.len(), 1);
        assert_eq!(first.kinds[0].kind, "テスト");
        assert_eq!(
            (
                first.kinds[0].declined,
                first.kinds[0].adopted,
                first.kinds[0].rejected
            ),
            (4, 2, 1)
        );
        let second = &scores[1];
        assert_eq!(second.reviewer, "claude 指示 2");
        assert_eq!((second.passed_prs, second.reverted_after_pass), (1, 1));
        assert_eq!(second.miss_rate, Some(100));
        assert_eq!(second.hit_rate, None);
    }

    /// 題・本文だけを直して読み直した差し戻しには、結果が書かれない。あとの判断がある件は、待っていない。
    #[test]
    fn a_decline_judged_again_later_is_not_waiting() {
        let text = [
            verdict("a", "2026-12-02T00:00:00Z", 1, "one", false),
            verdict("b", "2026-12-02T01:00:00Z", 1, "one", false),
            verdict("c", "2026-12-02T02:00:00Z", 1, "two", true),
            // 別の PR の、いちばん新しい差し戻しは待っている。
            verdict("d", "2026-12-02T00:00:00Z", 2, "one", false),
            verdict("e", "2026-12-02T01:00:00Z", 2, "one", false),
            // 1回のレビューで2人が判断した件も、そのあとの判断がなければ待っている。
            verdict("f", "2026-12-02T00:00:00Z", 3, "one", true),
            verdict("f", "2026-12-02T00:00:00Z", 3, "two", false),
        ]
        .join("\n");
        let scores = count(&text, since(), None);
        let of = |name: &str| scores.iter().find(|s| s.reviewer == name).unwrap();
        assert_eq!((of("one").declined, of("one").open), (4, 1));
        assert_eq!((of("two").declined, of("two").open), (1, 1));
        assert_eq!(of("one").hit_rate, None);
    }

    /// 同じ担当でも、書いた側ごとに分けて数える。前の版の行は、書いた側が分からないものに入る（#851）。
    #[test]
    fn splits_a_reviewer_by_who_wrote_the_pr() {
        let by = |line: String, author: &str| {
            line.replace("\"pass\"", &format!("\"author\":\"{author}\",\"pass\""))
        };
        let text = [
            by(
                verdict("a", "2026-12-02T00:00:00Z", 1, "one", false),
                "x opus",
            ),
            outcome("a", 1, "adopted"),
            by(
                verdict("b", "2026-12-02T01:00:00Z", 1, "one", true),
                "x opus",
            ),
            by(
                verdict("c", "2026-12-02T02:00:00Z", 1, "one", true),
                "x opus",
            ),
            by(verdict("d", "2026-12-02T00:00:00Z", 2, "one", false), "y"),
            outcome("d", 2, "rejected"),
            by(verdict("e", "2026-12-02T01:00:00Z", 2, "one", true), "y"),
            revert(2, "2026-12-04T00:00:00Z"),
            verdict("f", "2026-12-02T00:00:00Z", 3, "one", true),
        ]
        .join("\n");
        let scores = count(&text, since(), None);
        assert_eq!(scores.len(), 1);
        let one = &scores[0];
        let rows: Vec<_> = one
            .authors
            .iter()
            .map(|a| {
                let rates = (a.hit_rate, a.miss_rate);
                (
                    a.author.as_deref(),
                    a.verdicts,
                    a.declined,
                    a.passed_prs,
                    rates,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (Some("x opus"), 3, 1, 1, (Some(100), Some(0))),
                (Some("y"), 2, 1, 1, (Some(0), Some(100))),
                (None, 1, 0, 1, (None, Some(0))),
            ]
        );
        // 担当ごとの数は、分けた数の合計のまま。
        assert_eq!((one.verdicts, one.declined, one.passed_prs), (6, 2, 3));
        assert_eq!((one.hit_rate, one.miss_rate), (Some(50), Some(33)));
    }

    #[test]
    fn leaves_out_verdicts_before_the_period_and_other_projects() {
        let text = [
            verdict("a", "2026-11-20T00:00:00Z", 1, "old", false),
            outcome("a", 1, "adopted"),
            verdict("b", "2026-12-02T00:00:00Z", 2, "new", false),
            outcome("b", 2, "pr_closed"),
        ]
        .join("\n");
        let scores = count(&text, since(), None);
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].reviewer, "new");
        assert_eq!(scores[0].pr_closed, 1);
        assert!(count(&text, since(), Some("other")).is_empty());
        assert_eq!(count(&text, since(), Some("p")).len(), 1);
    }
}
