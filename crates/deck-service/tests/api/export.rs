//! 判断の記録の書き出し（#207）：閉じた判断を残し、権限の確認と開いている判断待ちは入れない。

use crate::common::*;

#[tokio::test]
async fn export_holds_closed_decisions_but_not_permissions() {
    let h = harness();
    let mut decision = attention("d", AttentionKind::Decision);
    decision.options = vec!["A".into(), "B".into()];
    decision.recommended = Some(0);
    decision.work = Some(work_ref(1));
    let open = attention("q", AttentionKind::Question);
    h.emit(vec![
        DeckEvent::AttentionOpened(decision),
        DeckEvent::AttentionOpened(open),
        DeckEvent::AttentionOpened(permission("1", "s")),
    ]);
    for (id, answer) in [
        (
            "d",
            AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![1],
                edits: None,
                reason: None,
            }),
        ),
        (
            "a-1",
            AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
        ),
    ] {
        h.emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
            id: AttentionId(id.into()),
            status: AttentionStatus::Answered,
            answer: Some(answer),
            resolved_at: at(T0 + 60),
            resolution: None,
        })]);
    }

    let export: DeckExport = read(h.get(export_paths::EXPORT).await).await;
    assert_eq!(export.format, EXPORT_FORMAT);
    assert!(!export.decisions_truncated);
    let ids: Vec<_> = export.decisions.iter().map(|a| a.id.0.as_str()).collect();
    assert_eq!(ids, ["d"]);
    let d = &export.decisions[0];
    assert!(d.display.is_none());
    assert!(matches!(
        &d.answer,
        Some(AttentionAnswer::Choice(c)) if c.indexes == [1]
    ));

    // 企画で絞る。ない企画は断る。
    let path = format!("{}?project=p", export_paths::EXPORT);
    let only: DeckExport = read(h.get(&path).await).await;
    assert_eq!(only.project, Some(ProjectId("p".into())));
    assert_eq!(only.decisions.len(), 1);
    let path = format!("{}?project=nope", export_paths::EXPORT);
    error(h.get(&path).await, ApiErrorKind::NotFound).await;
}

/// #207 の②：会話の本文は頼んだときだけ入れ、鍵らしい文字列は伏字にし、古い発言もページをまたいで読む。
#[tokio::test]
async fn conversations_are_exported_only_when_asked_and_redacted() {
    let h = harness();
    // 企画 p に紐づけて起動した作業セッション。
    let id = h.start(SessionRole::Work, "w").await.session.id;
    let secret = format!("ghp_{}", "a1".repeat(18));
    // 1ページ（200 件）を超える数の発言。
    let messages: Vec<_> = (1..=250)
        .map(|seq| {
            let text = match seq {
                7 => format!("鍵は {secret} です"),
                _ => format!("発言 {seq}"),
            };
            DeckEvent::MessageAppended(message(&id.0, seq, vec![text_block(&text)]))
        })
        .collect();
    h.emit(messages);

    let plain: DeckExport = read(h.get(export_paths::EXPORT).await).await;
    assert!(plain.conversations.is_empty(), "頼まなければ入れない");

    let path = format!("{}?conversations=true", export_paths::EXPORT);
    let text = String::from_utf8(bytes(h.get(&path).await).await).unwrap();
    assert!(!text.contains(&secret), "鍵を書き出さない");
    let export: DeckExport = serde_json::from_str(&text).unwrap();
    assert!(!export.conversations_truncated);
    let conversation = export
        .conversations
        .iter()
        .find(|c| c.session == id)
        .expect("会話がない");
    assert_eq!(conversation.project, Some(ProjectId("p".into())));
    assert!(!conversation.truncated);
    let seqs: Vec<u32> = conversation.messages.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, (1..=250).collect::<Vec<_>>());
    let ContentBlock::Text(seventh) = &conversation.messages[6].blocks[0] else {
        panic!("{:?}", conversation.messages[6]);
    };
    assert!(seventh.text.contains("伏字"), "{}", seventh.text);

    // 企画で絞ると、企画に紐づかないセッションは入らない（絞らなければ入る）。
    let loose = h.start(SessionRole::Work, "w2").await.session.id;
    h.emit(vec![
        DeckEvent::BindingRemoved(WorkBinding {
            target: BindingTarget::Project(ProjectId("p".into())),
            session: loose.clone(),
        }),
        DeckEvent::MessageAppended(message(&loose.0, 1, vec![text_block("紐づけなし")])),
    ]);
    let all: DeckExport = read(
        h.get(&format!("{}?conversations=true", export_paths::EXPORT))
            .await,
    )
    .await;
    let found = all
        .conversations
        .iter()
        .find(|c| c.session == loose)
        .unwrap();
    assert_eq!(found.project, None);
    let path = format!("{}?project=p&conversations=true", export_paths::EXPORT);
    let only: DeckExport = read(h.get(&path).await).await;
    assert!(only.conversations.iter().all(|c| c.session != loose));
    assert!(only.conversations.iter().any(|c| c.session == id));
}
