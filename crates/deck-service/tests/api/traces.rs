//! エージェントの実行の記録（トレース、#160）と、Claude Code 自身のトレースの受け口（#524）。

use deck_agent::ProcessCliLauncher;
use deck_service::{TraceReceiver, new_trace_secret, trace_router};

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
        detail: None,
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

/// LLM の呼び出しの金額の目安は、セッションの記録だけに、単価の分かるものだけ付く（#98）。
#[tokio::test]
async fn session_traces_carry_cost_estimates_for_known_models_only() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let turn = span(&id, "turn-1", SpanKind::Turn, 0);
    let mut known = span(&id, "llm:known", SpanKind::Llm, 100);
    known.name = "claude-opus-5-5".into();
    known.tokens = Some(SpanTokens {
        input: 10_000,
        output: 1_000,
        cache_read: 100_000,
    });
    let mut unknown = known.clone();
    unknown.span_id = "llm:unknown".into();
    unknown.name = "claude-unknown-9".into();
    h.emit_spans(vec![turn, known, unknown]);

    let list: TraceList = read(h.get(&trace_paths::session(&id)).await).await;
    assert_eq!(list.spans.len(), 3);
    let costs = list.llm_cost_micro_usd.unwrap();
    assert_eq!(
        costs.into_iter().collect::<Vec<_>>(),
        [("llm:known".to_string(), 90_000)]
    );

    let across: TraceList = read(h.get(trace_paths::SPANS).await).await;
    assert_eq!(across.llm_cost_micro_usd, None);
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

/// Claude Code 自身のトレース（#524）の OTLP/JSON の本文。
fn otlp_body() -> serde_json::Value {
    let attr =
        |key: &str, value: serde_json::Value| serde_json::json!({ "key": key, "value": value });
    let nanos = |offset_ms: i64| ((T0 * 1000 + offset_ms) * 1_000_000).to_string();
    serde_json::json!({ "resourceSpans": [{ "scopeSpans": [{ "spans": [
        {
            "name": "claude_code.llm_request", "spanId": "a1",
            "startTimeUnixNano": nanos(0), "endTimeUnixNano": nanos(1_900),
            "attributes": [
                attr("model", serde_json::json!({ "stringValue": "claude-opus-5-5" })),
                attr("gen_ai.response.id", serde_json::json!({ "stringValue": "req_011A" })),
                attr("ttft_ms", serde_json::json!({ "intValue": "820" })),
                attr("attempt", serde_json::json!({ "intValue": 2 })),
            ],
        },
        // 子（権限の待ち、実行）が親より先に届く。
        {
            "name": "claude_code.tool.blocked_on_user", "spanId": "b1", "parentSpanId": "t1",
            "attributes": [attr("duration_ms", serde_json::json!({ "intValue": "4000" }))],
        },
        {
            "name": "claude_code.tool.execution", "spanId": "e1", "parentSpanId": "t1",
            "startTimeUnixNano": nanos(6_000), "endTimeUnixNano": nanos(6_450),
            "attributes": [
                attr("tool_use_id", serde_json::json!({ "stringValue": "toolu_1" })),
                attr("success", serde_json::json!({ "boolValue": false })),
                attr("error_class", serde_json::json!({ "stringValue": "ShellError" })),
            ],
            "status": { "code": 2 },
        },
        {
            "name": "claude_code.tool", "spanId": "t1",
            "attributes": [attr("tool_use_id", serde_json::json!({ "stringValue": "toolu_1" }))],
        },
    ]}]}]})
}

fn otlp_post(header_value: Option<&str>, body: Vec<u8>) -> Request<Body> {
    let mut request = Request::post(deck_agent::otel::TRACES_PATH)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(value) = header_value {
        request = request.header(deck_agent::otel::TRACE_HEADER, value);
    }
    request.body(Body::from(body)).unwrap()
}

#[tokio::test]
async fn claude_code_traces_add_details_to_the_spans_of_their_own_session() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut llm = span(&id, "llm:msg_A", SpanKind::Llm, 100);
    llm.name = "claude-opus-5-5".into();
    llm.status = SpanStatus::Ok;
    llm.duration_ms = Some(1_800);
    let mut tool = span(&id, "toolu_1", SpanKind::Tool, 2_000);
    tool.status = SpanStatus::Error;
    tool.duration_ms = Some(4_500);
    tool.waited_ms = Some(3_000);
    h.emit_spans(vec![llm.clone(), tool.clone()]);

    let secret = b"test-secret".to_vec();
    let app = trace_router(TraceReceiver::new(h.service.clone(), secret.clone()));
    let header_value = format!("{}.{}", id.0, deck_agent::otel::trace_token(&secret, &id));
    let body = otlp_body().to_string().into_bytes();

    // 鍵がない、違う、ブラウザーから、protobuf は断る。
    let refused = [
        (otlp_post(None, body.clone()), StatusCode::UNAUTHORIZED),
        (
            otlp_post(Some(&format!("{}.00", id.0)), body.clone()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            {
                let mut request = otlp_post(Some(&header_value), body.clone());
                request
                    .headers_mut()
                    .insert(header::ORIGIN, "http://example.com".parse().unwrap());
                request
            },
            StatusCode::FORBIDDEN,
        ),
        (
            {
                let mut request = otlp_post(Some(&header_value), body.clone());
                request.headers_mut().insert(
                    header::CONTENT_TYPE,
                    "application/x-protobuf".parse().unwrap(),
                );
                request
            },
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            otlp_post(Some(&header_value), b"not json".to_vec()),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (request, status) in refused {
        assert_eq!(app.clone().oneshot(request).await.unwrap().status(), status);
    }
    let list: TraceList = read(h.get(&trace_paths::session(&id)).await).await;
    assert!(list.spans.iter().all(|span| span.detail.is_none()));

    let ok = app
        .clone()
        .oneshot(otlp_post(Some(&header_value), body))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(bytes(ok).await, b"{}");

    let list: TraceList = read(h.get(&trace_paths::session(&id)).await).await;
    llm.detail = Some(SpanDetail {
        ttft_ms: Some(820),
        attempts: Some(2),
        ..SpanDetail::default()
    });
    tool.detail = Some(SpanDetail {
        run_ms: Some(450),
        error_class: Some("ShellError".into()),
        ..SpanDetail::default()
    });
    // 権限の待ちは、Claude Code の測った長さにする。
    tool.waited_ms = Some(4_000);
    assert_eq!(list.spans, vec![llm, tool]);
}

#[tokio::test]
async fn a_fake_claude_started_by_deck_sends_its_traces_to_the_receiver() {
    use deck_agent::CliLauncher;
    use std::os::unix::fs::PermissionsExt;
    if std::process::Command::new("curl")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("curl がないので飛ばす");
        return;
    }
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut tool = span(&id, "toolu_1", SpanKind::Tool, 2_000);
    tool.status = SpanStatus::Ok;
    tool.duration_ms = Some(4_500);
    h.emit_spans(vec![tool]);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let secret = new_trace_secret().unwrap();
    let export = deck_agent::otel::TraceExport {
        endpoint: format!(
            "http://{}{}",
            listener.local_addr().unwrap(),
            deck_agent::otel::TRACES_PATH
        ),
        secret: secret.clone(),
    };
    let app = trace_router(TraceReceiver::new(h.service.clone(), secret));
    tokio::spawn(async move { axum::serve(listener, app).await });

    // 偽物の claude：渡された送り先と鍵で、トレースを1回送って終わる。
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("otlp.json"), otlp_body().to_string()).unwrap();
    let script = dir.path().join("claude");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         env | grep -E '^(OTEL_|CLAUDE_CODE_)' | sort > env.txt\n\
         curl -sS -o response.txt -w '%{http_code}' -X POST \
           -H 'content-type: application/json' \
           -H \"${OTEL_EXPORTER_OTLP_TRACES_HEADERS%%=*}: ${OTEL_EXPORTER_OTLP_TRACES_HEADERS#*=}\" \
           --data-binary @otlp.json \"$OTEL_EXPORTER_OTLP_TRACES_ENDPOINT\" > status.txt\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = ProcessCliLauncher::default()
        .with_program(script)
        .with_trace_export(export);
    let mut spec = deck_agent::LaunchSpec::work(dir.path());
    spec.session_id = Some(id.clone());
    let child = launcher.launch(&spec).unwrap();

    let mut joined = None;
    for _ in 0..100 {
        let list: TraceList = read(h.get(&trace_paths::session(&id)).await).await;
        if let Some(detail) = list.spans.into_iter().find_map(|span| span.detail) {
            joined = Some(detail);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(child);
    let status = std::fs::read_to_string(dir.path().join("status.txt")).unwrap_or_default();
    assert_eq!(status, "200");
    assert_eq!(
        joined,
        Some(SpanDetail {
            run_ms: Some(450),
            error_class: Some("ShellError".into()),
            ..SpanDetail::default()
        })
    );
    let env = std::fs::read_to_string(dir.path().join("env.txt")).unwrap();
    assert!(
        env.contains("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA=1"),
        "{env}"
    );
    assert!(
        env.contains("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL=http/json"),
        "{env}"
    );
    assert!(!env.contains("OTEL_LOG_"), "{env}");
}

/// 作業中のセッションの中で動かなくなったサブエージェントを、止まりの見張りが判断待ちで知らせ、
/// 終われば失効させる（#98）。
#[tokio::test]
async fn a_stuck_subagent_is_reported_by_the_stall_watch_and_closed_when_it_ends() {
    let h = harness();
    let id = working_session(&h).await;
    let turn = span(&id, "turn-1", SpanKind::Turn, 0);
    let mut task = subagent(&id, "task-1", 0);
    let mut bash = span(&id, "bash-1", SpanKind::Tool, 60_000);
    bash.parent_id = Some("task-1".into());
    bash.name = "Bash".into();
    // 前のターンに閉じ損ねて残ったサブエージェントは見ない。
    let mut leftover = subagent(&id, "task-0", 0);
    leftover.turn_id = Some(TurnId("turn-0".into()));
    let mut old_turn = span(&id, "turn-0", SpanKind::Turn, -60_000);
    old_turn.status = SpanStatus::Error;
    old_turn.duration_ms = Some(60_000);
    h.emit_spans(vec![old_turn, leftover, turn, task.clone(), bash]);
    h.service.watch_stalls().unwrap();
    assert!(subagent_stalls(&h.state().await).is_empty());

    // 中のコマンドが始まってから24分、何も始まらず終わらない。
    h.advance(25 * 60);
    h.service.watch_stalls().unwrap();
    let open = subagent_stalls(&h.state().await);
    assert_eq!(open.len(), 1);
    assert!(
        open[0]
            .ask
            .contains("のサブエージェント（Task）が 24分 何も進めていない"),
        "{}",
        open[0].ask
    );
    assert_eq!(
        open[0].ask.matches("のサブエージェント（Task）").count(),
        1,
        "{}",
        open[0].ask
    );
    assert_eq!(open[0].session.as_ref(), Some(&id));

    // 止まったままでも、次の見張りで開き直したり足したりしない。
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    let again = subagent_stalls(&h.state().await);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].id, open[0].id);

    // サブエージェントが終われば、次の見張りで失効する。
    task.status = SpanStatus::Ok;
    task.duration_ms = Some(31 * 60 * 1000);
    h.emit_spans(vec![task]);
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert!(subagent_stalls(&h.state().await).is_empty());
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let gone = closed.items.iter().find(|a| a.id == open[0].id).unwrap();
    assert_eq!(gone.resolution, Some(AttentionResolution::Superseded));
}

/// 権限の確認を待っていた間は無活動に数えず、利用者が閉じた知らせは同じ止まりで開き直さない（#98）。
#[tokio::test]
async fn a_subagent_waiting_on_permission_is_not_idle_and_a_closed_notice_stays_closed() {
    let h = harness();
    let id = working_session(&h).await;
    h.emit_spans(vec![
        span(&id, "turn-1", SpanKind::Turn, 0),
        subagent(&id, "task-1", 0),
    ]);
    // 25分のあいだ権限の確認を待っていて、いま作業中に戻った。
    h.advance(25 * 60);
    set_state(&h, &id, SessionState::WaitingPermission);
    h.service.watch_stalls().unwrap();
    set_state(&h, &id, SessionState::Working);
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert!(subagent_stalls(&h.state().await).is_empty());

    // 戻ってから20分以上、何も進まなければ知らせる。
    h.advance(20 * 60);
    h.service.watch_stalls().unwrap();
    let open = subagent_stalls(&h.state().await);
    assert_eq!(open.len(), 1);
    assert!(
        open[0].ask.contains("25分 何も進めていない"),
        "{}",
        open[0].ask
    );

    // 利用者が閉じたら、同じ止まりではもう開かない。
    let dismiss = AnswerRequest {
        answer: AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
        idempotency_key: key("d"),
        approval: None,
    };
    read::<AttentionItem>(
        h.post(&format!("/v2/attention/{}/answer", open[0].id.0), &dismiss)
            .await,
    )
    .await;
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert!(subagent_stalls(&h.state().await).is_empty());
}

/// 企画 `p` に紐づいた、作業中の作業セッション。
async fn working_session(h: &Harness) -> SessionId {
    let id = h.start(SessionRole::Work, "w").await.session.id;
    set_state(h, &id, SessionState::Working);
    h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
        target: BindingTarget::Project(ProjectId("p".into())),
        session: id.clone(),
    })]);
    id
}

fn set_state(h: &Harness, id: &SessionId, state: SessionState) {
    let mut updated = session(&id.0, state);
    updated.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    updated.role = Some(SessionRole::Work);
    h.emit(vec![DeckEvent::SessionUpdated(updated)]);
}

fn subagent(session: &SessionId, id: &str, offset_ms: i64) -> TraceSpan {
    let mut task = span(session, id, SpanKind::Tool, offset_ms);
    task.name = "Task".into();
    task
}

fn subagent_stalls(state: &StateSnapshot) -> Vec<AttentionItem> {
    state
        .attention
        .iter()
        .filter(|a| a.id.0.starts_with("stall:subagent:p:"))
        .cloned()
        .collect()
}
