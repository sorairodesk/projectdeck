//! 週ごとの振り返り（#230）。

use crate::common::*;

#[tokio::test]
async fn the_week_lists_answered_and_open_decisions_without_permission_checks() {
    let h = harness();
    let mut answered = attention("d1", AttentionKind::Decision);
    answered.options = vec!["A".into(), "B".into()];
    let open = attention("d2", AttentionKind::Question);
    h.emit(vec![
        DeckEvent::AttentionOpened(answered),
        DeckEvent::AttentionOpened(open),
        DeckEvent::AttentionOpened(permission("p1", "s")),
    ]);
    let request = AnswerRequest {
        answer: AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
        }),
        idempotency_key: key("w"),
    };
    let response = h.post("/v2/attention/d1/answer", &request).await;
    assert_eq!(response.status(), StatusCode::OK);

    let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    assert_eq!(
        review.since.unix_secs() + 7 * 24 * 60 * 60,
        review.until.unix_secs()
    );
    let decided: Vec<&str> = review.decisions.iter().map(|d| d.id.0.as_str()).collect();
    assert_eq!(decided, ["d1"]);
    assert!(review.decisions[0].answer.is_some());
    assert!(!review.decisions[0].by_deck);
    let pending: Vec<&str> = review.pending.iter().map(|d| d.id.0.as_str()).collect();
    assert_eq!(pending, ["d2"]);
    assert!(review.incidents.is_empty());
    assert_eq!(review.incidents_error, None);

    // 企画で絞ると、企画の分からない判断待ちは出ない。
    let path = format!(
        "{}?project=other&days=3",
        weekly_review_paths::WEEKLY_REVIEW
    );
    let narrowed: WeeklyReview = read(h.get(&path).await).await;
    assert!(narrowed.decisions.is_empty() && narrowed.pending.is_empty());
    assert_eq!(narrowed.project, Some(ProjectId("other".into())));

    for bad in ["days=0", "days=32", "days=x"] {
        let path = format!("{}?{bad}", weekly_review_paths::WEEKLY_REVIEW);
        assert_eq!(
            h.get(&path).await.status(),
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}
