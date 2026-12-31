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
            reason: None,
        }),
        idempotency_key: key("w"),
        approval: None,
    };
    let response = h.post("/v2/attention/d1/answer", &request).await;
    assert_eq!(response.status(), StatusCode::OK);
    // 期間の終わり（今）は含まない。
    h.advance(1);

    let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    assert_eq!(
        review.since.unix_secs() + 7 * 24 * 60 * 60,
        review.until.unix_secs()
    );
    let decided: Vec<&str> = review.decisions.iter().map(|d| d.id.0.as_str()).collect();
    assert_eq!(decided, ["d1"]);
    assert!(review.decisions[0].answer.is_some());
    assert!(!review.decisions[0].by_deck);
    assert!(!review.pending[0].by_deck, "開いているものには付けない");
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

#[tokio::test]
async fn the_week_counts_how_long_each_track_sat_in_each_column() {
    let h = harness();
    let request = CreateTrackRequest {
        column: Column::Todo,
        ..new_track("調べる", vec![], "c1")
    };
    let created: Track = read(h.post("/v2/tracks", &request).await).await;
    h.advance(2 * 3_600);
    let path = format!("/v2/tracks/{}", created.id);
    let update = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("u1")
    };
    assert_eq!(h.post(&path, &update).await.status(), StatusCode::OK);
    h.advance(3 * 3_600);

    let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    assert_eq!(review.time_use.len(), 1);
    let row = &review.time_use[0];
    assert_eq!(row.track, created.id);
    assert_eq!(row.title.as_deref(), Some("調べる"));
    assert_eq!(
        (row.todo_secs, row.in_progress_secs),
        (2 * 3_600, 3 * 3_600)
    );
    assert_eq!(
        (row.preview_secs, row.blocked_secs, row.waiting_secs),
        (0, 0, 0)
    );

    // 企画で絞ると、ほかの企画の Track は出ない。
    let path = format!("{}?project=other", weekly_review_paths::WEEKLY_REVIEW);
    let narrowed: WeeklyReview = read(h.get(&path).await).await;
    assert!(narrowed.time_use.is_empty());
    // 同じ行を `GET /v2/time-use` で、期間を決めて読める。
    let report: TimeUseReport = read(h.get(TIME_USE_PATH).await).await;
    assert_eq!(
        report.until.unix_secs() - report.since.unix_secs(),
        7 * 24 * 3_600
    );
    assert_eq!(report.rows, review.time_use);
    let until = report.until.unix_secs();
    let stamp = |secs: i64| Timestamp::from_unix_secs(secs).unwrap().to_string();
    // 最後の1時間だけ数えると、作業中の1時間だけ。
    let path = format!(
        "{TIME_USE_PATH}?since={}&until={}",
        stamp(until - 3_600),
        stamp(until)
    );
    let hour: TimeUseReport = read(h.get(&path).await).await;
    assert_eq!(hour.rows.len(), 1);
    assert_eq!(
        (hour.rows[0].todo_secs, hour.rows[0].in_progress_secs),
        (0, 3_600)
    );
    let other: TimeUseReport = read(h.get(&format!("{TIME_USE_PATH}?project=other")).await).await;
    assert!(other.rows.is_empty());
    assert_eq!(other.project, Some(ProjectId("other".into())));
    // 始まりが終わりより後、長すぎる期間、読めない時刻は断る。
    for bad in [
        format!("since={}&until={}", stamp(until), stamp(until - 1)),
        format!(
            "since={}&until={}",
            stamp(until - 32 * 24 * 3_600),
            stamp(until)
        ),
        "since=yesterday".to_string(),
    ] {
        let response = h.get(&format!("{TIME_USE_PATH}?{bad}")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn the_next_week_shows_what_happened_to_last_weeks_open_decisions() {
    let h = harness();
    h.emit(vec![
        DeckEvent::AttentionOpened(attention("d1", AttentionKind::Decision)),
        DeckEvent::AttentionOpened(attention("d2", AttentionKind::Question)),
    ]);
    // 初めての週は、前の週がないので省く。
    let first = h.get(weekly_review_paths::WEEKLY_REVIEW).await;
    let body: serde_json::Value = read(first).await;
    assert!(body.get("follow_up").is_none());

    let request = AnswerRequest {
        answer: AttentionAnswer::Text(TextAnswer {
            text: "こうする".into(),
        }),
        idempotency_key: key("w"),
        approval: None,
    };
    let response = h.post("/v2/attention/d2/answer", &request).await;
    assert_eq!(response.status(), StatusCode::OK);
    h.clock.0.fetch_add(7 * 24 * 60 * 60, Ordering::SeqCst);

    let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    let follow_up = review.follow_up.expect("前の週から");
    let states: Vec<(&str, FollowUpDecisionState)> = follow_up
        .decisions
        .iter()
        .map(|d| (d.id.0.as_str(), d.state))
        .collect();
    assert_eq!(
        states,
        [
            ("d1", FollowUpDecisionState::Open),
            ("d2", FollowUpDecisionState::Answered),
        ]
    );
    assert_eq!(follow_up.counts(), (1, 1));
    // 別の企画の振り返りは、別の写し。
    let path = format!("{}?project=other", weekly_review_paths::WEEKLY_REVIEW);
    let other: WeeklyReview = read(h.get(&path).await).await;
    assert_eq!(other.follow_up, None);
}

fn picked(title: &str, refs: &[&str]) -> deck_agent::PickedMaterial {
    deck_agent::PickedMaterial {
        title: title.into(),
        reason: "来週の順番が変わる".into(),
        evidence: refs.iter().map(|r| r.to_string()).collect(),
    }
}

async fn ask_picks(h: &Harness, redo: bool) -> WeeklyReview {
    let request = WeeklyPicksRequest {
        redo,
        ..WeeklyPicksRequest::default()
    };
    let response = h.post(weekly_review_paths::WEEKLY_PICKS, &request).await;
    assert_eq!(response.status(), StatusCode::OK);
    read(response).await
}

#[tokio::test]
async fn picks_are_made_on_request_keep_known_evidence_and_stay_with_the_week() {
    let h = harness();
    let picker = h.picker.clone();
    h.emit(vec![DeckEvent::AttentionOpened(attention(
        "d1",
        AttentionKind::Decision,
    ))]);
    // 頼むまでは選ばない。
    let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    assert_eq!(review.picks, None);
    assert!(picker.calls().is_empty());

    picker.answer(vec![
        picked("答えていない判断", &["p1", "z9"]),
        picked("根拠のない材料", &["z9"]),
    ]);
    let first = ask_picks(&h, false).await;
    let picks = first.picks.expect("材料");
    assert_eq!(picks.error, None);
    assert_eq!(picks.picks.len(), 1);
    assert_eq!(
        picks.picks[0].evidence,
        [WeeklyEvidence::Decision {
            id: AttentionId("d1".into()),
            title: first.pending[0].title.clone(),
        }]
    );
    let sent = &picker.calls()[0];
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].reference, "p1");

    // 同じ週は写しを返し、選び直さない。読むだけの振り返りにも出る。
    picker.answer(vec![picked("別の材料", &["p1"])]);
    let again = ask_picks(&h, false).await;
    assert_eq!(
        again.picks.as_ref().unwrap().picks[0].title,
        "答えていない判断"
    );
    let read_again: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    assert_eq!(read_again.picks, again.picks);
    assert_eq!(picker.calls().len(), 1);

    // 作り直しは頼んだときだけ。
    let redone = ask_picks(&h, true).await;
    assert_eq!(redone.picks.unwrap().picks[0].title, "別の材料");
    assert_eq!(picker.calls().len(), 2);
}

#[tokio::test]
async fn when_claude_cannot_pick_the_review_comes_back_with_the_reason_and_no_picks() {
    let h = harness();
    let picker = h.picker.clone();
    h.emit(vec![DeckEvent::AttentionOpened(attention(
        "d1",
        AttentionKind::Decision,
    ))]);
    picker.fail(Some("利用の枠が切れた"));
    let failed = ask_picks(&h, false).await;
    assert_eq!(failed.pending.len(), 1);
    let picks = failed.picks.unwrap();
    assert!(picks.picks.is_empty());
    assert!(picks.error.unwrap().contains("利用の枠が切れた"));
    // 失敗は残さないので、次に頼めばもう一度選ぶ。
    let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    assert_eq!(review.picks, None);
    picker.fail(None);
    picker.answer(vec![picked("材料", &["p1"])]);
    let retried = ask_picks(&h, false).await;
    assert_eq!(retried.picks.unwrap().picks.len(), 1);

    // 項目がない期間は AI を呼ばずに理由を返す。
    let other = harness();
    let empty_picker = other.picker.clone();
    let empty = ask_picks(&other, false).await;
    assert!(empty.picks.unwrap().error.is_some());
    assert!(empty_picker.calls().is_empty());
}

#[tokio::test]
async fn a_draining_deck_keeps_the_picks_it_has_but_starts_no_new_ones() {
    let h = harness();
    let picker = h.picker.clone();
    h.emit(vec![DeckEvent::AttentionOpened(attention(
        "d1",
        AttentionKind::Decision,
    ))]);
    let drain = serde_json::json!({ "secs": 600 });
    let ask = |redo| WeeklyPicksRequest {
        redo,
        ..WeeklyPicksRequest::default()
    };
    let path = weekly_review_paths::WEEKLY_PICKS;

    // まだ選んでいない週は、選び始めずに断る。
    read::<serde_json::Value>(h.post(deck_service::DRAIN_PATH, &drain).await).await;
    error(h.post(path, &ask(false)).await, ApiErrorKind::Conflict).await;
    assert!(picker.calls().is_empty());

    // 解けたら選べる。
    read::<serde_json::Value>(h.delete(deck_service::DRAIN_PATH).await).await;
    picker.answer(vec![picked("材料", &["p1"])]);
    let first = ask_picks(&h, false).await;
    assert_eq!(first.picks.as_ref().unwrap().picks.len(), 1);

    // 選んである週は、途中でも返す。選び直しは断る。
    read::<serde_json::Value>(h.post(deck_service::DRAIN_PATH, &drain).await).await;
    assert_eq!(ask_picks(&h, false).await.picks, first.picks);
    error(h.post(path, &ask(true)).await, ApiErrorKind::Conflict).await;
    assert_eq!(picker.calls().len(), 1);
}
