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
