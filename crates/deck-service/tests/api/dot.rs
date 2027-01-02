use crate::common::*;

/// `idle_stop_secs` を指定すると、本番と同じ [`ProcessPool`] で無操作のプロセスを止める。
fn harness_stopping(
    store: impl DeckStore + 'static,
    dots_dir: Option<PathBuf>,
    idle_stop_secs: Option<u32>,
) -> Harness {
    // 作業の紐づけ先だけ、作業フォルダが決まっていない。
    harness_built(store, dots_dir, false, idle_stop_secs)
}

pub(crate) const MESSAGES: &str = "/v2/coordinators/global/messages";

const HANDOFF_REPLY: &str = "```deck-handoff\n{\"purpose\":[\"段1\"],\"decided\":[\"squash merge\"],\"done\":[],\"open\":[\"レビュー\"],\"changes\":[],\"verification\":[],\"policies\":[],\"unknowns\":[],\"memory\":[{\"kind\":\"rule\",\"text\":\"develop へ直接 push しない\",\"source\":\"利用者\"}]}\n```";

#[tokio::test]
async fn global_dot_exists_and_project_dots_are_created_once() {
    let h = harness();
    let list: CoordinatorList = read(h.get("/v2/coordinators").await).await;
    assert_eq!(list.coordinators.len(), 1);
    let global = &list.coordinators[0];
    assert_eq!(global.id.0, GLOBAL_COORDINATOR);
    assert!(global.scope.is_empty());
    assert_eq!(global.session, None);
    assert_eq!(global.housekeeping.on_tokens, 1_000);
    assert_eq!(global.housekeeping.every_secs, 86_400);

    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let made: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    assert_eq!(made.id.0, "project-p");
    assert_eq!(made.name, "P の bot");
    assert_eq!(made.scope, [ProjectId("p".into())]);
    let again: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    assert_eq!(again, made);
    let unknown = CreateCoordinatorRequest {
        project: ProjectId("none".into()),
    };
    error(
        h.post("/v2/coordinators", &unknown).await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.get("/v2/coordinators/project-none").await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.post("/v2/coordinators/project-none/messages", &say("x", "k"))
            .await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn dot_uses_project_and_session_agent_settings() {
    let h = harness_stopping(MemoryStore::default(), None, Some(1_800));
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    h.set(project_target(), Some("haiku"), Some(Effort::Low), "s1")
        .await;
    let chosen_by_dot = |h: &Harness| {
        let spec = h.launched().pop().unwrap();
        (spec.model, spec.effort)
    };

    // 全体の dot には企画の設定を使わない。
    h.say(MESSAGES, "今の状況は？", "d1").await;
    assert_eq!(chosen_by_dot(&h), chosen("opus", None));

    let path = "/v2/coordinators/project-p/messages";
    let sent = h.say(path, "相談", "d2").await;
    assert_eq!(chosen_by_dot(&h), chosen("haiku", Some(Effort::Low)));

    // セッションの設定は、次にプロセスを起こすときに企画の設定より先に使う。
    let target = SettingsTarget::Session(sent.session.clone());
    h.set(target, Some("sonnet"), None, "s2").await;
    h.dot_turn(&sent, 10, "了解", 2);
    h.service.tick_coordinators();
    let before = h.launched().len();
    h.advance(3_600);
    let resumed = h.say(path, "続き", "d3").await;
    assert_eq!(resumed.session, sent.session);
    assert!(h.launched().len() > before, "起こし直す");
    assert_eq!(chosen_by_dot(&h), chosen("sonnet", Some(Effort::Low)));
}

#[tokio::test]
async fn project_bot_runs_on_the_chosen_pc_that_sees_the_service_files() {
    let mut mac = match devices().find(&HostId("macbook".into())) {
        Some(mac) => mac.clone(),
        None => unreachable!(),
    };
    let mini = DeviceSettings {
        id: HostId("mini".into()),
        name: "Mac mini".into(),
        mounts: Vec::new(),
        ..mac.clone()
    };
    // 見本の会話の端末（`h`）を、サービスの PC にする。
    mac.mounts = vec![HostId("h".into())];
    let devices = Devices::in_memory(vec![mac, mini]).serving(HostId("h".into()), Vec::new());
    let h = harness_full(MemoryStore::default(), None, true, Some(1_800), devices);
    h.service.poll_works().unwrap();
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    read::<Device>(h.post("/v2/devices/mini/available", &on).await).await;
    let choose = |host: &str| SetProjectHostsRequest {
        work: Some(match host {
            "service" => WorkHostChoice::Service,
            device => WorkHostChoice::Device(HostId(device.into())),
        }),
        data: None,
    };
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let path = "/v2/coordinators/project-p/messages";

    // Mac からはサービスの PC のフォルダが見えるので、bot も Mac で動き、MCP のトンネルを待つ。
    read::<ProjectHosts>(h.post("/v2/projects/p/hosts", &choose("macbook")).await).await;
    let first = h.say(path, "相談", "b1").await;
    let spec = h.launched().pop().unwrap();
    assert_eq!(spec.role, SessionRole::Coordinator);
    assert_eq!(
        spec.remote.map(|remote| remote.host),
        Some(HostId("macbook".into()))
    );
    assert_eq!(spec.wait_ports, [1]);

    // サービスの PC に戻すと、次に起こすときは Mac の会話を再開せず、サービスの PC で新しく始める。
    h.dot_turn_on("macbook", &first, 10, "了解", 2);
    h.service.tick_coordinators();
    read::<ProjectHosts>(h.post("/v2/projects/p/hosts", &choose("service")).await).await;
    h.advance(3_600);
    let moved = h.say(path, "続き", "b2").await;
    assert_ne!(moved.session, first.session);
    let spec = h.launched().pop().unwrap();
    assert_eq!(spec.remote, None);
    assert_eq!(spec.start, StartFrom::New);

    // Mac mini からはフォルダが見えないので、選んでも bot はサービスの PC で動く。
    read::<ProjectHosts>(h.post("/v2/projects/p/hosts", &choose("mini")).await).await;
    h.dot_turn(&moved, 10, "了解", 3);
    h.service.tick_coordinators();
    h.advance(3_600);
    let stayed = h.say(path, "まだいる？", "b3").await;
    assert_eq!(stayed.session, moved.session, "同じ PC なので再開する");
    let spec = h.launched().pop().unwrap();
    assert_eq!(spec.remote, None);
}

#[tokio::test]
async fn sending_to_a_dot_wakes_an_opus_session_with_read_only_tools() {
    let h = harness();
    let sent = h.say(MESSAGES, "今の判断待ちは？", "d1").await;
    let spec = h.launched()[0].clone();
    assert_eq!(spec.role, SessionRole::Coordinator);
    assert_eq!(spec.model.as_deref(), Some("opus"));
    assert_eq!(spec.allowed_tools, ["Read", "Glob", "Grep"]);
    assert!(
        spec.mcp_config
            .unwrap()
            .contains("http://127.0.0.1:1/mcp/global")
    );
    assert_eq!(
        h.sent(),
        [(sent.session.clone(), "今の判断待ちは？".into())]
    );
    let again = h.say(MESSAGES, "今の判断待ちは？", "d1").await;
    assert!(again.outcome.duplicate);
    assert_eq!(h.sent().len(), 1, "再送では送らない");
    assert_eq!(
        h.dot("global").await.coordinator.session,
        Some(sent.session.clone())
    );
    assert_eq!(h.dot("global").await.sessions[0].session, sent.session);
    // 統括 dot の起動も記録に残る（#225）。
    let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{}", sent.session)).await).await;
    assert_eq!(shown.launches.len(), 1, "{:?}", shown.launches);
    assert_eq!(shown.launches[0].executor, "claude_code");
    assert_eq!(shown.launches[0].model.as_deref(), Some("opus"));

    // セッションの窓口からは、定期整理に割り込めないので送れない。
    let direct = format!("/v2/sessions/{}/messages", sent.session);
    error(
        h.post(&direct, &say("x", "d2")).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    error(
        h.post(MESSAGES, &say("  ", "d3")).await,
        ApiErrorKind::Invalid,
    )
    .await;

    // 企画の dot のセッションは企画に紐づく。
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let own = h
        .say("/v2/coordinators/project-p/messages", "相談", "d4")
        .await;
    assert!(h.state().await.bindings.contains(&WorkBinding {
        target: BindingTarget::Project(ProjectId("p".into())),
        session: own.session,
    }));
}

#[tokio::test]
async fn dot_hands_off_and_the_next_session_reads_the_memory() {
    let h = harness();
    let first = h.say(MESSAGES, "相談", "h1").await;
    // 利用者が dot のセッションに上書きした設定は、引き継ぎで世代が替わっても残る。
    let target = SettingsTarget::Session(first.session.clone());
    h.set(target, Some("sonnet"), Some(Effort::High), "hs")
        .await;
    h.dot_turn(
        &first,
        999,
        "```deck-memory\n- decision: iPhone を主に使う\n```",
        100,
    );
    h.advance(10);
    assert!(!h.dot("global").await.coordinator.handing_off);
    assert_eq!(h.dot("global").await.memory[0].text, "iPhone を主に使う");

    let second = h.say(MESSAGES, "続き", "h2").await;
    h.dot_turn(&second, 1_001, "はい", 101);
    h.advance(10);
    let dot = h.dot("global").await;
    assert!(dot.coordinator.handing_off);
    assert_eq!(dot.coordinator.context_tokens, Some(1_001));
    // 引き継ぎの途中に送った発言は、順番待ちにためて、引き継ぎのあとの新しいセッションへ渡す。
    let waiting = h.say(MESSAGES, "割り込み", "h3").await;
    assert!(waiting.outcome.queued);
    assert_eq!(waiting.session, first.session);
    assert_eq!(h.coordinator_queue("global").await, ["割り込み"]);

    let handoff_turn = CoordinatorSendOutcome {
        session: first.session.clone(),
        outcome: SendOutcome {
            turn_id: Some(TurnId("fake-turn-3".into())),
            queued: false,
            duplicate: false,
        },
    };
    h.dot_turn(&handoff_turn, 1_100, HANDOFF_REPLY, 102);
    h.advance(10);
    assert!(
        h.runtime
            .calls()
            .contains(&RuntimeCall::Close(first.session.clone()))
    );
    let dot = h.dot("global").await;
    assert!(!dot.coordinator.handing_off);
    assert_eq!(dot.coordinator.generation, 1);
    assert!(dot.coordinator.last_handoff_at.is_some());
    assert_eq!(dot.last_handoff.unwrap().open, ["レビュー"]);
    assert_eq!(dot.sessions[1].reason, Some(HandoffReason::Tokens));
    assert_eq!(dot.sessions[1].handoff.as_ref().unwrap().purpose, ["段1"]);
    assert_eq!(dot.memory.len(), 2);

    // ためた発言は、引き継ぎが終わったら新しいセッションで渡す。
    let next = dot.coordinator.session.expect("新しいセッションで渡す");
    assert_ne!(next, first.session);
    assert_eq!(h.sent().last(), Some(&(next.clone(), "割り込み".into())));
    assert!(h.coordinator_queue("global").await.is_empty());
    let spec = h.launched().last().unwrap().clone();
    assert_eq!(spec.start, StartFrom::New);
    assert_eq!(spec.model.as_deref(), Some("sonnet"));
    assert_eq!(spec.effort, Some(Effort::High));
    let carried = h.state().await.agent_settings;
    assert!(
        carried.iter().any(|s| {
            s.target == SettingsTarget::Session(next.clone())
                && s.model.as_deref() == Some("sonnet")
                && s.effort == Some(Effort::High)
        }),
        "{carried:?}"
    );
    let prompt = std::fs::read_to_string(&spec.system_prompt_files[0]).unwrap();
    for part in [
        "iPhone を主に使う",
        "develop へ直接 push しない",
        "squash merge",
    ] {
        assert!(prompt.contains(part), "{prompt}");
    }
    assert_eq!(h.dot("global").await.sessions.len(), 2);
}

/// 企画の名前の中のかっこでは、bot の指示の文の囲みを閉じられない（#1659）。
#[tokio::test]
async fn a_project_name_stays_inside_its_quotes_in_the_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness_in(MemoryStore::default(), Some(dir.path().join("dots")));
    let named = ProjectSummary {
        name: TRICKY_TITLE.into(),
        ..project()
    };
    h.emit(vec![DeckEvent::ProjectUpdated(named)]);
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    h.say("/v2/coordinators/project-p/messages", "相談", "d1")
        .await;
    let spec = h.launched().pop().unwrap();
    let prompt = std::fs::read_to_string(&spec.system_prompt_files[0]).unwrap();
    let who = format!("dot「{TRICKY_SHOWN} の bot」です。");
    let scope = format!("企画「{TRICKY_SHOWN}」（ID p）です。");
    assert!(prompt.contains(&who) && prompt.contains(&scope), "{prompt}");
}

#[tokio::test]
async fn dot_memory_and_session_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("coordinators");
    let open = || {
        harness_in(
            SqliteStore::open(location.clone()).unwrap(),
            Some(dots.clone()),
        )
    };
    let before = {
        let h = open();
        let sent = h.say(MESSAGES, "覚えて", "r1").await;
        h.dot_turn(
            &sent,
            10,
            "```deck-memory\n- rule: 夜は通知しない\n```",
            100,
        );
        h.service.shutdown();
        sent
    };
    assert!(dots.join("global/memory.md").is_file());

    let h = open();
    let dot = h.dot("global").await;
    assert_eq!(dot.memory[0].text, "夜は通知しない");
    assert_eq!(dot.coordinator.session, Some(before.session.clone()));
    let after = h.say(MESSAGES, "続き", "r2").await;
    assert_eq!(after.session, before.session);
    let spec = h.launched()[0].clone();
    assert_eq!(spec.start, StartFrom::Resume(before.session));
    assert_eq!(spec.first_seq, 101);
}

#[tokio::test]
async fn dot_reads_deck_through_read_only_mcp_tools() {
    let h = harness();
    h.emit(vec![DeckEvent::AttentionOpened({
        let mut item = attention("q1", AttentionKind::Question);
        item.work = Some(work_ref(1));
        item
    })]);
    let app = mcp_router(h.service.clone());
    let init = mcp(&app, "global", "initialize", serde_json::json!({})).await;
    assert!(init["result"]["capabilities"]["tools"].is_object());
    let listed = mcp(&app, "global", "tools/list", serde_json::json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "deck_state",
            "deck_work",
            "create_track",
            "move_track",
            "start_track_session",
            "enqueue_pr",
            "send_to_session",
            "read_session",
            "create_issue",
            "review_idea",
            "ask_user",
            "supersede_asks",
            "request_go_ahead",
            "post_to_gateway",
        ]
    );
    let read_only: Vec<_> = tools
        .iter()
        .filter(|t| t["annotations"]["readOnlyHint"] == true)
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(read_only, ["deck_state", "deck_work", "read_session"]);
    // 精査の確度は 0〜100 の整数で、省ける（#203）。
    let review = tools.iter().find(|t| t["name"] == "review_idea").unwrap();
    let confidence = &review["inputSchema"]["properties"]["confidence"];
    assert_eq!(
        (
            &confidence["type"],
            &confidence["minimum"],
            &confidence["maximum"]
        ),
        (&"integer".into(), &0.into(), &100.into())
    );
    assert_eq!(
        review["inputSchema"]["required"],
        serde_json::json!(["track", "recommend", "text"])
    );
    // 問いは Markdown で書けて、コマンドはコードの囲みに書く（dot の指示文と同じ）。
    let ask = tools.iter().find(|t| t["name"] == "ask_user").unwrap();
    let question = ask["inputSchema"]["properties"]["question"]["description"]
        .as_str()
        .unwrap();
    assert!(question.contains("Markdown"), "{question}");
    assert!(question.contains("コードの囲み（```）"), "{question}");

    let before = h.state().await.rev;
    let (is_error, text) = tool(&app, "global", "deck_state", serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(state["projects"][0]["id"], "p");
    assert_eq!(state["works"].as_array().unwrap().len(), 2);
    assert_eq!(
        state["works"][0]["issue_url"],
        "https://github.com/o/r/issues/1"
    );
    assert_eq!(state["attention"][0]["id"], "q1");
    assert!(state["generated_at"].is_string() && state["rev"].is_number());

    // 要る部分だけを選んで読める。企画でも絞れる。
    let pick = serde_json::json!({ "sections": ["attention", "works"] });
    let (is_error, text) = tool(&app, "global", "deck_state", pick).await;
    assert!(!is_error, "{text}");
    let picked: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(picked["attention"][0]["id"], "q1");
    assert_eq!(picked["works"].as_array().unwrap().len(), 2);
    for absent in [
        "projects",
        "tracks",
        "sessions",
        "merge_queue",
        "pr_reviews",
    ] {
        assert!(picked.get(absent).is_none(), "{absent}");
    }
    let other = serde_json::json!({ "sections": ["works"], "project": "other" });
    let (_, text) = tool(&app, "global", "deck_state", other).await;
    let other: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(other["works"].as_array().unwrap().is_empty());
    // ホストごとの空きも、要るときだけ読める。
    let hosts = serde_json::json!({ "sections": ["hosts"] });
    let (is_error, text) = tool(&app, "global", "deck_state", hosts).await;
    assert!(!is_error, "{text}");
    let hosts: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(hosts["hosts"]["hosts"].is_array(), "{text}");
    assert!(hosts["hosts"]["projects"].is_array(), "{text}");
    assert!(hosts.get("works").is_none());
    let bad = serde_json::json!({ "sections": ["everything"] });
    let (is_error, _) = tool(&app, "global", "deck_state", bad).await;
    assert!(is_error);

    let work = serde_json::json!({ "project": "p", "repo": "o/r", "issue": 1 });
    let (is_error, text) = tool(&app, "global", "deck_work", work.clone()).await;
    assert!(!is_error, "{text}");
    assert!(text.contains("本文") && text.contains("+x"));
    let (is_error, _) = tool(&app, "global", "gh_issue_create", serde_json::json!({})).await;
    assert!(is_error);
    assert_eq!(h.state().await.rev, before, "読むだけで何も変わらない");

    // 企画の dot は、受け持ちの外を読めない。
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let other = serde_json::json!({ "project": "other", "repo": "o/r", "issue": 1 });
    let (is_error, text) = tool(&app, "project-p", "deck_work", other).await;
    assert!(is_error, "{text}");
    let (is_error, _) = tool(&app, "project-p", "deck_work", work).await;
    assert!(!is_error);
    let (is_error, _) = tool(&app, "none", "deck_state", serde_json::json!({})).await;
    assert!(is_error);

    // ブラウザのページと、別の名前での要求は断る。
    for (name, value) in [
        (header::ORIGIN, "http://127.0.0.1:5000"),
        (header::HOST, "evil.example:5000"),
    ] {
        let mut request = Request::post("/mcp/global")
            .header(header::HOST, "127.0.0.1:5000")
            .body(Body::from("{}"))
            .unwrap();
        request.headers_mut().insert(name, value.parse().unwrap());
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}

/// 作業の作業フォルダが決まり、企画の dot がいる状態。
/// 企画 `p` の承認の設定をすべて「自動」にした dot。
/// 作業を始める・送るの承認を「自動」にし、#1・#2 の Track を利用者が採用した（Todo に上げた）dot。
/// bot が承認なしに始めるのは、採用した Track の Issue だけ（#299）。
pub(crate) async fn dot_harness(store: impl DeckStore + 'static) -> (Harness, Router) {
    let (h, app) = new_project_dot_harness(store).await;
    approve_and_adopt(&h, "").await;
    (h, app)
}

/// 置き場所を引き継いで開き直した Deck（[`harness_in_data_dir`]）に、[`dot_harness`] と同じ dot を用意する。
pub(crate) async fn set_up_dot(h: &Harness, run: &str) -> Router {
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    approve_and_adopt(h, run).await;
    mcp_router(h.service.clone())
}

async fn approve_and_adopt(h: &Harness, run: &str) {
    for kind in [DotWriteKind::StartSession, DotWriteKind::SendMessage] {
        let k = format!("auto-{kind:?}{run}");
        set_mode(h, kind, ApprovalMode::Auto, &k).await;
    }
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        adopt(h, &track, &format!("adopt-{issue}{run}")).await;
    }
}

/// 取り込んだばかりの企画の dot。
pub(crate) async fn new_project_dot_harness(store: impl DeckStore + 'static) -> (Harness, Router) {
    let h = harness_built(store, None, true, None);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    (h, app)
}

/// 成功する dot の書き込み。
pub(crate) async fn written(
    app: &Router,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let (is_error, text) = tool(app, "project-p", name, arguments).await;
    assert!(!is_error, "{name}: {text}");
    serde_json::from_str(&text).unwrap()
}

pub(crate) fn deny() -> AttentionAnswer {
    AttentionAnswer::Deny(DenyAnswer {
        message: "今はしない".into(),
    })
}

/// カードから、応答のたびに計算する値を除いた Track。
fn records(state: &StateSnapshot) -> Vec<Track> {
    let mut tracks: Vec<Track> = state.tracks.iter().map(|card| card.track.clone()).collect();
    tracks.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    tracks
}

/// Track の出所（#319）。
async fn dot_provenance(h: &Harness, track: &str) -> TrackProvenance {
    read(
        h.get(&format!("{TRACK_PROVENANCE_PATH}?track={track}"))
            .await,
    )
    .await
}

/// ID で選んだ Track のカード。
pub(crate) fn card_by_id(state: &StateSnapshot, id: &str) -> TrackCard {
    state
        .tracks
        .iter()
        .find(|card| card.track.id.0 == id)
        .unwrap_or_else(|| panic!("Track {id} がない"))
        .clone()
}

/// dot への知らせの先頭。
const NOTICE: &str = "［Deck からの自動の知らせ］";

/// dot でない子プロセスの起動と送信。
fn agent_calls(h: &Harness) -> (usize, usize) {
    let calls = h.runtime.calls();
    let starts = calls
        .iter()
        .filter(|c| matches!(c, RuntimeCall::Start(spec) if spec.role != SessionRole::Coordinator));
    let sends = calls
        .iter()
        .filter(|c| matches!(c, RuntimeCall::Send { text, .. } if !text.starts_with(NOTICE)));
    (starts.count(), sends.count())
}

/// dot の会話に届いた知らせ。
pub(crate) fn notices(h: &Harness) -> Vec<(SessionId, String)> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            RuntimeCall::Send { session, text } if text.starts_with(NOTICE) => {
                Some((session, text))
            }
            _ => None,
        })
        .collect()
}

/// `create_track` の引数。取り込んだ Issue はもう Track に入っているので、まだ取り込んでいない番号を
/// 指定する。
fn dot_new_track(title: &str, issue: u32) -> serde_json::Value {
    serde_json::json!({
        "title": title,
        "links": [{ "kind": "issue", "repo": "o/r", "number": issue }],
    })
}

#[tokio::test]
async fn dot_writes_run_directly_by_default() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    // 試験を動かす機械のディスクの空きが少ないと、作業を始めるのを断られる（#1600）。
    crate::start_queue::monitor(&h, crate::start_queue::ROOMY);

    // 取り込んだ作業は、もう Track になっている。
    let count = h.state().await.tracks.len();
    let created = written(&app, "create_track", serde_json::json!({ "title": "見本" })).await;
    assert_eq!(created["status"], "done");
    let track = created["track"]["id"].as_str().unwrap().to_string();
    let state = h.state().await;
    assert_eq!(state.tracks.len(), count + 1);
    assert_eq!(card_by_id(&state, &track).track.column, Column::Idea);
    // 作ったのは dot（#319）。Idea に作ったので採用の記録はない。
    let made = dot_provenance(&h, &track).await;
    assert_eq!(
        made.created_by,
        TrackActor::Dot(CoordinatorId("project-p".into()))
    );
    assert!(made.adoptions.is_empty());
    let (_, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(text.contains(&track), "dot は作った Track を読める: {text}");

    // Idea から Todo に上げる（採用する）のは利用者。bot からは、理由を添えても動かせない。
    for adopt in [
        serde_json::json!({ "track": track, "column": "todo" }),
        serde_json::json!({ "track": track, "column": "todo", "reason": "優先度が高い" }),
    ] {
        let (is_error, text) = tool(&app, "project-p", "move_track", adopt).await;
        assert!(is_error, "{text}");
    }
    // 作業中や Preview へ飛ばしても採用と同じなので、動かせない。Todo・作業中・Preview に作ることもできない。
    let to_wip = serde_json::json!({ "track": track, "column": "in_progress" });
    for column in ["in_progress", "preview"] {
        let skip = serde_json::json!({ "track": track, "column": column });
        let (is_error, text) = tool(&app, "project-p", "move_track", skip).await;
        assert!(is_error && text.contains("採用"), "{column}: {text}");
    }
    for column in ["todo", "in_progress", "preview"] {
        let new = serde_json::json!({ "title": "採用済みにしたい", "column": column });
        let (is_error, text) = tool(&app, "project-p", "create_track", new).await;
        assert!(is_error && text.contains("採用"), "{column}: {text}");
    }
    // 前の版が読めない優先度は、道具の定義に出さず、渡されても承認に回さず断る。
    for priority in ["p0", "p4"] {
        let new = serde_json::json!({ "title": "優先度", "priority": priority });
        let (is_error, text) = tool(&app, "project-p", "create_track", new).await;
        assert!(is_error && text.contains(priority), "{priority}: {text}");
    }
    let listed = mcp(&app, "project-p", "tools/list", serde_json::json!({})).await;
    let create = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "create_track")
        .unwrap();
    assert_eq!(
        create["inputSchema"]["properties"]["priority"]["enum"],
        serde_json::json!(["p1", "p2", "p3"])
    );
    // Done から開き直すのも採用と同じ。
    let done = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "済み", "column": "done" }),
    )
    .await;
    let done = done["track"]["id"].as_str().unwrap().to_string();
    for column in ["todo", "in_progress", "preview"] {
        let reopen = serde_json::json!({ "track": done, "column": column });
        let (is_error, text) = tool(&app, "project-p", "move_track", reopen).await;
        assert!(is_error && text.contains("採用"), "{column}: {text}");
    }
    assert_eq!(h.state().await.tracks.len(), count + 2);
    assert_eq!(
        card_by_id(&h.state().await, &track).track.column,
        Column::Idea
    );
    // 利用者が採用したあとの列の移動は、bot ができる。
    adopt(&h, &track, "adopt").await;
    assert_eq!(
        written(&app, "move_track", to_wip.clone()).await["status"],
        "done"
    );
    assert_eq!(
        card_by_id(&h.state().await, &track).track.column,
        Column::InProgress
    );
    assert_eq!(
        written(&app, "move_track", to_wip).await["status"],
        "unchanged"
    );

    // 作業を始められるのは、取り込んだ Issue がつながっている Track。
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start).await;
    let session = SessionId(started["session"].as_str().unwrap().into());
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    assert_eq!(spec.role, SessionRole::Work);
    // 頼んだ文のあとに、Deck での進め方（Ready にする、待つあいだはターンを終えてよい）を添える。
    let prompt = spec.prompt.clone().unwrap();
    assert!(
        prompt.starts_with("実装して\n\n［Deck での進め方］"),
        "{prompt}"
    );
    assert_eq!(spec.permission_mode.as_deref(), Some("bypassPermissions"));
    let state = h.state().await;
    let targets: Vec<_> = state
        .bindings
        .iter()
        .filter(|b| b.session == session)
        .map(|b| b.target.clone())
        .collect();
    assert!(targets.contains(&BindingTarget::Work(work_ref(1))));
    assert!(targets.contains(&BindingTarget::Track(TrackId(track.clone()))));

    let send = serde_json::json!({ "session": session.0, "text": "続けて" });
    assert_eq!(
        written(&app, "send_to_session", send).await["status"],
        "done"
    );
    assert!(h.runtime.calls().contains(&RuntimeCall::Send {
        session,
        text: "続けて".into(),
    }));
    assert!(h.state().await.attention.is_empty());
}

/// Idea の Track に足す Issue を頼んだあとで、利用者がその Track を採用したら、頼みを許可しても Issue を
/// 作らない（#299）。許可したのは採用した Track に足すことではなく、足すと bot が承認なしに始められる
/// ようになるため。
#[tokio::test]
async fn an_issue_asked_for_an_idea_track_is_not_added_once_the_track_is_adopted() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let created = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "Issue のない作業" }),
    )
    .await;
    let track = created["track"]["id"].as_str().unwrap().to_string();
    let arguments = serde_json::json!({
        "title": "設定の画面を作る", "body": "詳しく", "track": track,
    });
    let reply = written(&app, "create_issue", arguments).await;
    assert_eq!(reply["status"], "awaiting_approval");
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    adopt(&h, &track, "adopt").await;
    let _ = answer(&h, &id, allow(), "a").await;
    assert!(h.github.state().issues.is_empty(), "採用したあとは作らない");
    let told = notices(&h);
    assert!(
        told.iter().any(|(_, text)| text.contains("採用の列")),
        "{told:?}"
    );

    // 採用した Track に足すと頼み直せば、承認の問いに、bot が始められるようになることを書く。
    let more = serde_json::json!({ "title": "設定の保存", "body": "続き", "track": track });
    let reply = written(&app, "create_issue", more).await;
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    let ask = h
        .state()
        .await
        .attention
        .into_iter()
        .find(|a| a.id == id)
        .unwrap()
        .ask;
    assert!(ask.contains("承認なしに始められる"), "{ask}");
    let _: AttentionItem = read(answer(&h, &id, allow(), "b").await).await;
    assert_eq!(h.github.state().issues.len(), 1, "頼み直したものは作る");
}

#[tokio::test]
async fn dot_creates_an_issue_for_a_track_after_approval() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let created = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "Issue のない作業" }),
    )
    .await;
    let track = created["track"]["id"].as_str().unwrap().to_string();

    // 作成先は企画のリポジトリだけ。
    let outside = serde_json::json!({ "title": "T", "repo": "x/y" });
    let (is_error, _) = tool(&app, "project-p", "create_issue", outside).await;
    assert!(is_error);

    // 「Idea から Issue を作るときの設定」を保存していなければ、承認を挟む。
    let arguments = serde_json::json!({
        "title": "設定の画面を作る", "body": "詳しく", "track": track,
    });
    let reply = written(&app, "create_issue", arguments.clone()).await;
    assert_eq!(reply["status"], "awaiting_approval");
    assert!(h.github.state().issues.is_empty(), "承認までは作らない");
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    let item = h
        .state()
        .await
        .attention
        .into_iter()
        .find(|a| a.id == id)
        .unwrap();
    assert!(
        item.ask.contains("o/r に Issue「設定の画面を作る」を作り"),
        "{}",
        item.ask
    );

    let _: AttentionItem = read(answer(&h, &id, allow(), "a").await).await;
    let issues = h.github.state().issues.clone();
    assert_eq!(issues.len(), 1);
    assert!(issues[0].starts_with("詳しく"), "{issues:?}");
    let ideas = h.ideas().await;
    assert_eq!(ideas.len(), 1);
    assert_eq!(ideas[0].state, IdeaState::Promoted);
    let number = ideas[0].issue.as_ref().unwrap().number;
    let state = h.state().await;
    let card = card_by_id(&state, &track);
    let item = TrackItem::Issue(GitHubItem::new(work_ref(1).repo, number));
    assert!(
        card.track.links.iter().any(|l| l.item == item),
        "Track に付く"
    );
    assert_eq!(
        state
            .tracks
            .iter()
            .filter(|c| c.track.links.iter().any(|l| l.item == item))
            .count(),
        1,
        "渡した Track のほかに Track を作らない"
    );
    let told = notices(&h);
    assert!(told[0].1.contains("許可"), "{told:?}");

    // 付けた Issue で作業を始められる。Track はまだ Idea（利用者が採用していない）なので、始めるのは
    // 承認のあと。
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let waiting = written(&app, "start_track_session", start).await;
    assert_eq!(waiting["status"], "awaiting_approval", "{waiting}");
    let id = AttentionId(waiting["attention"].as_str().unwrap().into());
    let ask = h
        .state()
        .await
        .attention
        .into_iter()
        .find(|a| a.id == id)
        .unwrap()
        .ask;
    assert!(
        ask.contains("採用した Track（Todo・作業中・Preview）につないだ Issue ではない"),
        "{ask}"
    );
    let _: AttentionItem = read(answer(&h, &id, allow(), "b").await).await;
    assert!(
        h.runtime
            .calls()
            .iter()
            .any(|c| matches!(c, RuntimeCall::Start(_))),
        "許可したら始まる"
    );

    // 設定が自動なら、その場で作る。同じ内容は2つ作らない。
    h.set_mode(ApprovalMode::Auto, "auto").await;
    let again = written(&app, "create_issue", arguments).await;
    assert_eq!(again["status"], "done");
    assert_eq!(again["issue"]["number"], number.0);
    assert_eq!(h.github.state().issues.len(), 1);

    // 利用者が採用した Track に足す Issue は、その作業の採用でもあるので、設定が自動でも承認を挟む。
    adopt(&h, &track, "adopt").await;
    let more = serde_json::json!({
        "title": "設定の保存", "body": "続き", "track": track, "distinct_from": [number.0],
    });
    let reply = written(&app, "create_issue", more).await;
    assert_eq!(reply["status"], "awaiting_approval", "{reply}");
    assert_eq!(h.github.state().issues.len(), 1, "承認までは作らない");
}

/// Track を渡さずに作った Issue にも、その場で Track ができ、結果の track ですぐ始められる（#474）。
#[tokio::test]
async fn dot_issue_without_a_track_gets_one_at_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    h.set_mode(ApprovalMode::Auto, "auto").await;
    let arguments = serde_json::json!({ "title": "通知を減らす", "body": "詳しく" });
    let reply = written(&app, "create_issue", arguments.clone()).await;
    assert_eq!(reply["status"], "done", "{reply}");
    let track = reply["track"].as_str().expect("track を返す").to_string();
    let number = IssueNumber(reply["issue"]["number"].as_u64().unwrap() as u32);
    let state = h.state().await;
    let card = card_by_id(&state, &track);
    let item = TrackItem::Issue(GitHubItem::new(work_ref(1).repo, number));
    assert!(card.track.links.iter().any(|l| l.item == item));
    assert_eq!(card.track.column, Column::Idea);

    // 同じ内容をもう一度頼んでも、同じ Track を返し、増やさない。
    let again = written(&app, "create_issue", arguments).await;
    assert_eq!(again["track"].as_str(), Some(track.as_str()));
    assert_eq!(h.state().await.tracks.len(), state.tracks.len());

    // 返った Track で始められる（Track がまだ Idea なので、承認を待つ）。
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let waiting = written(&app, "start_track_session", start).await;
    assert_eq!(waiting["status"], "awaiting_approval", "{waiting}");

    // 同じ内容を、別の Track を渡して頼んでも、Issue をその Track に2つ目として付けない。
    let other = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "別の作業" }),
    )
    .await;
    let other = other["track"]["id"].as_str().unwrap().to_string();
    let with_track =
        serde_json::json!({ "title": "通知を減らす", "body": "詳しく", "track": other });
    let reply = written(&app, "create_issue", with_track).await;
    assert_eq!(reply["track"].as_str(), Some(track.as_str()), "{reply}");
    assert!(
        reply["warning"].as_str().unwrap().contains(&track),
        "{reply}"
    );
    let state = h.state().await;
    let holders = state
        .tracks
        .iter()
        .filter(|c| c.track.links.iter().any(|l| l.item == item))
        .count();
    assert_eq!(holders, 1, "Issue の Track は1つ");
}

/// dot の質問の答えの知らせ。
fn answer_notices(h: &Harness) -> Vec<String> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            RuntimeCall::Send { text, .. } if text.starts_with("［Deck からの答えの知らせ］") => {
                Some(text)
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn dot_asks_the_user_and_hears_the_answer() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let one = serde_json::json!({ "question": "どちら？", "options": ["A"] });
    let (is_error, _) = tool(&app, "project-p", "ask_user", one).await;
    assert!(is_error, "選択肢が1つの問いは断る");

    let arguments = serde_json::json!({
        "question": "どちらの案で進めますか", "options": ["A 案", "B 案"], "recommended": 0,
    });
    let asked = written(&app, "ask_user", arguments.clone()).await;
    assert_eq!(asked["status"], "asked");
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let again = written(&app, "ask_user", arguments).await;
    assert_eq!(
        again["attention"], asked["attention"],
        "同じ質問は増やさない"
    );
    let state = h.state().await;
    let item = state.attention.iter().find(|a| a.id == id).unwrap();
    assert_eq!(item.kind, AttentionKind::Decision);
    assert_eq!(item.options, ["A 案", "B 案"]);
    assert_eq!(item.recommended, Some(0));
    assert!(
        worker_notices(&h).is_empty(),
        "dot 自身の質問は worker の知らせにしない"
    );

    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
        reason: None,
    });
    let closed: AttentionItem = read(answer(&h, &id, pick.clone(), "c").await).await;
    assert_eq!(closed.status, AttentionStatus::Answered);
    let told = answer_notices(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("質問: どちらの案で進めますか"), "{told:?}");
    assert!(told[0].contains("選んだもの: B 案"), "{told:?}");
    // 同じ要求の繰り返しでは、送り直さない。
    let _: AttentionItem = read(answer(&h, &id, pick, "c").await).await;
    assert_eq!(answer_notices(&h).len(), 1);

    // 選択肢がなければ、自由に答える問い。
    let free = serde_json::json!({ "question": "締め切りはいつ？" });
    let asked = written(&app, "ask_user", free).await;
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let kind = h
        .state()
        .await
        .attention
        .into_iter()
        .find(|a| a.id == id)
        .unwrap()
        .kind;
    assert_eq!(kind, AttentionKind::Question);
    let text = AttentionAnswer::Text(TextAnswer {
        text: "金曜".into(),
    });
    let _: AttentionItem = read(answer(&h, &id, text, "t").await).await;
    assert!(answer_notices(&h)[1].contains("答え:\n金曜"));
}

/// 閉じた判断待ち1件。
async fn closed_item(h: &Harness, id: &AttentionId) -> AttentionItem {
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    closed
        .items
        .into_iter()
        .find(|a| &a.id == id)
        .unwrap_or_else(|| panic!("{id} が閉じていない"))
}

fn asked_id(asked: &serde_json::Value) -> AttentionId {
    AttentionId(asked["attention"].as_str().unwrap().into())
}

#[tokio::test]
async fn dot_asks_get_a_deadline_and_a_default_even_when_omitted() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let now = h.clock.now();
    let free = serde_json::json!({ "question": "締め切りはいつ？" });
    let id = asked_id(&written(&app, "ask_user", free).await);
    let state = h.state().await;
    let item = state.attention.iter().find(|a| a.id == id).unwrap();
    assert_eq!(
        item.deadline,
        Timestamp::from_unix_secs(now.unix_secs() + 24 * 60 * 60)
    );
    assert_eq!(item.on_timeout, TimeoutDefault::Hold);

    // proceed は推す選択肢のある問いだけ。範囲の外の期限も断る。
    for bad in [
        serde_json::json!({ "question": "どちら？", "options": ["A", "B"], "on_timeout": "proceed" }),
        serde_json::json!({ "question": "何？", "on_timeout": "proceed" }),
        serde_json::json!({ "question": "何？", "deadline_minutes": 0 }),
        serde_json::json!({ "question": "何？", "deadline_minutes": 43_201 }),
        serde_json::json!({ "question": "何？", "on_timeout": "allow" }),
        serde_json::json!({ "question": "何？", "premise": "" }),
    ] {
        let (is_error, text) = tool(&app, "project-p", "ask_user", bad.clone()).await;
        assert!(is_error, "{bad}: {text}");
    }

    // hold は期限を過ぎても閉じず、期限切れになるだけ。
    let hold = serde_json::json!({ "question": "どちら？", "options": ["A", "B"], "recommended": 0, "deadline_minutes": 1 });
    let id = asked_id(&written(&app, "ask_user", hold).await);
    h.advance(61);
    let state = h.state().await;
    let item = state.attention.iter().find(|a| a.id == id).unwrap();
    assert!(item.is_overdue(h.clock.now()));
    assert!(answer_notices(&h).is_empty());
}

#[tokio::test]
async fn an_unanswered_ask_proceeds_with_the_recommended_option_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let arguments = serde_json::json!({
        "question": "どちらの案で進めますか", "options": ["A 案", "B 案"], "recommended": 1,
        "deadline_minutes": 1, "on_timeout": "proceed", "high_impact": false,
        "reversibility": "instant",
    });
    let id = asked_id(&written(&app, "ask_user", arguments).await);
    h.advance(30);
    assert!(h.state().await.attention.iter().any(|a| a.id == id));

    h.advance(31);
    let closed = closed_item(&h, &id).await;
    assert_eq!(closed.status, AttentionStatus::Answered);
    assert_eq!(
        closed.answer,
        Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: None,
        }))
    );
    assert_eq!(closed.resolution, Some(AttentionResolution::Expired));
    assert_eq!(
        closed.display.unwrap().answer_summary.as_deref(),
        Some("B 案（期限切れで既定）")
    );
    let told = answer_notices(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("期限までに利用者の答えがありませんでした"),
        "{told:?}"
    );
    assert!(
        told[0].contains("既定の案（recommended）で進めてください: B 案"),
        "{told:?}"
    );

    // 後から来た利用者の答えは断り、整理をくり返しても二重に答えない。
    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    error(answer(&h, &id, pick, "late").await, ApiErrorKind::Conflict).await;
    h.advance(600);
    assert_eq!(answer_notices(&h).len(), 1);
}

/// main・費用・権限・公開にかかわるか、かかわるか分からない質問は、期限が来ても推す案に進めない（#829）。
#[tokio::test]
async fn an_ask_about_main_or_money_never_proceeds_by_its_deadline() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let ask = |extra: serde_json::Value| {
        let mut arguments = serde_json::json!({
            "question": "main にマージしますか", "options": ["する", "しない"], "recommended": 0,
            "reversibility": "instant", "deadline_minutes": 1, "on_timeout": "proceed",
        });
        for (name, value) in extra.as_object().unwrap() {
            arguments[name] = value.clone();
        }
        arguments
    };
    for extra in [
        serde_json::json!({}),
        serde_json::json!({ "high_impact": true }),
        serde_json::json!({ "high_impact": false, "impacts": [{ "cost": "約 $20" }, null] }),
    ] {
        let (is_error, refused) = tool(&app, "project-p", "ask_user", ask(extra.clone())).await;
        assert!(
            is_error && refused.contains("high_impact"),
            "{extra}: {refused}"
        );
    }

    // 前の版で開いたもの（印がない）と、期限までに戻せなくなるものは、期限を過ぎても待つ。
    let stored = |id: &str| {
        let mut item = attention(&format!("dot-ask:project-p:{id}"), AttentionKind::Decision);
        item.options = vec!["する".into(), "しない".into()];
        item.recommended = Some(0);
        item.risk = Some(RiskTier::ReversibleWrite);
        item.on_timeout = TimeoutDefault::Proceed;
        item.deadline = Some(at(h.clock.now().unix_secs() + 60));
        item
    };
    let old = stored("old");
    let mut closing = stored("closing");
    closing.high_impact = Some(false);
    closing.reversal = Some(ReversalPlan {
        reversibility: Reversibility::Windowed,
        how: Some("前の版に戻す".into()),
        until: Some(at(h.clock.now().unix_secs() + 30)),
    });
    let ids = [old.id.clone(), closing.id.clone()];
    h.emit(vec![
        DeckEvent::AttentionOpened(old),
        DeckEvent::AttentionOpened(closing),
    ]);
    h.advance(120);
    let open = open_ids(&h).await;
    assert!(ids.iter().all(|id| open.contains(id)), "{open:?}");
    assert!(answer_notices(&h).is_empty());
}

#[tokio::test]
async fn an_unanswered_ask_can_be_cancelled_and_the_dot_is_told_to_stop() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let arguments = serde_json::json!({
        "question": "本番の設定を変えてよいですか", "deadline_minutes": 5, "on_timeout": "cancel",
    });
    let id = asked_id(&written(&app, "ask_user", arguments).await);
    h.advance(5 * 60);
    let closed = closed_item(&h, &id).await;
    assert_eq!(closed.status, AttentionStatus::Dismissed);
    assert_eq!(closed.resolution, Some(AttentionResolution::Expired));
    let told = answer_notices(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("この判断が要る手順はやめてください"),
        "{told:?}"
    );
}

#[tokio::test]
async fn a_human_answer_before_the_deadline_wins() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let arguments = serde_json::json!({
        "question": "どちら？", "options": ["A", "B"], "recommended": 1,
        "deadline_minutes": 1, "on_timeout": "proceed", "high_impact": false,
        "reversibility": "instant",
    });
    let id = asked_id(&written(&app, "ask_user", arguments).await);
    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let _: AttentionItem = read(answer(&h, &id, pick.clone(), "human").await).await;
    h.advance(120);
    let closed = closed_item(&h, &id).await;
    assert_eq!(
        closed.answer,
        Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        }))
    );
    assert_eq!(closed.resolution, None);
    let told = answer_notices(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("選んだもの: A"), "{told:?}");
}

/// 応答の `superseded` の ID（`ask_user` は ID の列、`supersede_asks` は `attention` を持つものの列）。
fn superseded_ids(reply: &serde_json::Value) -> Vec<String> {
    reply["superseded"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|v| v.as_str().or(v["attention"].as_str()).unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

async fn open_ids(h: &Harness) -> Vec<AttentionId> {
    h.state()
        .await
        .attention
        .into_iter()
        .map(|a| a.id)
        .collect()
}

#[tokio::test]
async fn the_same_ask_on_another_premise_is_a_new_ask_and_keeps_the_old_one() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let ask = |premise: &str| serde_json::json!({ "question": "この PR を merge しますか", "options": ["はい", "いいえ"], "recommended": 0, "premise": premise });
    let first = written(&app, "ask_user", ask("pr/1=aaa")).await;
    let again = written(&app, "ask_user", ask("pr/1=aaa")).await;
    assert_eq!(
        asked_id(&again),
        asked_id(&first),
        "同じ前提の同じ質問は増やさない"
    );
    assert!(superseded_ids(&again).is_empty());

    // 違う PR に同じ文で聞いても、前の質問は失効させず、別の質問として開く。
    let other = written(&app, "ask_user", ask("pr/2=bbb")).await;
    assert_ne!(asked_id(&other), asked_id(&first));
    assert!(superseded_ids(&other).is_empty(), "{other}");
    assert!(other.get("superseded").is_none(), "{other}");
    let open = open_ids(&h).await;
    assert!(open.contains(&asked_id(&first)) && open.contains(&asked_id(&other)));
    let state = h.state().await;
    let new = state
        .attention
        .iter()
        .find(|a| a.id == asked_id(&other))
        .unwrap();
    assert_eq!(new.replaces, None);
    assert!(answer_notices(&h).is_empty());
}

#[tokio::test]
async fn supersede_asks_by_premise_touches_only_the_same_key() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let ask = |question: &str, premise: Option<&str>| {
        let mut arguments = serde_json::json!({ "question": question });
        if let Some(premise) = premise {
            arguments["premise"] = premise.into();
        }
        arguments
    };
    let pr1 =
        asked_id(&written(&app, "ask_user", ask("PR 1 を直しますか", Some("pr/1=aaa"))).await);
    let pr2 =
        asked_id(&written(&app, "ask_user", ask("PR 2 を直しますか", Some("pr/2=bbb"))).await);
    let plain = asked_id(&written(&app, "ask_user", ask("締め切りは？", None)).await);
    let bare = asked_id(&written(&app, "ask_user", ask("この版でよいですか", Some("ccc"))).await);

    // key=value でない premise は断る。
    for bad in ["ccc", "=x", "pr/1="] {
        let (is_error, text) = tool(
            &app,
            "project-p",
            "supersede_asks",
            serde_json::json!({ "premise": bad }),
        )
        .await;
        assert!(is_error, "{bad}: {text}");
    }
    // 同じ value なら何も失効させない。
    let same = written(
        &app,
        "supersede_asks",
        serde_json::json!({ "premise": "pr/1=aaa" }),
    )
    .await;
    assert!(superseded_ids(&same).is_empty(), "{same}");

    // pr/1 の前提が変わった。pr/2・前提のない質問・key=value でない前提の質問は残す。
    let result = written(
        &app,
        "supersede_asks",
        serde_json::json!({ "premise": "pr/1=zzz" }),
    )
    .await;
    assert_eq!(superseded_ids(&result), [pr1.0.as_str()]);
    let old = closed_item(&h, &pr1).await;
    assert_eq!(old.status, AttentionStatus::Dismissed);
    assert_eq!(old.resolution, Some(AttentionResolution::Superseded));
    assert_eq!(
        open_ids(&h).await,
        [pr2.clone(), plain.clone(), bare.clone()]
    );

    // replaces で出し直すと、前の質問を失効させ、応答の superseded に返す。
    let replaced = written(
        &app,
        "ask_user",
        serde_json::json!({ "question": "PR 2 を直しますか", "premise": "pr/2=ccc", "replaces": pr2.0 }),
    )
    .await;
    assert_eq!(superseded_ids(&replaced), [pr2.0.as_str()]);
    let state = h.state().await;
    let new = state
        .attention
        .iter()
        .find(|a| a.id == asked_id(&replaced))
        .unwrap();
    assert_eq!(new.replaces.as_ref(), Some(&pr2));
    assert_eq!(
        closed_item(&h, &pr2).await.resolution,
        Some(AttentionResolution::Superseded)
    );
    // 閉じた質問を replaces にしても、失効させるものはない。
    let again = written(
        &app,
        "ask_user",
        serde_json::json!({ "question": "PR 1 を直しますか", "premise": "pr/1=zzz", "replaces": pr1.0 }),
    )
    .await;
    assert!(superseded_ids(&again).is_empty(), "{again}");

    let (is_error, _) = tool(&app, "project-p", "supersede_asks", serde_json::json!({})).await;
    assert!(is_error, "premise も attention もなければ断る");
    let result = written(
        &app,
        "supersede_asks",
        serde_json::json!({ "attention": [plain.0] }),
    )
    .await;
    assert_eq!(superseded_ids(&result), [plain.0.as_str()]);
    // 失効させた質問は dot に知らせない。
    assert!(answer_notices(&h).is_empty());
}

#[tokio::test]
async fn asking_again_with_another_timeout_replaces_the_old_ask() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let ask = |on_timeout: &str, minutes: u32| {
        serde_json::json!({
            "question": "どちらの案で進めますか", "options": ["A 案", "B 案"], "recommended": 1,
            "deadline_minutes": minutes, "on_timeout": on_timeout, "high_impact": false,
            "reversibility": "instant",
        })
    };
    let proceed = written(&app, "ask_user", ask("proceed", 2)).await;
    let first = asked_id(&proceed);
    // 少しあとに同じ設定で聞き直しても、同じ質問のまま（期限は長さで比べる）。
    h.advance(30);
    let same = written(&app, "ask_user", ask("proceed", 2)).await;
    assert_eq!(asked_id(&same), first);
    assert!(superseded_ids(&same).is_empty());

    // hold で聞き直すと、前の proceed の質問を失効させ、hold の質問に替える。
    let held = written(&app, "ask_user", ask("hold", 2)).await;
    let second = asked_id(&held);
    assert_ne!(second, first);
    assert_eq!(superseded_ids(&held), [first.0.as_str()]);
    assert_eq!(
        closed_item(&h, &first).await.resolution,
        Some(AttentionResolution::Superseded)
    );
    let state = h.state().await;
    let item = state.attention.iter().find(|a| a.id == second).unwrap();
    assert_eq!(item.on_timeout, TimeoutDefault::Hold);
    assert_eq!(item.replaces.as_ref(), Some(&first));
    // 前の proceed の期限を過ぎても、既定の案では進めない。
    h.advance(3 * 60);
    assert!(open_ids(&h).await.contains(&second));
    assert!(answer_notices(&h).is_empty());

    // 期限の長さだけを変えても、出し直す。
    let longer = written(&app, "ask_user", ask("hold", 60)).await;
    assert_eq!(superseded_ids(&longer), [second.0.as_str()]);
    assert_eq!(open_ids(&h).await, [asked_id(&longer)]);
}

#[tokio::test]
async fn a_dot_cannot_replace_or_supersede_what_is_not_its_own_ask() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let mine = asked_id(
        &written(
            &app,
            "ask_user",
            serde_json::json!({ "question": "締め切りは？", "premise": "pr/1=aaa" }),
        )
        .await,
    );
    let coordinator = mine.0.split(':').nth(1).unwrap().to_string();
    // ほかの dot の開いた質問（同じ key の前提）、この dot の「使っていいよ」の頼み、bot の書き込みの
    // 承認、作業セッションの権限の確認。
    let mut theirs = attention("dot-ask:coordinator-other:1-2", AttentionKind::Question);
    theirs.premise = Some("pr/1=old".into());
    let others = [
        theirs,
        attention(
            &format!("dot-go:{coordinator}:1-2"),
            AttentionKind::Decision,
        ),
        attention("dot-write:1-2", AttentionKind::Permission),
        attention("a-9", AttentionKind::Permission),
    ];
    let ids: Vec<AttentionId> = others.iter().map(|a| a.id.clone()).collect();
    h.emit(others.into_iter().map(DeckEvent::AttentionOpened).collect());
    for id in &ids {
        assert!(open_ids(&h).await.contains(id), "{id}");
        let (is_error, text) = tool(
            &app,
            "project-p",
            "ask_user",
            serde_json::json!({ "question": "何？", "replaces": id.0 }),
        )
        .await;
        assert!(is_error, "{id}: {text}");
    }
    let result = written(
        &app,
        "supersede_asks",
        serde_json::json!({ "attention": ids.iter().map(|id| id.0.clone()).collect::<Vec<_>>() }),
    )
    .await;
    assert!(superseded_ids(&result).is_empty(), "{result}");
    // 同じ key の前提でも、ほかの dot の質問には触らない。
    let result = written(
        &app,
        "supersede_asks",
        serde_json::json!({ "premise": "pr/1=new" }),
    )
    .await;
    assert_eq!(superseded_ids(&result), [mine.0.as_str()]);
    let open = open_ids(&h).await;
    for id in &ids {
        assert!(open.contains(id), "{id} が閉じた");
    }
}

/// bot が承認なしに始めるのは、利用者が Deck で採用した Track（Todo・作業中・Preview）の Issue だけ
/// （#299）。公開のリポジトリでは、だれでも Issue を立てられるため。企画の設定が自動でも、Track が
/// Idea なら承認を挟む。GitHub の「採用」ラベルは見ない。
#[tokio::test]
async fn the_dot_starts_unadopted_issues_only_after_approval() {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    for kind in [DotWriteKind::StartSession, DotWriteKind::SendMessage] {
        set_mode(&h, kind, ApprovalMode::Auto, &format!("auto-{kind:?}")).await;
    }
    // ラベルが付いていても、Track が Idea のままなら承認を待つ。
    assert!(
        h.works.lock().unwrap().works[0]
            .tags
            .contains(&Tag("採用".into()))
    );
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let waiting = written(&app, "start_track_session", start.clone()).await;
    assert_eq!(waiting["status"], "awaiting_approval", "{waiting}");
    assert!(
        !h.runtime
            .calls()
            .iter()
            .any(|c| matches!(c, RuntimeCall::Start(_))),
        "承認までは始めない"
    );
    // 利用者が Todo に上げれば、ラベルがなくてもその場で始まる。
    h.works.lock().unwrap().works[0].tags.clear();
    h.service.poll_works().unwrap();
    adopt(&h, &track, "adopt").await;
    let started = written(&app, "start_track_session", start).await;
    assert!(started["session"].is_string(), "{started}");
}

#[tokio::test]
async fn phone_flag_lets_the_dot_start_work_and_the_dot_can_ask_for_it() {
    // 携帯のない設定では頼めない。
    let (_, app) = new_project_dot_harness(MemoryStore::default()).await;
    let reason = serde_json::json!({ "reason": "#1 の続きを夜のうちに進めたい" });
    let (is_error, text) = tool(&app, "project-p", "request_go_ahead", reason.clone()).await;
    assert!(is_error && text.contains("携帯"), "{text}");

    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    // 試験を動かす機械のディスクの空きが少ないと、作業を始めるのを断られる（#1600）。
    crate::start_queue::monitor(&h, crate::start_queue::ROOMY);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    let go_ahead =
        async || written(&app, "deck_state", serde_json::json!({})).await["go_ahead"].clone();
    let (is_error, _) = tool(
        &app,
        "project-p",
        "request_go_ahead",
        serde_json::json!({ "reason": " " }),
    )
    .await;
    assert!(is_error, "理由のない頼みは断る");

    // 新しい企画は作業を始めるのに承認が要る。印が下りている間はそのまま（Track は利用者が採用した）。
    let track = card_of(&h.state().await, 1).track.id.0;
    adopt(&h, &track, "adopt").await;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    assert_eq!(
        written(&app, "start_track_session", start.clone()).await["status"],
        "awaiting_approval"
    );
    assert_eq!(go_ahead().await, false);

    // dot が頼むと、選択肢つきの判断待ちになる。同じ dot の頼みは増やさない。
    let asked = written(&app, "request_go_ahead", reason.clone()).await;
    assert_eq!(asked["status"], "asked");
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let again = written(&app, "request_go_ahead", reason.clone()).await;
    assert_eq!(again["attention"], asked["attention"]);
    let state = h.state().await;
    let item = state.attention.iter().find(|a| a.id == id).unwrap();
    assert_eq!(item.kind, AttentionKind::Decision);
    assert_eq!(
        item.options,
        ["使っていいよ（スマホの印を ON）", "今はやめておく"]
    );
    // 1つ選択の決めてほしいことでも、以後の許しを与える頼みなので、画面は1タップで送らない。
    assert!(!item.display.as_ref().unwrap().one_tap);
    assert!(
        item.ask.contains("#1 の続きを夜のうちに進めたい"),
        "{}",
        item.ask
    );
    assert!(
        worker_notices(&h).is_empty(),
        "dot 自身の頼みは worker の知らせにしない"
    );

    // 断ると、印は下りたまま。
    let no = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
        reason: None,
    });
    let _: AttentionItem = read(answer(&h, &id, no, "no").await).await;
    assert!(answer_notices(&h)[0].contains("今はやめておく"));
    let list: DeviceList = read(h.get("/v2/devices").await).await;
    assert!(!list.go_ahead);

    // 利用者がトグルで印を立てると、開いている頼みも「使っていいよ」で閉じる。
    let asked = written(&app, "request_go_ahead", reason.clone()).await;
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let on = SetDeviceAvailableRequest { available: true };
    let off = SetDeviceAvailableRequest { available: false };
    read::<Device>(h.post("/v2/devices/iphone/available", &on).await).await;
    assert!(
        h.state().await.attention.iter().all(|a| a.id != id),
        "頼みは閉じる"
    );
    assert!(answer_notices(&h)[1].contains("ON になりました"));
    assert_eq!(go_ahead().await, true);
    let list: DeviceList = read(h.get("/v2/devices").await).await;
    assert!(list.go_ahead);
    assert_eq!(
        written(&app, "request_go_ahead", reason.clone()).await["status"],
        "already_on"
    );

    // 印が立っている間は、承認を待たずに作業を始める。
    let started = written(&app, "start_track_session", start.clone()).await;
    assert!(started["session"].is_string(), "{started}");

    // 「使っていいよ」を選ぶと、携帯の印が立つ。
    read::<Device>(h.post("/v2/devices/iphone/available", &off).await).await;
    assert_eq!(go_ahead().await, false);
    let asked = written(&app, "request_go_ahead", reason).await;
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    // dot がターンの途中なら、知らせはターンが終わってから送る。
    let dot = h
        .runtime
        .calls()
        .into_iter()
        .find_map(|c| match c {
            RuntimeCall::Send { session, text }
                if text.starts_with("［Deck からの答えの知らせ］") =>
            {
                Some(session)
            }
            _ => None,
        })
        .unwrap();
    h.owned_state(&dot, SessionState::Working, SessionRole::Coordinator);
    let yes = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let _: AttentionItem = read(answer(&h, &id, yes, "yes").await).await;
    assert_eq!(go_ahead().await, true);
    assert_eq!(answer_notices(&h).len(), 2, "ターンの途中には送らない");
    h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
    h.service.tick_coordinators();
    assert_eq!(answer_notices(&h).len(), 3);
    assert!(answer_notices(&h)[2].contains("ON になりました"));
}

/// worker の節目の知らせの先頭。
const WORKER_NOTICE: &str = "［Deck からの作業の知らせ］";

/// dot の会話に届いた worker の知らせ。
fn worker_notices(h: &Harness) -> Vec<String> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            RuntimeCall::Send { text, .. } if text.starts_with(WORKER_NOTICE) => Some(text),
            _ => None,
        })
        .collect()
}

fn worker_turn(session: &SessionId, is_error: bool) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: session.clone(),
        turn_id: None,
        is_error,
        stop_reason: is_error.then(|| "error_during_execution".into()),
        duration_ms: 1,
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cost_usd: 0.0,
        },
        models: Vec::new(),
    })
}

#[tokio::test]
async fn dot_hears_from_the_workers_it_started_and_reads_them() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({
        "track": track, "prompt": "実装して", "model": "opus", "effort": "high",
    });
    let started = written(&app, "start_track_session", start).await;
    let worker = SessionId(started["session"].as_str().unwrap().into());
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    assert_eq!(spec.model.as_deref(), Some("opus"));
    assert_eq!(spec.effort, Some(Effort::High));
    let bad = serde_json::json!({ "track": track, "prompt": "x", "model": "-x" });
    let (is_error, _) = tool(&app, "project-p", "start_track_session", bad).await;
    assert!(is_error, "モデルの指定は確かめる");

    // 利用者が自分で始めた作業は、dot に知らせない。
    let own = h.start(SessionRole::Work, "own").await.session.id;
    h.emit(vec![worker_turn(&own, false)]);
    assert!(worker_notices(&h).is_empty());

    // 会話の名前は外から決まるので、Deck の文に見せかけられない（#1659）。
    let sessions = h.state().await.sessions;
    let mut named = sessions.into_iter().find(|s| s.id == worker).unwrap();
    named.name = Some(TRICKY_TITLE.into());
    h.emit(vec![DeckEvent::SessionUpdated(named)]);

    // dot が始めた作業のターンの終わりは、最後の返答を添えて知らせる。
    h.emit(vec![
        DeckEvent::MessageAppended(message(&worker.0, 100, vec![text_block("PR を作りました")])),
        worker_turn(&worker, false),
    ]);
    let notices = worker_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("ターンを終えました"), "{}", notices[0]);
    assert_title_kept_inside(&notices[0]);
    assert!(notices[0].contains("PR を作りました"));
    assert!(notices[0].contains("o/r#1"));
    assert!(notices[0].contains("利用者の新しい依頼ではありません"));

    // 利用者の判断待ちは、答えられるのが利用者だけなので送らず、数だけ覚える。
    let mut ask = attention("permission:w1", AttentionKind::Permission);
    ask.session = Some(worker.clone());
    ask.ask = "Bash: rm -rf target".into();
    h.emit(vec![DeckEvent::AttentionOpened(ask)]);
    assert_eq!(worker_notices(&h).len(), 1, "判断待ちでは bot を起こさない");

    // 失敗は知らせる。送らなかった判断待ちの数を、終わりに1行で添える。
    h.emit(vec![worker_turn(&worker, true)]);
    let notices = worker_notices(&h);
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[1].contains("失敗しました（error_during_execution）"));
    assert!(!notices[1].contains("判断を待っています"));
    assert!(
        notices[1].ends_with(
            "［Deck が bot に送らなかった、その間の動き］作業の判断待ち（利用者が答える） 1 件。\
             どれも対応は要りません。中身は read_session と deck_state で読めます。"
        ),
        "{}",
        notices[1]
    );

    // 覚えた対応は、再起動しても残るようにファイルに置く。
    let saved = std::fs::read_to_string(h.home.path().join("coordinators/workers.json")).unwrap();
    assert!(saved.contains(&worker.0) && saved.contains("project-p"));

    // dot は worker の会話を読める。受け持ちの外のセッションは読めない。
    let arguments = serde_json::json!({ "session": worker.0, "limit": 5 });
    let (is_error, text) = tool(&app, "project-p", "read_session", arguments).await;
    assert!(!is_error, "{text}");
    let page: serde_json::Value = serde_json::from_str(&text).unwrap();
    let texts: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap().to_string())
        .collect();
    assert!(texts.iter().any(|t| t == "PR を作りました"), "{texts:?}");
    let chat = h.start(SessionRole::Chat, "c").await.session.id;
    for binding in h.state().await.bindings {
        if binding.session == chat {
            let request = BindingRequest {
                binding,
                idempotency_key: key("unbind"),
            };
            let _: WorkBinding = read(h.post("/v2/bindings/remove", &request).await).await;
        }
    }
    let outside = serde_json::json!({ "session": chat.0 });
    let (is_error, _) = tool(&app, "project-p", "read_session", outside.clone()).await;
    assert!(is_error, "企画の dot は紐づけのないセッションを読めない");
    let (is_error, text) = tool(&app, "global", "read_session", outside).await;
    assert!(!is_error, "全体の dot は読める: {text}");
}

#[tokio::test]
async fn manual_dot_writes_do_nothing_without_permission() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start.clone()).await;
    let session = started["session"].as_str().unwrap().to_string();
    for (index, kind) in DotWriteKind::ALL.into_iter().enumerate() {
        set_mode(&h, kind, ApprovalMode::Manual, &format!("m{index}")).await;
    }
    assert_eq!(h.state().await.dot_approvals[0].manual, DotWriteKind::ALL);

    let requests = [
        ("create_track", serde_json::json!({ "title": "2つ目" })),
        (
            "move_track",
            serde_json::json!({ "track": track, "column": "done" }),
        ),
        ("start_track_session", start),
        (
            "send_to_session",
            serde_json::json!({ "session": session, "text": "続けて" }),
        ),
    ];
    let before = h.state().await;
    let calls = agent_calls(&h);
    let unchanged = async || {
        let state = h.state().await;
        // 判断待ちの数や並びはカードに出るので、保存した Track だけを比べる。
        assert_eq!(records(&state), records(&before));
        // 結果を知らせるために dot の会話が始まると、企画への紐づけが増える。
        let works = |bindings: &[WorkBinding]| {
            bindings
                .iter()
                .filter(|b| !matches!(b.target, BindingTarget::Project(_)))
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(works(&state.bindings), works(&before.bindings));
        assert_eq!(agent_calls(&h), calls);
    };

    let mut asked = Vec::new();
    for (name, arguments) in &requests {
        let reply = written(&app, name, arguments.clone()).await;
        assert_eq!(reply["status"], "awaiting_approval", "{name}");
        // 同じ内容をもう一度頼んでも、判断待ちは増えない。
        let again = written(&app, name, arguments.clone()).await;
        assert_eq!(again["attention"], reply["attention"]);
        asked.push(AttentionId(reply["attention"].as_str().unwrap().into()));
    }
    unchanged().await;
    let state = h.state().await;
    assert_eq!(state.attention.len(), 4);
    for ((item, (name, _)), kind) in state.attention.iter().zip(&requests).zip(DotWriteKind::ALL) {
        assert_eq!(item.kind, AttentionKind::Permission);
        // リスクの段階を添えるが、dot の書き込みは段階の設定で自動に答えない。
        assert_eq!(item.risk, Some(kind.risk()), "{name}");
        assert_eq!(item.by_policy, None, "{name}");
        let permission = item.permission.as_ref().unwrap();
        assert_eq!(permission.tool_name, format!("mcp__deck__{name}"));
        assert_eq!(permission.truncation, None, "全文を見せる");
        let display = item.display.as_ref().unwrap();
        assert_eq!(display.title, item.ask);
        assert!(!display.can_remember);
        assert!(!display.one_tap, "{name}");
    }
    assert!(
        state.attention[0]
            .permission
            .as_ref()
            .unwrap()
            .input_preview
            .contains("2つ目")
    );

    // 権限の確認には、allow か deny でしか答えられない。「以後も許可」はない。
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    error(
        answer(&h, &asked[0], dismiss, "dismiss").await,
        ApiErrorKind::Invalid,
    )
    .await;
    let remember = AttentionAnswer::Allow(AllowAnswer {
        remember: true,
        edited_input: None,
        edited_risk: None,
    });
    error(
        answer(&h, &asked[0], remember, "remember").await,
        ApiErrorKind::Invalid,
    )
    .await;
    unchanged().await;
    assert_eq!(h.state().await.attention.len(), 4);

    // 断ると、何も変わらずに閉じる。閉じたものは、あとから許可できない。
    for (index, id) in asked.iter().enumerate() {
        let item: AttentionItem = read(answer(&h, id, deny(), &format!("deny{index}")).await).await;
        assert_eq!(item.status, AttentionStatus::Answered);
        let summary = item.display.and_then(|d| d.answer_summary);
        assert!(summary.is_some_and(|s| s.starts_with("拒否")));
    }
    unchanged().await;
    assert!(h.state().await.attention.is_empty());
    error(
        answer(&h, &asked[0], allow(), "late").await,
        ApiErrorKind::Conflict,
    )
    .await;
    unchanged().await;

    // 前の会話が送信を待っているだけなら、改めて頼んだ開始は許可できる（動いている作業には重ねない、#2194）。
    move_session(&h, &session, SessionState::Idle).await;
    h.clock.0.fetch_add(60, Ordering::SeqCst);

    // 改めて頼んで許可すると、行われる。同じ鍵の再送では2回行わない。
    for (index, (name, arguments)) in requests.iter().enumerate() {
        let reply = written(&app, name, arguments.clone()).await;
        let id = AttentionId(reply["attention"].as_str().unwrap().into());
        for _ in 0..2 {
            let _: AttentionItem =
                read(answer(&h, &id, allow(), &format!("allow{index}")).await).await;
        }
    }
    let state = h.state().await;
    assert!(state.attention.is_empty());
    assert_eq!(state.tracks.len(), before.tracks.len() + 1);
    assert_eq!(card_by_id(&state, &track).track.column, Column::Done);
    assert_eq!(agent_calls(&h), (calls.0 + 1, calls.1 + 1));
    // 承認を挟んで作った Track も、作ったのは頼んだ dot（#319）。
    let made = state
        .tracks
        .iter()
        .find(|card| !before.tracks.iter().any(|b| b.track.id == card.track.id))
        .unwrap();
    assert_eq!(
        dot_provenance(&h, &made.track.id.0).await.created_by,
        TrackActor::Dot(CoordinatorId("project-p".into()))
    );
}

/// 本物の CLI の出来事の代わりに、会話の状態だけを変える。始めた時刻は残す。
async fn move_session(h: &Harness, id: &str, state: SessionState) {
    let sessions = h.state().await.sessions;
    let mut moved = sessions.into_iter().find(|s| s.id.0 == id).unwrap();
    moved.state = state;
    h.emit(vec![DeckEvent::SessionUpdated(moved)]);
}

/// 開始の承認だけが「手動」の dot。
async fn manual_starts() -> (Harness, Router) {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "m").await;
    (h, app)
}

async fn start_args(h: &Harness, issue: u32, prompt: &str) -> serde_json::Value {
    let track = card_of(&h.state().await, issue).track.id.0;
    serde_json::json!({ "track": track, "prompt": prompt })
}

async fn ask_start(
    h: &Harness,
    app: &Router,
    issue: u32,
    prompt: &str,
) -> (AttentionId, serde_json::Value) {
    let args = start_args(h, issue, prompt).await;
    let reply = written(app, "start_track_session", args).await;
    assert_eq!(reply["status"], "awaiting_approval", "{reply}");
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    (id, reply)
}

fn start_prompts(h: &Harness) -> Vec<String> {
    let calls = h.runtime.calls().into_iter();
    calls
        .filter_map(|call| match call {
            RuntimeCall::Start(spec) => spec.prompt,
            _ => None,
        })
        .filter(|prompt| prompt.contains("指示"))
        .collect()
}

#[tokio::test]
async fn a_start_asked_again_replaces_the_open_approval() {
    let (h, app) = manual_starts().await;
    let (old, _) = ask_start(&h, &app, 1, "古い指示").await;
    let (other, _) = ask_start(&h, &app, 2, "別の作業の指示").await;
    let (new, reply) = ask_start(&h, &app, 1, "新しい指示").await;
    assert_eq!(reply["superseded"], serde_json::json!([old.0]));

    // 開いているのは、別の Track の開始と、新しい頼みだけ。
    let mut open = open_ids(&h).await;
    open.sort_by(|a, b| a.0.cmp(&b.0));
    let mut kept = vec![other, new.clone()];
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(open, kept);
    let closed = closed_item(&h, &old).await;
    assert_eq!(closed.resolution, Some(AttentionResolution::Superseded));
    let summary = closed.display.and_then(|d| d.answer_summary).unwrap();
    assert!(summary.contains("出し直した"), "{summary}");

    // 古い承認を許可しても、古い指示では始まらない。
    error(
        answer(&h, &old, allow(), "old").await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(start_prompts(&h).is_empty());
    let _: AttentionItem = read(answer(&h, &new, allow(), "new").await).await;
    let started = start_prompts(&h);
    assert_eq!(started.len(), 1, "{started:?}");
    assert!(started[0].starts_with("新しい指示"), "{started:?}");
}

#[tokio::test]
async fn a_start_that_passes_without_approval_closes_the_older_approval() {
    let (h, app) = manual_starts().await;
    let (old, _) = ask_start(&h, &app, 1, "古い指示").await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "a").await;
    let args = start_args(&h, 1, "新しい指示").await;
    let started = written(&app, "start_track_session", args).await;
    assert_eq!(started["status"], "done", "{started}");
    let closed = closed_item(&h, &old).await;
    assert_eq!(closed.resolution, Some(AttentionResolution::Superseded));
}

#[tokio::test]
async fn an_allowed_start_is_not_run_beside_the_same_work_already_at_work() {
    let (h, app) = manual_starts().await;
    let (id, _) = ask_start(&h, &app, 1, "bot の指示").await;
    // 承認を待つ間に、利用者が同じ作業を始める。
    let works = h.state().await.works;
    let work = works.into_iter().find(|w| w.work.issue.0 == 1).unwrap();
    let request = StartSessionRequest {
        role: SessionRole::Work,
        target: BindingTarget::Work(work.work),
        prompt: Some("利用者が始める".into()),
        model: None,
        effort: None,
        provider: None,
        idempotency_key: key("by-user"),
    };
    let response: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let session = response.session.id.0;
    for (state, k) in [(SessionState::Working, "w"), (SessionState::Idle, "i")] {
        move_session(&h, &session, state).await;
        error(answer(&h, &id, allow(), k).await, ApiErrorKind::Conflict).await;
    }
    assert!(start_prompts(&h).iter().all(|p| !p.contains("bot の指示")));
    assert_eq!(open_ids(&h).await, [id]);
}

#[tokio::test]
async fn dot_approval_is_chosen_per_write_and_can_return_to_auto() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let approval = set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Manual, "a").await;
    assert_eq!(approval.manual, [DotWriteKind::MoveTrack]);
    let rev = h.state().await.rev;
    set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Manual, "b").await;
    assert_eq!(h.state().await.rev, rev, "同じ設定は記録しない");

    // 移動だけが承認を挟む。
    let created = written(&app, "create_track", serde_json::json!({ "title": "T" })).await;
    assert_eq!(created["status"], "done");
    let track = created["track"]["id"].clone();
    adopt(&h, track.as_str().unwrap(), "adopt").await;
    let to_todo = serde_json::json!({ "track": track, "column": "in_progress" });
    let reply = written(&app, "move_track", to_todo.clone()).await;
    assert_eq!(reply["status"], "awaiting_approval");

    let approval = set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Auto, "c").await;
    assert!(approval.manual.is_empty());
    assert!(h.state().await.dot_approvals.is_empty());
    assert_eq!(h.state().await.attention.len(), 1, "出した承認待ちは残る");
    assert_eq!(written(&app, "move_track", to_todo).await["status"], "done");

    let unknown = SetDotApprovalRequest {
        project: ProjectId("none".into()),
        kind: DotWriteKind::MoveTrack,
        mode: ApprovalMode::Manual,
        idempotency_key: key("d"),
    };
    error(
        h.post("/v2/dot-approvals", &unknown).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn the_dot_cannot_adopt_an_idea_and_leaves_its_move_reason_in_the_thread() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let created = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "採用候補" }),
    )
    .await;
    let track = created["track"]["id"].as_str().unwrap().to_string();
    // 列の移動を「手動」にしていても、Idea から Todo へは判断待ちにもせず断る（決めるのは利用者）。
    set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Manual, "m").await;
    let adopt = serde_json::json!({ "track": track, "column": "todo", "reason": "目標に直結する" });
    let (is_error, text) = tool(&app, "project-p", "move_track", adopt).await;
    assert!(is_error, "{text}");
    let state = h.state().await;
    assert!(state.attention.is_empty());
    assert_eq!(card_by_id(&state, &track).track.column, Column::Idea);

    // ほかの列への移動（ここでは Done へ）は、理由を Track のスレッドに書く。
    set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Auto, "a").await;
    let done = serde_json::json!({
        "track": track,
        "column": "done",
        "reason": "  利用者に\n頼まれた  ",
    });
    assert_eq!(written(&app, "move_track", done).await["status"], "done");
    let threads: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    let thread = threads
        .threads
        .iter()
        .find(|t| t.anchor.channel == ChannelRef::Track(TrackId(track.clone())))
        .expect("Track のスレッドができる");
    let page: ThreadPage = read(h.get(&format!("/v2/threads/{}", thread.id.0)).await).await;
    let [post] = page.posts.as_slice() else {
        panic!("理由は1件: {:?}", page.posts);
    };
    assert!(
        post.body.starts_with("bot が列を「Idea」から「"),
        "{}",
        post.body
    );
    assert!(
        post.body.ends_with("に動かした：利用者に 頼まれた"),
        "{}",
        post.body
    );

    // 長すぎる理由は断る。
    let long = serde_json::json!({ "track": track, "column": "idea", "reason": "あ".repeat(301) });
    let (is_error, text) = tool(&app, "project-p", "move_track", long).await;
    assert!(is_error, "{text}");
}

/// 書き込みどうしが待ち合って止まると、`#[tokio::test]` は終わるときに止まったスレッドを待ち続ける。
/// 止まったことを失敗として出せるように、時間を切り、残ったスレッドは待たずに捨てる。
fn must_return(scenario: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let ended = runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(30), scenario).await
    });
    runtime.shutdown_background();
    assert!(ended.is_ok(), "Deck の書き込みが止まったまま返らない");
}

#[test]
fn a_reasoned_move_of_a_track_with_a_thread_does_not_stop_later_writes() {
    must_return(async {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let created = written(&app, "create_track", serde_json::json!({ "title": "候補" })).await;
        let track = created["track"]["id"].as_str().unwrap().to_string();
        let thread_of = || async {
            let threads: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
            let found = threads
                .threads
                .iter()
                .find(|t| t.anchor.channel == ChannelRef::Track(TrackId(track.clone())))
                .expect("Track のスレッドがある");
            format!("/v2/threads/{}", found.id.0)
        };
        let move_to = |column: &str, reason: &str| {
            let arguments =
                serde_json::json!({ "track": track, "column": column, "reason": reason });
            let app = app.clone();
            async move { written(&app, "move_track", arguments).await }
        };

        // 1回目は節目のスレッドを作り、2回目からはそのスレッドに書き足す。時計は進めないので、
        // 同じ秒に続けて動かしても理由が抜けないことも見る。
        assert_eq!(move_to("done", "1回目").await["status"], "done");
        let thread = thread_of().await;
        assert_eq!(move_to("idea", "2回目").await["status"], "done");

        // 利用者の投稿と重なっても、投稿の番号は重ならず、抜けもない。
        let posts_path = format!("{thread}/posts");
        let post = |n: usize| {
            let request = AddTextPostRequest {
                idempotency_key: IdempotencyKey(format!("post-{n}")),
                body: format!("投稿{n}"),
                author: None,
            };
            let (h, path) = (&h, &posts_path);
            async move { read::<ThreadPost>(h.post(path, &request).await).await }
        };
        let (moved, ..) = tokio::join!(move_to("done", "3回目"), post(1), post(2), post(3));
        assert_eq!(moved["status"], "done");

        let page: ThreadPage = read(h.get(&thread).await).await;
        assert_eq!(
            page.posts.iter().map(|p| p.pos).collect::<Vec<_>>(),
            (0..6).collect::<Vec<_>>()
        );
        for reason in ["1回目", "2回目", "3回目"] {
            let told = page.posts.iter().filter(|p| p.body.ends_with(reason));
            assert_eq!(told.count(), 1, "{reason}: {:?}", page.posts);
        }

        // そのあとの bot の書き込みも通る。
        let after = written(&app, "create_track", serde_json::json!({ "title": "次" })).await;
        assert_eq!(after["status"], "done");
    });
}

/// Track のスレッドの投稿の文。スレッドは1本までのことも見る。
pub(crate) async fn track_posts(h: &Harness, track: &str) -> Vec<String> {
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    let mut threads = list
        .threads
        .iter()
        .filter(|t| t.anchor.channel == ChannelRef::Track(TrackId(track.into())));
    let Some(thread) = threads.next() else {
        return Vec::new();
    };
    assert_eq!(threads.next(), None, "Track のスレッドは1本");
    let page: ThreadPage = read(h.get(&format!("/v2/threads/{}", thread.id.0)).await).await;
    page.posts.into_iter().map(|post| post.body).collect()
}

/// 列の移動に承認が要る企画で、採用した #1 を `to` へ動かす承認を頼む。Track と承認待ちの ID を返す。
async fn asked_move(h: &Harness, app: &Router, to: &str, reason: &str) -> (String, AttentionId) {
    let manual = format!("manual:{reason}");
    set_mode(h, DotWriteKind::MoveTrack, ApprovalMode::Manual, &manual).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let arguments = serde_json::json!({ "track": track, "column": to, "reason": reason });
    let reply = written(app, "move_track", arguments).await;
    assert_eq!(reply["status"], "awaiting_approval", "{reply}");
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    (track, id)
}

/// 利用者が画面で許可した移動の理由は、直した文で、Track のスレッドに1件だけ残る。同じ答えの再送や、次の回では
/// 増えない。断った移動の理由は残さない（#1210）。
#[test]
fn the_reason_of_a_move_allowed_on_the_screen_is_left_once() {
    must_return(async {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let progress = || h.service.advance_track_progress().unwrap();
        progress();
        let (track, id) = asked_move(&h, &app, "in_progress", "断られる").await;
        let _: AttentionItem = read(answer(&h, &id, deny(), "deny").await).await;
        progress();
        assert_eq!(track_posts(&h, &track).await, [""; 0]);

        // スレッドがないときと、もうあるときの両方を見る。
        let mut left = Vec::new();
        for (n, (from, to, to_name)) in [
            ("Todo", "in_progress", "WIP"),
            ("WIP", "preview", "Preview"),
        ]
        .into_iter()
        .enumerate()
        {
            let (_, id) = asked_move(&h, &app, to, "出した理由").await;
            let shown = h.state().await.attention[0].permission.clone().unwrap();
            let edited = shown.input_preview.replace("出した理由", "直した 理由");
            let allow = AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: Some(edited),
                edited_risk: None,
            });
            for _ in 0..2 {
                let _: AttentionItem =
                    read(answer(&h, &id, allow.clone(), &format!("allow{n}")).await).await;
                progress();
            }
            left.push(format!(
                "bot が列を「{from}」から「{to_name}」に動かした：直した 理由"
            ));
            assert_eq!(track_posts(&h, &track).await, left);
        }

        // 承認の要らない移動の理由も、今までどおり1件。
        set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Auto, "auto").await;
        let arguments = serde_json::json!({ "track": track, "column": "todo", "reason": "戻す" });
        assert_eq!(
            written(&app, "move_track", arguments).await["status"],
            "done"
        );
        progress();
        left.push("bot が列を「Preview」から「Todo」に動かした：戻す".into());
        assert_eq!(track_posts(&h, &track).await, left);

        // bot を止めている間に利用者が許可した移動の理由も残す。
        let (_, id) = asked_move(&h, &app, "in_progress", "停止中").await;
        crate::bot_control::pause(&h.service);
        let _: AttentionItem = read(answer(&h, &id, allow(), "paused").await).await;
        progress();
        left.push("bot が列を「Todo」から「WIP」に動かした：停止中".into());
        assert_eq!(track_posts(&h, &track).await, left);
    });
}

/// 移動の承認待ちは期限では閉じない。おやすみモードで Deck が許可した移動の理由も、1件だけ残る（#1210）。
#[test]
fn the_reason_of_a_move_allowed_at_night_is_left_once() {
    must_return(async {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        h.service.advance_track_progress().unwrap();
        let (track, id) = asked_move(&h, &app, "in_progress", "夜の理由").await;
        h.advance(30 * 24 * 3600);
        h.service.advance_track_progress().unwrap();
        assert_eq!(h.state().await.attention[0].id, id, "期限では答えない");
        assert_eq!(track_posts(&h, &track).await, [""; 0]);

        crate::overnight::night_until(&h, T0 + 30 * 24 * 3600 + 8 * 3600);
        h.advance(60);
        assert_eq!(
            card_of(&h.state().await, 1).track.column,
            Column::InProgress
        );
        for _ in 0..2 {
            h.advance(60);
            h.service.advance_track_progress().unwrap();
        }
        assert_eq!(
            track_posts(&h, &track).await,
            ["bot が列を「Todo」から「WIP」に動かした：夜の理由"]
        );
    });
}

/// 理由を書けなければ、書けるようになった回に1件だけ書く。書く前に Deck が終わるときは、終わる前に書く（#1210）。
#[test]
fn a_reason_not_written_yet_survives_a_failure_and_a_stop() {
    must_return(async {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        let open = || SqliteStore::open(location.clone()).unwrap();
        let raw = |sql: &str| {
            let db = rusqlite::Connection::open(&location.database).unwrap();
            db.execute_batch(sql).unwrap();
        };
        let (h, app) = dot_harness(open()).await;
        h.service.advance_track_progress().unwrap();
        let (track, id) = asked_move(&h, &app, "in_progress", "1回目").await;
        raw("CREATE TRIGGER full BEFORE INSERT ON thread_posts
             BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;");
        let _: AttentionItem = read(answer(&h, &id, allow(), "a1").await).await;
        h.service.advance_track_progress().unwrap();
        assert_eq!(track_posts(&h, &track).await, [""; 0]);
        raw("DROP TRIGGER full;");
        for _ in 0..2 {
            h.service.advance_track_progress().unwrap();
        }
        let mut left = vec!["bot が列を「Todo」から「WIP」に動かした：1回目".to_owned()];
        assert_eq!(track_posts(&h, &track).await, left);

        let (_, id) = asked_move(&h, &app, "preview", "2回目").await;
        let _: AttentionItem = read(answer(&h, &id, allow(), "a2").await).await;
        h.service.shutdown();
        drop(h);
        let h = harness_with(open());
        h.service.advance_track_progress().unwrap();
        left.push("bot が列を「WIP」から「Preview」に動かした：2回目".into());
        assert_eq!(track_posts(&h, &track).await, left);
    });
}

#[tokio::test]
async fn a_track_moved_while_waiting_is_not_moved_back_by_permission() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    adopt(&h, &track, "adopt").await;
    set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Manual, "m").await;
    let arguments = serde_json::json!({ "track": track, "column": "in_progress" });
    let reply = written(&app, "move_track", arguments).await;
    let id = AttentionId(reply["attention"].as_str().unwrap().into());

    // 承認を待つ間に、利用者が画面で先の列へ動かす。
    let update = UpdateTrackRequest {
        column: Some(Column::Preview),
        ..track_change("u")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &update).await).await;
    let before = records(&h.state().await);

    error(answer(&h, &id, allow(), "a").await, ApiErrorKind::Conflict).await;
    let state = h.state().await;
    assert_eq!(records(&state), before, "Track は書かない");
    let told = notices(&h);
    assert!(told[0].1.contains("行えませんでした。理由: "), "{told:?}");
    assert!(told[0].1.contains("動いている"), "{told:?}");
    assert_eq!(card_by_id(&state, &track).track.column, Column::Preview);
    assert_eq!(state.attention.len(), 1, "判断待ちは開いたまま");

    // 断れば閉じる。
    let item: AttentionItem = read(answer(&h, &id, deny(), "d").await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    assert_eq!(
        card_by_id(&h.state().await, &track).track.column,
        Column::Preview
    );
}

#[tokio::test]
async fn dot_writes_stay_inside_the_project() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    // Deck の外で動いているセッションには送れない。
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let before = h.state().await;
    let doc = |path: &str| serde_json::json!({ "title": "T", "links": [{ "kind": "doc", "path": path }] });
    let refused = [
        (
            "create_track",
            serde_json::json!({ "project": "other", "title": "T" }),
        ),
        (
            "create_track",
            serde_json::json!({
                "title": "T",
                "links": [{ "kind": "issue", "repo": "x/y", "number": 1 }],
            }),
        ),
        // 取り込んだ Issue は、もう別の Track に入っている。
        ("create_track", dot_new_track("T", 1)),
        ("create_track", doc("/etc/passwd")),
        ("create_track", doc("../secret.md")),
        ("create_track", doc("docs/../../secret.md")),
        ("create_track", doc("")),
        ("create_track", doc("   ")),
        ("create_track", doc("./secret.md")),
        ("create_track", doc("docs//secret.md")),
        ("create_track", doc("docs/")),
        ("create_track", doc("docs/ .. /secret.md")),
        ("create_track", doc(r"..\..\secret.md")),
        ("create_track", doc(r"\\host\share\secret.md")),
        ("create_track", doc("C:/secret.md")),
        ("create_track", doc("c:secret.md")),
        ("create_track", doc("docs/a\nb.md")),
        ("create_track", doc("%2e%2e/secret.md")),
        ("create_track", doc("docs%2Fsecret.md")),
        ("create_track", serde_json::json!({ "title": " " })),
        (
            "create_track",
            serde_json::json!({ "title": "T", "unknown": 1 }),
        ),
        (
            "move_track",
            serde_json::json!({ "track": "none", "column": "todo" }),
        ),
        (
            "start_track_session",
            serde_json::json!({ "track": "none", "prompt": "x" }),
        ),
        (
            "send_to_session",
            serde_json::json!({ "session": "ext", "text": "x" }),
        ),
    ];
    for (name, arguments) in refused {
        let (is_error, text) = tool(&app, "project-p", name, arguments.clone()).await;
        assert!(is_error, "{name} {arguments}: {text}");
    }
    let state = h.state().await;
    assert_eq!(state.tracks, before.tracks);
    assert!(state.attention.is_empty());
    assert_eq!(agent_calls(&h), (0, 0));

    // 画面の Track API も、企画の外を指すパスを断る。
    let outside = TrackItem::Doc(DocItem {
        path: "../secret.md".into(),
    });
    let create = new_track("T", vec![outside.clone()], "outside");
    error(h.post("/v2/tracks", &create).await, ApiErrorKind::Invalid).await;
    let links = format!("/v2/tracks/{}/links", card_of(&state, 1).track.id.0);
    error(
        h.post(&links, &link_request(outside, "outside-link")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    assert_eq!(h.state().await.tracks, before.tracks);

    // 相対パスの書類はつなげる。Issue のない Track では作業を始められない。
    for path in [".github/notes.md", "docs/設計 メモ.md", "docs/50%.md"] {
        written(&app, "create_track", doc(path)).await;
    }
    let created = written(&app, "create_track", doc("docs/design.md")).await;
    let start = serde_json::json!({ "track": created["track"]["id"], "prompt": "x" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", start).await;
    assert!(is_error, "{text}");
    // 統括 dot は企画を指定して作る。
    let (is_error, text) = tool(
        &app,
        "global",
        "create_track",
        serde_json::json!({ "title": "T" }),
    )
    .await;
    assert!(is_error, "{text}");
}

#[tokio::test]
async fn only_the_user_takes_in_an_issue_written_by_someone_outside() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let mut work = work_summary(9, Column::Idea);
    work.title = "外の人の題名".into();
    work.outside_author = Some("someone".into());
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    let before = h.state().await;

    // Issue としても、同じ番号の PR としても付けられない。まだ取り込んでいない Issue も付けられない。
    let as_pr = serde_json::json!({
        "title": "T",
        "links": [{ "kind": "pr", "repo": "o/r", "number": 9 }],
    });
    for (arguments, expected) in [
        (dot_new_track("T", 9), "外の人"),
        (as_pr, "外の人"),
        (dot_new_track("T", 99), "取り込んでいない"),
    ] {
        let (is_error, text) = tool(&app, "project-p", "create_track", arguments).await;
        assert!(is_error && text.contains(expected), "{text}");
    }
    assert_eq!(h.state().await.tracks, before.tracks);

    // 取り込むまでは、bot に題名も本文も見せない（数だけ）。
    let (_, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(!text.contains("外の人の題名"), "{text}");
    assert!(text.contains("outside_issues_untaken"), "{text}");
    let open = serde_json::json!({ "project": "p", "repo": "o/r", "issue": 9 });
    let (is_error, text) = tool(&app, "project-p", "deck_work", open.clone()).await;
    assert!(is_error && text.contains("外の人"), "{text}");

    // 利用者は画面の Track API で取り込める。
    let issue = TrackItem::Issue(GitHubItem::new(work_ref(9).repo, IssueNumber(9)));
    let taken = new_track("外の人の Issue", vec![issue.clone()], "take-in");
    let created: Track = read(h.post("/v2/tracks", &taken).await).await;
    assert_eq!(created.column, Column::Idea);
    assert!(created.links.iter().any(|link| link.item == issue));
    let (_, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(
        text.contains("外の人の題名"),
        "取り込んだあとは見える: {text}"
    );
    // 偽の取得元に詳細はないので取得では失敗するが、外の人の Issue としては断らない。
    let (_, text) = tool(&app, "project-p", "deck_work", open).await;
    assert!(!text.contains("外の人"), "{text}");
}

/// bot も Track を作るときに作業のモデルを選べる（#308）。渡せない値は断る。
#[tokio::test]
async fn the_bot_chooses_the_model_of_a_new_track() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let created = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "重い作業", "model": "opus" }),
    )
    .await;
    let id = TrackId(created["track"]["id"].as_str().unwrap().into());
    let state = h.state().await;
    let track = state.tracks.iter().find(|c| c.track.id == id).unwrap();
    assert_eq!(track.track.model.as_deref(), Some("opus"));
    let (is_error, text) = tool(
        &app,
        "project-p",
        "create_track",
        serde_json::json!({ "title": "T", "model": "-x" }),
    )
    .await;
    assert!(is_error && text.contains("モデル"), "{text}");
}

/// 公開のリポジトリでは誰でも fork から PR を出せる。bot は fork の PR や、出どころを確かめられない PR を
/// Track に付けられない（#319）。このリポジトリのブランチの PR は付けられ、取り込んだ作業の PR は
/// 読み直さない。
#[tokio::test]
async fn the_bot_links_no_pr_from_a_fork() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let repo = work_ref(1).repo;
    let origin = |author: &str, cross: bool| PrOrigin {
        author: author.into(),
        head_branch: "main".into(),
        cross_repository: cross,
    };
    let pr_numbered = |number: u32, origin: Option<PrOrigin>| PrRef {
        number,
        origin,
        ..pr(PrState::Open)
    };
    {
        let mut works = h.works.lock().unwrap();
        works.prs = vec![
            (repo.clone(), pr_numbered(30, Some(origin("someone", true)))),
            (
                repo.clone(),
                pr_numbered(31, Some(origin("sorairodesk", false))),
            ),
            (repo.clone(), pr_numbered(32, None)),
        ];
    }
    let with_pr = |number: u32| {
        serde_json::json!({
            "title": format!("PR {number}"),
            "links": [{ "kind": "pr", "repo": "o/r", "number": number }],
        })
    };
    let before = h.state().await;
    for (number, expected) in [(30, "fork"), (32, "分からない"), (33, "確かめられない")]
    {
        let (is_error, text) = tool(&app, "project-p", "create_track", with_pr(number)).await;
        assert!(is_error && text.contains(expected), "#{number}: {text}");
        // 外の人の名前は bot に返さない（#319）。
        assert!(!text.contains("someone"), "#{number}: {text}");
    }
    assert_eq!(h.state().await.tracks, before.tracks);

    let created = written(&app, "create_track", with_pr(31)).await;
    assert_eq!(created["track"]["links"].as_array().unwrap().len(), 1);

    // 取り込んだ作業の PR で、このリポジトリから出たと分かっているものは読み直さない。
    let mut work = work_summary(5, Column::Idea);
    work.pr = Some(pr_numbered(40, Some(origin("sorairodesk", false))));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    let reads = pr_reads(&h).len();
    written(&app, "create_track", with_pr(40)).await;
    assert_eq!(pr_reads(&h).len(), reads);
}

#[tokio::test]
async fn dot_approvals_and_waiting_writes_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let asked = {
        // #1・#2 は `dot_harness` で利用者が採用した。
        let (h, app) = dot_harness(SqliteStore::open(location.clone()).unwrap()).await;
        let track = card_of(&h.state().await, 1).track.id.0;
        set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Manual, "m").await;
        let arguments = serde_json::json!({ "track": track, "column": "preview" });
        let reply = written(&app, "move_track", arguments).await;
        AttentionId(reply["attention"].as_str().unwrap().into())
    };
    // 許可の前は、bot の移動を GitHub へ書く待ちに積まない（積んであるのは利用者の採用だけ）。
    let waiting = SqliteStore::open(location.clone())
        .unwrap()
        .outbox()
        .unwrap();
    let columns: Vec<Column> = waiting.iter().map(|e| e.column).collect();
    assert_eq!(
        columns,
        [Column::Todo, Column::Todo],
        "許可の前は bot の移動を積まない"
    );

    let h = harness_with(SqliteStore::open(location.clone()).unwrap());
    let state = h.state().await;
    assert_eq!(state.dot_approvals[0].manual, [DotWriteKind::MoveTrack]);
    assert_eq!(state.attention.len(), 1);
    assert_eq!(state.attention[0].id, asked);
    let _: AttentionItem = read(answer(&h, &asked, allow(), "a").await).await;
    assert_eq!(card_of(&h.state().await, 1).track.column, Column::Preview);
    drop(h);
    // 列の変更は、GitHub Projects へ書く待ちに積む（#2 は利用者の採用のまま）。
    let outbox = SqliteStore::open(location).unwrap().outbox().unwrap();
    let mut written: Vec<(GitHubItem, Column)> =
        outbox.iter().map(|e| (e.item.clone(), e.column)).collect();
    written.sort_by_key(|(item, _)| item.number());
    assert_eq!(
        written,
        [(item(1), Column::Preview), (item(2), Column::Todo)]
    );
}

#[tokio::test]
async fn new_projects_start_with_manual_session_writes_and_known_ones_do_not_change() {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    assert_eq!(
        h.state().await.dot_approvals,
        [DotApproval::for_new_project(ProjectId("p".into()))]
    );
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let reply = written(&app, "start_track_session", start).await;
    assert_eq!(reply["status"], "awaiting_approval");
    let created = written(&app, "create_track", serde_json::json!({ "title": "T" })).await;
    assert_eq!(created["status"], "done");

    // 利用者が「自動」に戻したあと、取り直しても既定を当て直さない。
    for kind in [DotWriteKind::StartSession, DotWriteKind::SendMessage] {
        set_mode(&h, kind, ApprovalMode::Auto, &format!("{kind:?}")).await;
    }
    h.advance(3_600);
    h.service.poll_works().unwrap();
    assert!(h.state().await.dot_approvals.is_empty());

    // 前の版で保存した企画は、取り直して中身が変わっても「自動」のまま。
    let mut store = MemoryStore::default();
    let known = ProjectSummary {
        name: "前の名前".into(),
        ..project()
    };
    store
        .commit(at(T0), vec![DeckEvent::ProjectUpdated(known)])
        .unwrap();
    let h = harness_with(store);
    h.service.poll_works().unwrap();
    let state = h.state().await;
    assert_eq!(state.projects[0].name, "P");
    assert!(state.dot_approvals.is_empty());
}

#[tokio::test]
async fn sending_to_a_session_without_bindings_always_asks() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let session = h.start(SessionRole::Chat, "s").await.session;
    for binding in h.state().await.bindings {
        if binding.session == session.id {
            let request = BindingRequest {
                binding,
                idempotency_key: key("r"),
            };
            let removed = h.post("/v2/bindings/remove", &request).await;
            let _: WorkBinding = read(removed).await;
        }
    }
    let send = serde_json::json!({ "session": session.id.0, "text": "続けて" });
    let (is_error, text) = tool(&app, "global", "send_to_session", send).await;
    assert!(!is_error, "{text}");
    assert!(text.contains("awaiting_approval"), "{text}");
    assert_eq!(agent_calls(&h).1, 0);
}

#[tokio::test]
async fn answers_are_sent_to_the_dot_and_a_stopped_dot_is_resumed() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let path = "/v2/coordinators/project-p/messages";
    let sent = h.say(path, "相談", "s").await;
    for kind in [DotWriteKind::CreateTrack, DotWriteKind::MoveTrack] {
        set_mode(&h, kind, ApprovalMode::Manual, &format!("{kind:?}")).await;
    }
    let ask = async |title: &str| {
        let arguments = serde_json::json!({ "title": title });
        let reply = written(&app, "create_track", arguments).await;
        AttentionId(reply["attention"].as_str().unwrap().into())
    };

    let first = ask("1つ目").await;
    let _: AttentionItem = read(answer(&h, &first, deny(), "d").await).await;
    // 同じ鍵の再送では、知らせを重ねない。
    let _: AttentionItem = read(answer(&h, &first, deny(), "d").await).await;
    let told = notices(&h);
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].0, sent.session);
    assert!(told[0].1.contains("断られました"), "{told:?}");
    assert!(told[0].1.contains("今はしない"), "{told:?}");
    assert!(told[0].1.contains("1つ目"), "{told:?}");

    // dot の会話のプロセスが終わっていても、再開して届ける。
    let second = ask("2つ目").await;
    let mut ended = session(&sent.session.0, SessionState::Done);
    ended.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    ended.role = Some(SessionRole::Coordinator);
    h.emit(vec![DeckEvent::SessionUpdated(ended)]);
    let _: AttentionItem = read(answer(&h, &second, allow(), "a").await).await;
    let spec = h.launched().last().unwrap().clone();
    assert_eq!(spec.start, StartFrom::Resume(sent.session.clone()));
    let told = notices(&h);
    assert_eq!(told.len(), 2);
    assert_eq!(told[1].0, sent.session);
    assert!(told[1].1.contains("許可され、行いました"), "{told:?}");
}

#[tokio::test]
async fn answers_that_cannot_be_delivered_are_sent_later() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    set_mode(&h, DotWriteKind::CreateTrack, ApprovalMode::Manual, "m").await;
    let arguments = serde_json::json!({ "title": "T" });
    let reply = written(&app, "create_track", arguments).await;
    let id = AttentionId(reply["attention"].as_str().unwrap().into());

    // dot の会話を始められなくても、答えは受け付ける。
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let item: AttentionItem = read(answer(&h, &id, deny(), "d").await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    assert!(notices(&h).is_empty());

    h.runtime.0.lock().unwrap().fake.fail_start = false;
    h.advance(10);
    assert_eq!(notices(&h).len(), 1);
    h.advance(10);
    assert_eq!(notices(&h).len(), 1, "届いたものは送り直さない");
}

const REPORT_HANDOFF: &str = "```deck-handoff\n{\"purpose\":[\"段2\"],\"decided\":[],\"done\":[\"API を足した\",\"試験を書いた\"],\"open\":[\"レビュー\",\"画面\"],\"changes\":[],\"verification\":[],\"policies\":[],\"unknowns\":[],\"memory\":[]}\n```";

#[tokio::test]
async fn dot_report_shows_the_last_handoff_and_open_attention() {
    let h = harness();
    let path = "/v2/projects/p/dot-report";
    let empty: DotReport = read(h.get(path).await).await;
    assert_eq!(empty.project, ProjectId("p".into()));
    assert_eq!(empty.progress, None);
    assert!(empty.attention.is_empty());
    assert_eq!(empty.attention_total, 0);
    error(
        h.get("/v2/projects/none/dot-report").await,
        ApiErrorKind::NotFound,
    )
    .await;

    // dot がいても、引き継ぐまでは進捗を持たない。
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let waiting: DotReport = read(h.get(path).await).await;
    assert_eq!(waiting.progress, None);

    let sent = h
        .say("/v2/coordinators/project-p/messages", "相談", "r1")
        .await;
    h.dot_turn(&sent, 1_001, "はい", 1);
    h.advance(10);
    assert!(h.dot("project-p").await.coordinator.handing_off);
    let handoff_turn = CoordinatorSendOutcome {
        session: sent.session.clone(),
        outcome: SendOutcome {
            turn_id: Some(TurnId("fake-turn-2".into())),
            queued: false,
            duplicate: false,
        },
    };
    h.dot_turn(&handoff_turn, 1_100, REPORT_HANDOFF, 2);
    h.advance(10);
    let dot = h.dot("project-p").await;
    assert!(!dot.coordinator.handing_off);

    // 「終わったこと」「残りの作業」の順に、3行まで出す。
    let report: DotReport = read(h.get(path).await).await;
    let progress = report.progress.unwrap();
    assert_eq!(Some(progress.at), dot.coordinator.last_handoff_at);
    let lines: Vec<_> = progress
        .lines
        .iter()
        .map(|line| (line.kind, line.text.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            (DotProgressKind::Done, "API を足した"),
            (DotProgressKind::Done, "試験を書いた"),
            (DotProgressKind::Open, "レビュー"),
        ]
    );

    // 判断待ちは新しい順に3件。件数は絞る前のもの。企画に紐づけていないセッションの分は数えない。
    for i in 0..4_i64 {
        let mut ask = attention(&format!("q{i}"), AttentionKind::Question);
        ask.work = Some(work_ref(1));
        ask.created_at = at(T0 + i);
        h.emit(vec![DeckEvent::AttentionOpened(ask)]);
    }
    h.observe_external(vec![session("stray", SessionState::Idle)]);
    h.emit(vec![DeckEvent::AttentionOpened(permission("y", "stray"))]);
    let report: DotReport = read(h.get(path).await).await;
    assert_eq!(report.attention_total, 4);
    let ids: Vec<_> = report
        .attention
        .iter()
        .map(|item| item.id.0.as_str())
        .collect();
    assert_eq!(ids, ["q3", "q2", "q1"]);
}

/// PR の節目（CI の失敗、レビューの差し戻し）は、その PR を書いている作業セッションに直接届く。
/// サービスを起こして最初の回は、前からある節目を覚えるだけで送らない。
#[tokio::test]
async fn pr_milestones_go_to_the_session_writing_the_pr() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start).await;
    let session = SessionId(started["session"].as_str().unwrap().into());
    h.owned_state(&session, SessionState::Idle, SessionRole::Work);

    // 前からある CI の失敗は、最初の回では送らない。
    let mut work = work_summary(1, Column::InProgress);
    let mut failed = pr(PrState::Draft);
    failed.head_sha = Some("aaaaaaa111".into());
    failed.ci = Some(CiState::Failed);
    work.pr = Some(failed.clone());
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.service.advance_merge_queue().unwrap();
    assert!(
        h.sent_to(&session)
            .iter()
            .all(|t| !t.contains("CI が落ちました"))
    );

    // 新しい head の CI の失敗は、1回だけ届く。
    failed.head_sha = Some("bbbbbbb222".into());
    work.pr = Some(failed);
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    h.service.advance_merge_queue().unwrap();
    h.service.advance_merge_queue().unwrap();
    let got: Vec<String> = h
        .sent_to(&session)
        .into_iter()
        .filter(|t| t.contains("CI が落ちました"))
        .collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("PR #7（head bbbbbbb）"), "{}", got[0]);
    assert!(got[0].contains("［Deck での進め方］"), "{}", got[0]);
}

/// 読み直した作業の PR（偽の GitHub の `gh pr view`）。
fn pr_reads(h: &Harness) -> Vec<(RepoRef, u32)> {
    h.works.lock().unwrap().pr_reads.lock().unwrap().clone()
}

/// GitHub 側（偽の取得元）の作業 #1 の PR を変える。
fn set_github_pr(h: &Harness, edit: impl FnOnce(&mut PrRef)) {
    set_github_pr_of(&h.works, 1, edit);
}

/// GitHub 側（偽の取得元）の作業 #`issue` の PR を変える。
fn set_github_pr_of(works: &Mutex<FakeWorkSource>, issue: u32, edit: impl FnOnce(&mut PrRef)) {
    let mut works = works.lock().unwrap();
    let work = works
        .works
        .iter_mut()
        .find(|w| w.work == work_ref(issue))
        .unwrap();
    edit(work.pr.as_mut().unwrap());
}

fn stored_pr(h: &Harness) -> PrRef {
    stored_pr_of(h, 1)
}

fn stored_pr_of(h: &Harness, issue: u32) -> PrRef {
    h.service
        .snapshot()
        .unwrap()
        .works
        .into_iter()
        .find(|w| w.work == work_ref(issue))
        .and_then(|w| w.pr)
        .unwrap()
}

/// 作業セッションに届いた CI の失敗の知らせ。
fn ci_failures_told(h: &Harness, session: &SessionId) -> usize {
    h.sent_to(session)
        .iter()
        .filter(|t| t.contains("CI が落ちました"))
        .count()
}

/// 作業 #1・#2 に開いた PR（#7・#8、head は `head1`・`head2`、検査の途中）を置いて取り込み、
/// それぞれを書いている作業セッションを始める。
async fn prs_being_written() -> (Harness, Vec<SessionId>) {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    for (index, issue) in [1_u32, 2].into_iter().enumerate() {
        let mut work = work_summary(issue, Column::InProgress);
        let mut open = pr(PrState::Open);
        open.number = 6 + issue;
        open.url = format!("https://example.invalid/{}", open.number);
        open.head_sha = Some(format!("head{issue}"));
        open.ci = Some(CiState::Pending);
        work.pr = Some(open);
        h.works.lock().unwrap().works[index] = work;
    }
    h.service.poll_works().unwrap();
    let mut sessions = Vec::new();
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        let start = serde_json::json!({ "track": track, "prompt": "実装して" });
        let started = written(&app, "start_track_session", start).await;
        let session = SessionId(started["session"].as_str().unwrap().into());
        h.owned_state(&session, SessionState::Idle, SessionRole::Work);
        sessions.push(session);
    }
    // 知らせの最初の回（前からある節目を覚えるだけ）。
    h.service.advance_merge_queue().unwrap();
    (h, sessions)
}

fn reads_of(h: &Harness, number: u32) -> usize {
    pr_reads(h).iter().filter(|(_, n)| *n == number).count()
}

/// #773：停止中も PR の読み直しと取り直しは動くが、知らせは送らず、知らせ済みにもしない。再開後の回に
/// 1回だけ届く。
#[tokio::test]
async fn pr_notices_found_while_the_bot_is_paused_are_told_once_after_the_resume() {
    let (h, sessions) = prs_being_written().await;
    pause_bot(&h);
    set_github_pr(&h, |pr| {
        pr.head_sha = Some("head1b".into());
        pr.ci = Some(CiState::Failed);
    });
    h.service.poll_work_prs().unwrap();
    assert_eq!(stored_pr(&h).ci, Some(CiState::Failed), "読んで記録はする");
    assert_eq!(ci_failures_told(&h, &sessions[0]), 0);
    resume_bot(&h);
    h.service.advance_merge_queue().unwrap();
    h.service.advance_merge_queue().unwrap();
    assert_eq!(ci_failures_told(&h, &sessions[0]), 1);
}

/// #773：停止中の取り直しで見つけた merge は、再開後に、作業の終わりの確かめ・次の知らせの順で1回ずつ届く。
#[tokio::test]
async fn a_merge_found_while_the_bot_is_paused_is_told_once_in_order_after_the_resume() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    start_with_difference(&h, &app).await;
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    pause_bot(&h);
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    h.service.poll_work_prs().unwrap();
    notice_round(&h);
    assert!(converge_notices(&h).is_empty());
    assert!(next_notices(&h).is_empty());
    resume_bot(&h);
    notice_round(&h);
    notice_round(&h);
    let notices = converge_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let check = notices[0].find("作業の終わりの確かめ").unwrap();
    let next = notices[0].find("この作業で次にすることがあれば");
    assert!(next.is_some_and(|next| check < next), "{}", notices[0]);
    assert_eq!(next_notices(&h).len(), 1);
}

/// 1つの PR が読めなくても、ほかの PR は読んで記録する。読めなかった PR は次の回も読む。
#[tokio::test]
async fn a_pr_that_cannot_be_read_does_not_stop_the_others() {
    let (h, sessions) = prs_being_written().await;
    // GitHub 側で #7 が読めない（偽の取得元から外す）。#8 は CI が落ちた。
    h.works.lock().unwrap().works[0].pr = None;
    set_github_pr_of(&h.works, 2, |pr| {
        pr.head_sha = Some("head2b".into());
        pr.ci = Some(CiState::Failed);
    });
    h.service.poll_work_prs().unwrap();
    assert_eq!((reads_of(&h, 7), reads_of(&h, 8)), (1, 1));
    let stored = stored_pr_of(&h, 2);
    assert_eq!(
        (stored.head_sha.as_deref(), stored.ci),
        (Some("head2b"), Some(CiState::Failed))
    );
    assert_eq!(ci_failures_told(&h, &sessions[1]), 1);
    // 読めなかった PR は保存のまま。
    let stored = stored_pr_of(&h, 1);
    assert_eq!(
        (stored.head_sha.as_deref(), stored.ci),
        (Some("head1"), Some(CiState::Pending))
    );
    h.service.poll_work_prs().unwrap();
    assert_eq!(reads_of(&h, 7), 2);
}

/// 読んでいる間に全件の取得があったら、読んだ値は記録も覚えもしない（全件の取得の値を、それより
/// 前に読み始めた値で上書きしないため）。次の回に読み直して記録する。
#[tokio::test]
async fn reads_are_dropped_when_a_full_fetch_ran_meanwhile() {
    let (h, sessions) = prs_being_written().await;
    let fetches = h.work_fetches.load(Ordering::SeqCst);
    let service = Arc::downgrade(&h.service);
    let (clock, works) = (h.clock.clone(), h.works.clone());
    *h.before_pr_read.lock().unwrap() = Some(Box::new(move || {
        // 全件の取得（`gh` を呼ぶ間は読み直しがロックを持たないので、待たされない）。
        clock.0.fetch_add(61, Ordering::SeqCst);
        service.upgrade().unwrap().poll_works().unwrap();
        // その後で CI が落ちた。
        set_github_pr_of(&works, 1, |pr| pr.ci = Some(CiState::Failed));
    }));
    h.service.poll_work_prs().unwrap();
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), fetches + 1);
    assert_eq!(reads_of(&h, 7), 1);
    assert_eq!(stored_pr(&h).ci, Some(CiState::Pending), "読んだ値を捨てる");
    assert_eq!(ci_failures_told(&h, &sessions[0]), 0);
    h.service.poll_work_prs().unwrap();
    assert_eq!(stored_pr(&h).ci, Some(CiState::Failed));
    assert_eq!(ci_failures_told(&h, &sessions[0]), 1);
}

/// GitHub で merge されていても、前の全件の取得から60秒たっていなければ取り直さない（記録もしない）。
/// 取り直しは頼んでおき、GitHub の変化の調べが60秒あとに取り直す。
#[tokio::test]
async fn a_merge_found_too_soon_after_a_full_fetch_is_left_to_the_change_check() {
    let (h, _sessions) = prs_being_written().await;
    let fetches = h.work_fetches.load(Ordering::SeqCst);
    set_github_pr(&h, |pr| {
        pr.state = PrState::Merged;
        pr.ci = None;
    });
    h.service.poll_work_prs().unwrap();
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), fetches);
    assert_eq!(stored_pr(&h).state, PrState::Open);
    // merge した PR は、保存が変わるまで読まない。
    h.service.poll_work_prs().unwrap();
    assert_eq!(reads_of(&h, 7), 1);
    h.advance(61);
    h.service.poll_github_changes().unwrap();
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), fetches + 1);
    assert_eq!(stored_pr(&h).state, PrState::Merged);
}

/// push の直後は GitHub が古い head を返すことがある。セッションが動いたあとの最初の読みで古い head
/// の終わった検査を見ても読むのをやめず、次の回に新しい head を読んで記録する。
#[tokio::test]
async fn the_new_head_is_read_even_when_the_first_read_after_a_push_sees_the_old_one() {
    let (h, sessions) = prs_being_written().await;
    set_github_pr(&h, |pr| pr.ci = Some(CiState::Failed));
    h.service.poll_work_prs().unwrap();
    h.service.poll_work_prs().unwrap();
    h.service.poll_work_prs().unwrap();
    assert_eq!(
        reads_of(&h, 7),
        2,
        "続けて2回終わっていれば、読むのをやめる"
    );
    // セッションが直して push した。GitHub はまだ古い head を返す。
    h.owned_state(&sessions[0], SessionState::Working, SessionRole::Work);
    h.service.poll_work_prs().unwrap();
    assert_eq!(reads_of(&h, 7), 3);
    set_github_pr(&h, |pr| {
        pr.head_sha = Some("head1b".into());
        pr.ci = Some(CiState::Pending);
    });
    h.service.poll_work_prs().unwrap();
    assert_eq!(reads_of(&h, 7), 4);
    let stored = stored_pr(&h);
    assert_eq!(
        (stored.head_sha.as_deref(), stored.ci),
        (Some("head1b"), Some(CiState::Pending))
    );
}

/// 作業セッションが書いている PR の CI は、全件の取得（`poll_works`）を待たずに、その PR だけを
/// 読み直して記録し、CI の失敗を書いているセッションに知らせる。書いているセッションのない PR と、
/// 検査の終わった head は読まない。merge は全件の取得に任せる。
#[tokio::test]
async fn the_ci_of_a_pr_being_written_is_read_on_its_own_and_its_failure_is_told() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let mut work = work_summary(1, Column::InProgress);
    let mut open = pr(PrState::Draft);
    open.head_sha = Some("aaaaaaa111".into());
    open.ci = Some(CiState::Pending);
    work.pr = Some(open);
    h.works.lock().unwrap().works[0] = work;
    h.service.poll_works().unwrap();

    // 書いている作業セッションがいなければ、`gh` を呼ばない。
    h.service.poll_work_prs().unwrap();
    assert!(pr_reads(&h).is_empty());

    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start).await;
    let session = SessionId(started["session"].as_str().unwrap().into());
    h.owned_state(&session, SessionState::Idle, SessionRole::Work);
    // 知らせの最初の回（前からある節目を覚えるだけ）。
    h.service.advance_merge_queue().unwrap();

    // 検査の途中は、回ごとに読む。
    h.service.poll_work_prs().unwrap();
    h.service.poll_work_prs().unwrap();
    assert_eq!(pr_reads(&h).len(), 2);

    // GitHub で CI が落ちると、全件の取得なしに記録して、書いているセッションに知らせる。
    let fetches = h.work_fetches.load(Ordering::SeqCst);
    set_github_pr(&h, |pr| {
        pr.state = PrState::Open;
        pr.head_sha = Some("bbbbbbb222".into());
        pr.ci = Some(CiState::Failed);
    });
    h.service.poll_work_prs().unwrap();
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), fetches);
    let stored = stored_pr(&h);
    assert_eq!(
        (stored.state, stored.head_sha.as_deref(), stored.ci),
        (PrState::Open, Some("bbbbbbb222"), Some(CiState::Failed))
    );
    let told: Vec<String> = h
        .sent_to(&session)
        .into_iter()
        .filter(|t| t.contains("CI が落ちました"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("PR #7（head bbbbbbb）"), "{}", told[0]);

    // 検査の終わった head は、続けて2回そう読めたら、head かセッションが変わるまで読まない。
    h.service.poll_work_prs().unwrap();
    let settled = pr_reads(&h).len();
    h.service.poll_work_prs().unwrap();
    h.service.poll_work_prs().unwrap();
    assert_eq!(pr_reads(&h).len(), settled);
    h.service.advance_merge_queue().unwrap();
    assert_eq!(
        h.sent_to(&session)
            .iter()
            .filter(|t| t.contains("CI が落ちました"))
            .count(),
        1,
        "同じ失敗は2回知らせない"
    );

    // 新しい head は読む。GitHub で merge されていたら記録せず、全件の取得に任せる。
    set_github_pr(&h, |pr| {
        pr.state = PrState::Merged;
        pr.ci = None;
    });
    h.emit(vec![DeckEvent::WorkUpdated({
        let mut work = work_summary(1, Column::InProgress);
        let mut moved = pr(PrState::Open);
        moved.head_sha = Some("ccccccc333".into());
        moved.ci = Some(CiState::Pending);
        work.pr = Some(moved);
        work
    })]);
    h.advance(61);
    h.service.poll_work_prs().unwrap();
    assert_eq!(pr_reads(&h).len(), settled + 1);
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), fetches + 1);
    assert_eq!(stored_pr(&h).state, PrState::Merged);
    // merge した PR はもう読まない。
    h.service.poll_work_prs().unwrap();
    assert_eq!(pr_reads(&h).len(), settled + 1);
}

/// CI の直しの止めどころ（service/fix_loop.rs）を試す、PR を書いている作業セッションのある dot。
async fn fix_loop_harness(
    settings: deck_service::FixLoopSettings,
    checks: Option<Arc<dyn deck_service::FailedChecks>>,
) -> (Harness, SessionId, WorkSummary) {
    fix_loop_over(MemoryStore::default(), settings, checks).await
}

/// [`fix_loop_harness`] を、`store` の上で。
async fn fix_loop_over(
    store: MemoryStore,
    settings: deck_service::FixLoopSettings,
    checks: Option<Arc<dyn deck_service::FailedChecks>>,
) -> (Harness, SessionId, WorkSummary) {
    let (h, app) = dot_harness(store).await;
    h.service
        .enable_fix_loop(deck_service::FixLoop { settings, checks })
        .unwrap();
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start).await;
    let session = SessionId(started["session"].as_str().unwrap().into());
    h.owned_state(&session, SessionState::Idle, SessionRole::Work);
    let mut work = work_summary(1, Column::InProgress);
    work.pr = Some(pr(PrState::Draft));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    // 最初の回は今ある節目を覚えるだけ。
    h.service.advance_merge_queue().unwrap();
    (h, session, work)
}

/// 作業の PR の head と CI を変えて、定期の処理を1回回す。
fn ci_round(h: &Harness, work: &mut WorkSummary, head: &str, ci: CiState) {
    let pr = work.pr.as_mut().unwrap();
    pr.head_sha = Some(head.into());
    pr.ci = Some(ci);
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.service.advance_merge_queue().unwrap();
}

fn ci_texts(h: &Harness, session: &SessionId, what: &str) -> Vec<String> {
    h.sent_to(session)
        .into_iter()
        .filter(|t| t.contains(what))
        .collect()
}

fn fix_stops(state: &StateSnapshot) -> Vec<AttentionItem> {
    state
        .attention
        .iter()
        .filter(|a| a.id.0.starts_with("fix-loop:"))
        .cloned()
        .collect()
}

fn choose(index: u32, k: &str) -> AnswerRequest {
    AnswerRequest {
        answer: AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![index],
            edits: None,
            reason: None,
        }),
        idempotency_key: key(k),
        approval: None,
    }
}

/// 落ちた検査がいつも同じで、いつも出そろっている偽物。
struct SameChecks;

impl deck_service::FailedChecks for SameChecks {
    fn failed_checks(&self, _: &RepoRef, _: &str) -> Result<deck_service::CheckResults, String> {
        Ok(deck_service::CheckResults {
            failed: vec!["test".into(), "clippy".into()],
            pending: false,
            ..Default::default()
        })
    }
}

/// 落ちた検査は `test` で、出そろっているかを試験が切り替えられる偽物（`true` なら出そろっていない）。
/// 読んだ回数も数える。
#[derive(Clone, Default)]
struct ToggleChecks {
    pending: Arc<std::sync::atomic::AtomicBool>,
    reads: Arc<AtomicUsize>,
}

impl deck_service::FailedChecks for ToggleChecks {
    fn failed_checks(&self, _: &RepoRef, _: &str) -> Result<deck_service::CheckResults, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(deck_service::CheckResults {
            failed: vec!["test".into()],
            pending: self.pending.load(Ordering::SeqCst),
            ..Default::default()
        })
    }
}

/// 試験が結果を替えられる偽物。
#[derive(Clone, Default)]
struct ScriptedChecks(Arc<Mutex<deck_service::CheckResults>>);

impl deck_service::FailedChecks for ScriptedChecks {
    fn failed_checks(&self, _: &RepoRef, _: &str) -> Result<deck_service::CheckResults, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

/// 検査が走らなかっただけの head は「直して」と頼まず、そのことを1回だけ知らせ、直しの回数に数えない。同じ head の
/// 検査が走って落ちたら、1回目の失敗として知らせる（#1979）。
#[tokio::test]
async fn checks_that_did_not_run_are_told_apart_and_not_counted() {
    let checks = ScriptedChecks::default();
    checks.0.lock().unwrap().not_run = vec!["test".into()];
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(checks.clone()))).await;
    let not_run = |h: &Harness| ci_texts(h, &session, "走らなかった検査があります");
    let failed = |h: &Harness| ci_texts(h, &session, "CI が落ちました");
    let mut round = |head: &str| {
        h.owned_state(&session, SessionState::Idle, SessionRole::Work);
        h.advance(301);
        ci_round(&h, &mut work, head, CiState::Failed);
    };
    for n in 1..=7 {
        let head = format!("{n}{n}{n}{n}{n}{n}{n}aaa");
        round(&head);
        round(&head);
        assert_eq!((not_run(&h).len(), failed(&h).len()), (n, 0));
    }
    let told = not_run(&h).remove(0);
    assert!(told.contains("PR #7（head 1111111）"), "{told}");
    assert!(told.contains("わけを確かめたあとの1回だけ"), "{told}");
    assert!(
        told.contains("<not_run_checks>test</not_run_checks>"),
        "{told}"
    );
    assert!(fix_stops(&h.state().await).is_empty());

    checks.0.lock().unwrap().failed = vec!["clippy".into()];
    round("7777777aaa");
    round("7777777aaa");
    let told = failed(&h);
    assert_eq!((not_run(&h).len(), told.len()), (7, 1));
    assert!(told[0].contains("5回中1回目"), "{}", told[0]);
}

/// 走らなかった間は、直しの時間の上限（120分）に数えない。走って通ったあとの同じ head の失敗も知らせる（#1979）。
#[tokio::test]
async fn the_time_to_fix_does_not_run_while_checks_do_not_run() {
    let checks = ScriptedChecks::default();
    let set = |failed: &str, not_run: &str| {
        let names = |name: &str| (!name.is_empty()).then(|| name.to_owned()).into_iter();
        let mut results = checks.0.lock().unwrap();
        results.failed = names(failed).collect();
        results.not_run = names(not_run).collect();
    };
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(checks.clone()))).await;
    let mut round = |head: &str, ci: CiState| {
        h.owned_state(&session, SessionState::Idle, SessionRole::Work);
        h.advance(600);
        ci_round(&h, &mut work, head, ci);
        ci_texts(&h, &session, "CI が落ちました").len()
    };
    set("clippy", "");
    assert_eq!(round("1111111aaa", CiState::Failed), 1);
    set("", "test");
    for _ in 0..18 {
        assert_eq!(round("2222222aaa", CiState::Failed), 1);
    }
    set("test", "");
    assert_eq!(round("2222222aaa", CiState::Failed), 2);
    assert!(fix_stops(&h.state().await).is_empty());

    set("", "test");
    round("3333333aaa", CiState::Failed);
    round("3333333aaa", CiState::Passed);
    set("lint", "");
    assert_eq!(round("3333333aaa", CiState::Failed), 3);
}

/// 走らなかった head が、通ったあとにまた走らなかったら、もう一度知らせる。別の head をはさんで戻った head が落ちたら、
/// ふつうの失敗として知らせる（#1979）。
#[tokio::test]
async fn a_head_that_did_not_run_can_be_told_again() {
    let checks = ScriptedChecks::default();
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(checks.clone()))).await;
    let mut round = |head: &str, ci: CiState, not_run: bool| {
        {
            let mut results = checks.0.lock().unwrap();
            *results = deck_service::CheckResults::default();
            let names = if not_run {
                &mut results.not_run
            } else {
                &mut results.failed
            };
            names.push("test".into());
        }
        h.owned_state(&session, SessionState::Idle, SessionRole::Work);
        h.advance(301);
        ci_round(&h, &mut work, head, ci);
        (
            ci_texts(&h, &session, "走らなかった検査があります").len(),
            ci_texts(&h, &session, "CI が落ちました").len(),
        )
    };
    assert_eq!(round("1111111aaa", CiState::Failed, true), (1, 0));
    round("1111111aaa", CiState::Passed, true);
    assert_eq!(round("1111111aaa", CiState::Failed, true), (2, 0));
    assert_eq!(round("2222222aaa", CiState::Failed, true), (3, 0));
    assert_eq!(round("1111111aaa", CiState::Failed, false), (3, 1));
}

/// 同じ PR を持つ2つの作業の値がずれて、head が走らなかったままでも、知らせは head ごとに1回だけ。値がそろったあとに
/// 走って落ちたら、ふつうの失敗として1回知らせる（#1979）。
#[tokio::test]
async fn works_that_disagree_on_the_head_do_not_repeat_the_notice() {
    const NOW: &str = "1111111aaa";
    let stale_values = [
        ("2222222aaa", CiState::Failed),
        ("2222222aaa", CiState::Passed),
        (NOW, CiState::Passed),
    ];
    for (stale, (head, ci)) in [1, 2]
        .into_iter()
        .flat_map(|n| stale_values.map(|v| (n, v)))
    {
        let case = format!("#{stale} {head} {ci:?}");
        let checks = ScriptedChecks::default();
        checks.0.lock().unwrap().not_run = vec!["test".into()];
        let (h, session, _) =
            fix_loop_harness(Default::default(), Some(Arc::new(checks.clone()))).await;
        let show = |stale_head: &str, stale_ci: CiState| {
            let of = |issue| {
                let (head, ci) = if issue == stale {
                    (stale_head, stale_ci)
                } else {
                    (NOW, CiState::Failed)
                };
                let mut work = work_summary(issue, Column::InProgress);
                work.pr = Some(PrRef {
                    head_sha: Some(head.into()),
                    ci: Some(ci),
                    ..pr(PrState::Draft)
                });
                DeckEvent::WorkUpdated(work)
            };
            h.owned_state(&session, SessionState::Idle, SessionRole::Work);
            h.advance(301);
            h.emit(vec![of(1), of(2)]);
            h.service.advance_merge_queue().unwrap();
        };
        let told = |what: &str| {
            h.sent()
                .iter()
                .filter(|(_, text)| text.contains(what))
                .count()
        };
        for _ in 0..8 {
            show(head, ci);
        }
        let heads = if ci == CiState::Failed { 2 } else { 1 };
        assert_eq!(told("走らなかった検査があります"), heads, "{case}");
        show(NOW, CiState::Failed);
        checks.0.lock().unwrap().failed = vec!["clippy".into()];
        for _ in 0..4 {
            show(NOW, CiState::Failed);
        }
        assert_eq!(told("走らなかった検査があります"), heads, "{case}");
        assert_eq!(told("CI が落ちました"), 1, "{case}");
    }
}

/// 走らなかったと知らせた PR を閉じて開き直しても、そのあと走って落ちたら知らせる（#1979）。
#[tokio::test]
async fn a_reopened_pr_whose_checks_did_not_run_is_still_told_when_they_fail() {
    let checks = ScriptedChecks::default();
    checks.0.lock().unwrap().not_run = vec!["test".into()];
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(checks.clone()))).await;
    let mut round = |state: PrState| {
        work.pr.as_mut().unwrap().state = state;
        h.owned_state(&session, SessionState::Idle, SessionRole::Work);
        h.advance(301);
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        ci_texts(&h, &session, "CI が落ちました").len()
    };
    for state in [
        PrState::Draft,
        PrState::Closed,
        PrState::Draft,
        PrState::Draft,
    ] {
        assert_eq!(round(state), 0);
    }
    checks.0.lock().unwrap().failed = vec!["clippy".into()];
    round(PrState::Draft);
    round(PrState::Draft);
    assert_eq!(round(PrState::Draft), 1);
}

/// 渡る前に会話が終わって企画の bot に知らせ直すときも、時間切れと、走らなかったことが分かる（#1346・#1979）。
#[tokio::test]
async fn how_checks_ended_is_told_again_when_the_session_ends_first() {
    for (timed_out, part) in [
        (true, "<timed_out_checks>test</timed_out_checks>"),
        (false, "<not_run_checks>test</not_run_checks>"),
    ] {
        let checks = ScriptedChecks::default();
        {
            let names = vec!["test".to_string()];
            let mut results = checks.0.lock().unwrap();
            match timed_out {
                true => (results.failed, results.timed_out) = (names.clone(), names),
                false => results.not_run = names,
            }
        }
        let (h, session, mut work) =
            fix_loop_harness(Default::default(), Some(Arc::new(checks))).await;
        h.owned_state(&session, SessionState::Working, SessionRole::Work);
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        assert!(ci_texts(&h, &session, part).is_empty(), "順番を待つ");
        h.owned_state(&session, SessionState::Done, SessionRole::Work);
        for _ in 0..3 {
            h.advance(60);
            h.service.advance_merge_queue().unwrap();
        }
        let told = h.sent().into_iter();
        let told = told.filter(|(to, text)| *to != session && text.contains(part));
        assert_eq!(told.count(), 1, "{part}");
    }
}

/// 時間切れと取り消しは、これまでどおり失敗に数え、知らせの中で見分けられるようにする（#1346）。
#[tokio::test]
async fn timed_out_and_cancelled_checks_are_named_in_the_failure_notice() {
    let checks = ScriptedChecks::default();
    *checks.0.lock().unwrap() = deck_service::CheckResults {
        failed: vec!["clippy".into(), "test".into(), "lint".into()],
        timed_out: vec!["test".into()],
        cancelled: vec!["lint".into()],
        ..Default::default()
    };
    let (h, session, mut work) = fix_loop_harness(Default::default(), Some(Arc::new(checks))).await;
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 1);
    for part in [
        "5回中1回目",
        "<timed_out_checks> は時間切れ、<cancelled_checks> は取り消し",
        "<timed_out_checks>test</timed_out_checks>",
        "<cancelled_checks>lint</cancelled_checks>",
        "<failed_checks>clippy\nlint\ntest</failed_checks>",
        "通すために、テストや検査を消す・無効にする・飛ばす・対象から外すこと",
        "外だと確かめられたときの1回だけ",
        "merge 先だけでも落ちるものは、外に数えます",
    ] {
        assert!(told[0].contains(part), "{part}: {}", told[0]);
    }
}

/// 検査が読めない偽物（gh が失敗したとき）。
struct BrokenChecks;

impl deck_service::FailedChecks for BrokenChecks {
    fn failed_checks(&self, _: &RepoRef, _: &str) -> Result<deck_service::CheckResults, String> {
        Err("gh: boom".into())
    }
}

/// 読んでいる間に1回だけ何かを差し込む偽物。落ちた検査はいつも同じ。
#[derive(Default)]
struct HookedChecks(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl deck_service::FailedChecks for HookedChecks {
    fn failed_checks(
        &self,
        repo: &RepoRef,
        head: &str,
    ) -> Result<deck_service::CheckResults, String> {
        let hook = self.0.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        SameChecks.failed_checks(repo, head)
    }
}

/// CI の失敗を調べている間に停止・保護が入ったら、直しを止めた判断待ちは開かず、再開後（保護の
/// 解除のあと）に1件だけ開く（#773）。
#[tokio::test]
async fn a_pause_while_reading_the_failed_checks_opens_no_fix_stop_until_it_is_over() {
    for protected in [false, true] {
        let settings = deck_service::FixLoopSettings {
            max_rounds: 1,
            max_minutes: 120,
        };
        let checks = Arc::new(HookedChecks::default());
        let (h, session, mut work) = fix_loop_harness(settings, Some(checks.clone())).await;
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        assert!(fix_stops(&h.state().await).is_empty());
        let service = h.service.clone();
        *checks.0.lock().unwrap() = Some(Box::new(move || {
            if protected {
                register_sessions_on(&service, Some(&session));
            }
            pause_bot_on(&service);
            if protected {
                cancel_bot_pause_on(&service);
            }
        }));
        ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
        assert!(checks.0.lock().unwrap().is_none(), "差し込めていない");
        for _ in 0..3 {
            h.service.advance_merge_queue().unwrap();
        }
        assert!(fix_stops(&h.state().await).is_empty(), "保護 {protected}");
        if protected {
            // 終わったと確かめられないうちは解除できず、終わっても自動では解除しない。
            assert!(resolve_bot_holds(&h).is_err());
            register_sessions(&h, None);
            h.service.bot_drive().unwrap();
            h.service.advance_merge_queue().unwrap();
            assert!(fix_stops(&h.state().await).is_empty());
            resolve_bot_holds(&h).unwrap();
        } else {
            resume_bot(&h);
        }
        for _ in 0..3 {
            h.service.advance_merge_queue().unwrap();
        }
        assert_eq!(fix_stops(&h.state().await).len(), 1);
    }
}

/// 直しの知らせを上限の回数まで送ったら、次の失敗は知らせずに利用者の判断待ちにする。CI が通ったら
/// 失敗を知らせていたセッションに1回だけ知らせ、判断待ちを失効させて数え直す。
#[tokio::test]
async fn ci_fix_notices_stop_at_the_round_limit_and_green_resets_them() {
    let settings = deck_service::FixLoopSettings {
        max_rounds: 2,
        max_minutes: 120,
    };
    let (h, session, mut work) = fix_loop_harness(settings, None).await;

    // 失敗を知らせる前の成功は知らせない。
    ci_round(&h, &mut work, "0000000aaa", CiState::Passed);
    assert!(ci_texts(&h, &session, "CI が通りました").is_empty());

    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[0].contains("直しの知らせは2回中1回目です"),
        "{}",
        told[0]
    );
    assert!(
        told[1].contains("直しの知らせは2回中2回目です"),
        "{}",
        told[1]
    );
    assert!(told[0].contains("cargo clippy"), "{}", told[0]);
    assert!(fix_stops(&h.state().await).is_empty());

    // 上限に達したあとの失敗は知らせず、判断待ちを1つだけ開く。
    ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
    ci_round(&h, &mut work, "4444444aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 2);
    let stops = fix_stops(&h.state().await);
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!(stops[0].id.0, "fix-loop:o:r:7:3333333aaa");
    let ask = &stops[0].ask;
    assert!(ask.contains("PR o/r#7（head 3333333）"), "{ask}");
    assert!(
        ask.contains("は2回知らせても CI が通らなかったため"),
        "{ask}"
    );
    assert!(ask.contains("落ちた検査: （分からない）"), "{ask}");
    assert_eq!(stops[0].session.as_ref(), Some(&session));
    assert_eq!(stops[0].work, Some(work.work.clone()));

    // CI が通ったら1回だけ知らせ、判断待ちを失効させる。
    ci_round(&h, &mut work, "5555555aaa", CiState::Passed);
    ci_round(&h, &mut work, "5555555aaa", CiState::Passed);
    let green = ci_texts(&h, &session, "CI が通りました");
    assert_eq!(green.len(), 1, "{green:?}");
    assert!(green[0].contains("PR #7（head 5555555）"), "{}", green[0]);
    assert!(fix_stops(&h.state().await).is_empty());

    // 数え直したので、次の失敗はまた知らせる。
    ci_round(&h, &mut work, "6666666aaa", CiState::Failed);
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 3, "{told:?}");
    assert!(told[2].contains("2回中1回目"), "{}", told[2]);
}

/// 前の Service の Codex が残っているかもしれないフォルダ（[`crate::executor_guards::leave_codex_in`]）。
const GUARDED_FOLDER: &str = "/tmp/deck-guarded";

/// 作業の会話が、前の Service のものとして `folder` に残っている。守りの外のフォルダにすると、守りが解けたのと同じ。
fn lost_in(h: &Harness, id: &SessionId, folder: &str) {
    stopped_in(h, id, folder, SessionState::Unknown);
}

/// 作業の会話が、`folder` を作業フォルダにして `state` で残っている。
fn stopped_in(h: &Harness, id: &SessionId, folder: &str, state: SessionState) {
    let mut lost = session(&id.0, state);
    lost.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    lost.role = Some(SessionRole::Work);
    lost.cwd = Some(folder.into());
    h.emit(vec![DeckEvent::SessionUpdated(lost)]);
}

/// Codex だけが書いている PR の知らせは、その会話の順番待ちに1回だけ入れる。もう受けない会話なら、bot に回す。失敗の記録と、
/// CI の直しを止めた判断待ちからは、どちらの会話もたどれる（#90）。
#[tokio::test]
async fn notices_of_a_pr_written_by_codex_go_to_it_while_it_listens() {
    let settings = deck_service::FixLoopSettings {
        max_rounds: 1,
        max_minutes: 120,
    };
    for listens in [true, false] {
        failing_codex(settings, listens).await;
    }
}

async fn failing_codex(settings: deck_service::FixLoopSettings, listens: bool) {
    let (h, session, mut work) = fix_loop_over(MemoryStore::default(), settings, None).await;
    let state = match listens {
        true => SessionState::Working,
        false => SessionState::Interrupted,
    };
    h.emit(vec![crate::codex_messages::as_codex(&session, state)]);
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    let review = declined_review("1111111aaa", T0);
    h.emit(vec![review]);
    notice_rounds_with_idle_dots(&h);
    let queued = h.session_queue(&session).await.join("\n");
    for what in ["の CI が落ちました", "1111111aaa の直す点"] {
        let rows = queued.matches(what).count();
        let told = (rows, times_sent(&h, what));
        assert_eq!(
            told,
            if listens { (1, 0) } else { (0, 1) },
            "{what} {listens}"
        );
    }
    assert_eq!(
        times_sent(&h, "見つからないか、送れませんでした"),
        if listens { 0 } else { 2 }
    );
    let file = h.home.path().join("incidents.jsonl");
    let incidents = std::fs::read_to_string(file).unwrap();
    let kept = format!("\"session\":\"{session}\"");
    assert!(incidents.contains(&kept), "{incidents}");
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    let stops = fix_stops(&h.state().await);
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].session.as_ref(), Some(&session));
}

/// 版の切り替えの準備中は、Codex の作業への知らせを、捨てず、直しの回数も進めず、落ちた検査も読まずに待たせる。解けたら
/// 1回だけ渡る。前に失敗を知らせた PR の CI が通ったことも、消えない（#90）。
#[tokio::test]
async fn notices_to_codex_wait_out_a_drain() {
    let checks = ToggleChecks::default();
    let reads = || checks.reads.load(Ordering::SeqCst);
    // 待たせた回を数えると、解けたときには、もう直しを止めている。
    let settings = deck_service::FixLoopSettings {
        max_rounds: 1,
        max_minutes: 120,
    };
    let (h, session, mut work) = fix_loop_harness(settings, Some(Arc::new(checks.clone()))).await;
    let codex = crate::codex_messages::as_codex(&session, SessionState::Working);
    h.emit(vec![codex]);
    for (ci, what) in [
        (CiState::Failed, "の CI が落ちました"),
        (CiState::Passed, "の CI が通りました"),
    ] {
        h.service.start_drain(600, false).unwrap();
        let (before, rows) = (reads(), h.session_queue(&session).await.len());
        ci_round(&h, &mut work, "1111111aaa", ci);
        notice_rounds_with_idle_dots(&h);
        assert_eq!(reads(), before, "{what}");
        assert_eq!(h.session_queue(&session).await.len(), rows, "{what}");
        h.service.stop_drain().unwrap();
        notice_rounds_with_idle_dots(&h);
        let queued = h.session_queue(&session).await;
        assert_eq!(queued.len(), rows + 1, "{queued:?}");
        assert!(queued[rows].contains(what), "{queued:?}");
        assert_eq!(times_sent(&h, what), 0);
    }
}

/// 守りで待たせた時間は、直しの時間の上限に数えない。守りの間に片付いたか、直しを止めたマージキューの失敗は、解けた
/// あとも送らない（#90）。
#[tokio::test]
async fn failures_that_waited_for_a_guard_are_fair_to_the_work() {
    let queue_failed = "マージキューで止まりました";
    let enter = |h: &Harness, entry| h.emit(vec![DeckEvent::MergeQueueUpdated(entry)]);
    // 守りの間に起きたことと、解けたあとに届くマージキューの失敗の数。
    let cases = [
        ("片付かない", 1),
        ("入れ直した", 0),
        ("直しを止めた", 0),
        ("何も起きない", 0),
    ];
    let cases = cases.map(|(case, told)| [(case, told, false), (case, told, true)]);
    for (case, queue_told, parked) in cases.into_iter().flatten() {
        let settings = deck_service::FixLoopSettings {
            max_rounds: if case == "直しを止めた" { 1 } else { 5 },
            max_minutes: 120,
        };
        let mut store = MemoryStore::default();
        crate::executor_guards::leave_codex_in(&mut store, GUARDED_FOLDER);
        let (h, session, mut work) = fix_loop_over(store, settings, None).await;
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        if case == "直しを止めた" {
            ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
            assert_eq!(fix_stops(&h.state().await).len(), 1);
        }
        if parked {
            h.runtime
                .0
                .lock()
                .unwrap()
                .fake
                .parked
                .push(session.clone());
        } else {
            h.runtime.0.lock().unwrap().silent_start = true;
            h.service.close_session(&session).unwrap();
        }
        let lost_in = |h: &Harness, id: &SessionId, folder: &str| match parked {
            true => stopped_in(h, id, folder, SessionState::Idle),
            false => lost_in(h, id, folder),
        };
        lost_in(&h, &session, GUARDED_FOLDER);
        if case != "何も起きない" {
            ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
            // 作業の PR の head は、キューの件より遅れて届くことがある。
            enter(&h, failed_entry("q1", "3333333bbb"));
        }
        h.service.advance_merge_queue().unwrap();
        h.advance(3 * 60 * 60);
        h.service.advance_merge_queue().unwrap();
        match case {
            "入れ直した" => {
                let mut again = failed_entry("q2", "3333333aaa");
                again.state = MergeQueueState::Waiting;
                again.enqueued_at = at(T0 + 60 * 60);
                enter(&h, again);
            }
            "直しを止めた" => {
                ci_round(&h, &mut work, "3333333aaa", CiState::Passed);
                assert!(fix_stops(&h.state().await).is_empty());
            }
            _ => {}
        }
        h.service.advance_merge_queue().unwrap();
        lost_in(&h, &session, "/tmp/deck-test-x");
        if case == "何も起きない" {
            ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
        }
        for _ in 0..3 {
            h.service.advance_merge_queue().unwrap();
        }
        assert_eq!(
            ci_texts(&h, &session, queue_failed).len(),
            queue_told,
            "{case} {parked}"
        );
        if case != "直しを止めた" {
            let told = ci_texts(&h, &session, "CI が落ちました");
            assert_eq!(told.len(), 2, "{case} {told:?}");
            assert!(told[1].contains("5回中2回目"), "{}", told[1]);
            assert!(fix_stops(&h.state().await).is_empty(), "{case}");
        }
    }
}

/// 作業フォルダの守りの間に CI が通ったら、直しの回数を数え直す。そのあとの失敗は、守りが解けたら1回目として届く。
/// 守りの間は、落ちた検査を回のたびに読まない（#90）。
#[tokio::test]
async fn ci_fix_counts_start_over_when_green_during_a_guard() {
    for max_rounds in [1, 5] {
        let settings = deck_service::FixLoopSettings {
            max_rounds,
            max_minutes: 120,
        };
        let mut store = MemoryStore::default();
        crate::executor_guards::leave_codex_in(&mut store, GUARDED_FOLDER);
        let checks = ToggleChecks::default();
        let (h, session, mut work) =
            fix_loop_over(store, settings, Some(Arc::new(checks.clone()))).await;
        let failed = |h: &Harness| ci_texts(h, &session, "CI が落ちました");
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        assert_eq!(failed(&h).len(), 1);
        ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
        assert_eq!(fix_stops(&h.state().await).len(), 1, "{max_rounds}");

        h.runtime.0.lock().unwrap().silent_start = true;
        h.service.close_session(&session).unwrap();
        lost_in(&h, &session, GUARDED_FOLDER);
        ci_round(&h, &mut work, "3333333aaa", CiState::Passed);
        assert!(fix_stops(&h.state().await).is_empty(), "{max_rounds}");
        let reads = checks.reads.load(Ordering::SeqCst);
        ci_round(&h, &mut work, "4444444aaa", CiState::Failed);
        for _ in 0..5 {
            h.service.advance_merge_queue().unwrap();
        }
        assert_eq!(checks.reads.load(Ordering::SeqCst), reads, "{max_rounds}");
        assert_eq!(failed(&h).len(), 1);
        // 守りの外のフォルダになった（守りが解けたのと同じ）。
        lost_in(&h, &session, "/tmp/deck-test-x");
        h.service.advance_merge_queue().unwrap();
        h.service.advance_merge_queue().unwrap();
        let told = failed(&h);
        assert_eq!(told.len(), 2, "{max_rounds} {told:?}");
        assert!(told[1].contains("PR #7（head 4444444）"), "{}", told[1]);
        let first = format!("{max_rounds}回中1回目");
        assert!(told[1].contains(&first), "{}", told[1]);
    }
}

/// bot を止めていた時間は、直しの時間の上限に数えない。止めずに上限を過ぎた PR は、今までどおり止まる（#2163）。
#[tokio::test]
async fn the_time_to_fix_does_not_run_while_the_bot_is_paused() {
    for paused in [true, false] {
        let (h, session, mut work) = fix_loop_harness(Default::default(), None).await;
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        let minutes = |count: u32| {
            for _ in 0..count {
                h.advance(5 * 60);
                h.service.advance_merge_queue().unwrap();
            }
        };
        minutes(6);
        if paused {
            pause_bot(&h);
        }
        minutes(24);
        if paused {
            resume_bot(&h);
        }
        minutes(12);
        h.owned_state(&session, SessionState::Idle, SessionRole::Work);
        ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
        let told = ci_texts(&h, &session, "CI が落ちました").len();
        let stops = fix_stops(&h.state().await).len();
        assert_eq!((told, stops), if paused { (2, 0) } else { (1, 1) });
        minutes(8);
        h.owned_state(&session, SessionState::Idle, SessionRole::Work);
        ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
        assert_eq!(
            fix_stops(&h.state().await).len(),
            1,
            "直していた時間が上限を過ぎた"
        );
    }
}

/// 続けて2つの head で同じ検査が落ちたら止める。利用者が「続けさせる」を選んだら数え直し、今の失敗を
/// もう一度知らせる。
#[tokio::test]
async fn the_same_failing_checks_twice_stop_until_the_user_continues() {
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(SameChecks))).await;
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 1);
    assert!(
        told[0].contains("<failed_checks>clippy\ntest</failed_checks>"),
        "{}",
        told[0]
    );

    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 1);
    let stops = fix_stops(&h.state().await);
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert!(
        stops[0]
            .ask
            .contains("は続けて2つの head で同じ検査が落ちたため"),
        "{}",
        stops[0].ask
    );
    assert!(
        stops[0].ask.contains("落ちた検査: clippy、test"),
        "{}",
        stops[0].ask
    );

    // 「続けさせる」を選ぶと、次の回に今の失敗をもう一度知らせる。
    let id = stops[0].id.clone();
    h.service
        .answer_attention(&id, choose(0, "continue"))
        .unwrap();
    h.service.advance_merge_queue().unwrap();
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("PR #7（head 2222222）"), "{}", told[1]);
    assert!(told[1].contains("5回中1回目"), "{}", told[1]);
}

/// 「止めたままにする」を選ぶか、判断待ちを閉じる（dismiss）と、head が変わっても知らせず、判断待ちも
/// 増やさない。CI が通るまで止めたまま。
#[tokio::test]
async fn a_kept_or_dismissed_stop_stays_stopped_on_new_heads() {
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    for (name, answer) in [("keep", choose(1, "keep").answer), ("dismiss", dismiss)] {
        let (h, session, mut work) =
            fix_loop_harness(Default::default(), Some(Arc::new(SameChecks))).await;
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
        let id = fix_stops(&h.state().await)[0].id.clone();
        let request = AnswerRequest {
            answer,
            idempotency_key: key(name),
            approval: None,
        };
        h.service.answer_attention(&id, request).unwrap();
        ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
        ci_round(&h, &mut work, "4444444aaa", CiState::Failed);
        assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 1, "{name}");
        assert!(
            fix_stops(&h.state().await).is_empty(),
            "{name}: 判断待ちは増やさない"
        );

        // CI が通ったら数え直す。
        ci_round(&h, &mut work, "5555555aaa", CiState::Passed);
        ci_round(&h, &mut work, "6666666aaa", CiState::Failed);
        let told = ci_texts(&h, &session, "CI が落ちました");
        assert_eq!(told.len(), 2, "{name}: {told:?}");
        assert!(told[1].contains("5回中1回目"), "{name}: {}", told[1]);
    }
}

/// 最初の知らせから上限の時間を過ぎてから落ちたら止める（サービスの時計で測る）。
#[tokio::test]
async fn ci_fix_notices_stop_after_the_time_limit() {
    let settings = deck_service::FixLoopSettings {
        max_rounds: 5,
        max_minutes: 30,
    };
    let (h, session, mut work) = fix_loop_harness(settings, None).await;
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    h.clock.0.fetch_add(20 * 60, Ordering::SeqCst);
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 2);
    h.clock.0.fetch_add(11 * 60, Ordering::SeqCst);
    ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 2);
    let stops = fix_stops(&h.state().await);
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert!(
        stops[0].ask.contains("最初の知らせから30分を過ぎても"),
        "{}",
        stops[0].ask
    );
    // 記録はデータの置き場のファイルに残る。
    let file = h.home.path().join("pr-notices.json");
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("\"o/r#7\""), "{saved}");
    assert!(saved.contains("\"time\""), "{saved}");
    assert!(saved.contains("\"saved_at\""), "{saved}");

    // PR が閉じたら記録を捨て、判断待ちを失効させる。
    let pr = work.pr.as_mut().unwrap();
    pr.state = PrState::Closed;
    pr.ci = None;
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.service.advance_merge_queue().unwrap();
    assert!(fix_stops(&h.state().await).is_empty());
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("\"o/r#7\""), "{saved}");
}

/// 落ちた検査を読めなくても（gh の失敗）、直しの知らせは送る。同じ検査の条件は見ない。
#[tokio::test]
async fn ci_fix_notices_go_out_when_the_checks_cannot_be_read() {
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(BrokenChecks))).await;
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told.iter().all(|t| !t.contains("<failed_checks>")),
        "{told:?}"
    );
    assert!(told[1].contains("5回中2回目"), "{}", told[1]);
    assert!(fix_stops(&h.state().await).is_empty());
}

/// 検査が出そろっていない head では、同じ検査の条件を見ない。出そろったら読み直して、前の head と
/// 比べる。
#[tokio::test]
async fn unfinished_checks_are_compared_once_they_finish() {
    let checks = ToggleChecks::default();
    checks.pending.store(true, Ordering::SeqCst);
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(checks.clone()))).await;

    // 出そろわないうちは、同じ検査が落ちていても止めない。
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 3, "{told:?}");
    assert!(
        told.iter().all(|t| !t.contains("<failed_checks>")),
        "{told:?}"
    );
    assert!(fix_stops(&h.state().await).is_empty());

    // 知らせた head の検査は次の回に読み直し、まだ出そろっていなければ間を空けてから読む。
    let reads = checks.reads.load(Ordering::SeqCst);
    h.service.advance_merge_queue().unwrap();
    assert_eq!(checks.reads.load(Ordering::SeqCst), reads + 1);
    h.service.advance_merge_queue().unwrap();
    assert_eq!(checks.reads.load(Ordering::SeqCst), reads + 1);

    // 今の head の検査が出そろったら読み直す。前の head は出そろわないまま変わったので比べない。
    checks.pending.store(false, Ordering::SeqCst);
    h.clock.0.fetch_add(60, Ordering::SeqCst);
    h.service.advance_merge_queue().unwrap();
    assert!(fix_stops(&h.state().await).is_empty());

    // 次の head が、知らせたときは出そろっていなくても、出そろってから同じなら止める。
    checks.pending.store(true, Ordering::SeqCst);
    ci_round(&h, &mut work, "4444444aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 4);
    assert!(fix_stops(&h.state().await).is_empty());
    checks.pending.store(false, Ordering::SeqCst);
    h.clock.0.fetch_add(60, Ordering::SeqCst);
    h.service.advance_merge_queue().unwrap();
    let stops = fix_stops(&h.state().await);
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!(stops[0].id.0, "fix-loop:o:r:7:4444444aaa");
    assert!(
        stops[0].ask.contains("同じ検査が落ちたため"),
        "{}",
        stops[0].ask
    );
    assert!(
        stops[0].ask.contains("落ちた検査: test"),
        "{}",
        stops[0].ask
    );
    // 止めたあとは読みに行かない。
    let reads = checks.reads.load(Ordering::SeqCst);
    ci_round(&h, &mut work, "5555555aaa", CiState::Failed);
    assert_eq!(checks.reads.load(Ordering::SeqCst), reads);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 4);
}

/// 判断待ちを開けなかった止めは、次の回に開き直す。
#[tokio::test]
async fn a_fix_stop_that_could_not_be_opened_is_opened_on_the_next_round() {
    let settings = deck_service::FixLoopSettings {
        max_rounds: 1,
        max_minutes: 120,
    };
    let (h, session, mut work) = fix_loop_harness(settings, None).await;
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);

    // 同じ head の閉じた判断待ちと、その代わりに使う ID がもうあって、開くのに失敗する。
    let now = h.clock.0.load(Ordering::SeqCst);
    let base = "fix-loop:o:r:7:2222222aaa".to_string();
    let taken = format!("{base}:{now:x}");
    for id in [&base, &taken] {
        let mut closed = attention(id, AttentionKind::Decision);
        closed.status = AttentionStatus::Dismissed;
        closed.resolved_at = Some(at(now));
        h.emit(vec![DeckEvent::AttentionOpened(closed)]);
    }
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 1);
    assert!(fix_stops(&h.state().await).is_empty());

    // 次の回に開き直す。開いたあとは増やさない。
    h.clock.0.fetch_add(1, Ordering::SeqCst);
    h.service.advance_merge_queue().unwrap();
    h.service.advance_merge_queue().unwrap();
    let stops = fix_stops(&h.state().await);
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!(stops[0].id.0, format!("{base}:{:x}", now + 1));
    assert!(
        stops[0].ask.contains("PR o/r#7（head 2222222）"),
        "{}",
        stops[0].ask
    );
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 1);
}

/// PR #7 のマージキューの失敗。
fn failed_entry(id: &str, head: &str) -> MergeQueueEntry {
    MergeQueueEntry {
        id: MergeQueueEntryId(id.into()),
        project: ProjectId("p".into()),
        pr: GitHubItem::new(work_ref(1).repo, IssueNumber(7)),
        title: "W".into(),
        url: String::new(),
        base: "develop".into(),
        head_sha: head.into(),
        state: MergeQueueState::Failed,
        position: 0,
        enqueued_at: at(T0),
        updated_at: at(T0),
        requested_by: None,
        updating_from: None,
        merge_sha: None,
        message: Some("CI が落ちた".into()),
    }
}

/// 直しを止めた PR には、マージキューの失敗も知らせない。
#[tokio::test]
async fn queue_failures_are_not_sent_after_a_fix_stop() {
    let settings = deck_service::FixLoopSettings {
        max_rounds: 1,
        max_minutes: 120,
    };
    let (h, session, mut work) = fix_loop_harness(settings, None).await;
    // 止める前は届く。
    h.emit(vec![DeckEvent::MergeQueueUpdated(failed_entry(
        "q1",
        "0000000aaa",
    ))]);
    h.service.advance_merge_queue().unwrap();
    assert_eq!(
        ci_texts(&h, &session, "マージキューで止まりました").len(),
        1
    );
    let stopped = ci_texts(&h, &session, "マージキューで止まりました");
    assert!(
        stopped[0].contains("外だと確かめられたときの1回だけ"),
        "{stopped:?}"
    );
    assert!(
        stopped[0].contains("merge 先だけなら通り、この PR と合わせると落ちるものは、外に数えず"),
        "{stopped:?}"
    );

    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    assert_eq!(fix_stops(&h.state().await).len(), 1);
    h.emit(vec![DeckEvent::MergeQueueUpdated(failed_entry(
        "q2",
        "2222222aaa",
    ))]);
    h.service.advance_merge_queue().unwrap();
    h.service.advance_merge_queue().unwrap();
    assert_eq!(
        ci_texts(&h, &session, "マージキューで止まりました").len(),
        1
    );
}

/// 同じ head の再実行で CI が通ったら（「CI が通りました」の節目はもう扱った）、知らせずに数え直し、
/// 判断待ちを失効させる。
#[tokio::test]
async fn a_rerun_that_passes_on_the_same_head_resets_the_count() {
    let settings = deck_service::FixLoopSettings {
        max_rounds: 1,
        max_minutes: 120,
    };
    let (h, session, mut work) = fix_loop_harness(settings, None).await;
    ci_round(&h, &mut work, "1111111aaa", CiState::Passed);
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 1);
    // 再実行で同じ head が通った。
    ci_round(&h, &mut work, "1111111aaa", CiState::Passed);
    assert!(ci_texts(&h, &session, "CI が通りました").is_empty());

    // 数え直したので、上限1回でも次の head の失敗は知らせる。
    ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
    let told = ci_texts(&h, &session, "CI が落ちました");
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("1回中1回目"), "{}", told[1]);

    // 止めたあとに、もう通ったことのある head に戻って通っても、判断待ちを失効させて数え直す。
    ci_round(&h, &mut work, "3333333aaa", CiState::Failed);
    assert_eq!(fix_stops(&h.state().await).len(), 1);
    ci_round(&h, &mut work, "1111111aaa", CiState::Passed);
    assert!(fix_stops(&h.state().await).is_empty());
    ci_round(&h, &mut work, "4444444aaa", CiState::Failed);
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 3);
}

/// どの記録からも指されていない、開いている止めの判断待ち（記録が古くて捨てたときなど）は失効させる。
#[tokio::test]
async fn fix_stops_without_a_record_are_superseded() {
    let (h, _session, _work) = fix_loop_harness(Default::default(), None).await;
    let mut left = attention("fix-loop:o:r:7:1111111aaa", AttentionKind::Decision);
    left.options = vec!["続ける".into(), "止める".into()];
    h.emit(vec![DeckEvent::AttentionOpened(left)]);
    assert_eq!(fix_stops(&h.state().await).len(), 1);
    h.service.advance_merge_queue().unwrap();
    assert!(fix_stops(&h.state().await).is_empty());
}

#[tokio::test]
async fn dot_can_choose_the_host_that_starts_the_work() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let nope = serde_json::json!({ "track": track, "prompt": "実装して", "host": "nope" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", nope).await;
    assert!(is_error && text.contains("hosts"), "{text}");
    let service = serde_json::json!({ "track": track, "prompt": "実装して", "host": "service" });
    assert!(written(&app, "start_track_session", service).await["session"].is_string());
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    assert_eq!(spec.remote, None);
}

// ---- Slack の読み取り ----

const SLACK_NOTICE: &str = "［Deck からの Slack の知らせ］";

fn slack_channels() -> Vec<deck_sources::SlackChannel> {
    vec![deck_sources::SlackChannel {
        id: "C0GENERAL1".into(),
        name: Some("general".into()),
    }]
}

fn slack_me() -> deck_sources::fake::FakeSlack {
    deck_sources::fake::FakeSlack::default()
        .respond_with_scopes(
            "auth.test",
            serde_json::json!({ "ok": true, "user_id": "UME" }),
            &["channels:history", "users:read"],
        )
        .respond(
            "users.info user=UTA",
            serde_json::json!({ "ok": true, "user": { "profile": { "display_name": "田中" } } }),
        )
}

/// Slack を設定した harness。既読のファイルは一時フォルダに置く。
fn slack_harness(
    fake: deck_sources::fake::FakeSlack,
) -> (
    Harness,
    Arc<deck_sources::fake::FakeSlack>,
    tempfile::TempDir,
) {
    let h = harness();
    let fake = Arc::new(fake);
    let dir = tempfile::tempdir().unwrap();
    let reader = deck_sources::SlackReader::new(fake.clone(), slack_channels());
    h.service
        .enable_slack(deck_service::SlackAccess::new(
            reader,
            dir.path().join("slack-seen.json"),
            Some(Duration::from_secs(3600)),
        ))
        .unwrap();
    (h, fake, dir)
}

#[tokio::test]
async fn dot_reads_slack_only_in_the_set_channels_and_writes_nothing() {
    let since = T0 - 86_400;
    let fake = slack_me().respond(
        &format!("conversations.history channel=C0GENERAL1 limit=100 oldest={since}.000000"),
        serde_json::json!({ "ok": true, "messages": [
            { "ts": format!("{}.000100", T0 - 60), "user": "UTA", "text": "<@UME> 会議の資料は金曜締切です" },
        ] }),
    );
    let (h, fake, _dir) = slack_harness(fake);
    let app = mcp_router(h.service.clone());
    let listed = mcp(&app, "global", "tools/list", serde_json::json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let slack = tools
        .iter()
        .find(|t| t["name"] == "read_slack")
        .expect("Slack を設定したら出す");
    assert_eq!(slack["annotations"]["readOnlyHint"], true);
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;

    let before = h.state().await.rev;
    for channel in ["#random", "C0OTHER003", "D0DM000004"] {
        let args = serde_json::json!({ "channel": channel });
        let (is_error, text) = tool(&app, "project-p", "read_slack", args).await;
        assert!(is_error, "{channel}");
        assert!(
            text.contains("読んでよいチャンネルに入っていない"),
            "{text}"
        );
    }
    assert!(
        fake.calls().is_empty(),
        "決めていないチャンネルと DM は Slack を呼ぶ前に断る"
    );

    let args = serde_json::json!({ "channel": "general", "days": 1 });
    let (is_error, text) = tool(&app, "project-p", "read_slack", args).await;
    assert!(!is_error, "{text}");
    let read: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(read["messages"][0]["channel"], "#general");
    assert_eq!(read["messages"][0]["from"], "田中");
    assert_eq!(read["messages"][0]["mentions_me"], true);
    assert_eq!(read["messages"][0]["text"], "@UME 会議の資料は金曜締切です");

    // new は統括 bot だけが使う。
    let (is_error, _) = tool(
        &app,
        "project-p",
        "read_slack",
        serde_json::json!({ "new": true }),
    )
    .await;
    assert!(is_error);
    // 読むだけで、Deck は変わらない。
    assert_eq!(h.state().await.rev, before);
    // 書き込む API は呼ばない。
    assert!(
        fake.calls()
            .iter()
            .all(|call| ["auth.test", "users.info", "conversations."]
                .iter()
                .any(|ok| call.starts_with(ok))),
        "{:?}",
        fake.calls()
    );
}

#[tokio::test]
async fn read_slack_is_hidden_and_refused_without_settings() {
    let h = harness();
    let app = mcp_router(h.service.clone());
    let listed = mcp(&app, "global", "tools/list", serde_json::json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().all(|t| t["name"] != "read_slack"));
    let (is_error, text) = tool(
        &app,
        "global",
        "read_slack",
        serde_json::json!({ "channel": "general" }),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("Slack を設定していない"), "{text}");
}

#[tokio::test]
async fn global_dot_hears_about_new_slack_messages_once() {
    let first = format!("{}.000100", T0 + 100);
    let second = format!("{}.000200", T0 + 200);
    let mine = format!("{}.000300", T0 + 300);
    let fake = slack_me()
        // 1時間後の見回り：初めて見たとき（T0）より新しい発言。
        .respond(
            &format!("conversations.history channel=C0GENERAL1 limit=50 oldest={T0}.000000"),
            serde_json::json!({ "ok": true, "messages": [
                { "ts": mine, "user": "UME", "text": "了解です" },
                { "ts": second, "user": "UTA", "text": "日程を 12/20 に変えます" },
                { "ts": first, "user": "UTA", "text": "締切は 12/14 です" },
            ] }),
        )
        // 統括 bot が new で読む：前に読んだところがないので7日前から。
        .respond(
            &format!(
                "conversations.history channel=C0GENERAL1 limit=100 oldest={}.000000",
                T0 + 3600 - 7 * 86_400
            ),
            serde_json::json!({ "ok": true, "messages": [
                { "ts": first, "user": "UTA", "text": "締切は 12/14 です" },
                { "ts": second, "user": "UTA", "text": "日程を 12/20 に変えます" },
            ] }),
        )
        // 次の見回り：知らせたところ（自分の発言）より新しい発言はない。
        .respond(
            &format!("conversations.history channel=C0GENERAL1 limit=50 oldest={mine}"),
            serde_json::json!({ "ok": true, "messages": [] }),
        );
    let (h, fake, dir) = slack_harness(fake);
    let notices = |h: &Harness| -> Vec<String> {
        h.sent()
            .into_iter()
            .map(|(_, text)| text)
            .filter(|text| text.starts_with(SLACK_NOTICE))
            .collect()
    };

    // 初めては、今を起点にするだけで、昔の発言を読まない。
    h.service.slack_tick();
    assert!(fake.calls().is_empty());
    h.advance(60);
    h.service.slack_tick();
    assert!(fake.calls().is_empty(), "間隔の前は見ない");

    h.advance(3600 - 60);
    h.service.slack_tick();
    h.service.tick_coordinators();
    let sent = notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("#general 2件"),
        "自分の発言は数えない: {}",
        sent[0]
    );
    assert!(sent[0].contains("new: true"));

    // 統括 bot が新しい分を読む。
    let app = mcp_router(h.service.clone());
    let (is_error, text) = tool(
        &app,
        "global",
        "read_slack",
        serde_json::json!({ "new": true }),
    )
    .await;
    assert!(!is_error, "{text}");
    let read: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(read["messages"].as_array().unwrap().len(), 2);
    let saved = std::fs::read_to_string(dir.path().join("slack-seen.json")).unwrap();
    assert!(saved.contains(&second) && saved.contains(&mine), "{saved}");
    assert!(
        !saved.contains("xoxp"),
        "既読のファイルにトークンは入らない"
    );

    // 同じ発言はもう知らせない。
    h.advance(3600);
    h.service.slack_tick();
    h.service.tick_coordinators();
    assert_eq!(notices(&h).len(), 1);
}

#[tokio::test]
async fn read_slack_new_marks_only_what_it_returned() {
    let since = format!("{}.000000", T0 - 7 * 86_400);
    let ts: Vec<String> = (1..=4)
        .map(|i| format!("{}.000{i}00", T0 - 400 + i * 60))
        .collect();
    let message =
        |i: usize| serde_json::json!({ "ts": ts[i], "user": "UTA", "text": format!("発言{i}") });
    let fake = slack_me()
        // 件数の上限で切ると、Slack は新しいほうを返す。
        .respond(
            &format!("conversations.history channel=C0GENERAL1 limit=2 oldest={since}"),
            serde_json::json!({ "ok": true, "has_more": true, "messages": [message(3), message(2)] }),
        )
        // 切られた古いほうを、さかのぼって読む。
        .respond(
            &format!(
                "conversations.history channel=C0GENERAL1 limit=200 oldest={since} latest={}",
                ts[2]
            ),
            serde_json::json!({ "ok": true, "messages": [message(1), message(0)] }),
        )
        // 2回目は、1回目に返した最後の発言より後だけ。
        .respond(
            &format!("conversations.history channel=C0GENERAL1 limit=2 oldest={}", ts[1]),
            serde_json::json!({ "ok": true, "messages": [message(3), message(2)] }),
        );
    let (h, _fake, dir) = slack_harness(fake);
    let app = mcp_router(h.service.clone());
    let texts = |read: &serde_json::Value| -> Vec<String> {
        read["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["text"].as_str().unwrap().to_string())
            .collect()
    };

    let args = serde_json::json!({ "new": true, "limit": 2 });
    let (is_error, text) = tool(&app, "global", "read_slack", args.clone()).await;
    assert!(!is_error, "{text}");
    let first: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(texts(&first), ["発言0", "発言1"], "古いほうから返す");
    assert_eq!(first["has_more"], true);
    let saved = std::fs::read_to_string(dir.path().join("slack-seen.json")).unwrap();
    assert!(saved.contains(&ts[1]) && !saved.contains(&ts[3]), "{saved}");

    let (is_error, text) = tool(&app, "global", "read_slack", args).await;
    assert!(!is_error, "{text}");
    let second: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        texts(&second),
        ["発言2", "発言3"],
        "返していない発言は既読にしない"
    );
    assert_eq!(second["has_more"], false);
    let saved = std::fs::read_to_string(dir.path().join("slack-seen.json")).unwrap();
    assert!(saved.contains(&ts[3]), "{saved}");
}

/// `ts` の参加の知らせ（read_slack では読まない）。
fn slack_join(ts: &str) -> serde_json::Value {
    serde_json::json!({ "ts": ts, "subtype": "channel_join", "user": "UTA", "text": "joined" })
}

/// 参加の知らせだけの、上限（200件）いっぱいのページ。ts は `{secs}.000001`〜`{secs}.000200`。
fn slack_joins_page(secs: i64) -> serde_json::Value {
    let joins: Vec<serde_json::Value> = (1..=200)
        .rev()
        .map(|k| slack_join(&format!("{secs}.{k:06}")))
        .collect();
    serde_json::json!({ "ok": true, "has_more": true, "messages": joins })
}

#[tokio::test]
async fn read_slack_new_walks_past_pages_of_only_joins() {
    let since = format!("{}.000000", T0 - 7 * 86_400);
    let ts: Vec<String> = (1..=4)
        .map(|i| format!("{}.000{i}00", T0 - 400 + i * 60))
        .collect();
    let message =
        |i: usize| serde_json::json!({ "ts": ts[i], "user": "UTA", "text": format!("発言{i}") });
    let first_join = format!("{}.000500", T0 - 190);
    let fake = slack_me()
        .respond(
            &format!("conversations.history channel=C0GENERAL1 limit=2 oldest={since}"),
            serde_json::json!({ "ok": true, "has_more": true, "messages": [message(3), slack_join(&first_join)] }),
        )
        // さかのぼった1ページが参加の知らせだけでも、その一番古い ts からさらにさかのぼる。
        .respond(
            &format!(
                "conversations.history channel=C0GENERAL1 limit=200 oldest={since} latest={first_join}"
            ),
            slack_joins_page(T0 - 200),
        )
        .respond(
            &format!(
                "conversations.history channel=C0GENERAL1 limit=200 oldest={since} latest={}.000001",
                T0 - 200
            ),
            serde_json::json!({ "ok": true, "messages": [message(2), message(1), message(0)] }),
        );
    let (h, _fake, _dir) = slack_harness(fake);
    let app = mcp_router(h.service.clone());
    let args = serde_json::json!({ "new": true, "limit": 2 });
    let (is_error, text) = tool(&app, "global", "read_slack", args).await;
    assert!(!is_error, "{text}");
    let read: serde_json::Value = serde_json::from_str(&text).unwrap();
    let texts: Vec<&str> = read["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["発言0", "発言1"], "古いほうから返す");
    assert_eq!(read["has_more"], true);
    assert_eq!(read["skipped_older"], false);
}

#[tokio::test]
async fn read_slack_new_says_plainly_when_it_skipped_older_messages() {
    let since = format!("{}.000000", T0 - 7 * 86_400);
    let newest = format!("{}.000100", T0 - 60);
    let first_join = format!("{}.000500", T0 - 100);
    let mut fake = slack_me().respond(
        &format!("conversations.history channel=C0GENERAL1 limit=2 oldest={since}"),
        serde_json::json!({ "ok": true, "has_more": true, "messages": [
            { "ts": newest, "user": "UTA", "text": "新しい発言" },
            slack_join(&first_join),
        ] }),
    );
    // さかのぼる上限（10ページ）まで、まだ古いほうが残る。
    let mut latest = first_join.clone();
    for page in 1..=10 {
        let secs = T0 - 100 - page;
        fake = fake.respond(
            &format!(
                "conversations.history channel=C0GENERAL1 limit=200 oldest={since} latest={latest}"
            ),
            slack_joins_page(secs),
        );
        latest = format!("{secs}.000001");
    }
    let (h, _fake, dir) = slack_harness(fake);
    let app = mcp_router(h.service.clone());
    let args = serde_json::json!({ "new": true, "limit": 2 });
    let (is_error, text) = tool(&app, "global", "read_slack", args).await;
    assert!(!is_error, "{text}");
    let read: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(read["messages"].as_array().unwrap().len(), 1);
    assert_eq!(read["skipped_older"], true);
    // 飛ばした発言は new ではもう読まないので、続きを読めるとは言わない。
    assert_eq!(read["has_more"], false);
    let note = read["note"].as_str().unwrap();
    assert!(note.contains("飛ばした"), "{note}");
    assert!(!note.contains("続きを読める"), "{note}");
    let saved = std::fs::read_to_string(dir.path().join("slack-seen.json")).unwrap();
    assert!(saved.contains(&newest), "{saved}");
}

#[tokio::test]
async fn dot_ask_shows_impacts_and_hears_an_answer_approved_with_edits() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    // 影響の数が選択肢と合わない問いは断る。
    let bad = serde_json::json!({
        "question": "出しますか", "options": ["承認", "却下"], "recommended": 0,
        "impacts": [{ "files": ["a.rs"] }],
    });
    let (is_error, _) = tool(&app, "project-p", "ask_user", bad).await;
    assert!(is_error);
    // 一覧が長すぎる影響は断る（値ごとの上限の内でも、全体の上限を超える）。
    let long: Vec<String> = (0..10).map(|n| format!("{n}{}", "x".repeat(150))).collect();
    let bad = serde_json::json!({
        "question": "出しますか", "options": ["承認", "却下"], "recommended": 0,
        "impacts": [{ "files": long }, { "destinations": long }],
    });
    let (is_error, _) = tool(&app, "project-p", "ask_user", bad).await;
    assert!(is_error);
    // `impacts: null` は影響なしとして受ける。
    let plain = serde_json::json!({
        "question": "影響なしで出しますか", "options": ["承認", "却下"], "recommended": 0, "impacts": null,
    });
    let plain = written(&app, "ask_user", plain).await;
    let plain_id = asked_id(&plain);
    let state = h.state().await;
    let plain_item = state.attention.iter().find(|a| a.id == plain_id).unwrap();
    assert_eq!(plain_item.ask, "影響なしで出しますか");

    let arguments = serde_json::json!({
        "question": "リリースノートを出しますか", "options": ["承認", "却下"], "recommended": 0,
        "impacts": [
            { "files": ["docs/release.md"], "destinations": ["Slack #release"], "cost": "なし", "time": "約5分" },
            null,
        ],
    });
    let id = asked_id(&written(&app, "ask_user", arguments.clone()).await);
    let again = written(&app, "ask_user", arguments).await;
    assert_eq!(asked_id(&again), id, "影響を添えた同じ質問も増やさない");
    let state = h.state().await;
    let item = state.attention.iter().find(|a| a.id == id).unwrap();
    assert!(
        item.ask.contains(
            "- 「承認」 ファイル `docs/release.md` ／ 送り先 Slack #release ／ 費用 なし ／ 時間 約5分"
        ),
        "{}",
        item.ask
    );
    assert!(!item.ask.contains("「却下」"), "{}", item.ask);
    let display = item.display.as_ref().unwrap();
    assert!(display.can_edit, "bot の質問は修正して答えられる");
    assert!(display.one_tap, "そのまま選ぶのは1タップのまま");

    // 直してほしいことが空なら断る。
    let empty = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: Some("  ".into()),
        reason: None,
    });
    error(answer(&h, &id, empty, "e").await, ApiErrorKind::Invalid).await;

    let edited = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: Some("題を「12月の変更」にして".into()),
        reason: None,
    });
    let closed: AttentionItem = read(answer(&h, &id, edited, "c").await).await;
    assert_eq!(closed.status, AttentionStatus::Answered);
    assert_eq!(
        closed.display.unwrap().answer_summary.as_deref(),
        Some("承認（修正：題を「12月の変更」にして）")
    );
    let told = answer_notices(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("選んだもの: 承認"), "{told:?}");
    assert!(told[0].contains("修正して承認"), "{told:?}");
    assert!(
        told[0].contains("選んだ案に添えて直してほしいこと:\n題を「12月の変更」にして"),
        "{told:?}"
    );
}

#[tokio::test]
async fn dot_write_approved_with_edits_runs_the_edited_text_only() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let arguments = serde_json::json!({ "title": "設定の画面を作る", "body": "詳しく" });
    let reply = written(&app, "create_issue", arguments).await;
    assert_eq!(reply["status"], "awaiting_approval");
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    let item = h
        .state()
        .await
        .attention
        .into_iter()
        .find(|a| a.id == id)
        .unwrap();
    let display = item.display.as_ref().unwrap();
    assert!(display.can_edit);
    let impact = display.impact.as_ref().unwrap();
    assert_eq!(impact.destinations, ["GitHub の o/r に Issue を作る"]);
    let preview = &item.permission.as_ref().unwrap().input_preview;
    let mut input: serde_json::Value = serde_json::from_str(preview).unwrap();

    // 文の欄のほか（作成先など）は直せない。以後も許可とも一緒に使えない。
    let mut moved = input.clone();
    moved["repo"] = serde_json::json!({ "owner": "x", "name": "y" });
    let edit = |input: &serde_json::Value, remember| {
        AttentionAnswer::Allow(AllowAnswer {
            remember,
            edited_input: Some(input.to_string()),
            edited_risk: None,
        })
    };
    error(
        answer(&h, &id, edit(&moved, false), "m").await,
        ApiErrorKind::Invalid,
    )
    .await;
    input["body"] = "直した本文".into();
    error(
        answer(&h, &id, edit(&input, true), "r").await,
        ApiErrorKind::Invalid,
    )
    .await;
    assert!(h.github.state().issues.is_empty());

    let closed: AttentionItem = read(answer(&h, &id, edit(&input, false), "a").await).await;
    assert_eq!(closed.status, AttentionStatus::Answered);
    assert_eq!(
        closed.display.unwrap().answer_summary.as_deref(),
        Some("許可（修正して）")
    );
    let issues = h.github.state().issues.clone();
    assert_eq!(issues.len(), 1);
    assert!(issues[0].starts_with("直した本文"), "{issues:?}");
    let told = notices(&h);
    assert!(told[0].1.contains("修正して承認"), "{told:?}");
    assert!(told[0].1.contains("直した本文"), "{told:?}");
}

/// dot に送った Todo の知らせ（起こしたときの最初の指示も含む）。
fn todo_notices(h: &Harness) -> Vec<String> {
    const HEAD: &str = "［Deck からの Todo の知らせ］";
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            RuntimeCall::Send { text, .. } if text.contains(HEAD) => Some(text),
            RuntimeCall::Start(spec)
                if spec.prompt.as_deref().is_some_and(|p| p.contains(HEAD)) =>
            {
                spec.prompt
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn todo_tracks_wake_the_dot_once_until_a_reminder_is_due() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    // 取り込んだ Track は Idea で始まるので、利用者が Todo に上げる（#299）。
    for issue in [1, 2] {
        let id = card_of(&h.state().await, issue).track.id;
        let adopt = UpdateTrackRequest {
            column: Some(Column::Todo),
            ..track_change(&format!("adopt{issue}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &adopt).await).await;
    }
    let state = h.state().await;
    assert_eq!(card_of(&state, 1).track.column, Column::Todo);

    // 作業の開始に承認が要るあいだは、起こしても判断待ちを開くだけなので知らせない。
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    assert!(todo_notices(&h).is_empty());

    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    let sent = todo_notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("2 件"), "{}", sent[0]);

    // 同じ Track は、間隔をあけても知らせ直さない。
    h.advance(11 * 60);
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    assert_eq!(todo_notices(&h).len(), 1);

    // 6時間たっても始まっていなければ、もう一度知らせる。
    h.advance(6 * 60 * 60);
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    assert_eq!(todo_notices(&h).len(), 2);

    // Todo が空なら起こさない。
    for (issue, k) in [(1, "i1"), (2, "i2")] {
        let id = card_of(&h.state().await, issue).track.id;
        let idea = UpdateTrackRequest {
            column: Some(Column::Idea),
            ..track_change(k)
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &idea).await).await;
    }
    h.advance(7 * 60 * 60);
    let calls = h.runtime.calls().len();
    h.service.notify_todo_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls);
    assert_eq!(todo_notices(&h).len(), 2);
}

/// 企画 p の dot の質問として、開いた判断待ちを `n` 件出す。
fn open_dot_asks(h: &Harness, n: usize) -> Vec<AttentionId> {
    let items: Vec<AttentionItem> = (0..n)
        .map(|i| {
            attention(
                &format!("dot-ask:project-p:held{i}"),
                AttentionKind::Question,
            )
        })
        .collect();
    let ids = items.iter().map(|item| item.id.clone()).collect();
    h.emit(items.into_iter().map(DeckEvent::AttentionOpened).collect());
    ids
}

#[tokio::test]
async fn many_open_asks_hold_the_todo_notice_until_they_drop_below_the_limit() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    for issue in [1, 2] {
        let id = card_of(&h.state().await, issue).track.id;
        let adopt = UpdateTrackRequest {
            column: Some(Column::Todo),
            ..track_change(&format!("adopt{issue}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &adopt).await).await;
    }
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    let ids = open_dot_asks(&h, 10);

    // 10件に届いたら、Todo の Track は知らせず、止めた理由と戻る条件を1回だけ知らせる。
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    let sent = todo_notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("判断待ちが 10 件"), "{}", sent[0]);
    assert!(sent[0].contains("10 件を下回れば"), "{}", sent[0]);
    assert!(!sent[0].contains("Track が 2 件あります"), "{}", sent[0]);
    h.advance(11 * 60);
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    assert_eq!(todo_notices(&h).len(), 1, "止めている間は知らせ直さない");

    // 1件答えて9件になったら戻し、戻したことを頭に書いて Todo の Track を知らせる。
    h.emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
        id: ids[0].clone(),
        status: AttentionStatus::Dismissed,
        answer: None,
        resolved_at: at(T0),
        resolution: None,
    })]);
    h.advance(11 * 60);
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    let sent = todo_notices(&h);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent[1].contains("9 件で上限の 10 件を下回った"),
        "{}",
        sent[1]
    );
    assert!(sent[1].contains("Track が 2 件あります"), "{}", sent[1]);
}

/// 企画ごとの上限（#272）で止め、止めている企画を画面向けに返し、上限を上げれば戻す。
#[tokio::test]
async fn a_project_limit_holds_the_todo_notice_and_lists_the_held_project() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    for issue in [1, 2] {
        let id = card_of(&h.state().await, issue).track.id;
        let adopt = UpdateTrackRequest {
            column: Some(Column::Todo),
            ..track_change(&format!("adopt{issue}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &adopt).await).await;
    }
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    let limit = |hold: u32, k: &str| SetAttentionLimitRequest {
        project: ProjectId("p".into()),
        hold_limit: Some(hold),
        daily_target: None,
        idempotency_key: key(k),
    };
    let set: AttentionLimits = read(h.post("/v2/attention-limits", &limit(4, "l4")).await).await;
    assert!(set.held.is_empty());
    open_dot_asks(&h, 4);

    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    let sent = todo_notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("判断待ちが 4 件"), "{}", sent[0]);
    assert!(sent[0].contains("4 件を下回れば"), "{}", sent[0]);
    let listed: AttentionLimits = read(h.get("/v2/attention-limits").await).await;
    assert_eq!(listed.held.len(), 1, "{listed:?}");
    let held = &listed.held[0];
    assert_eq!(
        (held.project.0.as_str(), held.open, held.limit),
        ("p", 4, 4)
    );
    assert!(held.since.is_some());

    // 上限を 5 に上げれば、次の見回りで戻して Todo の Track を知らせる。
    let raised: AttentionLimits = read(h.post("/v2/attention-limits", &limit(5, "l5")).await).await;
    assert!(raised.held.is_empty());
    h.advance(11 * 60);
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    let sent = todo_notices(&h);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent[1].contains("4 件で上限の 5 件を下回った"),
        "{}",
        sent[1]
    );
    assert!(sent[1].contains("Track が 2 件あります"), "{}", sent[1]);
}

#[tokio::test]
async fn a_todo_track_the_dot_never_starts_is_noticed_again_then_reported_and_closed() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    // 取り込んだ Track は Idea で始まるので、利用者が Todo に上げる（#299）。
    for issue in [1, 2] {
        let id = card_of(&h.state().await, issue).track.id;
        let adopt = UpdateTrackRequest {
            column: Some(Column::Todo),
            ..track_change(&format!("adopt{issue}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &adopt).await).await;
    }
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    assert_eq!(todo_notices(&h).len(), 1);
    let stalls = |state: &StateSnapshot| -> Vec<AttentionItem> {
        state
            .attention
            .iter()
            .filter(|a| a.id.0.starts_with("stall:todo:"))
            .cloned()
            .collect()
    };

    // 30分たっても始まらなければ、見張りが1回だけ知らせ直させる。
    h.advance(30 * 60);
    h.service.watch_stalls().unwrap();
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    assert_eq!(todo_notices(&h).len(), 2);
    assert!(stalls(&h.state().await).is_empty());

    // 知らせ直して30分たっても始まらなければ、利用者に1つの判断待ちで知らせる。
    h.advance(30 * 60);
    h.service.watch_stalls().unwrap();
    let open = stalls(&h.state().await);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].kind, AttentionKind::Blocked);
    assert!(
        open[0].ask.contains("Todo の Track が始まっていません"),
        "{}",
        open[0].ask
    );
    // 5分より詰めては見張らず、開いている間は重ねて開かない。
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert_eq!(stalls(&h.state().await).len(), 1);

    // Todo から出れば、止まりが解けたので判断待ちは失効する。
    for (issue, k) in [(1, "i1"), (2, "i2")] {
        let id = card_of(&h.state().await, issue).track.id;
        let idea = UpdateTrackRequest {
            column: Some(Column::Idea),
            ..track_change(k)
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &idea).await).await;
    }
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert!(stalls(&h.state().await).is_empty());
}

#[tokio::test]
async fn a_wip_track_without_a_moving_session_is_told_to_the_dot_then_reported_and_closed() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    let id = card_of(&h.state().await, 1).track.id;
    let wip = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("wip1")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &wip).await).await;
    // dot が承認なしで始められる企画（始められなければ、セッションのない Track は見ない）。
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    let left_notices = |h: &Harness| -> Vec<String> {
        h.runtime
            .calls()
            .into_iter()
            .filter_map(|c| match c {
                RuntimeCall::Send { text, .. } if text.contains("作業中の列にありますが") => {
                    Some(text)
                }
                RuntimeCall::Start(spec)
                    if spec
                        .prompt
                        .as_deref()
                        .is_some_and(|p| p.contains("作業中の列にありますが")) =>
                {
                    spec.prompt
                }
                _ => None,
            })
            .collect()
    };
    let stalls = |state: &StateSnapshot| -> Vec<AttentionItem> {
        state
            .attention
            .iter()
            .filter(|a| a.id.0.starts_with("stall:left:"))
            .cloned()
            .collect()
    };

    // 作業中になってすぐは知らせない。30分たっても動かなければ、dot に1回知らせる。
    h.service.watch_stalls().unwrap();
    h.service.tick_coordinators();
    assert!(left_notices(&h).is_empty());
    h.advance(30 * 60);
    h.service.watch_stalls().unwrap();
    h.service.tick_coordinators();
    let sent = left_notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("start_track_session"), "{}", sent[0]);
    assert!(stalls(&h.state().await).is_empty());

    // 知らせて30分たっても動かなければ、利用者に知らせる。dot には知らせ直さない。
    h.advance(30 * 60);
    h.service.watch_stalls().unwrap();
    h.service.tick_coordinators();
    assert_eq!(left_notices(&h).len(), 1);
    let open = stalls(&h.state().await);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].kind, AttentionKind::Blocked);
    assert!(
        open[0].ask.contains("作業が動いていない Track"),
        "{}",
        open[0].ask
    );

    // 作業中から出れば、止まりが解けたので判断待ちは失効する。
    let todo = UpdateTrackRequest {
        column: Some(Column::Todo),
        ..track_change("todo1")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &todo).await).await;
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert!(stalls(&h.state().await).is_empty());
}

/// 作業中の列なのに作業が動いていない Track は、見張りが見つけたら看板のカードの Agent の札を赤くする
/// （#49）。作業が動けば戻る。
#[tokio::test]
async fn a_wip_track_whose_work_does_not_move_is_shown_red_on_the_board() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id;
    let wip = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("wip1")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &wip).await).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    let id = h.start(SessionRole::Work, "w").await.session.id;
    let set = |state: SessionState| {
        let mut seen = session(&id.0, state);
        seen.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        seen.role = Some(SessionRole::Work);
        seen
    };
    h.emit(vec![
        DeckEvent::SessionUpdated(set(SessionState::Idle)),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(track.clone()),
            session: id.clone(),
        }),
    ]);
    let agent = |state: &StateSnapshot| card_of(state, 1).display.agent;

    h.service.watch_stalls().unwrap();
    assert_ne!(agent(&h.state().await).tone, CardTone::Failed);
    h.advance(30 * 60);
    h.service.watch_stalls().unwrap();
    let shown = agent(&h.state().await);
    assert_eq!(shown.label, "作業中だが、作業が動いていない");
    assert_eq!(shown.tone, CardTone::Failed);

    // 作業が動けば、次の見張りで戻る。
    h.emit(vec![DeckEvent::SessionUpdated(set(SessionState::Working))]);
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert_ne!(agent(&h.state().await).tone, CardTone::Failed);
}

/// 利用者が見送った Issue（「見送り」ラベル）は、bot が Track に入れられない（#163）。
#[tokio::test]
async fn the_bot_cannot_bring_back_a_declined_issue() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let mut work = work_summary(9, Column::Idea);
    work.tags.push(Tag("見送り".into()));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    let before = h.state().await;
    let (is_error, text) = tool(&app, "project-p", "create_track", dot_new_track("T", 9)).await;
    assert!(is_error && text.contains("見送った"), "{text}");
    assert_eq!(h.state().await.tracks, before.tracks);
}

/// bot は Idea の Track の Issue に精査を書ける。承認は Issue 化と同じ設定で、Idea の列でない Track には
/// 書かない（#163）。
#[tokio::test]
async fn dot_reviews_an_idea_with_a_marked_comment_after_approval() {
    // #1 の Track は Idea のまま（`dot_harness` は採用する）。
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    for kind in [DotWriteKind::StartSession, DotWriteKind::SendMessage] {
        set_mode(&h, kind, ApprovalMode::Auto, &format!("auto-{kind:?}")).await;
    }
    let track = card_of(&h.state().await, 1).track.id.0;
    let arguments = serde_json::json!({
        "track": track, "recommend": "adopt", "text": " 良い点: 早い\n勧めの理由: 小さい ",
    });
    let reply = written(&app, "review_idea", arguments.clone()).await;
    assert_eq!(reply["status"], "awaiting_approval", "{reply}");
    assert!(h.github.state().comments.is_empty(), "承認までは書かない");
    let id = AttentionId(reply["attention"].as_str().unwrap().into());
    let ask = h
        .state()
        .await
        .attention
        .into_iter()
        .find(|a| a.id == id)
        .unwrap()
        .ask;
    assert!(ask.contains("精査（勧め: 採用）"), "{ask}");
    let _: AttentionItem = read(answer(&h, &id, allow(), "a").await).await;
    let comments = h.github.state().comments.clone();
    let [(path, body)] = comments.as_slice() else {
        panic!("{comments:?}");
    };
    assert_eq!(path, "repos/o/r/issues/1/comments");
    // 最後の行は、結果が分からないときに探すための目印（#1186）。
    let (review, mark) = body.rsplit_once("\n\n").unwrap();
    assert_eq!(
        review,
        "<!-- deck-idea-review: adopt by=dot -->\n\n良い点: 早い\n勧めの理由: 小さい"
    );
    assert!(mark.starts_with("<!-- deck-write:"), "{mark}");

    // 承認を待つ間に利用者が保留にしたら、承認しても書かない。保留中の Idea には頼めもしない。
    let second = card_of(&h.state().await, 2).track.id.0;
    let review = serde_json::json!({ "track": second, "recommend": "decline", "text": "重複" });
    let waiting = written(&app, "review_idea", review.clone()).await;
    let id = AttentionId(waiting["attention"].as_str().unwrap().into());
    let now = at(h.clock.0.load(Ordering::SeqCst));
    let hold = TriageTrackRequest {
        decision: TriageDecision::Hold(TriageHold {
            until: Timestamp::from_unix_secs(now.unix_secs() + 86_400).unwrap(),
            reason: None,
        }),
        idempotency_key: key("hold"),
    };
    read::<Track>(h.post(&format!("/v2/tracks/{second}/triage"), &hold).await).await;
    error(answer(&h, &id, allow(), "b").await, ApiErrorKind::Conflict).await;
    let comments = h.github.state().comments.clone();
    assert_eq!(comments.len(), 2, "保留のコメントだけ: {comments:?}");
    assert!(comments[1].1.starts_with("<!-- deck-idea-hold"));
    let (is_error, text) = tool(&app, "project-p", "review_idea", review).await;
    assert!(is_error && text.contains("保留"), "{text}");

    for bad in [
        serde_json::json!({ "track": track, "recommend": "maybe", "text": "x" }),
        serde_json::json!({ "track": track, "recommend": "adopt", "text": "  " }),
    ] {
        let (is_error, _) = tool(&app, "project-p", "review_idea", bad).await;
        assert!(is_error);
    }
    let waiting = written(&app, "review_idea", arguments.clone()).await;
    let id = AttentionId(waiting["attention"].as_str().unwrap().into());
    adopt(&h, &track, "adopt").await;
    h.trick_titles();
    let (is_error, text) = tool(&app, "project-p", "review_idea", arguments).await;
    assert!(is_error && text.contains("Idea の列にない"), "{text}");
    assert_title_kept_inside(&text);
    // 承認を待つ間に採用したら、承認しても書かない。
    let late = error(answer(&h, &id, allow(), "c").await, ApiErrorKind::Conflict).await;
    assert!(late.message.contains("もう Idea の列にない"), "{late:?}");
    assert_title_kept_inside(&late.message);
}

/// bot は精査に確度を付けて書ける。0〜100 の整数でなければ、承認を頼む前に断る（#203）。
#[tokio::test]
async fn dot_writes_the_confidence_of_a_review() {
    let (h, app) = new_project_dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let arguments = |confidence: serde_json::Value| {
        serde_json::json!({
            "track": track, "recommend": "adopt", "text": "根拠", "confidence": confidence,
        })
    };
    for bad in [
        serde_json::json!(101),
        serde_json::json!(-1),
        serde_json::json!(80.5),
        serde_json::json!("80"),
    ] {
        let (is_error, text) = tool(&app, "project-p", "review_idea", arguments(bad)).await;
        assert!(is_error, "{text}");
    }
    let waiting = written(&app, "review_idea", arguments(serde_json::json!(0))).await;
    let id = AttentionId(waiting["attention"].as_str().unwrap().into());
    let _: AttentionItem = read(answer(&h, &id, allow(), "a").await).await;
    let comments = h.github.state().comments.clone();
    let [(_, body)] = comments.as_slice() else {
        panic!("{comments:?}");
    };
    assert!(
        body.starts_with(
            "<!-- deck-idea-review: adopt by=dot -->\n<!-- deck-idea-confidence: 0 -->\n\n根拠"
        ),
        "{body}"
    );
}

/// 再起動のあと、Deck が作業セッションをどう扱ったかを、理由つきでセッションに残す（#491）。
#[tokio::test]
async fn a_restart_records_how_each_worker_was_handled() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("coordinators");
    let open = || {
        harness_built(
            SqliteStore::open(location.clone()).unwrap(),
            Some(dots.clone()),
            true,
            None,
        )
    };
    let (busy, idle, chat) = {
        let h = open();
        h.service.poll_works().unwrap();
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        for kind in [DotWriteKind::StartSession, DotWriteKind::SendMessage] {
            set_mode(&h, kind, ApprovalMode::Auto, &format!("auto-{kind:?}")).await;
        }
        let app = mcp_router(h.service.clone());
        let mut started = Vec::new();
        for issue in [1, 2] {
            let track = card_of(&h.state().await, issue).track.id.0;
            adopt(&h, &track, &format!("adopt-{issue}")).await;
            let start = serde_json::json!({ "track": track, "prompt": "実装して" });
            let reply = written(&app, "start_track_session", start).await;
            started.push(SessionId(reply["session"].as_str().unwrap().into()));
        }
        started.push(h.start(SessionRole::Chat, "c1").await.session.id);
        // 1つはターンの途中、もう1つは手すきで止まる。HTTP の応答は作業フォルダを省くので、保存した
        // 状態から作る。
        let state = h.service.snapshot().unwrap();
        let with_state = |id: &SessionId, to: SessionState, role: SessionRole| {
            let mut s = state.sessions.iter().find(|s| &s.id == id).unwrap().clone();
            s.state = to;
            // 本物の起動と同じく、作業の役割を持つ（試験の runtime は役割を付けない）。
            s.role = Some(role);
            // 起こし直すには作業フォルダが要る（試験の作業フォルダは作られない）。
            s.cwd = Some(dir.path().to_string_lossy().into_owned());
            DeckEvent::SessionUpdated(s)
        };
        h.emit(vec![
            with_state(&started[0], SessionState::Working, SessionRole::Work),
            with_state(&started[1], SessionState::Idle, SessionRole::Work),
            // 作業でないセッションは、ターンの途中で止まっても扱いを残さない。
            with_state(&started[2], SessionState::Working, SessionRole::Chat),
        ]);
        // 本物と同じく、止めるときにプロセスを閉じても、終わった記録にはしない。
        h.runtime.0.lock().unwrap().silent_start = true;
        h.service.shutdown();
        (started[0].clone(), started[1].clone(), started[2].clone())
    };

    let h = open();
    let handling = |state: &StateSnapshot, id: &SessionId| {
        state
            .sessions
            .iter()
            .find(|s| &s.id == id)
            .unwrap()
            .restart_handling
            .clone()
    };
    assert_eq!(handling(&h.state().await, &busy), None, "まだ扱っていない");
    h.service.tick_coordinators();
    let state = h.state().await;
    let resumed = handling(&state, &busy).expect("ターンの途中の作業を扱った");
    assert_eq!(resumed.action, RestartAction::Resumed, "{}", resumed.reason);
    assert!(
        resumed.reason.contains("続きを頼んだ"),
        "{}",
        resumed.reason
    );
    let told = handling(&state, &idle).expect("手すきの作業を扱った");
    assert_eq!(told.action, RestartAction::DotNotified, "{}", told.reason);
    assert_eq!(
        handling(&state, &chat),
        None,
        "作業でないセッションは残さない"
    );

    // 扱いを決めたあとに状態が変わっても、次の再起動まで残る。
    let mut later = state
        .sessions
        .iter()
        .find(|s| s.id == busy)
        .unwrap()
        .clone();
    later.state = SessionState::Idle;
    later.restart_handling = None;
    h.emit(vec![DeckEvent::SessionUpdated(later)]);
    assert_eq!(handling(&h.state().await, &busy), Some(resumed));

    // 統括 dot の deck_state からも読める。
    let app = mcp_router(h.service.clone());
    let (is_error, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    let summary: serde_json::Value = serde_json::from_str(&text).unwrap();
    let listed = summary["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == idle.0)
        .unwrap();
    assert_eq!(listed["restart_handling"]["action"], "dot_notified");
}

#[tokio::test]
async fn at_night_only_asks_marked_reversible_are_answered_with_the_recommended_option() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let now = h.service.overnight();
    assert!(now.active.is_none());
    let marked = written(
        &app,
        "ask_user",
        serde_json::json!({
            "question": "どちらの書き方にしますか", "options": ["A 案", "B 案"], "recommended": 1,
            "reversible": true, "high_impact": false,
        }),
    )
    .await;
    let unmarked = written(
        &app,
        "ask_user",
        serde_json::json!({
            "question": "どちらで出しますか", "options": ["A 案", "B 案"], "recommended": 0,
        }),
    )
    .await;
    // 戻せても、main・費用・権限・公開にかかわるもの、かかわるか書いていないものは待たせる（#829）。
    let about_main = serde_json::json!({
        "question": "main にマージしますか", "options": ["する", "しない"], "recommended": 0,
        "reversibility": "instant", "rollback": "git revert する",
    });
    let impact_unknown = written(&app, "ask_user", about_main.clone()).await;
    let mut high_impact = about_main;
    high_impact["question"] = "本番に出しますか".into();
    high_impact["high_impact"] = true.into();
    let high_impact = written(&app, "ask_user", high_impact).await;
    let not_reversible = written(
        &app,
        "ask_user",
        serde_json::json!({
            "question": "外に送りますか", "options": ["送る", "送らない"], "recommended": 0,
            "reversible": false, "rollback": "送った相手に取り消しの連絡をする", "deadline_minutes": 1440,
        }),
    )
    .await;
    let free = written(
        &app,
        "ask_user",
        serde_json::json!({ "question": "名前は何にしますか", "reversible": true, "high_impact": false }),
    )
    .await;
    let state = h.state().await;
    let risk = |asked: &serde_json::Value| {
        state
            .attention
            .iter()
            .find(|a| a.id == asked_id(asked))
            .unwrap()
            .risk
    };
    assert_eq!(risk(&marked), Some(RiskTier::ReversibleWrite));
    assert_eq!(risk(&unmarked), None);
    assert_eq!(risk(&not_reversible), Some(RiskTier::Irreversible));

    // 夜の前は答えない。
    h.advance(20);
    assert!(answer_notices(&h).is_empty());

    let until = at(h.clock.now().unix_secs() + 8 * 3600);
    h.service
        .set_overnight(SetOvernightRequest {
            on: true,
            until: Some(until),
        })
        .unwrap();
    h.advance(20);
    let told = answer_notices(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("選んだもの: B 案"), "{told:?}");
    assert!(told[0].contains("おやすみモード"), "{told:?}");
    let open: Vec<AttentionId> = h
        .state()
        .await
        .attention
        .into_iter()
        .map(|a| a.id)
        .collect();
    assert!(!open.contains(&asked_id(&marked)));
    for waits in [
        &unmarked,
        &impact_unknown,
        &high_impact,
        &not_reversible,
        &free,
    ] {
        assert!(open.contains(&asked_id(waits)), "{waits}");
    }

    h.advance(20);
    h.service
        .set_overnight(SetOvernightRequest {
            on: false,
            until: None,
        })
        .unwrap();
    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    let decided: Vec<_> = summary.decided.iter().map(|a| a.id.clone()).collect();
    assert_eq!(decided, [asked_id(&marked)]);
    assert_eq!(summary.undo.len(), 1);
    assert_eq!(summary.undo[0].attention, asked_id(&marked));
    assert!(
        summary.undo[0].how.contains("dot"),
        "{}",
        summary.undo[0].how
    );
}

#[tokio::test]
async fn asking_again_with_another_mark_or_pick_reopens_the_question() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let ask = async |reversible: bool, recommended: u32, high_impact: Option<bool>| {
        let mut arguments = serde_json::json!({
            "question": "どちらの書き方にしますか", "options": ["A 案", "B 案"],
            "recommended": recommended, "reversible": reversible,
        });
        if let Some(high_impact) = high_impact {
            arguments["high_impact"] = high_impact.into();
        }
        if !reversible {
            arguments["rollback"] = "書き直しの PR を出す".into();
            arguments["deadline_minutes"] = 1440.into();
        }
        let asked = written(&app, "ask_user", arguments).await;
        asked_id(&asked)
    };
    let first = ask(true, 0, Some(false)).await;
    assert_eq!(ask(true, 0, Some(false)).await, first, "同じなら増やさない");
    let high_impact = ask(true, 0, Some(true)).await;
    assert_ne!(
        high_impact, first,
        "main などにかかわるかの印を変えたら出し直す"
    );
    let impact_unknown = ask(true, 0, None).await;
    assert_ne!(impact_unknown, high_impact);
    let not_reversible = ask(false, 0, None).await;
    assert_ne!(not_reversible, impact_unknown, "印を変えたら出し直す");
    let other_pick = ask(false, 1, None).await;
    assert_ne!(other_pick, not_reversible, "推す案を変えたら出し直す");
    let open: Vec<_> = h.state().await.attention.into_iter().collect();
    let asks: Vec<_> = open
        .iter()
        .filter(|a| a.ask == "どちらの書き方にしますか")
        .collect();
    assert_eq!(asks.len(), 1, "前の問いは失効させる");
    assert_eq!(asks[0].id, other_pick);
    assert_eq!(asks[0].risk, Some(RiskTier::Irreversible));
    assert_eq!(asks[0].replaces.as_ref(), Some(&not_reversible));
}

#[tokio::test]
async fn the_questions_asked_before_the_work_are_added_to_its_prompt() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let ask = serde_json::json!({
        "question": "一覧は何順に並べますか", "options": ["新しい順", "優先度順"], "recommended": 1,
    });
    let id = asked_id(&written(&app, "ask_user", ask).await);

    // 答えのない問いを渡すと、作業は始まらない。
    let start = serde_json::json!({
        "track": track, "prompt": "実装して", "clarify": { "asked": [id.0] },
    });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", start.clone()).await;
    assert!(is_error && text.contains("まだ答えがない"), "{text}");
    assert!(h.runtime.calls().is_empty());

    // asked と none は1つだけ。
    let both = serde_json::json!({
        "track": track, "prompt": "実装して", "clarify": { "asked": [id.0], "none": "なし" },
    });
    let (is_error, _) = tool(&app, "project-p", "start_track_session", both).await;
    assert!(is_error);

    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    assert_eq!(answer(&h, &id, pick, "pick").await.status(), StatusCode::OK);
    let started = written(&app, "start_track_session", start).await;
    assert!(started["session"].is_string(), "{started}");
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    let prompt = spec.prompt.unwrap();
    assert!(
        prompt.starts_with("実装して\n\n## 作業の前に決めたこと"),
        "{prompt}"
    );
    assert!(
        prompt.contains("- 一覧は何順に並べますか → 新しい順（利用者が選んだ）"),
        "{prompt}"
    );
}

#[tokio::test]
async fn nothing_to_clarify_leaves_the_prompt_as_it_was() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({
        "track": track, "prompt": "実装して", "clarify": { "none": "Issue に作るものが書いてある" },
    });
    written(&app, "start_track_session", start).await;
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    let prompt = spec.prompt.unwrap();
    assert!(
        prompt.starts_with("実装して\n\n［Deck での進め方］"),
        "{prompt}"
    );
}

/// GitHub の作業 #1 を `work` に替えて、画面の「取り直す」（`POST /v2/sources/refresh`）を呼び、続けて
/// PR の節目を見る定期の処理と、dot へ送る定期整理を1回ずつ回す。本番で merge が dot に届く道と同じ
/// （runtime は `WorkUpdated` を出さない。#847）。
async fn refetched(h: &Harness, work: WorkSummary) {
    h.works.lock().unwrap().works[0] = work;
    h.advance(61);
    let fetches = h.work_fetches.load(Ordering::SeqCst);
    let _: SourceStatus = read(h.post("/v2/sources/refresh", &()).await).await;
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), fetches + 1);
    notice_round(h);
}

fn notice_round(h: &Harness) {
    h.service.advance_merge_queue().unwrap();
    h.service.tick_coordinators();
}

/// dot のターンを終わらせて、たまっている知らせを渡せるようにしながら、[`notice_round`] を3回まわす。
fn notice_rounds_with_idle_dots(h: &Harness) {
    for _ in 0..3 {
        for dot in h.service.coordinators().unwrap().coordinators {
            if let Some(session) = dot.session {
                h.owned_state(&session, SessionState::Idle, SessionRole::Coordinator);
            }
        }
        notice_round(h);
    }
}

/// 作業 #1 の PR が `state` の、GitHub の作業。
fn work_with_pr(number: u32, state: PrState) -> WorkSummary {
    let mut work = work_summary(1, Column::InProgress);
    let mut this = pr(state);
    this.number = number;
    work.pr = Some(this);
    work
}

/// dot に届いた、「次にすることがあれば」の知らせ（作業の PR の merge か close）。
fn next_notices(h: &Harness) -> Vec<String> {
    worker_notices(h)
        .into_iter()
        .filter(|text| text.contains("この作業で次にすることがあれば"))
        .collect()
}

/// #847：GitHub の取り直しで見つけた merge で、決めたこと・食い違い・原則を添えた確かめが1回だけ届く。
/// 「次にすることがあれば」の知らせより先に、同じ1通で届く。
#[tokio::test]
async fn a_merge_found_by_a_refetch_sends_the_end_of_work_check_once_before_the_next_step() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    put_principles(&h, "- テストを先に書く\n".as_bytes());
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({
        "track": track, "prompt": "実装して",
        "clarify": { "analyzed": { "found": ["Issue は notes.md だが完了の条件は README.md"] } },
    });
    written(&app, "start_track_session", start).await;

    // PR がまだ開いている間は、どちらも知らせない。
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    assert!(converge_notices(&h).is_empty());
    assert!(next_notices(&h).is_empty());

    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    let notices = converge_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    for line in [
        "PR #7",
        "- Issue は notes.md だが完了の条件は README.md",
        "- テストを先に書く",
    ] {
        assert!(notices[0].contains(line), "{line}: {}", notices[0]);
    }
    let check = notices[0].find("作業の終わりの確かめ").unwrap();
    let next = notices[0].find("この作業で次にすることがあれば");
    assert!(next.is_some_and(|next| check < next), "{}", notices[0]);

    // 取り直しと定期の処理を重ねても、作業のほかの値が変わっても、もう届かない。
    let mut renamed = work_with_pr(7, PrState::Merged);
    renamed.title = "題を変えた".into();
    refetched(&h, renamed).await;
    notice_round(&h);
    assert_eq!(converge_notices(&h).len(), 1);
    assert_eq!(next_notices(&h).len(), 1);
}

#[tokio::test]
async fn a_merged_pr_asks_dot_to_check_it_against_what_was_decided_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let ask = serde_json::json!({
        "question": "一覧は何順に並べますか", "options": ["新しい順", "優先度順"], "recommended": 1,
    });
    let id = asked_id(&written(&app, "ask_user", ask).await);
    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
        reason: None,
    });
    assert_eq!(answer(&h, &id, pick, "pick").await.status(), StatusCode::OK);
    let start = serde_json::json!({
        "track": track, "prompt": "実装して", "clarify": { "asked": [id.0] },
    });
    written(&app, "start_track_session", start).await;

    // PR がまだ開いている間は知らせない。
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    assert!(converge_notices(&h).is_empty());

    // merge されたら、決めたことを添えて1回だけ知らせる。
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    let notices = converge_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("- 一覧は何順に並べますか → 優先度順（利用者が選んだ）"),
        "{}",
        notices[0]
    );
    assert!(notices[0].contains("create_issue"), "{}", notices[0]);
}

#[tokio::test]
async fn a_merged_pr_of_an_earlier_stage_or_a_restart_is_told_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    // 前の段の PR がもう merge されている Issue。
    refetched(&h, work_with_pr(40, PrState::Merged)).await;

    let ask = serde_json::json!({
        "question": "一覧は何順に並べますか", "options": ["新しい順", "優先度順"], "recommended": 1,
    });
    let id = asked_id(&written(&app, "ask_user", ask).await);
    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
        reason: None,
    });
    assert_eq!(answer(&h, &id, pick, "pick").await.status(), StatusCode::OK);
    let start = serde_json::json!({
        "track": track, "prompt": "実装して", "clarify": { "asked": [id.0] },
    });
    written(&app, "start_track_session", start.clone()).await;
    // 止まった作業を、同じ決めたことで始め直した。
    written(&app, "start_track_session", start).await;

    // 前の段の PR では知らせない。
    refetched(&h, work_with_pr(40, PrState::Merged)).await;
    assert!(converge_notices(&h).is_empty());

    // この作業の PR の merge は、2つのセッションがあっても1通。
    refetched(&h, work_with_pr(41, PrState::Merged)).await;
    let notices = converge_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("PR #41"), "{}", notices[0]);
    assert_eq!(
        notices[0].matches("一覧は何順に並べますか").count(),
        1,
        "{}",
        notices[0]
    );
}

#[tokio::test]
async fn a_merged_pr_of_work_started_without_decisions_is_not_told() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    written(&app, "start_track_session", start).await;
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    assert!(converge_notices(&h).is_empty());
    assert_eq!(next_notices(&h).len(), 1);
}

/// merge されずに閉じた PR では確かめない。開き直して merge されたら確かめる。
#[tokio::test]
async fn a_closed_pr_is_checked_only_after_it_is_reopened_and_merged() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    start_with_difference(&h, &app).await;
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    refetched(&h, work_with_pr(7, PrState::Closed)).await;
    assert!(converge_notices(&h).is_empty());
    assert_eq!(next_notices(&h).len(), 1);
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    assert_eq!(converge_notices(&h).len(), 1);
    assert_eq!(next_notices(&h).len(), 2);
}

/// 食い違いを1つ確かめて、作業 #1 を始める。
async fn start_with_difference(h: &Harness, app: &Router) {
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({
        "track": track, "prompt": "実装して",
        "clarify": { "analyzed": { "found": ["Issue は一覧だが計画は表"] } },
    });
    let started = written(app, "start_track_session", start).await;
    assert!(started["session"].is_string(), "{started}");
}

/// #875：1つの PR が2つの Issue を閉じ、片方の取得だけが遅れても、遅れた側の確かめが1回届く。
/// 「次にすることがあれば」は PR ごとに1回のまま。
#[tokio::test]
async fn the_check_of_an_issue_fetched_later_than_its_pr_is_still_sent_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        let start = serde_json::json!({
            "track": track, "prompt": "実装して",
            "clarify": { "analyzed": { "found": [format!("Issue {issue} の食い違い")] } },
        });
        written(&app, "start_track_session", start).await;
    }
    let second = |state| {
        let mut work = work_summary(2, Column::InProgress);
        work.pr = Some(pr(state));
        work
    };
    h.works.lock().unwrap().works[1] = second(PrState::Open);
    refetched(&h, work_with_pr(7, PrState::Open)).await;

    // #1 だけが先に merge された値になる。#2 の値は古いまま。#1 に続きの PR が付いても、開き直したとは見ない。
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    refetched(&h, work_with_pr(9, PrState::Open)).await;
    let told = |h: &Harness, issue: u32| {
        let line = format!("Issue {issue} の食い違い");
        converge_notices(h)
            .iter()
            .filter(|text| text.contains(&line))
            .count()
    };
    assert_eq!((told(&h, 1), told(&h, 2)), (1, 0));

    h.works.lock().unwrap().works[1] = second(PrState::Merged);
    refetched(&h, work_with_pr(9, PrState::Open)).await;
    refetched(&h, work_with_pr(9, PrState::Open)).await;
    assert_eq!((told(&h, 1), told(&h, 2)), (1, 1));
    assert_eq!(next_notices(&h).len(), 1, "{:?}", next_notices(&h));
}

/// 落ちた検査を読んでいる間に、1回だけ割り込む偽物。割り込みが終わるか、1秒たつまで待つ。
#[derive(Clone, Default)]
struct InterruptedChecks {
    interrupt: Arc<Mutex<Option<Interrupt>>>,
    /// 割り込む前に、ふつうに読む回数。
    skip: Arc<std::sync::atomic::AtomicU32>,
    /// 検査が出そろっているか。
    finished: bool,
}

type Interrupt = Box<dyn FnOnce() + Send>;

impl deck_service::FailedChecks for InterruptedChecks {
    fn failed_checks(&self, _: &RepoRef, _: &str) -> Result<deck_service::CheckResults, String> {
        let one_less = |left: u32| left.checked_sub(1);
        let skipped = self
            .skip
            .try_update(Ordering::SeqCst, Ordering::SeqCst, one_less);
        if skipped.is_err()
            && let Some(interrupt) = self.interrupt.lock().unwrap().take()
        {
            let (done, wait) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                interrupt();
                let _ = done.send(());
            });
            let _ = wait.recv_timeout(std::time::Duration::from_secs(1));
        }
        Ok(deck_service::CheckResults {
            failed: vec!["test".into()],
            pending: !self.finished,
            ..Default::default()
        })
    }
}

/// #875：マージキューの回が、別の PR の落ちた検査を読み直している間に、作業の PR の読み直しが merge を
/// 見つけても、「次にすることがあれば」は1回だけ届く（古い状態を読んだ回が、知らせた節目を忘れない）。
#[tokio::test]
async fn a_merge_found_while_another_round_reads_checks_is_told_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let checks = InterruptedChecks::default();
    h.service
        .enable_fix_loop(deck_service::FixLoop {
            settings: Default::default(),
            checks: Some(Arc::new(checks.clone())),
        })
        .unwrap();
    start_with_difference(&h, &app).await;
    let track = card_of(&h.state().await, 2).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    written(&app, "start_track_session", start).await;
    let workers: Vec<SessionId> = h
        .state()
        .await
        .sessions
        .iter()
        .filter(|s| s.role == Some(SessionRole::Work))
        .map(|s| s.id.clone())
        .collect();
    for session in &workers {
        h.owned_state(session, SessionState::Idle, SessionRole::Work);
    }
    let other = |head: &str, ci| {
        let mut work = work_summary(2, Column::InProgress);
        let mut open = pr(PrState::Open);
        open.number = 8;
        open.head_sha = Some(head.into());
        open.ci = Some(ci);
        work.pr = Some(open);
        work
    };
    h.works.lock().unwrap().works[1] = other("aaaaaaa111", CiState::Pending);
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    // #8 の失敗を知らせる。検査は出そろわないので、次の回に読み直す。
    h.works.lock().unwrap().works[1] = other("aaaaaaa111", CiState::Failed);
    refetched(&h, work_with_pr(7, PrState::Open)).await;

    h.advance(61);
    let (service, works) = (h.service.clone(), h.works.clone());
    let (finished, wait) = std::sync::mpsc::channel();
    let interrupt = move || {
        {
            let repo = work_summary(1, Column::Todo).work.repo;
            let (merged, pushed) = (
                work_with_pr(7, PrState::Merged),
                other("bbbbbbb222", CiState::Pending),
            );
            let mut github = works.lock().unwrap();
            github.prs = vec![
                (repo.clone(), merged.pr.clone().unwrap()),
                (repo, pushed.pr.clone().unwrap()),
            ];
            github.works[0] = merged;
            github.works[1] = pushed;
        }
        service.poll_work_prs().unwrap();
        finished.send(()).unwrap();
    };
    *checks.interrupt.lock().unwrap() = Some(Box::new(interrupt));
    h.service.advance_merge_queue().unwrap();
    wait.recv_timeout(std::time::Duration::from_secs(10))
        .expect("割り込みが起きて、終わる");
    for _ in 0..3 {
        h.service.tick_coordinators();
        for dot in h.service.coordinators().unwrap().coordinators {
            if let Some(session) = dot.session {
                h.owned_state(&session, SessionState::Idle, SessionRole::Coordinator);
            }
        }
        notice_round(&h);
    }
    let count = |what: &str| -> usize {
        let texts = worker_notices(&h);
        texts.iter().map(|text| text.matches(what).count()).sum()
    };
    assert_eq!(count("作業の終わりの確かめとして"), 1);
    assert_eq!(count("PR #7 が merge されました。この作業で次に"), 1);
}

/// #875：落ちた検査を読んで CI の失敗を知らせている回に、別の回が並んでも、同じ回に見つけた merge は
/// 1回だけ届く。
#[tokio::test]
async fn a_merge_picked_up_by_two_overlapping_rounds_is_told_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let checks = InterruptedChecks::default();
    h.service
        .enable_fix_loop(deck_service::FixLoop {
            settings: Default::default(),
            checks: Some(Arc::new(checks.clone())),
        })
        .unwrap();
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        let start = serde_json::json!({ "track": track, "prompt": "実装して" });
        written(&app, "start_track_session", start).await;
    }
    let second = |state| {
        let mut work = work_summary(2, Column::InProgress);
        let mut this = pr(state);
        this.number = 8;
        work.pr = Some(this);
        work
    };
    h.works.lock().unwrap().works[1] = second(PrState::Open);
    refetched(&h, work_with_pr(7, PrState::Open)).await;

    // #7 の CI の失敗と、#8 の merge を同じ回に見つける。#7 の検査を読む間に、別の回が来る。
    let mut failed = work_with_pr(7, PrState::Open);
    let open = failed.pr.as_mut().unwrap();
    open.head_sha = Some("aaaaaaa111".into());
    open.ci = Some(CiState::Failed);
    h.works.lock().unwrap().works[1] = second(PrState::Merged);
    let service = h.service.clone();
    let (finished, wait) = std::sync::mpsc::channel();
    *checks.interrupt.lock().unwrap() = Some(Box::new(move || {
        service.advance_merge_queue().unwrap();
        finished.send(()).unwrap();
    }));
    refetched(&h, failed).await;
    wait.recv_timeout(std::time::Duration::from_secs(10))
        .expect("割り込みが起きて、終わる");
    notice_round(&h);
    let count: usize = worker_notices(&h)
        .iter()
        .map(|text| text.matches("PR #8 が merge されました。").count())
        .sum();
    assert_eq!(count, 1, "{:?}", worker_notices(&h));
}

/// 作業 #`issue` に、`state` の PR（番号は 6＋`issue`）が付いた GitHub の作業。`failed` なら CI が落ちている。
fn issue_with_pr(issue: u32, state: PrState, failed: bool) -> WorkSummary {
    let mut work = work_summary(issue, Column::InProgress);
    let mut this = pr(state);
    this.number = 6 + issue;
    if failed {
        this.head_sha = Some("aaaaaaa111".into());
        this.ci = Some(CiState::Failed);
    }
    work.pr = Some(this);
    work
}

/// Deck が回の途中で止まったあと、次の起動が読む `pr-notices.json`。
#[derive(Clone, Copy)]
enum StoppedRecord {
    /// 回が終わるのを待たずにプロセスが終わった。
    AtExit,
    /// 回が終わってからプロセスが終わった。
    AfterRound,
}

/// #1・#2 の作業を始めて、同じ回に `found` の PR を見つける。`checks_before` 回だけ検査を読んだあと、次に読んで
/// いる間に Deck を止める。作業セッションは、`workers` があればその状態にしておく。作業セッションに渡した文を返す。
async fn stop_while_reading_checks(
    dir: &std::path::Path,
    found: [WorkSummary; 2],
    workers: Option<SessionState>,
    checks_before: u32,
    record: StoppedRecord,
) -> Vec<String> {
    let file = dir.join("pr-notices.json");
    let at_exit = dir.join("at-exit.json");
    let h = harness_in_data_dir(dir);
    let checks = InterruptedChecks {
        skip: Arc::new(checks_before.into()),
        finished: true,
        ..InterruptedChecks::default()
    };
    h.service
        .enable_fix_loop(deck_service::FixLoop {
            settings: Default::default(),
            checks: Some(Arc::new(checks.clone())),
        })
        .unwrap();
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    let app = mcp_router(h.service.clone());
    let mut sessions = Vec::new();
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        adopt(&h, &track, &format!("adopt-{issue}")).await;
        let start = serde_json::json!({
            "track": track, "prompt": "実装して",
            "clarify": { "analyzed": { "found": [format!("Issue {issue} の食い違い")] } },
        });
        let started = written(&app, "start_track_session", start).await;
        sessions.push(SessionId(started["session"].as_str().unwrap().into()));
    }
    h.works.lock().unwrap().works[1] = issue_with_pr(2, PrState::Open, false);
    refetched(&h, issue_with_pr(1, PrState::Open, false)).await;
    for session in sessions.iter().filter(|_| workers.is_some()) {
        h.owned_state(session, workers.unwrap(), SessionRole::Work);
    }

    for (n, work) in found.into_iter().enumerate() {
        h.works.lock().unwrap().works[n] = work;
    }
    h.advance(61);
    h.service.poll_works().unwrap();
    let service = h.service.clone();
    let (finished, wait) = std::sync::mpsc::channel();
    let (from, to) = (file.clone(), at_exit.clone());
    *checks.interrupt.lock().unwrap() = Some(Box::new(move || {
        service.shutdown();
        std::fs::copy(from, to).unwrap();
        finished.send(()).unwrap();
    }));
    h.service.advance_merge_queue().unwrap();
    wait.recv_timeout(std::time::Duration::from_secs(10))
        .expect("回の途中で止まる");
    if let StoppedRecord::AtExit = record {
        std::fs::copy(&at_exit, &file).unwrap();
    }
    sessions.iter().flat_map(|id| h.sent_to(id)).collect()
}

/// 渡した文に `what` が出てくる回数（たまった知らせは1通にまとまるので、文の中を数える）。
fn times_sent(h: &Harness, what: &str) -> usize {
    let calls = h.runtime.calls().into_iter();
    calls
        .map(|call| match call {
            RuntimeCall::Send { text, .. } => text.matches(what).count(),
            _ => 0,
        })
        .sum()
}

/// #875：落ちた検査を読んでいる間に Deck が止まっても、同じ回の残りの節目は、次の起動の最初の回に1回ずつ
/// 届く。止まる前に知らせた節目は、その回が終わる前にプロセスが終わっても、もう届かない。
#[tokio::test]
async fn milestones_left_when_deck_stops_in_the_middle_of_a_round_are_told_once_after_the_restart()
{
    // merge された作業が、検査を読む作業より後（まだ知らせていない）か、前（知らせた）か。
    for (merged, failing) in [(2, 1), (1, 2)] {
        let dir = tempfile::tempdir().unwrap();
        let found = [1, 2].map(|issue| match issue == merged {
            true => issue_with_pr(issue, PrState::Merged, false),
            false => issue_with_pr(issue, PrState::Open, true),
        });
        stop_while_reading_checks(dir.path(), found, None, 0, StoppedRecord::AtExit).await;

        let h = harness_in_data_dir(dir.path());
        notice_rounds_with_idle_dots(&h);
        let next = format!("PR #{} が merge されました。この作業で次に", 6 + merged);
        let told = (
            times_sent(&h, &format!("- Issue {merged} の食い違い")),
            times_sent(&h, &next),
            times_sent(&h, &format!("- Issue {failing} の食い違い")),
            times_sent(&h, "の CI が落ちました"),
        );
        assert_eq!(
            told,
            (1, 1, 0, 1),
            "merge は #{merged}：{:?}",
            h.runtime.calls()
        );
    }
}

/// #1490：書いているセッションが終わっている PR の CI の失敗も、検査を読んでいる間に Deck が止まったら、知らせた
/// ことにせず、次の起動で1回ずつ dot に届く。
#[tokio::test]
async fn failures_without_a_writer_are_told_once_when_deck_stops_in_the_middle_of_a_round() {
    for record in [StoppedRecord::AtExit, StoppedRecord::AfterRound] {
        let dir = tempfile::tempdir().unwrap();
        let found = [1, 2].map(|issue| issue_with_pr(issue, PrState::Open, true));
        stop_while_reading_checks(dir.path(), found, Some(SessionState::Done), 1, record).await;

        let h = harness_in_data_dir(dir.path());
        notice_rounds_with_idle_dots(&h);
        let told =
            [7, 8].map(|n| times_sent(&h, &format!("PR #{n}（head aaaaaaa）の CI が落ちました")));
        assert_eq!(told, [1, 1], "{:?}", h.runtime.calls());
    }
}

/// #1490：作業セッションに渡した CI の失敗は、同じ回が終わる前にプロセスが終わり、次の起動で落ちた検査の名前が
/// 違って読めても、もう届かない。
#[tokio::test]
async fn a_failure_told_to_its_session_is_not_told_again_when_the_round_is_cut_short() {
    let dir = tempfile::tempdir().unwrap();
    let found = [1, 2].map(|issue| issue_with_pr(issue, PrState::Open, true));
    let (idle, record) = (Some(SessionState::Idle), StoppedRecord::AtExit);
    let sent = stop_while_reading_checks(dir.path(), found, idle, 1, record).await;
    let failure = "PR #7（head aaaaaaa）の CI が落ちました";
    let to_session = sent.iter().filter(|text| text.contains(failure)).count();
    assert_eq!(to_session, 1, "{sent:?}");

    // 検査を読まない Deck で開き直す（知らせの文から、落ちた検査の名前がなくなる）。
    let h = harness_in_data_dir(dir.path());
    notice_rounds_with_idle_dots(&h);
    assert_eq!(times_sent(&h, failure), 0, "{:?}", h.runtime.calls());
}

/// #1490：「閉じられました」を知らせた回が終わる前にプロセスが終わり、止まっている間に開き直して merge されても、
/// merge を1回知らせる。
#[tokio::test]
async fn a_merge_after_a_close_told_in_a_round_cut_short_is_told_once() {
    let dir = tempfile::tempdir().unwrap();
    let found = [
        issue_with_pr(1, PrState::Closed, false),
        issue_with_pr(2, PrState::Open, true),
    ];
    stop_while_reading_checks(dir.path(), found, None, 0, StoppedRecord::AtExit).await;

    let h = harness_in_data_dir(dir.path());
    {
        let mut github = h.works.lock().unwrap();
        github.works[0] = issue_with_pr(1, PrState::Merged, false);
        github.works[1] = issue_with_pr(2, PrState::Open, true);
    }
    h.service.poll_works().unwrap();
    notice_rounds_with_idle_dots(&h);
    let told = (
        times_sent(&h, "- Issue 1 の食い違い"),
        times_sent(&h, "PR #7 が merge されました。この作業で次に"),
        times_sent(&h, "PR #7 が merge されずに閉じられました"),
    );
    assert_eq!(told, (1, 1, 1), "{:?}", h.runtime.calls());
}

/// 開き直した Deck の時計（いつも初めの時刻）でも経った長さが同じになるよう、記録の時刻を戻して、`now` の Deck として
/// 開き直す。GitHub の作業は `works` のまま。
fn reopened(dir: &std::path::Path, now: i64, works: [WorkSummary; 2]) -> Harness {
    let h = reopened_before_fetch(dir, now, works);
    h.service.poll_works().unwrap();
    h
}

/// [`reopened`] の、GitHub の作業をまだ取得していない形。
fn reopened_before_fetch(dir: &std::path::Path, now: i64, works: [WorkSummary; 2]) -> Harness {
    let file = dir.join("pr-notices.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let mut saved: serde_json::Value = serde_json::from_str(&text).unwrap();
    let age = now - saved["saved_at"].as_i64().unwrap();
    let probe = tempfile::tempdir().unwrap();
    let start = harness_in_data_dir(probe.path()).clock.now().unix_secs();
    saved["saved_at"] = (start - age).into();
    std::fs::write(&file, saved.to_string()).unwrap();
    let h = harness_in_data_dir(dir);
    h.clock.0.store(now, Ordering::SeqCst);
    for (n, work) in works.into_iter().enumerate() {
        h.works.lock().unwrap().works[n] = work;
    }
    h
}

/// #1703：bot を1時間より長く止めている間に、merge があり、版を2回切り替えても、再開すると merge が1回届く。止める
/// 前に知らせた CI の失敗は、もう届かない。
#[tokio::test]
async fn a_merge_while_paused_for_hours_is_told_once_after_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness_in_data_dir(dir.path());
    let app = set_up_dot(&h, "").await;
    let mut sessions = Vec::new();
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        let start = serde_json::json!({ "track": track, "prompt": "実装して" });
        let started = written(&app, "start_track_session", start).await;
        let id = SessionId(started["session"].as_str().unwrap().into());
        h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        sessions.push(id);
    }
    notice_round(&h);
    // #2 の作業は終わっているので、CI の失敗は dot に届く（作業セッションへの知らせは、再送の鍵でも防げる）。
    h.owned_state(&sessions[1], SessionState::Done, SessionRole::Work);
    let failing = || issue_with_pr(2, PrState::Open, true);
    h.works.lock().unwrap().works[1] = failing();
    refetched(&h, issue_with_pr(1, PrState::Open, false)).await;
    notice_rounds_with_idle_dots(&h);
    let failure = "PR #8（head aaaaaaa）の CI が落ちました";
    assert_eq!(times_sent(&h, failure), 1);

    pause_bot(&h);
    let paused = |h: &Harness| {
        for _ in 0..18 {
            h.advance(5 * 60);
            notice_round(h);
        }
        h.clock.now().unix_secs()
    };
    let now = paused(&h);
    h.service.shutdown();
    drop((app, h));
    let merged = || [issue_with_pr(1, PrState::Merged, false), failing()];
    let h = reopened(dir.path(), now + 60, merged());
    assert!(!h.service.bot_running());
    let now = paused(&h);
    h.service.shutdown();
    drop(h);
    let h = reopened(dir.path(), now + 60, merged());
    resume_bot(&h);
    notice_rounds_with_idle_dots(&h);
    let told = [
        "PR #7 が merge されました。この作業で次に",
        failure,
        "の CI が落ちました",
    ];
    let told = told.map(|text| times_sent(&h, text));
    assert_eq!(told, [1, 0, 0], "{:?}", h.runtime.calls());
}

/// #1624：dot がターンの途中で受け取れない間に知らせた merge は、`shutdown` を通らずに Deck が落ちても、次の起動で
/// 1回だけ、確かめと「次にすることがあれば」が1通で届く。
#[tokio::test]
async fn a_merge_told_while_the_dot_is_busy_survives_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness_in_data_dir(dir.path());
    let app = set_up_dot(&h, "").await;
    start_with_difference(&h, &app).await;
    let open = || issue_with_pr(1, PrState::Open, false);
    refetched(&h, open()).await;
    let path = "/v2/coordinators/project-p/messages";
    let dot = h.say(path, "相談", "k").await.session;
    h.owned_state(&dot, SessionState::Working, SessionRole::Coordinator);
    refetched(&h, issue_with_pr(1, PrState::Merged, false)).await;
    let next = "PR #7 が merge されました。この作業で次に";
    assert_eq!(times_sent(&h, next), 0);
    drop((app, h));

    let h = harness_in_data_dir(dir.path());
    notice_rounds_with_idle_dots(&h);
    let told = [times_sent(&h, next), converge_notices(&h).len()];
    assert_eq!(told, [1, 1], "{:?}", h.runtime.calls());
    let notice = &converge_notices(&h)[0];
    let check = notice.find("作業の終わりの確かめ").unwrap();
    assert!(notice.find(next).is_some_and(|at| check < at), "{notice}");
}

/// 同じ PR を持つ2つの作業に紐づいた会話の、作業の終わりの確かめは、1回だけ届く。
#[tokio::test]
async fn a_session_bound_to_two_works_of_one_pr_is_checked_once() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    start_with_difference(&h, &app).await;
    let bindings = h.state().await.bindings;
    let session = bindings[0].session.clone();
    let request = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Work(work_ref(2)),
            session,
        },
        idempotency_key: IdempotencyKey("bind-2".into()),
    };
    let _: WorkBinding = read(h.post("/v2/bindings", &request).await).await;
    let both = |state| {
        let mut second = work_with_pr(7, state);
        second.work = work_ref(2);
        h.works.lock().unwrap().works[1] = second;
        work_with_pr(7, state)
    };
    refetched(&h, both(PrState::Open)).await;
    refetched(&h, both(PrState::Merged)).await;
    notice_round(&h);
    assert_eq!(times_sent(&h, "作業の終わりの確かめとして"), 1);
}

/// #1624：dot への知らせを残せなかった回は、merge の確かめも「次にすることがあれば」も知らせ済みにせず、次の回に
/// 1回だけ届ける。
#[tokio::test]
async fn a_merge_that_cannot_be_kept_for_the_dot_is_told_in_the_next_round() {
    let store = MemoryStore::default();
    let failing = store.fail_queue_writes.clone();
    let (h, app) = dot_harness(store).await;
    start_with_difference(&h, &app).await;
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    h.works.lock().unwrap().works[0] = work_with_pr(7, PrState::Merged);
    h.advance(61);
    h.service.poll_works().unwrap();
    failing.store(true, Ordering::SeqCst);
    notice_round(&h);
    notice_round(&h);
    failing.store(false, Ordering::SeqCst);
    let told = |h: &Harness| [converge_notices(h).len(), next_notices(h).len()];
    assert_eq!(told(&h), [0, 0]);
    notice_round(&h);
    notice_round(&h);
    assert_eq!(told(&h), [1, 1], "{:?}", h.runtime.calls());
}

/// #1747：1時間より長く落ちていた Deck を、bot を止めたまま起動しても、起動から再開までの間の merge が1回届く。落ちて
/// いる間に進んだ節目は、これまでどおり送らずに覚える。
#[tokio::test]
async fn a_merge_after_a_paused_start_with_an_old_record_is_told_once() {
    for rounds_before_fetch in [0, 3] {
        merge_after_a_paused_start(rounds_before_fetch).await;
    }
}

/// 起動してから最初の取得までに、停止中の回が `before_fetch` 回回る。
async fn merge_after_a_paused_start(before_fetch: usize) {
    let dir = tempfile::tempdir().unwrap();
    let h = harness_in_data_dir(dir.path());
    let app = set_up_dot(&h, "").await;
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        let start = serde_json::json!({ "track": track, "prompt": "実装して" });
        written(&app, "start_track_session", start).await;
    }
    let open = |issue| issue_with_pr(issue, PrState::Open, false);
    let merged = |issue| issue_with_pr(issue, PrState::Merged, false);
    h.works.lock().unwrap().works[1] = open(2);
    refetched(&h, open(1)).await;
    pause_bot(&h);
    notice_round(&h);
    let now = h.clock.now().unix_secs();
    h.service.shutdown();
    drop((app, h));

    let h = reopened_before_fetch(dir.path(), now + 2 * 3600, [open(1), merged(2)]);
    for _ in 0..before_fetch {
        notice_round(&h);
    }
    h.service.poll_works().unwrap();
    for _ in 0..18 {
        notice_round(&h);
        h.advance(5 * 60);
    }
    h.works.lock().unwrap().works[0] = merged(1);
    h.service.poll_works().unwrap();
    notice_round(&h);
    resume_bot(&h);
    notice_rounds_with_idle_dots(&h);
    let told =
        [7, 8].map(|n| times_sent(&h, &format!("PR #{n} が merge されました。この作業で次に")));
    assert_eq!(told, [1, 0], "{before_fetch}: {:?}", h.runtime.calls());
}

/// #1565：作業中のセッションの順番待ちに足す知らせは、再送の鍵と一緒に残すか、どちらも残さない。残せなければ
/// 次の回に送り直し、1行だけになる。
#[tokio::test]
async fn a_pr_notice_for_a_busy_session_is_queued_with_its_key_or_not_at_all() {
    let store = MemoryStore::default();
    let failing = store.fail_keyed_writes.clone();
    let (h, app) = dot_harness(store).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start).await;
    let worker = SessionId(started["session"].as_str().unwrap().into());
    refetched(&h, issue_with_pr(1, PrState::Open, false)).await;
    h.owned_state(&worker, SessionState::Working, SessionRole::Work);
    h.works.lock().unwrap().works[0] = issue_with_pr(1, PrState::Open, true);
    h.advance(61);
    h.service.poll_works().unwrap();

    failing.store(true, Ordering::SeqCst);
    notice_round(&h);
    notice_round(&h);
    failing.store(false, Ordering::SeqCst);
    let left = h.session_queue(&worker).await;
    assert!(left.is_empty(), "鍵を残せないのに行が残った: {left:?}");

    notice_round(&h);
    notice_round(&h);
    let queued = h.session_queue(&worker).await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(queued[0].contains("PR #7（head aaaaaaa）の CI が落ちました"));
    // 直しの回数は数え直さず、bot にも回さない。
    assert!(queued[0].contains("5回中1回目"), "{}", queued[0]);
    assert_eq!(times_sent(&h, "の CI が落ちました"), 0);
}

/// #90：作業フォルダの守りで起こせない作業への PR の知らせは、守りが解けるまで取っておき、1回だけ渡す。「送れなかった」と
/// して bot に回さない。
#[tokio::test]
async fn a_pr_notice_waits_for_a_guarded_folder() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let (guard, h) = crate::executor_guards::Guarded::on(&cwd);
    let app = set_up_dot(&h, "1").await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start).await;
    let worker = SessionId(started["session"].as_str().unwrap().into());
    refetched(&h, issue_with_pr(1, PrState::Open, false)).await;
    let mut left = session(&worker.0, SessionState::Unknown);
    left.role = Some(SessionRole::Work);
    left.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    left.cwd = Some(cwd);
    h.runtime.0.lock().unwrap().silent_start = true;
    h.service.close_session(&worker).unwrap();
    h.emit(vec![DeckEvent::SessionUpdated(left)]);
    refetched(&h, issue_with_pr(1, PrState::Open, true)).await;
    let failed = "PR #7（head aaaaaaa）の CI が落ちました";
    let told = |h: &Harness| h.sent_to(&worker).join("\n").matches(failed).count();
    for _ in 0..3 {
        notice_rounds_with_idle_dots(&h);
    }
    assert_eq!((told(&h), times_sent(&h, failed)), (0, 0));
    guard.lift(&h);
    notice_rounds_with_idle_dots(&h);
    // 渡した先は、作業の会話だけ。
    assert_eq!((told(&h), times_sent(&h, failed)), (1, 1));
    assert!(h.sent_to(&worker).concat().contains("5回中1回目"));
}

/// #90：起こし直せない Codex の会話しか送り先がなければ、守りの間でも待たせず、すぐ bot に回す。
#[tokio::test]
async fn a_pr_notice_for_a_guarded_codex_goes_to_the_dot() {
    let dir = tempfile::tempdir().unwrap();
    let (_guard, h) = crate::executor_guards::Guarded::on(&dir.path().to_string_lossy());
    let _app = set_up_dot(&h, "1").await;
    h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
        target: BindingTarget::Track(card_of(&h.state().await, 1).track.id),
        session: SessionId("c".into()),
    })]);
    refetched(&h, issue_with_pr(1, PrState::Open, false)).await;
    refetched(&h, issue_with_pr(1, PrState::Open, true)).await;
    notice_rounds_with_idle_dots(&h);
    assert_eq!(times_sent(&h, "PR #7（head aaaaaaa）の CI が落ちました"), 1);
    assert!(h.sent_to(&SessionId("c".into())).is_empty());
}

/// #875：1つの PR が閉じた2つの Issue のうち、片方が古い「閉じた」の値のままでも、merge は1回だけ知らせ、
/// 「閉じられました」を足さない。古い値の側の確かめは、値が追いついた回に1回届く。
#[tokio::test]
async fn an_issue_left_with_an_old_closed_value_gets_its_check_once_and_no_extra_close() {
    for hidden_meanwhile in [false, true] {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        for issue in [1, 2] {
            let track = card_of(&h.state().await, issue).track.id.0;
            let start = serde_json::json!({
                "track": track, "prompt": "実装して",
                "clarify": { "analyzed": { "found": [format!("Issue {issue} の食い違い")] } },
            });
            written(&app, "start_track_session", start).await;
        }
        let second = |state| {
            let mut work = work_summary(2, Column::InProgress);
            work.pr = Some(pr(state));
            work
        };
        let count = |what: &str| -> usize {
            let texts = worker_notices(&h);
            texts.iter().map(|text| text.matches(what).count()).sum()
        };
        // （#1 の確かめ、#2 の確かめ、merge の知らせ、閉じた知らせ）
        let told = || {
            notice_rounds_with_idle_dots(&h);
            (
                count("- Issue 1 の食い違い"),
                count("- Issue 2 の食い違い"),
                count("PR #7 が merge されました。この作業で次に"),
                count("PR #7 が merge されずに閉じられました"),
            )
        };
        h.works.lock().unwrap().works[1] = second(PrState::Open);
        refetched(&h, work_with_pr(7, PrState::Open)).await;
        h.works.lock().unwrap().works[1] = second(PrState::Closed);
        refetched(&h, work_with_pr(7, PrState::Closed)).await;
        assert_eq!(told(), (0, 0, 0, 1));

        // 開き直して merge された。#2 の値だけが古い。
        refetched(&h, work_with_pr(7, PrState::Merged)).await;
        assert_eq!(told(), (1, 0, 1, 1), "{hidden_meanwhile}");
        if hidden_meanwhile {
            for _ in 0..2 {
                refetched(&h, work_with_pr(9, PrState::Open)).await;
                refetched(&h, work_with_pr(7, PrState::Merged)).await;
            }
            assert_eq!(told(), (1, 0, 1, 1), "続きの PR に隠れて戻っても足さない");
        }
        h.works.lock().unwrap().works[1] = second(PrState::Merged);
        refetched(&h, work_with_pr(7, PrState::Merged)).await;
        assert_eq!(told(), (1, 1, 1, 1), "{hidden_meanwhile}");
    }
}

/// Deck を再起動したあとの最初の取り直しで、前からある merge は知らせ直さない（知らせたものも、確かめが
/// 届かなかった前の版で merge されたものも）。再起動のあとに見つけた merge は1回だけ知らせる。
#[tokio::test]
async fn a_restart_does_not_repeat_old_merges_but_tells_new_ones() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("coordinators");
    let open = || {
        let store = SqliteStore::open(location.clone()).unwrap();
        harness_built(store, Some(dots.clone()), true, None)
    };
    {
        let h = open();
        h.service.poll_works().unwrap();
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        for kind in [DotWriteKind::StartSession, DotWriteKind::SendMessage] {
            set_mode(&h, kind, ApprovalMode::Auto, &format!("auto-{kind:?}")).await;
        }
        let track = card_of(&h.state().await, 1).track.id.0;
        adopt(&h, &track, "adopt-1").await;
        start_with_difference(&h, &mcp_router(h.service.clone())).await;
        refetched(&h, work_with_pr(7, PrState::Open)).await;
        refetched(&h, work_with_pr(7, PrState::Merged)).await;
        assert_eq!(converge_notices(&h).len(), 1);
        // 前の版と同じ、merge は保存したが確かめを送っていない状態（取り直しだけして、節目を見ない）。
        h.works.lock().unwrap().works[0] = work_with_pr(8, PrState::Merged);
        h.advance(61);
        h.service.poll_works().unwrap();
        assert_eq!(converge_notices(&h).len(), 1);
        h.service.shutdown();
        // 止めたあとに回っても、知らせ済みにしない。
        h.service.advance_merge_queue().unwrap();
        let workers = std::fs::read_to_string(dots.join("workers.json")).unwrap();
        let workers: serde_json::Value = serde_json::from_str(&workers).unwrap();
        assert_eq!(workers["workers"][0]["converged"], serde_json::json!([7]));
    }
    let h = open();
    notice_round(&h);
    refetched(&h, work_with_pr(8, PrState::Merged)).await;
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    assert!(
        converge_notices(&h).is_empty(),
        "{:?}",
        converge_notices(&h)
    );
    refetched(&h, work_with_pr(9, PrState::Merged)).await;
    refetched(&h, work_with_pr(9, PrState::Merged)).await;
    let notices = converge_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("PR #9"), "{}", notices[0]);
}

/// 企画 `p` の原則の書類（`<data_dir>/docs/p/constitution.md`）を置く。
fn put_principles(h: &Harness, bytes: &[u8]) {
    let dir = h.home.path().join("docs").join("p");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("constitution.md"), bytes).unwrap();
}

/// 最後に始めた作業セッションへの最初の指示。
fn started_prompt(h: &Harness) -> String {
    let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
        panic!("起動していない");
    };
    spec.prompt.unwrap()
}

/// #95：企画の原則と、作業の前に突き合わせた食い違いが、作業の指示に足され、merge の確かめに戻る。
#[tokio::test]
async fn principles_and_checked_differences_go_to_the_work_and_back_to_the_merge_check() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    put_principles(&h, "# 原則\n\n- テストを先に書く\n".as_bytes());
    let track = card_of(&h.state().await, 1).track.id.0;
    let ask = serde_json::json!({
        "question": "一覧は何順に並べますか", "options": ["新しい順", "優先度順"], "recommended": 1,
    });
    let id = asked_id(&written(&app, "ask_user", ask).await);
    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
        reason: None,
    });
    assert_eq!(answer(&h, &id, pick, "pick").await.status(), StatusCode::OK);
    let start = serde_json::json!({
        "track": track, "prompt": "実装して",
        "clarify": { "asked": [id.0], "analyzed": { "found": ["完了の条件に並びがない"] } },
    });
    written(&app, "start_track_session", start).await;
    let prompt = started_prompt(&h);
    let principles = prompt.find("## この企画の原則").expect(&prompt);
    let decided = prompt.find("## 作業の前に決めたこと").expect(&prompt);
    let checked = prompt.find("## 作業の前に確かめた食い違い").expect(&prompt);
    assert!(principles < decided && decided < checked, "{prompt}");
    assert!(prompt.contains("- テストを先に書く"), "{prompt}");
    assert!(prompt.contains("- 完了の条件に並びがない"), "{prompt}");

    refetched(&h, work_with_pr(7, PrState::Open)).await;
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    let notices = converge_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    for line in [
        "- 一覧は何順に並べますか → 優先度順（利用者が選んだ）",
        "- 完了の条件に並びがない",
        "- テストを先に書く",
    ] {
        assert!(notices[0].contains(line), "{line}: {}", notices[0]);
    }
}

/// 突き合わせだけで始めた作業も、食い違いがあれば merge の確かめをする。原則は clarify を省いても足す。
#[tokio::test]
async fn analyzed_alone_is_checked_at_the_merge_and_principles_need_no_clarify() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({
        "track": track, "prompt": "実装して",
        "clarify": { "analyzed": { "found": ["Issue は一覧だが計画は表"] } },
    });
    let started = written(&app, "start_track_session", start).await;
    assert!(started["session"].is_string(), "{started}");
    let prompt = started_prompt(&h);
    assert!(
        prompt.starts_with("実装して\n\n## 作業の前に確かめた食い違い"),
        "{prompt}"
    );
    assert!(!prompt.contains("## この企画の原則"), "原則の書類がない");
    refetched(&h, work_with_pr(7, PrState::Open)).await;
    refetched(&h, work_with_pr(7, PrState::Merged)).await;
    let notices = converge_notices(&h);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("- Issue は一覧だが計画は表"),
        "{}",
        notices[0]
    );
    assert!(!notices[0].contains("この企画の原則"), "{}", notices[0]);

    // 6行以上の食い違いは断る。
    let track2 = card_of(&h.state().await, 2).track.id.0;
    let six: Vec<String> = (0..6).map(|n| format!("食い違い {n}")).collect();
    let start = serde_json::json!({
        "track": track2, "prompt": "実装して", "clarify": { "analyzed": { "found": six } },
    });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", start).await;
    assert!(is_error && text.contains("5 行まで"), "{text}");

    // clarify を省いても、原則の書類があれば足す。
    put_principles(&h, "テストを先に書く".as_bytes());
    let start = serde_json::json!({ "track": track2, "prompt": "実装して" });
    written(&app, "start_track_session", start).await;
    let prompt = started_prompt(&h);
    assert!(
        prompt.starts_with("実装して\n\n## この企画の原則\n\n"),
        "{prompt}"
    );
    assert!(
        prompt.contains("\n\nテストを先に書く\n\n（この企画の原則ここまで）"),
        "{prompt}"
    );
}

/// 読めない原則の書類（文章として読めない）は足さずに始める。
#[tokio::test]
async fn unreadable_principles_are_left_out() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    put_principles(&h, &[0xff, 0xfe, 0x00, 0x80]);
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    written(&app, "start_track_session", start).await;
    let prompt = started_prompt(&h);
    assert!(!prompt.contains("## この企画の原則"), "{prompt}");
    assert!(
        prompt.starts_with("実装して\n\n［Deck での進め方］"),
        "{prompt}"
    );
}

/// dot に届いた、作業の終わりの確かめの知らせ。
fn converge_notices(h: &Harness) -> Vec<String> {
    worker_notices(h)
        .into_iter()
        .filter(|text| text.contains("作業の終わりの確かめ"))
        .collect()
}

/// #268：bot が `ask_user` に可逆性を付ける。欠けのあるものは問いを出さずに断り、付けたものは判断待ちに
/// 残る。戻し方を変えたら出し直す。
/// 判断の材料が足りない問い（推しのない選択肢、期限を決めていない戻せない判断）は、判断待ちに出さずに
/// 足す欄を名指しして差し戻す（#226）。前提のない問いは出し、応答で前提がないと伝える。
#[tokio::test]
async fn asks_missing_material_are_sent_back_before_a_person_sees_them() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let (is_error, text) = tool(
        &app,
        "project-p",
        "ask_user",
        serde_json::json!({
            "question": "取引先に送りますか", "options": ["送る", "送らない"], "recommended": 1,
            "reversibility": "irreversible", "rollback": "訂正を送る",
        }),
    )
    .await;
    assert!(is_error, "{text}");
    assert!(text.contains("deadline_minutes"), "{text}");
    assert!(h.state().await.attention.is_empty());

    let asked = written(
        &app,
        "ask_user",
        serde_json::json!({
            "question": "取引先に送りますか", "options": ["送る", "送らない"], "recommended": 1,
            "reversibility": "irreversible", "rollback": "訂正を送る", "deadline_minutes": 120,
        }),
    )
    .await;
    assert!(
        asked["note"].as_str().unwrap().contains("premise"),
        "{asked}"
    );
    assert_eq!(h.state().await.attention.len(), 1);
}

#[tokio::test]
async fn asks_carry_how_to_undo_and_refuse_without_it() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let base = || {
        serde_json::json!({
            "question": "どちらで本番に出しますか", "options": ["今出す", "明日出す"], "recommended": 1,
        })
    };
    // 欠けや食い違いは断る（問いは開かない）。
    for (extra, expected) in [
        (serde_json::json!({ "reversible": false }), "戻し方なし"),
        (
            serde_json::json!({ "reversibility": "windowed", "rollback": "切り替え前の版に戻す" }),
            "戻せる期限なし",
        ),
        (
            serde_json::json!({ "reversibility": "instant", "rollback_until_minutes": 60 }),
            "期限つきでないのに期限がある",
        ),
        (
            serde_json::json!({ "reversibility": "irreversible", "reversible": true }),
            "食い違っている",
        ),
        (
            serde_json::json!({ "rollback": "戻す" }),
            "reversibility と一緒に使う",
        ),
    ] {
        let mut arguments = base();
        for (key, value) in extra.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        let (is_error, text) = tool(&app, "project-p", "ask_user", arguments).await;
        assert!(is_error, "{extra}: {text}");
        assert!(text.contains(expected), "{extra}: {text}");
    }
    assert!(
        !h.state()
            .await
            .attention
            .iter()
            .any(|a| a.ask.starts_with("どちらで本番に出しますか")),
        "断った問いは開かない"
    );

    // 期限つきで戻せる判断は、戻し方と期限が残り、おやすみモードの印は「やり直せる」になる。
    let mut arguments = base();
    arguments["reversibility"] = "windowed".into();
    arguments["rollback"] = "`deckctl switch` で前の版へ戻す".into();
    arguments["rollback_until_minutes"] = 120.into();
    let windowed = asked_id(&written(&app, "ask_user", arguments.clone()).await);
    let item = |state: &StateSnapshot, id: &AttentionId| {
        state
            .attention
            .iter()
            .find(|a| &a.id == id)
            .unwrap()
            .clone()
    };
    let state = h.state().await;
    let opened = item(&state, &windowed);
    let reversal = opened.reversal.clone().unwrap();
    assert_eq!(reversal.reversibility, Reversibility::Windowed);
    assert_eq!(
        reversal.how.as_deref(),
        Some("`deckctl switch` で前の版へ戻す")
    );
    assert_eq!(
        reversal.until.unwrap().unix_secs() - opened.created_at.unix_secs(),
        120 * 60
    );
    assert_eq!(opened.risk, Some(RiskTier::ReversibleWrite));
    // 同じ問いは増やさない。戻し方を変えたら出し直す。
    assert_eq!(
        asked_id(&written(&app, "ask_user", arguments.clone()).await),
        windowed
    );
    arguments["rollback"] = "前の版のフォルダへ入口を向け直す".into();
    let again = asked_id(&written(&app, "ask_user", arguments).await);
    assert_ne!(again, windowed, "戻し方を変えたら出し直す");

    // 戻せない判断は、被害を小さくする手順と一緒に出せ、段階は irreversible になる。
    let mut arguments = base();
    arguments["question"] = "利用者に知らせを送りますか".into();
    arguments["reversibility"] = "irreversible".into();
    arguments["rollback"] = "訂正の知らせを送る".into();
    arguments["deadline_minutes"] = 1440.into();
    let irreversible = asked_id(&written(&app, "ask_user", arguments).await);
    let opened = item(&h.state().await, &irreversible);
    assert_eq!(opened.risk, Some(RiskTier::Irreversible));
    assert_eq!(
        opened.reversal.unwrap().reversibility,
        Reversibility::Irreversible
    );

    // 印だけ（reversible: true）は「すぐ戻せる」として残す。
    let mut arguments = base();
    arguments["question"] = "見出しはどちらにしますか".into();
    arguments["reversible"] = true.into();
    let marked = asked_id(&written(&app, "ask_user", arguments).await);
    let opened = item(&h.state().await, &marked);
    assert_eq!(
        opened.reversal.unwrap().reversibility,
        Reversibility::Instant
    );
}

#[tokio::test]
async fn create_track_keeps_one_known_kind_as_a_tag() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let kinds_of = |state: &StateSnapshot, id: &str| -> Vec<String> {
        card_by_id(state, id)
            .track
            .tags
            .iter()
            .filter(|tag| tag.0.starts_with("kind:"))
            .map(|tag| tag.0.clone())
            .collect()
    };

    // 種類を付けると、タグ kind:<種類> として残る。
    let made = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "実装", "kind": "implement", "tags": ["area:x"] }),
    )
    .await;
    let id = made["track"]["id"].as_str().unwrap().to_string();
    assert_eq!(kinds_of(&h.state().await, &id), ["kind:implement"]);

    // タグで同じ種類を渡しても1つにまとまる。タグだけでも付く。
    let made = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "重ね", "kind": "docs", "tags": ["kind:docs"] }),
    )
    .await;
    let id = made["track"]["id"].as_str().unwrap().to_string();
    assert_eq!(kinds_of(&h.state().await, &id), ["kind:docs"]);
    let made = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "タグだけ", "tags": ["kind:review"] }),
    )
    .await;
    let id = made["track"]["id"].as_str().unwrap().to_string();
    assert_eq!(kinds_of(&h.state().await, &id), ["kind:review"]);

    // 表記の違う種類のタグは、そろえた1つにまとまる。
    let made = written(
        &app,
        "create_track",
        serde_json::json!({
            "title": "表記違い",
            "kind": "Docs",
            "tags": ["kind: docs ", "KIND:docs", "area:x"],
        }),
    )
    .await;
    let id = made["track"]["id"].as_str().unwrap().to_string();
    let state = h.state().await;
    assert_eq!(kinds_of(&state, &id), ["kind:docs"]);
    assert!(
        card_by_id(&state, &id)
            .track
            .tags
            .iter()
            .any(|tag| tag.0 == "area:x")
    );

    // 種類を付けなければ付かない（言葉から推し量らない）。
    let made = written(
        &app,
        "create_track",
        serde_json::json!({ "title": "レビューしてほしい" }),
    )
    .await;
    let id = made["track"]["id"].as_str().unwrap().to_string();
    assert!(kinds_of(&h.state().await, &id).is_empty());

    // 5種類以外と、食い違う2つの種類は断り、Track は増えない。
    let count = h.state().await.tracks.len();
    for args in [
        serde_json::json!({ "title": "x", "kind": "fix" }),
        serde_json::json!({ "title": "x", "kind": "" }),
        serde_json::json!({ "title": "x", "tags": ["kind:other"] }),
        serde_json::json!({ "title": "x", "tags": [" Kind:fix"] }),
        serde_json::json!({ "title": "x", "kind": "docs", "tags": ["KIND:review"] }),
        serde_json::json!({ "title": "x", "kind": "research", "tags": ["kind:review"] }),
    ] {
        let (is_error, text) = tool(&app, "project-p", "create_track", args.clone()).await;
        assert!(is_error, "{args}: {text}");
    }
    assert_eq!(h.state().await.tracks.len(), count);
}

#[tokio::test]
async fn an_irreversible_ask_without_a_rollback_is_never_passed_and_is_asked_again() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    // 戻せない判断を、期限で推す案に進める指定は、開くときに断る（戻し方があっても）。
    let proceed = serde_json::json!({
        "question": "取引先に送りますか", "options": ["送る", "送らない"], "recommended": 0,
        "on_timeout": "proceed", "reversibility": "irreversible", "rollback": "訂正を送る",
        "deadline_minutes": 60,
    });
    let (is_error, text) = tool(&app, "project-p", "ask_user", proceed).await;
    assert!(is_error && text.contains("on_timeout: proceed"), "{text}");

    // 前の版で開いた、戻し方のない戻せない問い（リスクの段階だけ irreversible）。
    let asked = written(
        &app,
        "ask_user",
        serde_json::json!({ "question": "どちら？", "options": ["A", "B"], "recommended": 0 }),
    )
    .await;
    let head = asked["attention"].as_str().unwrap();
    let head = &head[..head.rfind(':').unwrap() + 1];
    let id = AttentionId(format!("{head}legacy"));
    let mut legacy = attention(&id.0, AttentionKind::Decision);
    legacy.options = vec!["送る".into(), "送らない".into()];
    legacy.risk = Some(RiskTier::Irreversible);
    h.emit(vec![DeckEvent::AttentionOpened(legacy)]);

    // どの選択肢でも、選んで進めることは断る。
    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let refused = error(answer(&h, &id, pick, "pick").await, ApiErrorKind::Invalid).await;
    assert_eq!(refused.hint, Some(ApiErrorHint::RollbackNeeded));
    assert!(answer_notices(&h).is_empty());

    // 取り下げると、戻し方を付けて聞き直すよう dot に返す。
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let closed: AttentionItem = read(answer(&h, &id, dismiss, "dismiss").await).await;
    assert_eq!(closed.status, AttentionStatus::Dismissed);
    let told = answer_notices(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("rollback") && told[0].contains("聞き直して"),
        "{told:?}"
    );
}

/// bot（dot）が起こす作業の起動元は、最初に動く前に保存する（#773）。起こしたセッションの ID は起動の前に決まり、
/// その行が保存されている。利用者が手で起こしたセッション（同じプロバイダー）には起動元の行を作らない。
#[tokio::test]
async fn a_bot_started_session_has_its_origin_saved_before_it_runs() {
    use deck_store::{BotControlStore, BotTable};
    let location = |dir: &tempfile::TempDir| StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dir = tempfile::tempdir().unwrap();
    let (worker, manual) = {
        let (h, app) = dot_harness(SqliteStore::open(location(&dir)).unwrap()).await;
        let track = card_of(&h.state().await, 1).track.id.0;
        let start = serde_json::json!({ "track": track, "prompt": "実装して" });
        let started = written(&app, "start_track_session", start).await;
        let worker = SessionId(started["session"].as_str().unwrap().into());
        // 起動に渡した ID が、保存した起動元の ID と同じ（起動の前に ID を決めている）。
        let Some(RuntimeCall::Start(spec)) = h.runtime.calls().pop() else {
            panic!("起動していない");
        };
        assert_eq!(spec.session_id.as_ref(), Some(&worker));
        let manual = h.start(SessionRole::Work, "own").await.session.id;
        (worker, manual)
    };
    // 再起動のあと（保存を開き直す）も、bot の起動元だけが残り、手動のセッションには行がない。
    let store = SqliteStore::open(location(&dir)).unwrap();
    let origins = store.bot_docs(BotTable::SessionOrigins).unwrap();
    let ids: Vec<&str> = origins.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, [worker.0.as_str()]);
    assert!(!ids.contains(&manual.0.as_str()));
    assert!(
        origins[0].1.contains("\"bot\":\"project-p\""),
        "{origins:?}"
    );
}

/// 起動元を保存できないときは、セッションを起こさない（bot 所有を判別できないセッションを作らない）。
#[tokio::test]
async fn a_bot_start_is_refused_when_its_origin_cannot_be_saved() {
    let mut store = MemoryStore::default();
    store.fail_session_origin_writes = true;
    let (h, app) = dot_harness(store).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", start).await;
    assert!(is_error, "{text}");
    assert!(
        !h.runtime
            .calls()
            .iter()
            .any(|call| matches!(call, RuntimeCall::Start(_))),
        "起動元を保存できないのに起こした"
    );
}

// ---- #783：enforce を選んだ企画では、Todo の知らせも段階に従う（L2 では P3・P4 を知らせない） ----

async fn adopt_two_todo_tracks(h: &Harness) {
    for issue in [1, 2] {
        let id = card_of(&h.state().await, issue).track.id;
        let adopt = UpdateTrackRequest {
            column: Some(Column::Todo),
            ..track_change(&format!("adopt{issue}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &adopt).await).await;
    }
}

fn me() -> deck_service::Principal {
    deck_service::Principal::human("local")
}

fn project_p() -> ProjectId {
    ProjectId("p".into())
}

#[tokio::test]
async fn the_todo_notice_leaves_out_p3_but_not_p1_at_l2_once_enforce_is_chosen() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    adopt_two_todo_tracks(&h).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    // Track 1 は P3、Track 2 は P1。
    for (issue, priority, k) in [(1, Priority::P3, "p3"), (2, Priority::P1, "p1")] {
        let id = card_of(&h.state().await, issue).track.id;
        let change = UpdateTrackRequest {
            priority: Some(priority),
            ..track_change(k)
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &change).await).await;
    }
    let (_, tag) = h
        .service
        .attention_pressure_policy(&me(), &project_p())
        .unwrap();
    let mut request = SetPressurePolicyRequest::new(Mode::Enforce, "e");
    request.confirmed_hold_limit = Patch::Value(10);
    request.l2_trigger = Patch::Value(2);
    h.service
        .set_pressure_policy(&me(), &project_p(), Some(&tag), request)
        .unwrap();

    open_dot_asks(&h, 2);
    h.service.notify_todo_tracks().unwrap();
    h.service.tick_coordinators();
    let sent = todo_notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let state = h.state().await;
    let line = |issue| format!("Track {}", card_of(&state, issue).track.id);
    assert!(!sent[0].contains(&line(1)), "P3 を知らせた: {}", sent[0]);
    assert!(sent[0].contains(&line(2)), "P1 を知らせない: {}", sent[0]);
    assert_eq!(pressure_of(&h).metrics.reserved_count.value, Some(0));
}

fn pressure_of(h: &Harness) -> AttentionPressureResponse {
    h.service.attention_pressure(&me(), &project_p()).unwrap()
}

/// 夜は、朝になって気づいた利用者が戻せるもの（戻せる期限が夜の終わりの3時間後より先）にだけ答える
/// （#844 の夜の側。再現は #834）。
#[tokio::test]
async fn at_night_an_ask_that_cannot_be_undone_by_morning_waits() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let night = SetOvernightRequest {
        on: true,
        until: Timestamp::from_unix_secs(h.clock.now().unix_secs() + 8 * 3600),
    };
    h.service.set_overnight(night).unwrap();
    let mut asked = Vec::new();
    for (minutes, waits) in [
        (None, false),
        (Some(2 * 60), true),
        (Some(11 * 60), true),
        (Some(11 * 60 + 5), false),
    ] {
        let mut ask = serde_json::json!({
            "question": format!("切り替えますか（{minutes:?}）"), "options": ["切り替える", "待つ"],
            "recommended": 0, "high_impact": false, "reversibility": "instant",
        });
        if let Some(minutes) = minutes {
            ask["reversibility"] = "windowed".into();
            ask["rollback"] = "切り替え前の版に戻す".into();
            ask["rollback_until_minutes"] = minutes.into();
        }
        let id = asked_id(&written(&app, "ask_user", ask).await);
        asked.push((minutes, id, waits));
    }
    h.advance(60);
    let open = h.state().await.attention;
    for (minutes, id, waits) in asked {
        assert_eq!(open.iter().any(|a| a.id == id), waits, "{minutes:?}");
    }
}

/// `until` 分後まで戻せて、`deadline` 分後に答えがなければ推す案で進める問い。
fn proceeding_ask(deadline: u32, until: u32) -> serde_json::Value {
    serde_json::json!({
        "question": format!("切り替えますか（{deadline}・{until}）"),
        "options": ["切り替える", "待つ"], "recommended": 0, "high_impact": false,
        "reversibility": "windowed", "rollback": "切り替え前の版に戻す",
        "rollback_until_minutes": until,
        "deadline_minutes": deadline, "on_timeout": "proceed",
    })
}

/// 期限で推す案に進める問いは、答えの期限の3時間後より先まで戻せるものだけ開ける（#844。再現は #834）。
#[tokio::test]
async fn an_ask_whose_undo_window_is_almost_over_does_not_proceed_at_its_deadline() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    for until in [61, 60 + 180] {
        let ask = proceeding_ask(60, until);
        let (is_error, refused) = tool(&app, "project-p", "ask_user", ask).await;
        assert!(
            is_error && refused.contains("rollback_until_minutes"),
            "{until}: {refused}"
        );
    }
    // 期限を省くと 24 時間。
    let mut ask = proceeding_ask(60, 24 * 60);
    ask.as_object_mut().unwrap().remove("deadline_minutes");
    let (is_error, refused) = tool(&app, "project-p", "ask_user", ask).await;
    assert!(is_error, "{refused}");

    // 足りていれば、今までどおり期限で進む。
    let enough = asked_id(&written(&app, "ask_user", proceeding_ask(60, 60 + 181)).await);
    // 待つ（hold）なら、戻せる期限が短くても開ける。
    let mut hold = proceeding_ask(60, 61);
    hold["on_timeout"] = "hold".into();
    let hold = asked_id(&written(&app, "ask_user", hold).await);

    // 前の版で開いた、あと1分で戻せなくなるもの。
    let mut old = attention("dot-ask:project-p:old", AttentionKind::Decision);
    old.options = vec!["切り替える".into(), "待つ".into()];
    old.recommended = Some(0);
    old.risk = Some(RiskTier::ReversibleWrite);
    old.high_impact = Some(false);
    old.on_timeout = TimeoutDefault::Proceed;
    old.deadline = Some(at(h.clock.now().unix_secs() + 60 * 60));
    old.reversal = Some(ReversalPlan {
        reversibility: Reversibility::Windowed,
        how: Some("切り替え前の版に戻す".into()),
        until: Some(at(h.clock.now().unix_secs() + 61 * 60)),
    });
    let old_id = old.id.clone();
    h.emit(vec![DeckEvent::AttentionOpened(old)]);

    h.advance(60 * 60);
    let open = open_ids(&h).await;
    assert!(!open.contains(&enough), "{open:?}");
    assert!(open.contains(&hold), "{open:?}");
    assert!(open.contains(&old_id), "{open:?}");
}

/// 開いたときは足りていても、進める直前に足りなくなっていれば待つ（#844）。
#[tokio::test]
async fn a_deadline_applied_late_or_at_night_waits_when_the_undo_window_is_short() {
    // サービスの停止などで、期限の1時間後に当てる。残りは、ちょうど3時間なら待ち、それより長ければ進む。
    for (until, waits) in [(60 + 60 + 180, true), (60 + 60 + 181, false)] {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let id = asked_id(&written(&app, "ask_user", proceeding_ask(60, until)).await);
        h.advance(2 * 60 * 60);
        assert_eq!(open_ids(&h).await.contains(&id), waits, "{until}");
    }

    // 開いたあとに夜になり、夜のあいだに期限が来る。夜が明けても、もう戻せないので待つ。
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = asked_id(&written(&app, "ask_user", proceeding_ask(60, 6 * 60)).await);
    let night = SetOvernightRequest {
        on: true,
        until: Some(at(h.clock.now().unix_secs() + 8 * 3600)),
    };
    h.service.set_overnight(night).unwrap();
    h.advance(60 * 60);
    assert!(open_ids(&h).await.contains(&id), "夜のあいだ");
    h.advance(8 * 60 * 60);
    assert!(open_ids(&h).await.contains(&id), "夜のあと");
}

/// 戻せるかの印がない質問は、夜の線と同じく、期限でも進めない。開くときに断り、前の版で開いたものは待つ
/// （#829）。
#[tokio::test]
async fn an_ask_without_a_reversibility_mark_never_proceeds_by_its_deadline() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let ask = serde_json::json!({
        "question": "古い作業フォルダを消しますか", "options": ["消す", "残す"], "recommended": 0,
        "high_impact": false, "deadline_minutes": 1, "on_timeout": "proceed",
    });
    let (is_error, refused) = tool(&app, "project-p", "ask_user", ask).await;
    assert!(is_error && refused.contains("reversibility"), "{refused}");

    let mut old = attention("dot-ask:project-p:old", AttentionKind::Decision);
    old.options = vec!["消す".into(), "残す".into()];
    old.recommended = Some(0);
    old.high_impact = Some(false);
    old.on_timeout = TimeoutDefault::Proceed;
    old.deadline = Some(at(h.clock.now().unix_secs() + 60));
    let mut marked = old.clone();
    marked.id = AttentionId("dot-ask:project-p:marked".into());
    marked.risk = Some(RiskTier::ReversibleWrite);
    let (old_id, marked_id) = (old.id.clone(), marked.id.clone());
    h.emit(vec![
        DeckEvent::AttentionOpened(old),
        DeckEvent::AttentionOpened(marked),
    ]);
    h.advance(60);
    let open = open_ids(&h).await;
    assert!(open.contains(&old_id), "{open:?}");
    assert!(!open.contains(&marked_id), "{open:?}");
}

/// 期限が来て、次の見回りの前に夜を始めたときに待たせた質問も、朝のまとめに入る。
#[tokio::test]
async fn a_proceed_held_just_before_the_night_is_in_the_morning_summary() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let held = asked_id(&written(&app, "ask_user", proceeding_ask(60, 6 * 60)).await);
    h.clock
        .0
        .fetch_add(60 * 60 + 5, std::sync::atomic::Ordering::SeqCst);
    let night = SetOvernightRequest {
        on: true,
        until: Some(at(h.clock.now().unix_secs() + 8 * 3600)),
    };
    h.service.set_overnight(night).unwrap();
    h.advance(10);
    assert!(open_ids(&h).await.contains(&held));
    h.advance(8 * 3600);
    let waiting = h.service.overnight_summary().unwrap().waiting;
    assert!(waiting.iter().any(|a| a.id == held), "{waiting:?}");
}

/// 夜の前に開き、夜のあいだに期限が来ても待たせた質問は、朝のまとめの「待っている」に入る。
#[tokio::test]
async fn a_proceed_held_at_night_is_in_the_morning_summary() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let held = asked_id(&written(&app, "ask_user", proceeding_ask(60, 6 * 60)).await);
    let mut hold = proceeding_ask(60, 7 * 60);
    hold["on_timeout"] = "hold".into();
    let hold = asked_id(&written(&app, "ask_user", hold).await);
    h.advance(60);
    let night = SetOvernightRequest {
        on: true,
        until: Some(at(h.clock.now().unix_secs() + 8 * 3600)),
    };
    h.service.set_overnight(night).unwrap();
    h.advance(8 * 3600 + 60);
    let waiting = h.service.overnight_summary().unwrap().waiting;
    assert!(waiting.iter().any(|a| a.id == held), "{waiting:?}");
    assert!(!waiting.iter().any(|a| a.id == hold), "{waiting:?}");
}

/// 作業が3回続けて失敗した（Track を止める）。
fn stop_by_failures(h: &Harness, session: &SessionId) {
    for _ in 0..3 {
        h.emit(vec![DeckEvent::TurnFinished(TurnFinished {
            session: session.clone(),
            turn_id: None,
            is_error: true,
            stop_reason: Some("error_during_execution".into()),
            duration_ms: 1,
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 0,
                cost_usd: 0.0,
            },
            models: Vec::new(),
        })]);
    }
}

/// 止めた Track を、利用者が再開した。
async fn resume_stopped_track(h: &Harness) {
    h.service.start_ready_tracks().unwrap();
    let asks = h.state().await.attention;
    let ask = asks.iter().find(|a| a.id.0.starts_with("track-attempts:"));
    let path = format!("/v2/attention/{}/answer", ask.unwrap().id.0);
    let answered = h.post(&path, &choose(0, "resume")).await;
    assert_eq!(answered.status(), StatusCode::OK);
    h.service.start_ready_tracks().unwrap();
}

/// 失敗が続いて止めている Track の PR の CI が落ちても、渡せない知らせのために検査を読み直し続けない（#1052）。
#[tokio::test]
async fn failed_checks_are_not_read_while_the_track_is_stopped() {
    let checks = ToggleChecks::default();
    let (h, session, mut work) =
        fix_loop_harness(Default::default(), Some(Arc::new(checks.clone()))).await;
    stop_by_failures(&h, &session);
    for _ in 0..3 {
        ci_round(&h, &mut work, "aaaaaaa111", CiState::Failed);
    }
    assert_eq!(checks.reads.load(Ordering::SeqCst), 0);
    assert!(ci_texts(&h, &session, "CI").is_empty());

    // 再開したら、1回だけ知らせる。
    resume_stopped_track(&h).await;
    for _ in 0..2 {
        ci_round(&h, &mut work, "aaaaaaa111", CiState::Failed);
    }
    assert_eq!(ci_texts(&h, &session, "CI が落ちました").len(), 1);
}

/// 止めている Track では、待った時間も直しの時間の上限に数え、マージキューの失敗は入れ直したあとも届く。作業フォルダの
/// 守り（#90）だけが、どちらもしない。
#[tokio::test]
async fn a_stopped_track_keeps_its_fix_clock_and_queue_failures() {
    for ci_fails in [true, false] {
        let (h, session, mut work) = fix_loop_harness(Default::default(), None).await;
        if ci_fails {
            ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        }
        stop_by_failures(&h, &session);
        if ci_fails {
            ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
        } else {
            let again = MergeQueueEntry {
                state: MergeQueueState::Waiting,
                enqueued_at: at(T0 + 60),
                ..failed_entry("q2", "2222222aaa")
            };
            let entries = [failed_entry("q1", "2222222aaa"), again];
            h.emit(entries.map(DeckEvent::MergeQueueUpdated).to_vec());
        }
        h.service.advance_merge_queue().unwrap();
        h.advance(3 * 60 * 60);
        h.service.advance_merge_queue().unwrap();
        resume_stopped_track(&h).await;
        for _ in 0..3 {
            h.service.advance_merge_queue().unwrap();
        }
        let told = |what| ci_texts(&h, &session, what).len();
        let stops = fix_stops(&h.state().await).len();
        let told = (
            told("CI が落ちました"),
            told("マージキューで止まりました"),
            stops,
        );
        assert_eq!(told, if ci_fails { (1, 0, 1) } else { (0, 1, 0) });
    }
}

/// 止めている Track の PR でも、CI が通ったら、直しを止めた判断待ちは閉じる。通ったことは再開したあとに知らせ、
/// 間にまた落ちたら1回目から数える（#1593）。
#[tokio::test]
async fn a_fix_stop_closes_when_ci_passes_while_the_track_is_stopped() {
    for fails_again in [false, true] {
        let settings = deck_service::FixLoopSettings {
            max_rounds: 1,
            max_minutes: 120,
        };
        let (h, session, mut work) = fix_loop_harness(settings, None).await;
        ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
        ci_round(&h, &mut work, "2222222aaa", CiState::Failed);
        assert_eq!(fix_stops(&h.state().await).len(), 1);
        stop_by_failures(&h, &session);
        for _ in 0..2 {
            ci_round(&h, &mut work, "3333333aaa", CiState::Passed);
        }
        assert!(fix_stops(&h.state().await).is_empty());
        assert!(ci_texts(&h, &session, "CI が通りました").is_empty());
        if fails_again {
            ci_round(&h, &mut work, "4444444aaa", CiState::Failed);
        }
        let failed = ci_texts(&h, &session, "CI が落ちました").len();
        resume_stopped_track(&h).await;
        for _ in 0..2 {
            h.service.advance_merge_queue().unwrap();
        }
        let passed = ci_texts(&h, &session, "CI が通りました").len();
        assert_eq!(passed, usize::from(!fails_again));
        let told = ci_texts(&h, &session, "CI が落ちました").len() - failed;
        assert_eq!(told, usize::from(fails_again));
        assert!(fix_stops(&h.state().await).is_empty());
    }
}

/// 止めている Track の作業のセッションが終わっていても、PR の節目で bot に「頼んで」と回さない。再開したら回す
/// （#1593）。
#[tokio::test]
async fn a_pr_of_a_stopped_track_without_a_writer_waits_for_the_user() {
    let (h, session, mut work) = fix_loop_harness(Default::default(), None).await;
    stop_by_failures(&h, &session);
    h.owned_state(&session, SessionState::Failed, SessionRole::Work);
    let asked = |h: &Harness| times_sent(h, "直しが要るなら");
    ci_round(&h, &mut work, "1111111aaa", CiState::Failed);
    notice_rounds_with_idle_dots(&h);
    assert_eq!(asked(&h), 0);
    resume_stopped_track(&h).await;
    notice_rounds_with_idle_dots(&h);
    assert_eq!(asked(&h), 1);
}

/// 差し戻したレビュー。
pub(crate) fn declined_review(head: &str, started: i64) -> DeckEvent {
    DeckEvent::PrReviewUpdated(PrReview {
        id: PrReviewId(format!("review-{head}")),
        project: ProjectId("p".into()),
        pr: item(7),
        title: "PR".into(),
        url: String::new(),
        base: "develop".into(),
        head_sha: head.into(),
        state: PrReviewState::Declined,
        review: Some(format!("{head} の直す点")),
        basis: None,
        judgment: None,
        entry: None,
        message: None,
        text_print: None,
        started_at: at(started),
        updated_at: at(started),
    })
}

/// 止めている間に待たせた差し戻しは、再開したら最後のレビューの分だけ届く（作業の head の取得が遅れていても）。
/// その前に merge されたら、次の PR が出たあとも、もう届かない。
#[tokio::test]
async fn held_reviews_are_told_only_while_they_still_matter() {
    for (merged, late) in [(false, false), (false, true), (true, false)] {
        let (h, session, mut work) = fix_loop_harness(Default::default(), None).await;
        stop_by_failures(&h, &session);
        h.owned_state(&session, SessionState::Failed, SessionRole::Work);
        for (n, head) in ["1111111aaa", "2222222aaa"].into_iter().enumerate() {
            if n == 0 || !late {
                work.pr.as_mut().unwrap().head_sha = Some(head.into());
            }
            h.emit(vec![
                DeckEvent::WorkUpdated(work.clone()),
                declined_review(head, T0 + n as i64),
            ]);
            notice_rounds_with_idle_dots(&h);
        }
        if merged {
            work.pr.as_mut().unwrap().state = PrState::Merged;
            h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
            h.service.start_ready_tracks().unwrap();
            assert!(h.state().await.attention.is_empty(), "merge で止めが解ける");
        } else {
            resume_stopped_track(&h).await;
        }
        notice_rounds_with_idle_dots(&h);
        if merged {
            let next = work.pr.as_mut().unwrap();
            (next.number, next.state) = (8, PrState::Draft);
            h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
            notice_rounds_with_idle_dots(&h);
        }
        let texts: Vec<String> = h.sent().into_iter().map(|(_, text)| text).collect();
        let count = |what: &str| -> usize { texts.iter().map(|t| t.matches(what).count()).sum() };
        assert_eq!(count("1111111aaa の直す点"), 0, "{merged}: {texts:?}");
        assert_eq!(
            count("2222222aaa の直す点"),
            usize::from(!merged),
            "{texts:?}"
        );
    }
}
