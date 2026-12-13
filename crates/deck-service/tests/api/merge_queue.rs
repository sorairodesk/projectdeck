//! マージキューの読み取りの口：レビュー担当ごとの採点表（#249）。

use crate::common::*;

#[tokio::test]
async fn review_scores_count_the_findings_record() {
    let h = harness();
    let empty: ReviewScores = read(h.get(review_score_paths::REVIEW_SCORES).await).await;
    assert!(empty.reviewers.is_empty());
    assert_eq!(empty.error, None);
    assert_eq!(
        empty.since.unix_secs() + 30 * 24 * 60 * 60,
        empty.until.unix_secs()
    );

    let at = Timestamp::from_unix_secs(T0 - 3600).unwrap();
    let lines = [
        format!(
            r#"{{"type":"verdict","v":1,"review":"a","at":"{at}","project":"p","repo":"o/r","pr":1,"head":"h1","reviewer":"fake","pass":false,"reason":"境界"}}"#
        ),
        format!(
            r#"{{"type":"outcome","v":1,"review":"a","at":"{at}","repo":"o/r","pr":1,"outcome":"adopted"}}"#
        ),
    ];
    std::fs::write(
        h.home.path().join("review-findings.jsonl"),
        lines.join("\n") + "\n",
    )
    .unwrap();
    let scores: ReviewScores = read(h.get(review_score_paths::REVIEW_SCORES).await).await;
    assert_eq!(scores.reviewers.len(), 1);
    let fake = &scores.reviewers[0];
    assert_eq!(fake.reviewer, "fake");
    assert_eq!((fake.declined, fake.adopted), (1, 1));
    assert_eq!(fake.hit_rate, Some(100));

    let path = format!("{}?project=other", review_score_paths::REVIEW_SCORES);
    let narrowed: ReviewScores = read(h.get(&path).await).await;
    assert!(narrowed.reviewers.is_empty());

    for bad in ["days=0", "days=366", "days=x"] {
        let path = format!("{}?{bad}", review_score_paths::REVIEW_SCORES);
        assert_eq!(
            h.get(&path).await.status(),
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}
