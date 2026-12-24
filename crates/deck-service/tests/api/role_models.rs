//! 役割ごとの既定のモデルと推論の強さを、画面から変えること（#407）。

use axum::extract::ConnectInfo;
use deck_api::{ROLE_MODELS_PATH, ROLE_MODELS_SCREEN, SCHEDULES_SCREEN, SCREEN_HEADER};
use deck_service::{ApiToken, ClientAddr, TailscaleIdentity};

use crate::common::*;
use crate::dot::MESSAGES;

const HOST: &str = "127.0.0.1:18767";
const ALICE: &str = "alice@example.com";
const FILE: &str = "role-models.json";

fn wanted(role: SessionRole, model: Option<&str>, effort: Option<Effort>) -> SetRoleModelRequest {
    SetRoleModelRequest {
        role,
        model: model.map(Into::into),
        effort,
    }
}

fn save(h: &Harness, role: SessionRole, model: Option<&str>, effort: Option<Effort>) -> RoleModel {
    let shown = h
        .service
        .set_role_model(wanted(role, model, effort))
        .unwrap();
    of(&shown, role)
}

fn of(shown: &RoleModels, role: SessionRole) -> RoleModel {
    shown.roles.iter().find(|r| r.role == role).unwrap().clone()
}

/// 起動の記録の最後の、モデルを決めた層と、画面で保存した既定か。
fn source(launches: &[LaunchStamp]) -> (Option<ModelSource>, bool) {
    let last = launches.last().unwrap();
    (last.model_source, last.role_model_saved)
}

/// 起動のあとに発言を渡す会話の、最後の起動のモデルと推論の強さ。
fn last_launch(h: &Harness) -> (Option<String>, Option<Effort>) {
    let spec = h.launched().pop().unwrap();
    (spec.model, spec.effort)
}

const SAVED: (Option<ModelSource>, bool) = (Some(ModelSource::RoleDefault), true);
const NOT_SAVED: (Option<ModelSource>, bool) = (Some(ModelSource::RoleDefault), false);

#[tokio::test]
async fn a_saved_default_is_used_from_the_next_session() {
    let h = harness();
    let first = h.start(SessionRole::Work, "w1").await;
    assert_eq!(launched(&h), chosen("sonnet", None));
    assert_eq!(source(&first.launches), NOT_SAVED);

    let calls = h.runtime.calls().len();
    let work = save(&h, SessionRole::Work, Some("opus"), Some(Effort::High));
    assert_eq!(h.runtime.calls().len(), calls, "動いている会話には触らない");
    assert_eq!(
        (work.model.as_str(), work.effort),
        ("opus", Some(Effort::High))
    );
    assert_eq!(work.source, RoleModelSource::Screen);
    assert_eq!(
        (work.base_model.as_str(), work.base_source),
        ("sonnet", RoleModelSource::BuiltIn)
    );

    let second = h.start(SessionRole::Work, "w2").await;
    assert_eq!(launched(&h), chosen("opus", Some(Effort::High)));
    assert_eq!(source(&second.launches), SAVED);
    // ほかの役割は変わらない。
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(launched(&h), chosen("sonnet", None));
    // アプリが読む今の既定にも出る。
    let defaults: AgentDefaults = read(h.get("/v2/agent-defaults").await).await;
    assert_eq!(
        defaults.work,
        RoleDefault {
            model: "opus".into(),
            effort: Some(Effort::High)
        }
    );
    assert_eq!(defaults.chat.model, "sonnet");

    // 推論の強さだけを残せる。モデルは元の既定に戻る。
    let work = save(&h, SessionRole::Work, None, Some(Effort::Low));
    assert_eq!(work.source, RoleModelSource::BuiltIn);
    let third = h.start(SessionRole::Work, "w3").await;
    assert_eq!(launched(&h), chosen("sonnet", Some(Effort::Low)));
    assert_eq!(source(&third.launches), NOT_SAVED);
    save(&h, SessionRole::Work, None, None);
    h.start(SessionRole::Work, "w4").await;
    assert_eq!(launched(&h), chosen("sonnet", None));
}

/// 会話・企画の指定は、画面で保存した既定より先。
#[tokio::test]
async fn project_and_session_choices_come_before_the_saved_default() {
    let h = harness();
    save(&h, SessionRole::Work, Some("opus"), Some(Effort::Max));
    h.set(project_target(), Some("haiku"), None, "s1").await;
    let first = h.start(SessionRole::Work, "w1").await;
    assert_eq!(launched(&h), chosen("haiku", Some(Effort::Max)));
    assert_eq!(source(&first.launches), (Some(ModelSource::Project), false));
    let mut request = start_request(SessionRole::Work, "w2");
    request.model = Some("fable".into());
    request.effort = Some(Effort::Low);
    read::<SessionResponse>(h.post("/v2/sessions", &request).await).await;
    assert_eq!(launched(&h), chosen("fable", Some(Effort::Low)));

    // fork は元の会話のモデルで続ける。
    h.set(project_target(), None, None, "s2").await;
    let mut external = session("ext", SessionState::Idle);
    external.model = Some("claude-resolved-1".into());
    h.observe_external(vec![external]);
    h.fork(&SessionId("ext".into()), "f1").await;
    assert_eq!(launched(&h).0.as_deref(), Some("claude-resolved-1"));
}

/// 元の会話のモデルが分からない fork は、今の既定で始める。
#[tokio::test]
async fn a_fork_of_an_unknown_model_uses_the_saved_default() {
    let h = harness();
    save(&h, SessionRole::Work, Some("opus"), Some(Effort::High));
    let mut external = session("ext", SessionState::Idle);
    external.role = Some(SessionRole::Work);
    h.observe_external(vec![external]);
    let forked = h.fork(&SessionId("ext".into()), "f1").await;
    assert_eq!(launched(&h), chosen("opus", Some(Effort::High)));
    assert_eq!(source(&forked.launches), SAVED);
}

/// Track のモデルは、画面で保存した既定より先。推論の強さは別に決まる。
#[tokio::test]
async fn the_track_model_comes_before_the_saved_default() {
    let h = harness();
    h.service.poll_works().unwrap();
    save(&h, SessionRole::Work, Some("opus"), Some(Effort::High));
    let request = new_track("保存の直し", vec![], "t1");
    let track: Track = read(h.post("/v2/tracks", &request).await).await;
    let change = UpdateTrackRequest {
        model: Some("haiku".into()),
        ..track_change("m1")
    };
    read::<Track>(h.post(&format!("/v2/tracks/{}", track.id), &change).await).await;
    let request = StartSessionRequest {
        target: BindingTarget::Track(track.id),
        ..start_request(SessionRole::Work, "w1")
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    assert_eq!(launched(&h), chosen("haiku", Some(Effort::High)));
    assert_eq!(source(&started.launches), (Some(ModelSource::Track), false));
}

/// 起こし直しは、前の実行のモデルを続ける。モデルを知らせずに終わっていたら、今の既定にする。
#[tokio::test]
async fn a_revived_session_keeps_its_model_and_its_record() {
    let h = harness();
    let folder = tempfile::tempdir().unwrap();
    save(&h, SessionRole::Work, Some("opus"), Some(Effort::High));
    let id = h.start(SessionRole::Work, "w1").await.session.id;
    save(&h, SessionRole::Work, Some("haiku"), Some(Effort::Low));
    let ended = |model: Option<&str>, state| {
        let mut kept = session(&id.0, state);
        kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        kept.role = Some(SessionRole::Work);
        kept.cwd = Some(folder.path().display().to_string());
        kept.model = model.map(Into::into);
        kept.effort = Some(Effort::High);
        DeckEvent::SessionUpdated(kept)
    };
    h.emit(vec![ended(Some("claude-opus-x"), SessionState::Idle)]);
    h.service.shutdown();
    h.emit(vec![ended(Some("claude-opus-x"), SessionState::Unknown)]);
    let path = format!("/v2/sessions/{id}/messages");
    read::<SendOutcome>(h.post(&path, &say("続き", "r1")).await).await;
    assert_eq!(
        last_launch(&h),
        chosen("claude-opus-x", Some(Effort::High)),
        "既定を変えても、前からの会話は変わらない"
    );
    let launches = || async {
        let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{id}")).await).await;
        shown.launches
    };
    assert_eq!(source(&launches().await), SAVED, "印を引き継ぐ");

    h.service.shutdown();
    h.emit(vec![ended(None, SessionState::Unknown)]);
    read::<SendOutcome>(h.post(&path, &say("続き", "r2")).await).await;
    assert_eq!(last_launch(&h), chosen("haiku", Some(Effort::High)));
    assert_eq!(source(&launches().await), SAVED);
}

#[tokio::test]
async fn the_bot_and_thread_chats_use_the_saved_default() {
    let h = harness();
    h.service.poll_works().unwrap();
    save(
        &h,
        SessionRole::Coordinator,
        Some("fable"),
        Some(Effort::High),
    );
    let sent = h.say(MESSAGES, "今の状況は？", "d1").await;
    assert_eq!(last_launch(&h), chosen("fable", Some(Effort::High)));
    let detail: SessionResponse =
        read(h.get(&format!("/v2/sessions/{}", sent.session)).await).await;
    assert_eq!(source(&detail.launches), SAVED);

    save(&h, SessionRole::Chat, Some("haiku"), Some(Effort::Low));
    let request = CreateTextThreadRequest {
        title: "相談".into(),
        body: "最初の投稿".into(),
        author: None,
        anchor: Some(ThreadAnchor {
            channel: ChannelRef::Project(ProjectId("p".into())),
            message: None,
        }),
        idempotency_key: key("t1"),
    };
    let created: NewThread = read(h.post("/v2/projects/p/threads", &request).await).await;
    let messages = format!("/v2/threads/{}/messages", created.thread.0);
    let first: ThreadSendOutcome = read(h.post(&messages, &say("どう直す", "m1")).await).await;
    assert_eq!(last_launch(&h), chosen("haiku", Some(Effort::Low)));
    let detail: SessionResponse =
        read(h.get(&format!("/v2/sessions/{}", first.session)).await).await;
    assert_eq!(source(&detail.launches), SAVED);

    // モデルを知らせずに終わったスレッドの会話は、起こし直すと今の既定になる。
    save(&h, SessionRole::Chat, Some("opus"), None);
    let close = format!("/v2/sessions/{}/close", first.session);
    let request = Request::post(close).body(Body::empty()).unwrap();
    read::<SessionResponse>(h.raw(request).await).await;
    read::<ThreadSendOutcome>(h.post(&messages, &say("続き", "m2")).await).await;
    assert_eq!(last_launch(&h).0.as_deref(), Some("opus"));
}

#[tokio::test]
async fn the_saved_default_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let h = harness_in_data_dir(dir.path());
        h.service.poll_works().unwrap();
        save(&h, SessionRole::Work, Some("opus"), Some(Effort::High));
    }
    let h = harness_in_data_dir(dir.path());
    h.service.poll_works().unwrap();
    let work = h.start(SessionRole::Work, "w1").await;
    assert_eq!(launched(&h), chosen("opus", Some(Effort::High)));
    // 記録も、開き直したあとに読める。
    assert_eq!(source(&work.launches), SAVED);
    drop(h);
    let h = harness_in_data_dir(dir.path());
    let detail: SessionResponse =
        read(h.get(&format!("/v2/sessions/{}", work.session.id)).await).await;
    assert_eq!(source(&detail.launches), SAVED);
}

/// 読めないファイルでも会話は始められ、中身は消さない。後の版が足した値は、使わずに残す。
#[tokio::test]
async fn a_file_that_cannot_be_read_falls_back_and_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE);
    let h = harness_in_data_dir(dir.path());
    h.service.poll_works().unwrap();
    std::fs::write(&file, "{ 壊れた").unwrap();
    h.start(SessionRole::Work, "w1").await;
    assert_eq!(launched(&h), chosen("sonnet", None));
    assert!(h.service.role_models(None).unreadable);
    let refused = h
        .service
        .set_role_model(wanted(SessionRole::Work, Some("opus"), None))
        .unwrap_err();
    assert_eq!(refused.kind, ApiErrorKind::Conflict);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ 壊れた");

    let later = serde_json::json!({ "roles": {
        "work": { "model": "opus", "effort": "ultra" },
        "chat": { "model": "--x", "effort": "low" },
        "scout": { "model": "haiku" },
    }});
    std::fs::write(&file, later.to_string()).unwrap();
    h.start(SessionRole::Work, "w2").await;
    assert_eq!(launched(&h), chosen("opus", None));
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(launched(&h), chosen("sonnet", Some(Effort::Low)));
    save(&h, SessionRole::Chat, None, None);
    let kept: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(kept["roles"]["scout"], later["roles"]["scout"]);
    assert_eq!(kept["roles"]["work"], later["roles"]["work"]);
    assert_eq!(kept["roles"].get("chat"), None);
}

#[tokio::test]
async fn the_screen_tells_the_config_file_from_the_built_in_default() {
    let models = DefaultModels {
        chat: "haiku".into(),
        in_config: vec![SessionRole::Chat],
        ..DefaultModels::default()
    };
    let h = harness_with_models(
        MemoryStore::default(),
        None,
        false,
        None,
        Devices::none(),
        GhAccounts::default(),
        models,
    );
    let shown: RoleModels = read(h.get(ROLE_MODELS_PATH).await).await;
    let roles: Vec<_> = shown
        .roles
        .iter()
        .map(|r| (r.role, r.model.as_str(), r.source))
        .collect();
    assert_eq!(
        roles,
        [
            (SessionRole::Chat, "haiku", RoleModelSource::Config),
            (SessionRole::Work, "sonnet", RoleModelSource::BuiltIn),
            (SessionRole::Coordinator, "opus", RoleModelSource::BuiltIn),
        ]
    );
    let chat = save(&h, SessionRole::Chat, Some("opus"), None);
    assert_eq!(chat.source, RoleModelSource::Screen);
    assert_eq!(
        (chat.base_model.as_str(), chat.base_source),
        ("haiku", RoleModelSource::Config)
    );
}

type Headers = Vec<(&'static str, String)>;

async fn post(h: &Harness, headers: Headers, body: &impl Serialize) -> Response {
    let mut request = Request::post(ROLE_MODELS_PATH)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let mut request = request
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(ClientAddr::relayed(
            "127.0.0.1:40000".parse().unwrap(),
            "127.0.0.1:50000".parse().unwrap(),
        )));
    h.raw(request).await
}

/// 変えられるのは、画面を開いている人だけ。トークンを持つエージェントには変えられない。
#[tokio::test]
async fn only_a_person_at_the_screen_changes_the_default() {
    let h = harness();
    let token = "0123456789abcdef".repeat(4);
    h.service
        .enable_api_token(ApiToken::new(&token).unwrap())
        .unwrap();
    h.service
        .enable_tailscale_identity(TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
    let who = ("tailscale-user-login", ALICE.to_owned());
    let bearer = ("authorization", format!("Bearer {token}"));
    let mark = |screen: &str| (SCREEN_HEADER, screen.to_owned());
    let origin = ("origin", format!("http://{HOST}"));
    let request = wanted(SessionRole::Work, Some("opus"), None);
    for headers in [
        vec![bearer.clone()],
        vec![bearer, mark(ROLE_MODELS_SCREEN), origin.clone()],
        vec![who.clone()],
        vec![who.clone(), mark(ROLE_MODELS_SCREEN)],
        vec![who.clone(), mark(SCHEDULES_SCREEN), origin.clone()],
    ] {
        error(post(&h, headers, &request).await, ApiErrorKind::Forbidden).await;
    }
    let elsewhere = vec![
        who.clone(),
        mark(ROLE_MODELS_SCREEN),
        ("origin", "http://elsewhere.example".into()),
    ];
    let refused = post(&h, elsewhere, &request).await;
    assert!(refused.status().is_client_error());
    assert_eq!(
        of(&h.service.role_models(None), SessionRole::Work).source,
        RoleModelSource::BuiltIn
    );

    let person = || vec![who.clone(), mark(ROLE_MODELS_SCREEN), origin.clone()];
    let shown: RoleModels = read(post(&h, person(), &request).await).await;
    assert_eq!(of(&shown, SessionRole::Work).model, "opus");
    assert_eq!(shown.read_only, None);
    for body in [
        serde_json::json!({"role": "work", "model": "a b"}),
        serde_json::json!({"role": "work", "model": "--x"}),
        serde_json::json!({"role": "work", "effort": "huge"}),
        serde_json::json!({"role": "work", "modle": "opus"}),
    ] {
        error(post(&h, person(), &body).await, ApiErrorKind::Invalid).await;
    }
}
