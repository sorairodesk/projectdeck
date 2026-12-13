//! エージェントの実行の記録（トレース、#160）。

use crate::common::*;

fn span(session: &SessionId, id: &str, kind: SpanKind, offset_ms: i64) -> TraceSpan {
    let started_ms = T0 * 1000 + offset_ms;
    TraceSpan {
        session: session.clone(),
        span_id: id.into(),
        parent_id: (kind != SpanKind::Turn).then(|| "turn-1".into()),
        turn_id: Some(TurnId("turn-1".into())),
        kind,
        name: kind.as_str().into(),
        status: SpanStatus::Running,
        started_at: at(started_ms / 1000),
        started_ms,
        duration_ms: None,
        tokens: None,
        waited_ms: None,
        error: None,
    }
}

#[tokio::test]
async fn spans_from_the_agent_are_kept_and_listed_per_session_and_longest_first() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let turn = span(&id, "turn-1", SpanKind::Turn, 0);
    let mut llm = span(&id, "llm:msg_A", SpanKind::Llm, 100);
    let tool = span(&id, "toolu_1", SpanKind::Tool, 2_000);
    h.emit_spans(vec![turn.clone(), llm.clone(), tool.clone()]);
    // 終わった LLM の呼び出しは、同じ ID で書き換わる。
    llm.status = SpanStatus::Ok;
    llm.duration_ms = Some(1_900);
    h.emit_spans(vec![llm.clone()]);

    let list: TraceList = read(h.get(&trace_paths::session(&id)).await).await;
    assert_eq!(list.spans, vec![turn.clone(), llm.clone(), tool.clone()]);

    // 10分たっても終わらないツールを、止まっている呼び出しとして探せる。
    h.clock
        .0
        .store(T0 + 600, std::sync::atomic::Ordering::SeqCst);
    let path = format!(
        "{}?kind=tool&status=running&min_ms=300000",
        trace_paths::SPANS
    );
    let found: TraceList = read(h.get(&path).await).await;
    assert_eq!(found.spans, vec![tool.clone()]);
    let all: TraceList = read(h.get(trace_paths::SPANS).await).await;
    assert_eq!(
        all.spans
            .iter()
            .map(|s| s.span_id.as_str())
            .collect::<Vec<_>>(),
        ["turn-1", "toolu_1", "llm:msg_A"],
        "長い順（終わっていないものは今までの長さ）"
    );
    let other_project = format!("{}?project=nowhere", trace_paths::SPANS);
    let none: TraceList = read(h.get(&other_project).await).await;
    assert!(none.spans.is_empty());
    // とても古い since でもあふれず、残している範囲を返す。
    let oldest = format!("{}?since={}", trace_paths::SPANS, i64::MIN + 1);
    let kept: TraceList = read(h.get(&oldest).await).await;
    assert_eq!(kept.spans.len(), 3);
}

#[tokio::test]
async fn trace_queries_reject_unknown_sessions_and_bad_values() {
    let h = harness();
    let missing = h
        .get(&trace_paths::session(&SessionId("nobody".into())))
        .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let bad = h
        .get(&format!("{}?kind=thinking", trace_paths::SPANS))
        .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let future = h
        .get(&format!("{}?since={}", trace_paths::SPANS, T0 + 3_600))
        .await;
    assert_eq!(future.status(), StatusCode::BAD_REQUEST);
}
