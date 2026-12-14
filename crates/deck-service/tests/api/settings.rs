use crate::common::*;

#[tokio::test]
async fn the_requested_model_or_the_role_default_is_launched() {
    let h = harness();
    let model_of = |h: &Harness| {
        let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
            panic!("起動していない");
        };
        spec.model
    };
    h.start(SessionRole::Work, "w").await;
    assert_eq!(model_of(&h).as_deref(), Some("sonnet"), "作業用の既定");
    let mut request = start_request(SessionRole::Chat, "c");
    request.model = Some("claude-haiku-5-5".into());
    read::<SessionResponse>(h.post("/v2/sessions", &request).await).await;
    assert_eq!(model_of(&h).as_deref(), Some("claude-haiku-5-5"));
    for (k, model) in [("e", ""), ("d", "--dangerously"), ("s", "a b")] {
        let mut request = start_request(SessionRole::Chat, k);
        request.model = Some(model.into());
        error(
            h.post("/v2/sessions", &request).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    assert_eq!(h.runtime.calls().len(), 2);

    // fork は元のセッションのモデルを引き継ぐ。
    let mut external = session("ext", SessionState::Idle);
    external.model = Some("claude-fable-5-2".into());
    h.observe_external(vec![external]);
    let fork = ForkSessionRequest {
        prompt: None,
        idempotency_key: key("f"),
    };
    read::<SessionResponse>(h.post("/v2/sessions/ext/fork", &fork).await).await;
    assert_eq!(model_of(&h).as_deref(), Some("claude-fable-5-2"));
}

#[tokio::test]
async fn session_settings_override_project_settings_and_clear_to_inherit() {
    let h = harness();
    h.set(project_target(), Some("haiku"), Some(Effort::Low), "s1")
        .await;
    assert!(h.runtime.calls().is_empty(), "保存では起動しない");

    let first = h.start(SessionRole::Work, "w1").await.session.id;
    assert_eq!(launched(&h), chosen("haiku", Some(Effort::Low)));

    // 起動の要求で指定した項目はそのセッションの設定になり、残りは企画から継承する。
    let mut request = start_request(SessionRole::Chat, "c1");
    request.model = Some("claude-fable-5-2".into());
    let own = read::<SessionResponse>(h.post("/v2/sessions", &request).await)
        .await
        .session
        .id;
    assert_eq!(launched(&h), chosen("claude-fable-5-2", Some(Effort::Low)));
    let saved = |id: &SessionId, state: &StateSnapshot| {
        let target = SettingsTarget::Session(id.clone());
        let found = state.agent_settings.iter().find(|s| s.target == target);
        found.map(|s| (s.model.clone(), s.effort))
    };
    let state = h.state().await;
    assert_eq!(saved(&own, &state), Some(chosen("claude-fable-5-2", None)));
    assert_eq!(saved(&first, &state), None);

    // セッションの設定は、企画の設定より優先する。保存では動いているセッションを変えない。
    let calls = h.runtime.calls().len();
    let session_target = SettingsTarget::Session(first.clone());
    h.set(
        session_target.clone(),
        Some("opus"),
        Some(Effort::Max),
        "s2",
    )
    .await;
    assert_eq!(h.runtime.calls().len(), calls);
    let source = |response: &SessionResponse| response.launches.last().and_then(|s| s.model_source);
    let forked = h.fork(&first, "f1").await;
    assert_eq!(launched(&h), chosen("opus", Some(Effort::Max)));
    // モデルを決めた層（#613）：セッションに保存した設定は手の層。
    assert_eq!(source(&forked), Some(ModelSource::Request));

    // 継承に戻すと設定が消え、fork は元の会話のモデルと企画の推論の強さを使う。
    let cleared = h.set(session_target, None, None, "s3").await;
    assert!(cleared.is_empty());
    assert_eq!(saved(&first, &h.state().await), None);
    let forked = h.fork(&first, "f2").await;
    assert_eq!(launched(&h).1, Some(Effort::Low));
    // 元の会話のモデルが分からなければ、企画の設定（#613）。
    assert_eq!(source(&forked), Some(ModelSource::Project));

    h.set(project_target(), None, None, "s4").await;
    h.start(SessionRole::Work, "w2").await;
    assert_eq!(launched(&h), chosen("sonnet", None), "役割の既定");
}

/// fork は、元の会話のモデルが分かればそれで続け、モデルを決めた層を `parent` と残す（#613）。
#[tokio::test]
async fn a_fork_keeps_the_model_of_its_parent() {
    let h = harness();
    h.set(project_target(), Some("haiku"), None, "s1").await;
    let first = h.start(SessionRole::Work, "w1").await.session.id;
    let state = h.state().await;
    let mut known = state
        .sessions
        .iter()
        .find(|s| s.id == first)
        .unwrap()
        .clone();
    known.model = Some("claude-resolved-1".into());
    known.cwd = Some(std::env::temp_dir().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(known)]);
    let forked = h.fork(&first, "f1").await;
    assert_eq!(launched(&h).0.as_deref(), Some("claude-resolved-1"));
    let source = forked.launches.last().and_then(|s| s.model_source);
    assert_eq!(source, Some(ModelSource::Parent));
}

#[tokio::test]
async fn sessions_report_the_effort_they_were_launched_with() {
    let h = harness();
    let plain = h.start(SessionRole::Chat, "c1").await.session;
    assert_eq!(plain.effort, None, "指定がなければ省く");

    h.set(project_target(), None, Some(Effort::High), "s1")
        .await;
    let id = h.start(SessionRole::Work, "w1").await.session.id;
    h.set(project_target(), None, Some(Effort::Low), "s2").await;
    let forked = h.fork(&id, "f1").await.session;
    assert_eq!(forked.effort, Some(Effort::Low));
    let state = h.state().await;
    let effort = |id: &SessionId| state.sessions.iter().find(|s| &s.id == id).unwrap().effort;
    assert_eq!(
        effort(&id),
        Some(Effort::High),
        "後の設定変更では変わらない"
    );
    assert_eq!(effort(&forked.id), Some(Effort::Low));
}

#[tokio::test]
async fn agent_defaults_are_readable_with_etag() {
    let h = harness();
    let response = h.get("/v2/agent-defaults").await;
    let etag = response.headers()[header::ETAG].clone();
    let defaults: AgentDefaults = read(response).await;
    let role = |model: &str| RoleDefault {
        model: model.into(),
        effort: None,
    };
    assert_eq!(defaults.chat, role("sonnet"));
    assert_eq!(defaults.work, role("sonnet"));
    assert_eq!(defaults.coordinator, role("opus"));
    let models: Vec<&str> = defaults.models.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(models, ["fable", "opus", "sonnet", "haiku"]);
    assert!(defaults.models.iter().all(|m| m.efforts == Effort::ALL));
    assert_eq!(defaults.efforts, Effort::ALL);

    let request = Request::get("/v2/agent-defaults")
        .header(header::IF_NONE_MATCH, etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(request).await.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn agent_settings_reject_unknown_targets_and_bad_models() {
    let h = harness();
    for (target, model, kind) in [
        (project_target(), "a b", ApiErrorKind::Invalid),
        (project_target(), "--x", ApiErrorKind::Invalid),
        (
            SettingsTarget::Project(ProjectId("none".into())),
            "opus",
            ApiErrorKind::NotFound,
        ),
        (
            SettingsTarget::Session(SessionId("none".into())),
            "opus",
            ApiErrorKind::NotFound,
        ),
    ] {
        let request = settings_request(target, Some(model), None, model);
        error(h.post("/v2/agent-settings", &request).await, kind).await;
    }
    assert!(h.state().await.agent_settings.is_empty());

    // 知らない推論の強さは受け付けず、別の値にも置き換えない。
    let body = serde_json::json!({
        "target": {"kind": "project", "data": "p"},
        "effort": "huge",
        "idempotency_key": "e",
    });
    let response = h.post("/v2/agent-settings", &body).await;
    error(response, ApiErrorKind::Invalid).await;

    // 同じ内容の保存し直しは、版を進めない。
    h.set(project_target(), Some("opus"), None, "a").await;
    let rev = h.state().await.rev;
    h.set(project_target(), Some("opus"), None, "b").await;
    assert_eq!(h.state().await.rev, rev);
}

#[tokio::test]
async fn agent_settings_survive_a_restart_and_a_github_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let open = || harness_with(SqliteStore::open(location.clone()).unwrap());
    let session = {
        let h = open();
        h.service.poll_works().unwrap();
        h.set(project_target(), Some("haiku"), Some(Effort::High), "p")
            .await;
        let id = h.start(SessionRole::Work, "w").await.session.id;
        h.set(
            SettingsTarget::Session(id.clone()),
            None,
            Some(Effort::Medium),
            "s",
        )
        .await;
        id
    };

    let h = open();
    h.service.poll_works().unwrap();
    assert_eq!(h.state().await.agent_settings.len(), 2);
    assert!(h.runtime.calls().is_empty(), "再起動だけでは起動しない");
    h.fork(&session, "f").await;
    assert_eq!(launched(&h).1, Some(Effort::Medium));
    h.start(SessionRole::Chat, "c").await;
    assert_eq!(launched(&h), chosen("haiku", Some(Effort::High)));
}

fn limit(
    project: &str,
    hold: Option<u32>,
    target: Option<u32>,
    k: &str,
) -> SetAttentionLimitRequest {
    SetAttentionLimitRequest {
        project: ProjectId(project.into()),
        hold_limit: hold,
        daily_target: target,
        idempotency_key: key(k),
    }
}

/// 判断待ちの上限（#272）は企画ごとに残り、0 と知らない企画は断り、両方省くと既定の 10 件に戻す。
#[tokio::test]
async fn the_attention_hold_limit_is_kept_per_project_and_can_go_back() {
    let h = harness();
    let path = "/v2/attention-limits";
    let empty: AttentionLimits = read(h.get(path).await).await;
    assert_eq!(empty.default_hold_limit, DEFAULT_ATTENTION_HOLD_LIMIT);
    assert!(empty.limits.is_empty() && empty.held.is_empty());

    let set: AttentionLimits = read(h.post(path, &limit("p", Some(4), Some(20), "l1")).await).await;
    assert_eq!(set.limits.len(), 1);
    assert_eq!(
        (set.limits[0].hold_limit, set.limits[0].daily_target),
        (4, Some(20))
    );
    assert_eq!(read::<AttentionLimits>(h.get(path).await).await, set);
    // 同じ鍵の再送は最初の結果のまま。
    assert_eq!(
        read::<AttentionLimits>(h.post(path, &limit("p", Some(4), Some(20), "l1")).await).await,
        set
    );

    for (request, kind) in [
        (limit("p", Some(0), None, "l2"), ApiErrorKind::Invalid),
        (limit("p", None, Some(0), "l3"), ApiErrorKind::Invalid),
        (limit("ghost", Some(3), None, "l4"), ApiErrorKind::NotFound),
    ] {
        error(h.post(path, &request).await, kind).await;
    }
    assert_eq!(read::<AttentionLimits>(h.get(path).await).await, set);

    // 目安だけなら上限は既定のまま残す。
    let target: AttentionLimits = read(h.post(path, &limit("p", None, Some(5), "l5")).await).await;
    assert_eq!(
        (target.limits[0].hold_limit, target.limits[0].daily_target),
        (DEFAULT_ATTENTION_HOLD_LIMIT, Some(5))
    );
    let cleared: AttentionLimits = read(h.post(path, &limit("p", None, None, "l6")).await).await;
    assert!(cleared.limits.is_empty());
}
