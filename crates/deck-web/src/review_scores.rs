//! レビュー担当ごとの採点表（#249・#565）の文。画面はレビューの帯（`view/merge_queue.rs`）の中。
//!
//! サービスが数えた表（`GET /v2/review-scores`）を、担当ごとの1行の文に直す。件数が少ないうちは
//! 割合がぶれるので、割合には必ず元の件数を添える。

use deck_api::{ProjectId, ReviewScores, ReviewerScore, percent_encode, review_score_paths};

/// 問い合わせのパス。企画を省くと全部の企画。
pub fn api_path(project: Option<&ProjectId>, days: u32) -> String {
    let base = review_score_paths::REVIEW_SCORES;
    match project {
        Some(project) => format!("{base}?days={days}&project={}", percent_encode(&project.0)),
        None => format!("{base}?days={days}"),
    }
}

/// 表の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreRow {
    pub reviewer: String,
    /// 的中率と件数（「67%（2/3）」）。採否がまだなければ「-」。
    pub hit: String,
    /// 見落とし率と件数（「0%（0/2）」）。通した PR がなければ「-」。
    pub miss: String,
    /// 判断と差し戻しの数（「判断 5・差し戻し 3」）。
    pub counts: String,
    /// 差し戻しの内訳（「再現つき 1・閉じた 0・結果待ち 1」）。差し戻しがなければ `None`。
    pub declined: Option<String>,
    /// 当たった項目ごとの数（「テスト 2（採用 2・棄却 0）」）。多い順に3つまで。
    pub kinds: Option<String>,
}

fn rate(rate: Option<u32>, part: u32, whole: u32) -> String {
    match rate {
        Some(rate) => format!("{rate}%（{part}/{whole}）"),
        None => "-".into(),
    }
}

fn row(score: &ReviewerScore) -> ScoreRow {
    let kinds: Vec<String> = score
        .kinds
        .iter()
        .take(3)
        .map(|k| {
            format!(
                "{} {}（採用 {}・棄却 {}）",
                k.kind, k.declined, k.adopted, k.rejected
            )
        })
        .collect();
    ScoreRow {
        reviewer: score.reviewer.clone(),
        hit: rate(
            score.hit_rate,
            score.adopted,
            score.adopted + score.rejected,
        ),
        miss: rate(score.miss_rate, score.reverted_after_pass, score.passed_prs),
        counts: format!("判断 {}・差し戻し {}", score.verdicts, score.declined),
        declined: (score.declined > 0).then(|| {
            format!(
                "再現つき {}・閉じた {}・結果待ち {}",
                score.with_repro, score.pr_closed, score.open
            )
        }),
        kinds: (!kinds.is_empty()).then(|| kinds.join("、")),
    }
}

/// 担当ごとの行。並びはサービスのまま（判断の多い順）。
pub fn rows(scores: &ReviewScores) -> Vec<ScoreRow> {
    scores.reviewers.iter().map(row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{ReviewKindScore, Timestamp};

    #[test]
    fn the_path_carries_the_project_and_days() {
        assert_eq!(api_path(None, 30), "/v2/review-scores?days=30");
        assert_eq!(
            api_path(Some(&ProjectId("企画 a".into())), 7),
            "/v2/review-scores?days=7&project=%E4%BC%81%E7%94%BB%20a"
        );
    }

    #[test]
    fn rates_come_with_their_counts() {
        let at = Timestamp::from_unix_secs(0).unwrap();
        let scores = ReviewScores {
            since: at,
            until: at,
            project: None,
            reviewers: vec![
                ReviewerScore {
                    reviewer: "claude opus 指示 0a1b2c3d".into(),
                    verdicts: 5,
                    declined: 3,
                    adopted: 2,
                    rejected: 1,
                    open: 0,
                    with_repro: 1,
                    pr_closed: 0,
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
                },
                ReviewerScore {
                    reviewer: "fake".into(),
                    verdicts: 1,
                    passed_prs: 1,
                    miss_rate: Some(0),
                    ..ReviewerScore::default()
                },
            ],
            error: None,
        };
        let rows = rows(&scores);
        assert_eq!(rows[0].hit, "67%（2/3）");
        assert_eq!(rows[0].miss, "0%（0/2）");
        assert_eq!(rows[0].counts, "判断 5・差し戻し 3");
        assert_eq!(
            rows[0].declined.as_deref(),
            Some("再現つき 1・閉じた 0・結果待ち 0")
        );
        assert_eq!(rows[0].kinds.as_deref(), Some("テスト 2（採用 2・棄却 0）"));
        assert_eq!(rows[1].hit, "-");
        assert_eq!(rows[1].declined, None);
        assert_eq!(rows[1].kinds, None);
    }
}
