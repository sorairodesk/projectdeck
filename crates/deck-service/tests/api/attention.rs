use crate::common::*;

#[tokio::test]
async fn permission_is_answered_through_the_runtime() {
    let h = harness();
    let owned = h.start(SessionRole::Work, "k").await.session.id;
    h.emit(vec![DeckEvent::AttentionOpened(permission("1", &owned.0))]);
    let answer = |answer, k: &str| AnswerRequest {
        answer,
        idempotency_key: key(k),
        approval: None,
    };
    let path = "/v2/attention/a-1/answer";
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    error(
        h.post(path, &answer(dismiss, "d")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let allow = AttentionAnswer::Allow(AllowAnswer {
        remember: true,
        edited_input: None,
        edited_risk: None,
    });
    let item: AttentionItem = read(h.post(path, &answer(allow.clone(), "a")).await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    assert!(h.runtime.calls().contains(&RuntimeCall::AnswerPermission {
        session: owned,
        request_id: "1".into(),
        decision: PermissionDecision::Allow {
            remember: true,
            updated_input: None
        },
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
async fn permission_allowed_with_edits_sends_the_edited_input_to_the_runtime() {
    let h = harness();
    let owned = h.start(SessionRole::Work, "k").await.session.id;
    let mut item = permission("1", &owned.0);
    item.permission.as_mut().unwrap().input_preview =
        r#"{"command":"git push origin main","description":"push"}"#.into();
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    let open = h.state().await.attention;
    let display = open[0].display.clone().unwrap();
    assert!(display.can_edit);
    let impact = display.impact.unwrap();
    assert_eq!(impact.commands, ["git push origin main"]);
    assert_eq!(impact.destinations, ["git push（リモートのリポジトリ）"]);

    let path = "/v2/attention/a-1/answer";
    let edit = |input: &str, k: &str| AnswerRequest {
        answer: AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(input.into()),
            edited_risk: None,
        }),
        idempotency_key: key(k),
        approval: None,
    };
    // JSON のオブジェクトでない入力と、見せた入力と欄や型が違う入力（欄を足す・消す・型を変える）は断る。
    for (n, bad) in [
        "git push",
        "[1]",
        "",
        r#"{"command":"git push origin work","description":"push","dangerouslyDisableSandbox":true}"#,
        r#"{"command":"git push origin work"}"#,
        r#"{"command":["git","push"],"description":"push"}"#,
        r#"{"command":"git push origin work","description":null}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let request = edit(bad, &format!("bad{n}"));
        error(h.post(path, &request).await, ApiErrorKind::Invalid).await;
    }
    // 直した入力の段階は Deck が入れるので、答える側は付けられない。
    let mut with_risk = edit(r#"{"command":"ls","description":"push"}"#, "risk");
    if let AttentionAnswer::Allow(allow) = &mut with_risk.answer {
        allow.edited_risk = Some(RiskTier::Read);
    }
    error(h.post(path, &with_risk).await, ApiErrorKind::Invalid).await;
    assert!(
        !h.runtime
            .calls()
            .iter()
            .any(|call| matches!(call, RuntimeCall::AnswerPermission { .. })),
        "断った修正は CLI に渡さない"
    );
    assert_eq!(h.state().await.attention.len(), 1, "判断待ちは開いたまま");
    let edited = r#"{"command":"git push origin work","description":"push"}"#;
    let item: AttentionItem = read(h.post(path, &edit(edited, "ok")).await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    assert!(h.runtime.calls().contains(&RuntimeCall::AnswerPermission {
        session: owned,
        request_id: "1".into(),
        decision: PermissionDecision::Allow {
            remember: false,
            updated_input: Some(serde_json::from_str(edited).unwrap()),
        },
    }));
}

#[tokio::test]
async fn edits_are_refused_where_the_asker_cannot_take_them() {
    let h = harness();
    // Deck の中の選択肢の判断待ち（bot や クラウドの ask_user でない）は、直した答えを渡す先がない。
    let mut item = attention("d", AttentionKind::Decision);
    item.options = vec!["A".into(), "B".into()];
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    assert!(
        !h.state().await.attention[0]
            .display
            .clone()
            .unwrap()
            .can_edit
    );
    let request = AnswerRequest {
        answer: AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: Some("直して".into()),
            reason: None,
        }),
        idempotency_key: key("e"),
        approval: None,
    };
    error(
        h.post("/v2/attention/d/answer", &request).await,
        ApiErrorKind::Invalid,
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
        answer: AttentionAnswer::Choice(ChoiceAnswer {
            indexes,
            edits: None,
            reason: None,
        }),
        idempotency_key: key(k),
        approval: None,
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
            AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![1],
                edits: None,
                reason: None,
            }),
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
            approval: None,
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

#[tokio::test]
async fn work_session_permissions_are_denied_at_the_deadline_and_never_allowed() {
    let h = harness();
    let owned = h.start(SessionRole::Work, "k").await.session.id;
    // 期限の欄がない前の版の権限の確認は、開いてから10分で断る。
    h.emit(vec![DeckEvent::AttentionOpened(permission("1", &owned.0))]);
    // 10分より早い期限なら、その期限で断る。期限で許可することはない（proceed でも断る）。
    let mut proceed = permission("2", &owned.0);
    proceed.deadline = Some(at(T0 + 60));
    proceed.on_timeout = TimeoutDefault::Proceed;
    // hold と遅い期限が入っていても、10分で断る（CLI を何時間も止めない）。
    let mut held = permission("3", &owned.0);
    held.deadline = Some(at(T0 + 24 * 60 * 60));
    held.on_timeout = TimeoutDefault::Hold;
    // deck-agent が今開く形（10分の期限と cancel）。
    let mut current = permission("4", &owned.0);
    current.deadline = Some(at(T0 + PERMISSION_WAIT_SECS));
    current.on_timeout = TimeoutDefault::Cancel;
    h.emit(vec![
        DeckEvent::AttentionOpened(proceed),
        DeckEvent::AttentionOpened(held),
        DeckEvent::AttentionOpened(current),
    ]);
    let answered = |h: &Harness| -> Vec<(String, PermissionDecision)> {
        h.runtime
            .calls()
            .into_iter()
            .filter_map(|c| match c {
                RuntimeCall::AnswerPermission {
                    request_id,
                    decision,
                    ..
                } => Some((request_id, decision)),
                _ => None,
            })
            .collect()
    };
    h.advance(59);
    assert!(answered(&h).is_empty());
    h.advance(1);
    let calls = answered(&h);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, "2");
    h.advance(PERMISSION_WAIT_SECS - 61);
    assert_eq!(answered(&h).len(), 1);
    h.advance(1);
    let calls = answered(&h);
    let mut denied: Vec<&str> = calls.iter().map(|(id, _)| id.as_str()).collect();
    denied.sort_unstable();
    assert_eq!(denied, ["1", "2", "3", "4"], "{calls:?}");
    assert!(
        calls
            .iter()
            .all(|(_, d)| matches!(d, PermissionDecision::Expire { .. })),
        "{calls:?}"
    );
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    for id in ["a-1", "a-2", "a-3", "a-4"] {
        let item = closed.items.iter().find(|a| a.id.0 == id).unwrap();
        assert_eq!(item.resolution, Some(AttentionResolution::Expired), "{id}");
    }
    // 断ったあとは、整理をくり返しても二重に答えず、開いた権限の確認も残らない。
    h.advance(24 * 60 * 60);
    assert_eq!(answered(&h).len(), 4);
    assert!(
        !h.state()
            .await
            .attention
            .iter()
            .any(|a| a.kind == AttentionKind::Permission)
    );
}
