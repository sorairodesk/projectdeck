use crate::common::*;

#[tokio::test]
async fn idle_owned_sessions_stay_fresh_while_the_process_lives() {
    let h = harness();
    let started = h.start(SessionRole::Chat, "k1").await.session;
    let before = h.state().await;
    h.clock.0.store(T0 + 600, Ordering::SeqCst);
    h.service.observe_owned().unwrap();
    let after = h.state().await;
    assert_eq!(after.sessions[0].freshness, Freshness::Fresh);
    assert_eq!(
        after.sessions[0].observed.as_ref().unwrap().at,
        at(T0 + 600)
    );
    // 観測の時刻だけの更新では `rev` を上げない。
    assert_eq!(after.rev, before.rev);
    h.post(
        &format!("/v2/sessions/{}/close", started.id),
        &serde_json::json!({}),
    )
    .await;
    h.clock.0.store(T0 + 1200, Ordering::SeqCst);
    h.service.observe_owned().unwrap();
    assert_eq!(h.state().await.sessions[0].freshness, Freshness::Stale);
}

/// 一覧の区分と表示する状態はサービスが決める。状態や鮮度が変わると `rev` が上がり、SSE で画面が取り直す。
#[tokio::test]
async fn agent_list_follows_the_observed_state_and_freshness() {
    let h = harness();
    let sections = |list: AgentList| {
        list.sections
            .into_iter()
            .map(|s| (s.kind, s.rows.into_iter().map(|r| r.state).collect()))
            .collect::<Vec<(AgentSectionKind, Vec<SessionState>)>>()
    };
    h.observe_external(vec![session("ext", SessionState::Working)]);
    h.start(SessionRole::Chat, "k1").await;
    let before = h.state().await;
    let list: AgentList = read(h.get("/v2/agents").await).await;
    assert_eq!(list.sections[0].rows[0].role, Some(SessionRole::Chat));
    assert_eq!(
        sections(list),
        vec![
            (AgentSectionKind::Active, vec![SessionState::Idle]),
            (AgentSectionKind::Outside, vec![SessionState::Working]),
        ]
    );

    // 観測から5分たつと、どちらも未確認になる。待機中のセッションは「終了」ではなく「そのほか」に移る。
    h.clock.0.store(T0 + 300, Ordering::SeqCst);
    let list = read(h.get("/v2/agents").await).await;
    assert_eq!(
        sections(list),
        vec![
            (AgentSectionKind::Others, vec![SessionState::Unknown]),
            (AgentSectionKind::Outside, vec![SessionState::Unknown]),
        ]
    );
    assert!(h.state().await.rev > before.rev);
}

#[tokio::test]
async fn start_session_validates_and_replays_by_key() {
    let h = harness();
    let first = h.start(SessionRole::Chat, "k1").await;
    assert_eq!(first.session.role, Some(SessionRole::Chat));
    let again = h.start(SessionRole::Chat, "k1").await;
    assert_eq!(again.session.id, first.session.id);
    let calls = h.runtime.calls();
    assert_eq!(calls.len(), 1, "再送で2回起動しない");
    let RuntimeCall::Start(spec) = &calls[0] else {
        panic!("起動していない");
    };
    assert_eq!(spec.allowed_tools, ["Read", "Glob", "Grep"]);
    assert_eq!(spec.model.as_deref(), Some("sonnet"), "省くと会話用の既定");
    assert_eq!(
        spec.permission_mode, None,
        "作業用の権限のモードは会話用に効かない"
    );
    assert_eq!(h.state().await.bindings.len(), 1);

    // 同じ鍵を別の要求に使う。
    let other = start_request(SessionRole::Work, "k1");
    error(h.post("/v2/sessions", &other).await, ApiErrorKind::Conflict).await;
    let coordinator = start_request(SessionRole::Coordinator, "k2");
    error(
        h.post("/v2/sessions", &coordinator).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let empty_key = start_request(SessionRole::Chat, "");
    error(
        h.post("/v2/sessions", &empty_key).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let mut no_workspace = start_request(SessionRole::Work, "k3");
    no_workspace.target = BindingTarget::Work(work_ref(1));
    error(
        h.post("/v2/sessions", &no_workspace).await,
        ApiErrorKind::Conflict,
    )
    .await;
    let mut unknown = start_request(SessionRole::Work, "k4");
    unknown.target = BindingTarget::Work(work_ref(999));
    error(
        h.post("/v2/sessions", &unknown).await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert_eq!(h.runtime.calls().len(), 1);

    let timeline: TimelinePage = read(h.get("/v2/timeline?limit=10").await).await;
    assert_eq!(timeline.entries[0].kind, TimelineKind::SessionStarted);
}

#[tokio::test]
async fn a_failure_after_launch_stops_the_process() {
    let h = harness();
    h.runtime.0.lock().unwrap().silent_start = true;
    let request = start_request(SessionRole::Chat, "k");
    error(
        h.post("/v2/sessions", &request).await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert!(matches!(
        h.runtime.calls().last(),
        Some(RuntimeCall::Close(_))
    ));
}

#[tokio::test]
async fn send_only_to_owned_sessions_and_never_twice() {
    let h = harness();
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let owned = h.start(SessionRole::Work, "k").await.session.id;
    let path = format!("/v2/sessions/{owned}/messages");
    let request = SendRequest {
        text: "やって".into(),
        attachments: Vec::new(),
        interrupt: false,
        idempotency_key: key("s1"),
    };
    let first: SendOutcome = read(h.post(&path, &request).await).await;
    let second: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(!first.duplicate && second.duplicate);
    assert_eq!(first.turn_id, second.turn_id);
    let sends = h
        .runtime
        .calls()
        .iter()
        .filter(|c| matches!(c, RuntimeCall::Send { .. }))
        .count();
    assert_eq!(sends, 1);

    let to = |k: &str, text: &str| SendRequest {
        text: text.into(),
        attachments: Vec::new(),
        interrupt: false,
        idempotency_key: key(k),
    };
    error(
        h.post("/v2/sessions/ext/messages", &to("s2", "x")).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    error(
        h.post("/v2/sessions/none/messages", &to("s3", "x")).await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(h.post(&path, &to("s4", "  ")).await, ApiErrorKind::Invalid).await;

    let empty = Request::post("/v2/sessions/ext/close")
        .body(Body::empty())
        .unwrap();
    error(h.raw(empty).await, ApiErrorKind::Forbidden).await;
}

#[tokio::test]
async fn interrupt_close_and_fork() {
    let h = harness();
    let usage = UsageTotal {
        input_tokens: 10,
        output_tokens: 20,
        cache_read_tokens: 30,
        cost_usd: 0.5,
    };
    let mut external = session("ext", SessionState::Idle);
    external.usage = Some(usage.clone());
    h.observe_external(vec![external]);
    let owned = h.start(SessionRole::Work, "k").await.session.id;
    let post = |path: String| Request::post(path).body(Body::empty()).unwrap();

    let response = h.raw(post(format!("/v2/sessions/{owned}/interrupt"))).await;
    read::<SessionResponse>(response).await;
    for _ in 0..2 {
        let response = h.raw(post(format!("/v2/sessions/{owned}/close"))).await;
        let closed: SessionResponse = read(response).await;
        assert_eq!(closed.session.state, SessionState::Done);
    }

    let fork = ForkSessionRequest {
        prompt: Some("続き".into()),
        idempotency_key: key("f"),
    };
    let forked: SessionResponse = read(h.post("/v2/sessions/ext/fork", &fork).await).await;
    assert_ne!(forked.session.id.0, "ext");
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    assert_eq!(
        spec.start,
        deck_agent::StartFrom::Fork(SessionId("ext".into()))
    );
    assert_eq!(spec.role, SessionRole::Chat, "役割が分からなければ会話用");
    assert_eq!(spec.prior_usage, Some(usage));
    assert_eq!(spec.first_seq, 1);
}

#[tokio::test]
async fn messages_are_shortened_in_summary_and_blocks_return_the_whole_text() {
    let h = harness();
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let tool = |id: &str, chars: usize| {
        ContentBlock::ToolResult(ToolResultBlock {
            block_id: BlockId(id.into()),
            tool_use_id: id.into(),
            is_error: false,
            preview: "あ".repeat(chars),
            truncation: None,
        })
    };
    let attachment = ContentBlock::Attachment(AttachmentBlock {
        block_id: BlockId("image".into()),
        media_type: "image/png".into(),
        total_bytes: 10,
    });
    h.emit(vec![DeckEvent::MessageAppended(message(
        "ext",
        1,
        vec![tool("short", 500), tool("long", 501), attachment],
    ))]);

    let page: MessagePage = read(h.get("/v2/sessions/ext/messages?limit=10").await).await;
    let ContentBlock::ToolResult(short) = &page.messages[0].blocks[0] else {
        panic!()
    };
    let ContentBlock::ToolResult(long) = &page.messages[0].blocks[1] else {
        panic!()
    };
    assert_eq!(short.truncation, None);
    assert_eq!(long.preview.chars().count(), 500);
    // 添付は省いたことだけを送る。
    assert_eq!(
        page.messages[0].blocks[2],
        ContentBlock::Omitted(OmittedBlock {
            reason: OmitReason::Detail,
            block_id: Some(BlockId("image".into())),
        })
    );
    assert_eq!(
        long.truncation,
        Some(Truncation {
            shown_chars: 500,
            total_bytes: 1503
        })
    );

    let full: MessagePage = read(
        h.get("/v2/sessions/ext/messages?limit=10&detail=full")
            .await,
    )
    .await;
    let ContentBlock::ToolResult(long) = &full.messages[0].blocks[1] else {
        panic!()
    };
    assert_eq!(long.preview.chars().count(), 501);
    assert!(matches!(
        &full.messages[0].blocks[2],
        ContentBlock::Attachment(a) if a.media_type == "image/png" && a.total_bytes == 10
    ));

    let body: BlockBody = read(h.get("/v2/sessions/ext/blocks/long").await).await;
    assert_eq!(body.text.chars().count(), 501);
    error(
        h.get("/v2/sessions/ext/blocks/image").await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.get("/v2/sessions/ext/messages?limit=0").await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.get("/v2/sessions/ext/messages").await,
        ApiErrorKind::Invalid,
    )
    .await;
}

#[tokio::test]
async fn bindings_are_added_and_removed() {
    let h = harness();
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let binding = WorkBinding {
        target: BindingTarget::Work(work_ref(1)),
        session: SessionId("ext".into()),
    };
    let request = |k: &str| BindingRequest {
        binding: binding.clone(),
        idempotency_key: key(k),
    };
    read::<WorkBinding>(h.post("/v2/bindings", &request("1")).await).await;
    let rev = h.state().await.rev;
    read::<WorkBinding>(h.post("/v2/bindings", &request("2")).await).await;
    assert_eq!(
        h.state().await.rev,
        rev,
        "もうある紐づけでは版番号を進めない"
    );
    read::<WorkBinding>(h.post("/v2/bindings/remove", &request("3")).await).await;
    assert!(h.state().await.bindings.is_empty());
    error(
        h.post("/v2/bindings/remove", &request("4")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn restart_forgets_processes_of_the_previous_run() {
    let mut store = MemoryStore::default();
    let mut owned = session("old", SessionState::Working);
    owned.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::SessionUpdated(owned),
                DeckEvent::AttentionOpened(permission("1", "old")),
            ],
        )
        .unwrap();
    let h = harness_with(store);
    let state = h.state().await;
    assert_eq!(state.sessions[0].state, SessionState::Unknown);
    assert_eq!(state.sessions[0].freshness, Freshness::Unobserved);
    // 答えられなくなった権限の確認の代わりに、再開の判断待ちだけが残る（#331）。
    let ids: Vec<&str> = state.attention.iter().map(|a| a.id.0.as_str()).collect();
    assert_eq!(ids, ["restart-perm:a-1"]);
    let close = Request::post("/v2/sessions/old/close")
        .body(Body::empty())
        .unwrap();
    read::<SessionResponse>(h.raw(close).await).await;
    // セッションを閉じたら、再開の判断待ちも閉じる。
    assert!(h.state().await.attention.is_empty());
}

/// 落ちたあとの起動では、止めるときの記録がないので、作業セッションは何もせず、そう残す（#491）。
/// 作業でないセッションには扱いを残さない。
#[tokio::test]
async fn a_crash_leaves_working_sessions_and_says_so() {
    let mut store = MemoryStore::default();
    let mut work = session("work", SessionState::Working);
    work.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    work.role = Some(SessionRole::Work);
    let mut chat = session("chat", SessionState::Working);
    chat.ownership = Ownership::Owned(OwnedProcess { pid: 2 });
    chat.role = Some(SessionRole::Chat);
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::SessionUpdated(work),
                DeckEvent::SessionUpdated(chat),
            ],
        )
        .unwrap();
    let h = harness_with(store);
    let state = h.state().await;
    let handling = |id: &str| {
        state
            .sessions
            .iter()
            .find(|s| s.id.0 == id)
            .unwrap()
            .restart_handling
            .clone()
    };
    let left = handling("work").expect("作業セッションの扱いを残す");
    assert_eq!(left.action, RestartAction::Left);
    assert_eq!(left.at, at(T0));
    assert!(left.reason.contains("見張り"), "{}", left.reason);
    assert_eq!(handling("chat"), None);
}

/// 再起動で答えられなくなった権限の確認は、失効で閉じ、代わりに再開の判断待ちを出す（#331）。再開を選ぶと
/// 同じ会話を起こし直して知らせる。別の道で起き直したら、再開の判断待ちは失効で閉じる。
#[tokio::test]
async fn a_permission_lost_by_a_restart_is_offered_again_as_a_resume() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = MemoryStore::default();
    let mut events = Vec::new();
    for id in ["asked", "other"] {
        let mut owned = session(id, SessionState::WaitingPermission);
        owned.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
        owned.role = Some(SessionRole::Work);
        owned.cwd = Some(dir.path().display().to_string());
        events.push(DeckEvent::SessionUpdated(owned));
    }
    events.push(DeckEvent::AttentionOpened(permission("p1", "asked")));
    events.push(DeckEvent::AttentionOpened(permission("p2", "other")));
    store.commit(at(T0), events).unwrap();
    let h = harness_with(store);

    let state = h.state().await;
    let ids: Vec<&str> = state.attention.iter().map(|a| a.id.0.as_str()).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    let ask = state
        .attention
        .iter()
        .find(|a| a.id.0 == "restart-perm:a-p1")
        .expect("再開の判断待ちを出す");
    assert_eq!(ask.replaces, Some(AttentionId("a-p1".into())));
    assert_eq!(ask.session, Some(SessionId("asked".into())));
    assert_eq!(ask.on_timeout, TimeoutDefault::Hold);
    // 落ちたあとの扱いとして、利用者の判断待ちにしたことを残す（#491）。
    let handling = state
        .sessions
        .iter()
        .find(|s| s.id.0 == "asked")
        .and_then(|s| s.restart_handling.clone())
        .expect("扱いを残す");
    assert_eq!(handling.action, RestartAction::AskedUser);
    assert!(handling.reason.contains("落ちた"), "{}", handling.reason);
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let old = closed.items.iter().find(|a| a.id.0 == "a-p1").unwrap();
    assert_eq!(old.status, AttentionStatus::Dismissed);
    assert_eq!(old.resolution, Some(AttentionResolution::Superseded));

    // 再開を選ぶと、同じ会話を起こし直して、止まったことを知らせる。
    let choice = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let answered: AttentionItem = read(answer(&h, &ask.id, choice, "k1").await).await;
    assert_eq!(answered.status, AttentionStatus::Answered);
    let asked = SessionId("asked".into());
    assert!(h.runtime.calls().iter().any(|c| matches!(
        c,
        RuntimeCall::Start(spec) if spec.start == StartFrom::Resume(asked.clone())
    )));
    let sent = h.sent_to(&asked);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("権限の確認"), "{}", sent[0]);

    // もう1つのセッションは、利用者が送って起き直したので、再開の判断待ちは失効で閉じる。
    let path = "/v2/sessions/other/messages";
    let _: SendOutcome = read(h.post(path, &say("続きをお願い", "r1")).await).await;
    let state = h.state().await;
    assert!(state.attention.is_empty(), "{:?}", state.attention);
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let gone = closed
        .items
        .iter()
        .find(|a| a.id.0 == "restart-perm:a-p2")
        .unwrap();
    assert_eq!(gone.resolution, Some(AttentionResolution::Superseded));
}

/// ふつうに止めても（本番の版の入れ替えも同じ）、開いていた権限の確認は「再起動で答えられなくなった」として
/// 閉じ、再開の判断待ちを出す（#331）。プロセスを閉じると CLI が確認を理由なしで取り下げるので、その前に
/// 済ませる。
#[tokio::test]
async fn a_shutdown_offers_an_open_permission_again_as_a_resume() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut waiting = session(&id.0, SessionState::WaitingPermission);
    waiting.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    waiting.role = Some(SessionRole::Work);
    waiting.cwd = Some(dir.path().display().to_string());
    // dot の書き込みの承認待ちは CLI のプロセスを待たないので、止めても開いたまま残す。
    let mut dot_write = attention("dot-write:1-2", AttentionKind::Permission);
    dot_write.session = Some(id.clone());
    h.emit(vec![
        DeckEvent::SessionUpdated(waiting),
        DeckEvent::AttentionOpened(permission("p1", &id.0)),
        DeckEvent::AttentionOpened(dot_write.clone()),
    ]);
    // 本物の CLI は、閉じると開いていた確認を理由なしで取り下げる。
    h.runtime.0.lock().unwrap().on_close.insert(
        id.clone(),
        vec![DeckEvent::AttentionResolved(AttentionResolved {
            id: AttentionId("a-p1".into()),
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: at(T0),
            resolution: None,
        })],
    );

    h.service.shutdown();

    let state = h.state().await;
    let mut ids: Vec<&str> = state.attention.iter().map(|a| a.id.0.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["dot-write:1-2", "restart-perm:a-p1"]);
    let ask = state
        .attention
        .iter()
        .find(|a| a.id.0 == "restart-perm:a-p1")
        .unwrap()
        .clone();
    assert_eq!(ask.session, Some(id.clone()));
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let old = closed
        .items
        .iter()
        .find(|a| a.id.0 == "a-p1")
        .unwrap()
        .clone();
    assert_eq!(old.resolution, Some(AttentionResolution::Superseded));
    let kept = state.sessions.iter().find(|s| s.id == id).unwrap().clone();
    assert_eq!(kept.state, SessionState::Unknown);

    // 次の起動では、閉じた確認も再開の判断待ちも出し直さない（判断待ちは1つのまま残る）。
    let mut store = MemoryStore::default();
    let mut first = permission("p1", &id.0);
    first.created_at = at(T0);
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::SessionUpdated(kept),
                DeckEvent::AttentionOpened(first),
                DeckEvent::AttentionResolved(AttentionResolved {
                    id: old.id.clone(),
                    status: AttentionStatus::Dismissed,
                    answer: None,
                    resolved_at: at(T0),
                    resolution: Some(AttentionResolution::Superseded),
                }),
                DeckEvent::AttentionOpened(ask),
                DeckEvent::AttentionOpened(dot_write),
            ],
        )
        .unwrap();
    let next = harness_with(store);
    let state = next.state().await;
    let mut ids: Vec<&str> = state.attention.iter().map(|a| a.id.0.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["dot-write:1-2", "restart-perm:a-p1"]);
    assert_eq!(state.sessions[0].state, SessionState::Unknown);
}

/// 再開を選んでも起こし直せなかったら、理由を添えて同じ判断待ちを出し直す（選び直せるように）。
#[tokio::test]
async fn a_resume_that_fails_is_offered_again_with_the_reason() {
    let mut store = MemoryStore::default();
    let mut owned = session("gone", SessionState::WaitingPermission);
    owned.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
    owned.role = Some(SessionRole::Work);
    owned.cwd = Some("/nonexistent/deck-test-gone".into());
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::SessionUpdated(owned),
                DeckEvent::AttentionOpened(permission("p1", "gone")),
            ],
        )
        .unwrap();
    let h = harness_with(store);
    let ask = h.state().await.attention.remove(0);
    let choice = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    error(
        answer(&h, &ask.id, choice, "k1").await,
        ApiErrorKind::Conflict,
    )
    .await;
    let state = h.state().await;
    assert_eq!(state.attention.len(), 1, "{:?}", state.attention);
    let again = &state.attention[0];
    assert!(
        again.id.0.starts_with("restart-perm:a-p1~"),
        "{}",
        again.id.0
    );
    assert_eq!(again.replaces, Some(ask.id.clone()));
    assert!(again.ask.contains("再開できませんでした"), "{}", again.ask);
    assert_eq!(again.ask.matches("止まった確認").count(), 1);
}

/// 本番の入れ替え（サービスを止める）で閉じたセッションは、終わりではなく前の実行のもの（未確認）として
/// 残る。一覧に出て `resumable` が付き、送れば同じ会話を起こし直す。
#[tokio::test]
async fn sessions_closed_by_a_shutdown_stay_resumable() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    // 返事を待って止まっている（idle）作業セッション。
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(dir.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);

    h.service.shutdown();

    let state = h.state().await;
    let kept = state.sessions.iter().find(|s| s.id == id).unwrap();
    assert_eq!(kept.state, SessionState::Unknown);
    assert_eq!(kept.freshness, Freshness::Unobserved);
    let app = mcp_router(h.service.clone());
    let (is_error, text) = tool(&app, "global", "deck_state", serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    let listed: serde_json::Value = serde_json::from_str(&text).unwrap();
    let entry = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.0.as_str())
        .expect("一覧に残る");
    assert_eq!(entry["resumable"], true);

    let path = format!("/v2/sessions/{id}/messages");
    let sent: SendOutcome = read(h.post(&path, &say("続きをお願い", "r1")).await).await;
    assert!(!sent.queued);
    let Some(RuntimeCall::Start(spec)) = h
        .runtime
        .calls()
        .into_iter()
        .rev()
        .find(|c| matches!(c, RuntimeCall::Start(_)))
    else {
        panic!("起こし直していない");
    };
    assert_eq!(spec.start, StartFrom::Resume(id.clone()));
    assert_eq!(h.sent_to(&id), ["続きをお願い"]);
}

/// 前の実行の `claude` に見立てた子プロセス。コマンドラインに会話の ID がある。
#[cfg(target_os = "linux")]
fn left_process(id: &SessionId) -> std::process::Child {
    // `sh` が `sleep` に置き換わらないよう、後ろにもう1つ命令を置く。
    let child = std::process::Command::new("sh")
        .args(["-c", "sleep 30; true", &id.0])
        .spawn()
        .unwrap();
    // spawn から exec までの間は、子のコマンドラインがまだテスト自身のもの。会話の ID が見えるまで待つ
    // （待たないと、重いときに前の実行のプロセスを見落とす）。
    let cmdline = format!("/proc/{}/cmdline", child.id());
    for _ in 0..200 {
        if std::fs::read(&cmdline)
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(&id.0))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child
}

/// 前の実行のプロセスが、同じ会話の ID を持ったまま残っているあいだは、起こし直さずに断る（二重に動かさない）。
/// 終わったら（プロセスがなくなったら）送れる。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_leftover_process_blocks_resuming_the_same_conversation() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut left_over = left_process(&id);
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess {
        pid: left_over.id(),
    });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(dir.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);
    h.service.shutdown();
    // 本物の実行では、閉じたあとの記録も前の pid を持ったまま（テストの偽物は閉じると pid を 1 にする）。
    let mut kept = session(&id.0, SessionState::Unknown);
    kept.ownership = Ownership::Owned(OwnedProcess {
        pid: left_over.id(),
    });
    kept.role = Some(SessionRole::Work);
    kept.cwd = Some(dir.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(kept)]);

    let path = format!("/v2/sessions/{id}/messages");
    let calls = h.runtime.calls().len();
    error(
        h.post(&path, &say("続きをお願い", "r1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(h.runtime.calls().len(), calls, "起こし直していない");

    left_over.kill().unwrap();
    left_over.wait().unwrap();
    let sent: SendOutcome = read(h.post(&path, &say("続きをお願い", "r2")).await).await;
    assert!(!sent.queued);
    assert_eq!(h.sent_to(&id), ["続きをお願い"]);
}

/// まだ起動していない順番待ち（`Queued`）のセッションは、再開する会話がないので、終わった記録のままにする。
#[tokio::test]
async fn queued_sessions_are_not_kept_resumable_by_a_shutdown() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Queued, SessionRole::Work);
    h.service.shutdown();
    let state = h.state().await;
    let session = state.sessions.iter().find(|s| s.id == id).unwrap();
    assert_eq!(session.state, SessionState::Done);
}

/// 終わったセッションに MCP の `send_to_session` で送ると、「持たない」と断らず、次にすることを示す。
#[tokio::test]
async fn sending_to_an_ended_session_points_to_start_track_session() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "auto").await;
    let app = mcp_router(h.service.clone());

    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut done = session(&id.0, SessionState::Done);
    done.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    done.role = Some(SessionRole::Work);
    h.runtime.0.lock().unwrap().fake.close(&id).unwrap();
    h.emit(vec![DeckEvent::SessionUpdated(done)]);

    let send = serde_json::json!({ "session": id.0, "text": "続けて" });
    let (is_error, text) = tool(&app, "project-p", "send_to_session", send).await;
    assert!(is_error, "{text}");
    assert!(text.contains("start_track_session"), "{text}");
}

/// 観測しているだけのセッションの会話は記録から読み、保存には取り込まない。
#[tokio::test]
async fn external_sessions_serve_messages_from_the_transcript() {
    const ID: &str = "11111111-1111-4111-8111-111111111111";
    let h = harness();
    let mut observed = session(ID, SessionState::Working);
    observed.ownership = Ownership::External(ExternalSession {
        source: ExternalSource::AgentsCli,
    });
    h.observe_external(vec![observed]);
    let path = format!("/v2/sessions/{ID}/messages?limit=10");

    // 記録がまだない。
    let page: MessagePage = read(h.get(&path).await).await;
    assert!(page.messages.is_empty() && !page.has_more);

    let long = "x".repeat(2_000);
    let lines = [
        serde_json::json!({"type":"user","timestamp":"2026-12-01T09:00:00Z",
            "message":{"content":"見本の指示"}}),
        serde_json::json!({"type":"assistant","timestamp":"2026-12-01T09:00:01Z","message":{"content":[
            {"type":"thinking","thinking":"見本の考え"},
            {"type":"tool_use","id":"t1","name":"Bash","input":{"command":long}}]}}),
    ];
    let dir = h.home.path().join(".claude/projects/-w");
    std::fs::create_dir_all(&dir).unwrap();
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(dir.join(format!("{ID}.jsonl")), body).unwrap();

    let response = h.get(&path).await;
    let etag = response.headers()[header::ETAG].clone();
    let page: MessagePage = read(response).await;
    assert_eq!(page.messages.len(), 2);
    let ContentBlock::ToolUse(tool) = &page.messages[1].blocks[0] else {
        panic!("{:?}", page.messages[1].blocks);
    };
    // 既定の詳細度は要約。省いた本文はあとから取る。
    assert_eq!(tool.input_preview.len(), 500);
    assert!(tool.truncation.is_some());
    let block: BlockBody = read(
        h.get(&format!("/v2/sessions/{ID}/blocks/{}", tool.block_id))
            .await,
    )
    .await;
    assert!(block.text.contains(&long));
    error(
        h.get(&format!("/v2/sessions/{ID}/blocks/999999-0")).await,
        ApiErrorKind::NotFound,
    )
    .await;

    let request = Request::get(&path)
        .header(header::IF_NONE_MATCH, etag.clone())
        .body(Body::empty())
        .unwrap();
    let unchanged = h.raw(request).await;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(unchanged.headers()[header::ETAG], etag);
    assert!(bytes(unchanged).await.is_empty());

    // 詳細度が違えば本文が違うので、同じ ETag にはならない。
    let full = h.get(&format!("{path}&detail=full")).await;
    assert_ne!(full.headers()[header::ETAG], etag);

    // 観測しているだけのセッションには送れない。
    let send = SendRequest {
        text: "送る".into(),
        attachments: Vec::new(),
        interrupt: false,
        idempotency_key: key("k-ext"),
    };
    error(
        h.post(&format!("/v2/sessions/{ID}/messages"), &send).await,
        ApiErrorKind::Forbidden,
    )
    .await;
}

/// 会話に出した添付の画像は、会話の記録から本体を読んで、その種類のまま返す（#80）。
#[tokio::test]
async fn attachment_blocks_serve_the_image_from_the_transcript() {
    const ID: &str = "11111111-1111-4111-8111-111111111111";
    let h = harness();
    h.service
        .enable_api_token(deck_service::ApiToken::new(&"0123456789abcdef".repeat(4)).unwrap())
        .unwrap();
    let cookie = format!("{TOKEN_COOKIE}={}", "0123456789abcdef".repeat(4));
    let get = |path: String| {
        let cookie = cookie.clone();
        let h = &h;
        async move {
            h.raw(
                Request::get(path)
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
        }
    };
    let observed = session(ID, SessionState::Idle);
    h.observe_external(vec![observed]);
    // PNG の先頭と、SVG（画像として返さない）。
    let png = b"\x89PNG\r\n\x1a\nfake".to_vec();
    let encode = |bytes: &[u8]| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    };
    let image = |media_type: &str, bytes: &[u8]| {
        serde_json::json!({"type":"image","source":{"type":"base64","media_type":media_type,
            "data":encode(bytes)}})
    };
    let first = serde_json::json!({"type":"user","timestamp":"2026-12-01T09:00:00Z",
        "message":{"content":[{"type":"text","text":"見て"}, image("image/png", &png)]}})
    .to_string();
    let second = serde_json::json!({"type":"user","timestamp":"2026-12-01T09:00:01Z",
        "message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":[
            {"type":"text","text":"撮った"}, image("image/svg+xml", b"<svg/>")]}]}})
    .to_string();
    let dir = h.home.path().join(".claude/projects/-w");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{ID}.jsonl")),
        format!("{first}\n{second}\n"),
    )
    .unwrap();
    let block = |id: &str| format!("/v2/sessions/{ID}/blocks/{id}");

    // トークンがなければ断る（`<img>` は Cookie で読む）。
    let refused = h.get(&block("0-1")).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    let page: MessagePage =
        read(get(format!("/v2/sessions/{ID}/messages?limit=10&detail=full")).await).await;
    let ids: Vec<String> = page
        .messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::Attachment(a) => Some(a.block_id.0.clone()),
            _ => None,
        })
        .collect();
    let inner = format!("{}-0-1", first.len() + 1);
    assert_eq!(ids, ["0-1".to_string(), inner.clone()]);

    let ok = get(block("0-1")).await;
    assert_eq!(ok.status(), StatusCode::OK);
    let headers = ok.headers().clone();
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    // 観測しているだけのセッションの ID は記録の中の位置で、書き直されると別の添付を指しうるので、
    // immutable にせず、中身の ETag で確かめ直させる。
    assert_eq!(headers[header::CACHE_CONTROL], "private, max-age=300");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(headers.get(header::CONTENT_DISPOSITION).is_none());
    let etag = headers[header::ETAG].to_str().unwrap().to_string();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
    assert_eq!(bytes(ok).await, png);
    // 中身が同じなら、本体を送らずに 304。
    let again = h
        .raw(
            Request::get(block("0-1"))
                .header(header::COOKIE, cookie.clone())
                .header(header::IF_NONE_MATCH, etag.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(again.headers()[header::ETAG], etag.as_str());
    assert!(bytes(again).await.is_empty());

    // 画像として出せない種類は、開かずに保存させる。
    let svg = get(block(&inner)).await;
    assert_eq!(svg.status(), StatusCode::OK);
    assert_eq!(
        svg.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(svg.headers()[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(bytes(svg).await, b"<svg/>");

    // 添付でない区切りは、これまでどおり本文を JSON で返す。
    let text: BlockBody = read(get(block(&format!("{}-0", first.len() + 1))).await).await;
    assert_eq!(text.text, "撮った\n（画像）");

    // 知らない ID、場所を指すような ID、知らないセッションは 404。
    for path in [
        block("0-2"),
        block("0-9"),
        block("999999-1"),
        block("toolu_1:1"),
        block("..%2F..%2F.credentials.json"),
        block("%2Fetc%2Fpasswd"),
        block("0-1-..%2F..%2Fx"),
        format!("/v2/sessions/..%2F{ID}/blocks/0-1"),
        "/v2/sessions/22222222-2222-4222-8222-222222222222/blocks/0-1".to_string(),
    ] {
        let response = get(path.clone()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

/// Deck が持つセッションの添付は、保存の発言で添付と分かったものだけ、記録の末尾から本体を探す。
/// 添付でない区切りは、これまでどおり本文を返す（#80）。
#[tokio::test]
async fn owned_attachment_blocks_are_read_from_the_transcript() {
    // 記録の名前にできるよう、ID は UUID の形にする。
    let h = harness();
    let mut started = session("33333333-3333-4333-8333-333333333333", SessionState::Idle);
    started.ownership = Ownership::Owned(OwnedProcess { pid: 20_001 });
    let owned = started.id.clone();
    h.emit(vec![DeckEvent::SessionUpdated(started)]);
    h.emit(vec![DeckEvent::MessageAppended(message(
        &owned.0,
        1,
        vec![
            ContentBlock::ToolResult(ToolResultBlock {
                block_id: BlockId("toolu_1:result".into()),
                tool_use_id: "toolu_1".into(),
                is_error: false,
                preview: "撮った".into(),
                truncation: None,
            }),
            ContentBlock::Attachment(AttachmentBlock {
                block_id: BlockId("toolu_1:1".into()),
                media_type: "image/png".into(),
                total_bytes: 3,
            }),
        ],
    ))]);
    let line = serde_json::json!({"type":"user","timestamp":"2026-12-01T09:00:00Z",
        "message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":[
            {"type":"text","text":"撮った"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"QUJD"}}]}]}})
    .to_string();
    let dir = h.home.path().join(".claude/projects/-w");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{owned}.jsonl")), format!("{line}\n")).unwrap();

    let ok = h
        .get(&format!("/v2/sessions/{owned}/blocks/toolu_1:1"))
        .await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(bytes(ok).await, b"ABC");
    let body: BlockBody = read(
        h.get(&format!("/v2/sessions/{owned}/blocks/toolu_1:result"))
            .await,
    )
    .await;
    assert_eq!(body.text, "撮った");
    // 保存の発言にない ID は、記録を探さずに 404。
    error(
        h.get(&format!("/v2/sessions/{owned}/blocks/toolu_1:0"))
            .await,
        ApiErrorKind::NotFound,
    )
    .await;
}

/// Deck が持つセッションの添付は、記録が見つからなければ 404（本体は保存していない）。
#[tokio::test]
async fn owned_attachment_blocks_without_a_transcript_are_not_found() {
    let h = harness();
    let owned = h.start(SessionRole::Work, "k").await.session.id;
    h.emit(vec![DeckEvent::MessageAppended(message(
        &owned.0,
        1,
        vec![ContentBlock::Attachment(AttachmentBlock {
            block_id: BlockId("toolu_1:0".into()),
            media_type: "image/png".into(),
            total_bytes: 10,
        })],
    ))]);
    for id in ["toolu_1:0", "toolu_1%3A0", "..%2Ftoolu_1:0"] {
        error(
            h.get(&format!("/v2/sessions/{owned}/blocks/{id}")).await,
            ApiErrorKind::NotFound,
        )
        .await;
    }
}

/// 除く名前の作業フォルダの外のセッションは、一覧にも出来事にも出さず、会話は 404 にする。
/// 前の版が保存したものも隠す。
#[tokio::test]
async fn work_sessions_are_not_exposed() {
    let h = harness();
    let work = h.home.path().join("company/repo");
    let mut hidden = session("work", SessionState::Working);
    hidden.cwd = Some(work.display().to_string());
    hidden.name = Some("業務の件名".into());
    let shown = session("mine", SessionState::Idle);
    // 取得元が返してしまっても、保存にあるだけでも出さない。
    h.observe_external(vec![hidden, shown]);

    let state = h.state().await;
    let ids: Vec<_> = state.sessions.iter().map(|s| s.id.0.as_str()).collect();
    assert_eq!(ids, ["mine"]);
    for path in [
        "/v2/sessions/work",
        "/v2/sessions/work/messages?limit=5",
        "/v2/sessions/work/blocks/0-0",
    ] {
        error(h.get(path).await, ApiErrorKind::NotFound).await;
    }
    let fork = ForkSessionRequest {
        prompt: None,
        idempotency_key: key("fork-work"),
    };
    error(
        h.post("/v2/sessions/work/fork", &fork).await,
        ApiErrorKind::NotFound,
    )
    .await;
    let binding = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Project(ProjectId("p".into())),
            session: SessionId("work".into()),
        },
        idempotency_key: key("bind-work"),
    };
    error(
        h.post("/v2/bindings", &binding).await,
        ApiErrorKind::NotFound,
    )
    .await;

    let backlog = h.service.subscribe(Some(Rev(0))).unwrap().backlog;
    let text = serde_json::to_string(&backlog).unwrap();
    assert!(text.contains("mine"));
    assert!(!text.contains("業務の件名") && !text.contains("company"));

    // 一覧から消えて記録もないセッションは、途中で移ったかを確かめられないので出さない。
    h.observe_external(Vec::new());
    assert!(h.state().await.sessions.is_empty());
    error(h.get("/v2/sessions/mine").await, ApiErrorKind::NotFound).await;
    let backlog = h.service.subscribe(Some(Rev(0))).unwrap().backlog;
    assert!(!serde_json::to_string(&backlog).unwrap().contains("mine"));
    let mut shown = session("mine", SessionState::Idle);
    shown.state = SessionState::Working;
    h.observe_external(vec![shown]);

    // 起動した後の変化も流さない。
    let mut live = h.service.subscribe(None).unwrap().live;
    h.clock.0.store(T0 + 400, Ordering::SeqCst);
    h.service.refresh_freshness().unwrap();
    let mut received = Vec::new();
    while let Ok(envelope) = live.try_recv() {
        received.push(serde_json::to_string(&*envelope).unwrap());
    }
    assert!(received.iter().any(|e| e.contains("mine")));
    assert!(!received.iter().any(|e| e.contains("業務の件名")));
}

/// 作業用のセッションの worktree の変更。起点との分かれ目からの変更を行ごとに返し、worktree のない
/// セッション（会話用、観測しているだけ）には返さない。
#[tokio::test]
async fn work_session_diff_reads_its_own_worktree() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.rs"), "fn a() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&["switch", "-q", "-c", "feature/x"]);
    std::fs::write(repo.join("a.rs"), "fn a() { b(); }\n").unwrap();

    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(repo.display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle.clone())]);
    // 読む場所を設定するまでは読まない。
    error(
        h.get(&format!("/v2/sessions/{id}/diff")).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    let other = tempfile::tempdir().unwrap();
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![other.path().to_path_buf()],
            bases: Default::default(),
        })
        .unwrap();
    // 置き場所の外の作業フォルダは読まない。
    error(
        h.get(&format!("/v2/sessions/{id}/diff")).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    let h = harness();
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![dir.path().to_path_buf()],
            bases: Default::default(),
        })
        .unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(repo.display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);

    let diff: SessionDiff = read(h.get(&format!("/v2/sessions/{id}/diff")).await).await;
    assert_eq!(diff.session, id);
    assert_eq!(diff.base.as_deref(), Some("origin/main"));
    assert_eq!(diff.branch.as_deref(), Some("feature/x"));
    assert_eq!(diff.files.len(), 1);
    let file = &diff.files[0];
    assert_eq!(
        (file.path.as_str(), file.status),
        ("a.rs", DiffFileStatus::Modified)
    );
    let added: Vec<_> = file.hunks[0]
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .map(|line| (line.new_line, line.text.as_str()))
        .collect();
    assert_eq!(added, vec![(Some(1), "fn a() { b(); }")]);
    // 作業フォルダは応答に出さない。
    let text = serde_json::to_string(&diff).unwrap();
    assert!(!text.contains(&repo.display().to_string()));

    let chat = h.start(SessionRole::Chat, "k2").await.session.id;
    error(
        h.get(&format!("/v2/sessions/{chat}/diff")).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    error(
        h.get("/v2/sessions/ext/diff").await,
        ApiErrorKind::Forbidden,
    )
    .await;
    error(
        h.get("/v2/sessions/none/diff").await,
        ApiErrorKind::NotFound,
    )
    .await;
}

/// 作業のチェックポイント。残す・並べる・戻す。使えるセッションは変更（diff）と同じで、戻すのは作業中で
/// ないときに、確かめた（`confirm`）要求だけ。
#[tokio::test]
async fn work_session_checkpoints_keep_list_and_restore_files() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stderr(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(repo.join("a.rs"), "fn a() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);

    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(repo.display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle.clone())]);
    let list_path = format!("/v2/sessions/{id}/checkpoints");
    // 読む場所を設定するまでは使えない。
    error(h.get(&list_path).await, ApiErrorKind::Forbidden).await;
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![dir.path().to_path_buf()],
            bases: Default::default(),
        })
        .unwrap();

    let empty: CheckpointList = read(h.get(&list_path).await).await;
    assert!(empty.checkpoints.is_empty());
    assert_eq!(empty.max_checkpoints, MAX_CHECKPOINTS_PER_SESSION);

    std::fs::write(repo.join("a.rs"), "fn a() { b(); }\n").unwrap();
    std::fs::write(repo.join("new.rs"), "fn n() {}\n").unwrap();
    std::fs::create_dir_all(repo.join("target")).unwrap();
    std::fs::write(repo.join("target/out"), "build\n").unwrap();
    let head = git(&["rev-parse", "HEAD"]);
    let request = CreateCheckpointRequest {
        label: Some("  テストが通った\n".into()),
        idempotency_key: IdempotencyKey("cp-1".into()),
    };
    let first: Checkpoint = read(h.post(&list_path, &request).await).await;
    assert_eq!(first.number, 1);
    assert_eq!(first.label.as_deref(), Some("テストが通った"));
    assert_eq!(first.kind, CheckpointKind::Manual);
    assert_eq!(first.head, head.trim()[..12]);
    // 同じ鍵の再送は、同じものを返して2つ目を残さない。
    let again: Checkpoint = read(h.post(&list_path, &request).await).await;
    assert_eq!(again, first);

    std::fs::write(repo.join("a.rs"), "fn a() { c(); }\n").unwrap();
    std::fs::remove_file(repo.join("new.rs")).unwrap();
    std::fs::write(repo.join("later.rs"), "fn l() {}\n").unwrap();
    let listed: CheckpointList = read(h.get(&list_path).await).await;
    assert_eq!(listed.checkpoints.len(), 1);
    assert_eq!(listed.checkpoints[0].number, 1);
    // 一覧は worktree を読まないので、今との違いは数えない。
    assert_eq!(listed.checkpoints[0].changes, None);
    // 作業フォルダは応答に出さない。
    let text = serde_json::to_string(&listed).unwrap();
    assert!(!text.contains(&repo.display().to_string()));

    let restore_path = format!("/v2/sessions/{id}/checkpoints/1/restore");
    let restore = |key: &str, confirm: bool| RestoreCheckpointRequest {
        confirm,
        idempotency_key: IdempotencyKey(key.into()),
    };
    // 確かめていない要求は断る。
    error(
        h.post(&restore_path, &restore("r-0", false)).await,
        ApiErrorKind::Invalid,
    )
    .await;
    // 作業中は戻さない。
    let mut working = idle.clone();
    working.state = SessionState::Working;
    h.emit(vec![DeckEvent::SessionUpdated(working)]);
    error(
        h.post(&restore_path, &restore("r-1", true)).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(repo.join("later.rs").exists());
    h.emit(vec![DeckEvent::SessionUpdated(idle.clone())]);
    // 同じ worktree を使う別のセッション（fork など）が作業中でも戻さない。
    let mut sibling = session("sibling", SessionState::Working);
    sibling.ownership = Ownership::Owned(OwnedProcess { pid: 2 });
    sibling.role = Some(SessionRole::Work);
    sibling.cwd = Some(repo.join("src").display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(sibling.clone())]);
    error(
        h.post(&restore_path, &restore("r-1b", true)).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(repo.join("later.rs").exists());
    sibling.state = SessionState::Idle;
    h.emit(vec![DeckEvent::SessionUpdated(sibling)]);
    // 止めたプロセスが消えていないか、起こす順番を待つ発言があるときも戻さない。
    h.runtime.0.lock().unwrap().stuck = vec![id.clone()];
    error(
        h.post(&restore_path, &restore("r-1c", true)).await,
        ApiErrorKind::Conflict,
    )
    .await;
    h.runtime.0.lock().unwrap().stuck.clear();
    h.runtime.0.lock().unwrap().fake.unstarted = vec![id.clone()];
    error(
        h.post(&restore_path, &restore("r-1d", true)).await,
        ApiErrorKind::Conflict,
    )
    .await;
    h.runtime.0.lock().unwrap().fake.unstarted.clear();
    assert!(repo.join("later.rs").exists());
    // 無い番号、番号でないもの。
    error(
        h.post(
            &format!("/v2/sessions/{id}/checkpoints/9/restore"),
            &restore("r-2", true),
        )
        .await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.post(
            &format!("/v2/sessions/{id}/checkpoints/x1/restore"),
            &restore("r-3", true),
        )
        .await,
        ApiErrorKind::Invalid,
    )
    .await;

    let outcome: RestoreCheckpointOutcome =
        read(h.post(&restore_path, &restore("r-4", true)).await).await;
    assert_eq!(outcome.restored.number, 1);
    assert_eq!(outcome.kept.number, 2);
    assert_eq!(outcome.kept.kind, CheckpointKind::BeforeRestore);
    assert_eq!(
        std::fs::read_to_string(repo.join("a.rs")).unwrap(),
        "fn a() { b(); }\n"
    );
    assert!(repo.join("new.rs").exists());
    assert!(!repo.join("later.rs").exists());
    assert!(repo.join("target/out").exists());
    // HEAD は動かさない。
    assert_eq!(git(&["rev-parse", "HEAD"]), head);

    // チェックポイントからの差分。戻したあとの worktree は 1 と同じで、2（戻す前）には後のファイルがある。
    let diff_path = format!("/v2/sessions/{id}/checkpoints/1/diff");
    let same: CheckpointDiff = read(h.get(&diff_path).await).await;
    assert_eq!(same.from.number, 1);
    assert!(same.to.is_none());
    assert!(same.files.is_empty());
    let between: CheckpointDiff = read(h.get(&format!("{diff_path}?to=2")).await).await;
    assert_eq!(between.to.map(|to| to.number), Some(2));
    assert!(between.files.iter().any(|file| file.path == "later.rs"));
    for (path, kind) in [
        (
            format!("/v2/sessions/{id}/checkpoints/9/diff"),
            ApiErrorKind::NotFound,
        ),
        (format!("{diff_path}?to=9"), ApiErrorKind::NotFound),
        (
            format!("/v2/sessions/{id}/checkpoints/x1/diff"),
            ApiErrorKind::Invalid,
        ),
        (format!("{diff_path}?to=x"), ApiErrorKind::Invalid),
    ] {
        error(h.get(&path).await, kind).await;
    }

    // worktree のないセッションには使えない。
    let chat = h.start(SessionRole::Chat, "k2").await.session.id;
    error(
        h.get(&format!("/v2/sessions/{chat}/checkpoints")).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let other = CreateCheckpointRequest {
        label: None,
        idempotency_key: IdempotencyKey("cp-ext".into()),
    };
    error(
        h.post("/v2/sessions/ext/checkpoints", &other).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    error(
        h.get("/v2/sessions/none/checkpoints").await,
        ApiErrorKind::NotFound,
    )
    .await;
    for (session, kind) in [
        (chat.0.as_str(), ApiErrorKind::Forbidden),
        ("ext", ApiErrorKind::Forbidden),
        ("none", ApiErrorKind::NotFound),
    ] {
        let path = format!("/v2/sessions/{session}/checkpoints/1/diff");
        error(h.get(&path).await, kind).await;
    }
}

/// 再起動で前の実行のもの（未確認）になった作業セッションは、定期整理で、紐づいた Track が Done なら
/// 終わった扱いにし、続きのある作業はそのまま（送れば再開する）残す（#378）。
#[tokio::test]
async fn sessions_of_finished_work_are_ended_after_a_restart() {
    let mut store = MemoryStore::default();
    let track = |id: &str, column: Column| Track {
        id: TrackId(id.into()),
        project: ProjectId("p".into()),
        title: id.into(),
        column,
        priority: None,
        tags: vec![],
        links: vec![],
        created_at: at(T0),
        updated_at: at(T0),
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    };
    let work = |id: &str| {
        let mut s = session(id, SessionState::Idle);
        s.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
        s.role = Some(SessionRole::Work);
        s
    };
    let bind = |track: &str, session: &str| {
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(TrackId(track.into())),
            session: SessionId(session.into()),
        })
    };
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::TrackUpdated(track("finished", Column::Done)),
                DeckEvent::TrackUpdated(track("going", Column::InProgress)),
                DeckEvent::SessionUpdated(work("old-done")),
                DeckEvent::SessionUpdated(work("old-going")),
                DeckEvent::SessionUpdated(work("old-queued")),
                bind("finished", "old-done"),
                bind("going", "old-going"),
                bind("finished", "old-queued"),
            ],
        )
        .unwrap();
    // 順番待ちの発言が残っているセッションは、渡す前に終わらせない（渡せずに残り続けるので）。
    deck_store::SendQueueStore::put_queued_message(
        &mut store,
        &deck_store::QueuedRecord {
            id: QueuedMessageId("q1".into()),
            target: deck_store::QueueTarget::Session(SessionId("old-queued".into())),
            text: "続き".into(),
            queued_at: at(T0),
        },
    )
    .unwrap();
    let h = harness_with(store);
    h.service.tick_coordinators();

    let state = h.state().await;
    let state_of = |id: &str| {
        state
            .sessions
            .iter()
            .find(|s| s.id.0 == id)
            .map(|s| s.state)
    };
    assert_eq!(state_of("old-done"), Some(SessionState::Done));
    assert_eq!(state_of("old-going"), Some(SessionState::Unknown));
    assert_ne!(state_of("old-queued"), Some(SessionState::Done));
}

/// 再起動で前の実行のもののまま残ったセッションを閉じると、作業が終わったと言えなくても `done` にする（#1202）。統括 bot の
/// 会話も、どの bot も使っていない古いものなら閉じられる。前のプロセスが残っている間は断る。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn closing_a_session_left_by_a_restart_ends_it_once_its_process_is_gone() {
    let mut store = MemoryStore::default();
    let mut left = left_process(&SessionId("old-running".into()));
    let roles = [
        ("old-running", SessionRole::Work, left.id()),
        ("old-chat", SessionRole::Chat, 0),
        ("old-dot", SessionRole::Coordinator, 0),
    ];
    let events = roles.map(|(id, role, pid)| {
        let mut session = session(id, SessionState::Working);
        session.ownership = Ownership::Owned(OwnedProcess { pid });
        session.role = Some(role);
        DeckEvent::SessionUpdated(session)
    });
    store.commit(at(T0), events.to_vec()).unwrap();
    let h = harness_with(store);
    let close = async |id: &str| {
        let request = Request::post(format!("/v2/sessions/{id}/close"));
        h.raw(request.body(Body::empty()).unwrap()).await
    };
    let state_of = async |id: &str| {
        let sessions = h.state().await.sessions;
        sessions.iter().find(|s| s.id.0 == id).unwrap().state
    };

    let refused = error(close("old-running").await, ApiErrorKind::Conflict).await;
    assert_eq!(refused.hint, Some(ApiErrorHint::RetryLater));
    assert_eq!(state_of("old-running").await, SessionState::Unknown);
    left.kill().unwrap();
    left.wait().unwrap();
    for (id, _, _) in roles {
        let closed: SessionResponse = read(close(id).await).await;
        assert_eq!(closed.session.state, SessionState::Done, "{id}");
        assert_eq!(state_of(id).await, SessionState::Done, "{id}");
    }
    // 終わったものには、もう送れない。
    let send = say("続き", "m1");
    let refused = h.post("/v2/sessions/old-chat/messages", &send).await;
    let refused = error(refused, ApiErrorKind::Conflict).await;
    assert_eq!(refused.hint, Some(ApiErrorHint::NewSession));
}

/// `initialize` に `answer` の行を返す偽の CLI で、作業と会話用の会話を持つサービスを作る。
fn harness_answering(dir: &std::path::Path, answer: &str) -> Harness {
    std::fs::create_dir_all("/tmp/ws").unwrap();
    let program = dir.join("claude");
    let script = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) printf '%s\n' '{answer}' ;;
  esac
done
"#
    );
    std::fs::write(&program, script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&program, mode).unwrap();
    let launcher = deck_agent::ProcessCliLauncher::default().with_program(&program);
    let runtime = deck_agent::ClaudeRuntime::new(launcher, HostId("deck-server".into()));
    harness_on(Box::new(runtime))
}

async fn skill_list(h: &Harness, id: &SessionId) -> (SkillListState, Vec<SessionSkill>) {
    let path = format!("/v2/sessions/{}/skills", id.0);
    let list: SessionSkillList = read(h.get(&path).await).await;
    assert_eq!(&list.session, id);
    (list.state, list.skills)
}

/// 技能の一覧（#2431）：作業の会話は CLI の答えから組み込みを除いて出し、終わったら「まだない」。
/// 会話用には出さず、ない会話は 404。
#[tokio::test]
async fn work_sessions_list_the_skills_and_others_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let answer = r#"{"type":"control_response","response":{"subtype":"success","request_id":"deck-skills","response":{"commands":[{"name":"compact","builtin":true},{"name":"check","description":"確かめる"}]}}}"#;
    let h = harness_answering(dir.path(), answer);
    let work = h.start(SessionRole::Work, "work").await.session.id;
    let chat = h.start(SessionRole::Chat, "chat").await.session.id;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let (state, skills) = loop {
        let listed = skill_list(&h, &work).await;
        if listed.0 != SkillListState::NotYet {
            break listed;
        }
        assert!(std::time::Instant::now() < deadline, "一覧が届かない");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(state, SkillListState::Ready);
    let check = SessionSkill {
        name: "check".into(),
        description: "確かめる".into(),
    };
    assert_eq!(skills, [check]);
    let not_offered = (SkillListState::NotOffered, Vec::new());
    assert_eq!(skill_list(&h, &chat).await, not_offered);
    error(
        h.get("/v2/sessions/none/skills").await,
        ApiErrorKind::NotFound,
    )
    .await;

    let close = format!("/v2/sessions/{}/close", work.0);
    h.post(&close, &serde_json::json!({})).await;
    let not_yet = (SkillListState::NotYet, Vec::new());
    assert_eq!(skill_list(&h, &work).await, not_yet);
}

/// CLI の答えが読めなくても会話は始まり、一覧は「まだない」のまま。
#[tokio::test]
async fn an_unreadable_skill_answer_leaves_the_session_running() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness_answering(dir.path(), "これは JSON ではない");
    let work = h.start(SessionRole::Work, "work").await.session.id;
    let not_yet = (SkillListState::NotYet, Vec::new());
    assert_eq!(skill_list(&h, &work).await, not_yet);
}
