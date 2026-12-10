use crate::common::*;

#[tokio::test]
async fn permission_is_answered_through_the_runtime() {
    let h = harness();
    let owned = h.start(SessionRole::Work, "k").await.session.id;
    h.emit(vec![DeckEvent::AttentionOpened(permission("1", &owned.0))]);
    let answer = |answer, k: &str| AnswerRequest {
        answer,
        idempotency_key: key(k),
    };
    let path = "/v2/attention/a-1/answer";
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    error(
        h.post(path, &answer(dismiss, "d")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let allow = AttentionAnswer::Allow(AllowAnswer { remember: true });
    let item: AttentionItem = read(h.post(path, &answer(allow.clone(), "a")).await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    assert!(h.runtime.calls().contains(&RuntimeCall::AnswerPermission {
        session: owned,
        request_id: "1".into(),
        decision: PermissionDecision::Allow { remember: true },
    }));
    // 同じ鍵の再送は最初の結果、別の鍵は閉じているので断る。
    read::<AttentionItem>(h.post(path, &answer(allow.clone(), "a")).await).await;
    error(
        h.post(path, &answer(allow, "b")).await,
        ApiErrorKind::Conflict,
    )
    .await;
}

#[tokio::test]
async fn choice_answers_are_checked() {
    let h = harness();
    let mut item = attention("d", AttentionKind::Decision);
    item.options = vec!["A".into(), "B".into()];
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    let path = "/v2/attention/d/answer";
    let choice = |indexes: Vec<u32>, k: &str| AnswerRequest {
        answer: AttentionAnswer::Choice(ChoiceAnswer { indexes }),
        idempotency_key: key(k),
    };
    for (n, bad) in [vec![], vec![2], vec![0, 1], vec![0, 0]]
        .into_iter()
        .enumerate()
    {
        let request = choice(bad, &format!("bad{n}"));
        error(h.post(path, &request).await, ApiErrorKind::Invalid).await;
    }
    let item: AttentionItem = read(h.post(path, &choice(vec![1], "ok")).await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    assert!(h.state().await.attention.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_attention_is_listed_with_display_text() {
    let h = harness();
    let since = h.service.rev().0;
    let mut events = h
        .get(&format!("/v2/events?since={since}"))
        .await
        .into_body();
    let mut decision = attention("d", AttentionKind::Decision);
    decision.options = vec!["A".into(), "B".into()];
    decision.recommended = Some(0);
    h.emit(vec![
        DeckEvent::AttentionOpened(decision),
        DeckEvent::AttentionOpened(attention("q", AttentionKind::Question)),
    ]);
    // 画面に足される出来事にも、表示の文言が付く。
    let opened = envelope(&chunk(&mut events).await).event;
    assert!(matches!(opened, DeckEvent::AttentionOpened(a) if a.display.is_some()));
    let open = h.state().await.attention;
    let shown = |id: &str| {
        let item = open.iter().find(|a| a.id.0 == id).unwrap();
        item.display.clone().unwrap()
    };
    assert_eq!(shown("q").kind_label, "質問");
    assert_eq!(
        shown("d").recommendation.as_deref(),
        Some("推奨：A（ほか1案）")
    );

    let answers = [
        (
            "d",
            AttentionAnswer::Choice(ChoiceAnswer { indexes: vec![1] }),
        ),
        (
            "q",
            AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
        ),
    ];
    for (id, answer) in answers {
        let request = AnswerRequest {
            answer,
            idempotency_key: key(id),
        };
        let path = format!("/v2/attention/{id}/answer");
        let item: AttentionItem = read(h.post(&path, &request).await).await;
        assert!(item.display.unwrap().answer_summary.is_some());
    }
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let rows: Vec<_> = closed
        .items
        .iter()
        .map(|a| {
            let summary = a.display.as_ref().unwrap().answer_summary.clone();
            (a.id.0.as_str(), summary.unwrap())
        })
        .collect();
    assert_eq!(rows, [("q", "取り下げ".into()), ("d", "B".into())]);
}
