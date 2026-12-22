//! 作業の枠と、ホストの空きを待つ作業（#807）。

use crate::common::*;

/// サービスの PC で同時に動かす作業を1件に限った、企画の dot がいる Harness。`idle_stop_secs` を渡すと、
/// 本番と同じ `ProcessPool` でプロセスを止める。
async fn one_slot(idle_stop_secs: Option<u32>) -> (Harness, Router) {
    let devices = Devices::in_memory(Vec::new())
        .serving(HostId("server".into()), Vec::new())
        .limiting([(HostId("server".into()), 1)].into());
    let h = harness_full(MemoryStore::default(), None, true, idle_stop_secs, devices);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    for issue in [1, 2] {
        let id = track_id(&h, issue).await;
        adopt(&h, &id, &format!("adopt-{issue}")).await;
    }
    let app = mcp_router(h.service.clone());
    (h, app)
}

async fn track_id(h: &Harness, issue: u32) -> String {
    card_of(&h.state().await, issue).track.id.0
}

/// dot が Issue の作業を始める。結果の JSON を返す。
async fn start(h: &Harness, app: &Router, issue: u32) -> serde_json::Value {
    let arguments = serde_json::json!({
        "track": track_id(h, issue).await,
        "prompt": format!("#{issue} を実装する"),
        "model": "opus",
    });
    let (is_error, text) = tool(app, "project-p", "start_track_session", arguments).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

fn started_session(value: &serde_json::Value) -> String {
    assert_eq!(value["status"], "done", "{value}");
    value["session"].as_str().unwrap().to_owned()
}

/// 作業のセッションの状態を変える（本物の CLI の出来事の代わり）。
fn put_state(h: &Harness, id: &str, state: SessionState) {
    let mut moved = session(id, state);
    moved.role = Some(SessionRole::Work);
    moved.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    h.runtime.push(DeckEvent::SessionUpdated(moved));
    h.service.pump_runtime();
}

/// `text` を最初の指示に含む起動。
fn starts(h: &Harness, text: &str) -> Vec<LaunchSpec> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            RuntimeCall::Start(spec) => Some(spec),
            _ => None,
        })
        .filter(|spec| spec.prompt.as_deref().is_some_and(|p| p.contains(text)))
        .collect()
}

async fn badge(h: &Harness, issue: u32) -> Option<String> {
    card_of(&h.state().await, issue)
        .display
        .order
        .and_then(|order| order.badge)
        .map(|badge| badge.label)
}

#[tokio::test]
async fn an_idle_session_frees_its_slot_and_the_waiting_work_starts_as_asked() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);

    let held = start(&h, &app, 2).await;
    assert_eq!(held["status"], "waiting", "{held}");
    assert!(
        held["message"].as_str().unwrap().contains("上限の 1 件"),
        "{held}"
    );
    assert_eq!(
        badge(&h, 2).await.as_deref(),
        Some("ホストの空き待ち（空いたら自動で開始）")
    );
    let (_, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(text.contains("waiting_for_host"), "{text}");
    // 枠が埋まっている間は待つ。権限の待ちも枠を使う。
    h.service.start_ready_tracks().unwrap();
    put_state(&h, &first, SessionState::WaitingPermission);
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty());

    // ターンが終われば、会話を閉じなくても次の回に始まる。頼んだモデルのまま始める。
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    let launched = starts(&h, "#2 を実装する");
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].model.as_deref(), Some("opus"));
    assert_eq!(badge(&h, 2).await, None);

    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#2 を実装する").len(), 1, "1回だけ始める");
}

#[tokio::test]
async fn background_work_keeps_the_slot_for_a_while() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");

    h.runtime.0.lock().unwrap().background = vec![SessionId(first.clone())];
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty());

    // 置き忘れた開発サーバーのようなものは、いつまでも枠を持たない。
    h.advance(30 * 60);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#2 を実装する").len(), 1);
}

#[tokio::test]
async fn waiting_work_is_dropped_when_the_track_is_no_longer_wanted() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");

    let back = UpdateTrackRequest {
        column: Some(Column::Idea),
        ..track_change("back")
    };
    let path = format!("/v2/tracks/{}", track_id(&h, 2).await);
    let _: Track = read(h.post(&path, &back).await).await;
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty());
    assert_eq!(badge(&h, 2).await, None, "待ちをやめている");
}

/// 前の Track を待つ自動の開始は、混んでいても失敗にならず、空いたら始まる。
#[tokio::test]
async fn an_automatic_start_waits_for_a_busy_host() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    let create = CreateTrackRequest {
        column: Column::Done,
        ..new_track("先に終わるもの", vec![], "before")
    };
    let before: Track = read(h.post("/v2/tracks", &create).await).await;
    let after = SetTrackAfterRequest {
        after: vec![before.id],
        auto_start: true,
        prompt: Some("続きの作業".into()),
        idempotency_key: key("after"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 2).await);
    let _: Track = read(h.post(&path, &after).await).await;

    h.service.start_ready_tracks().unwrap();
    let auto = card_of(&h.state().await, 2).track.auto_start.unwrap();
    assert_eq!(auto.started, None, "失敗として終わらせない");

    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "続きの作業").len(), 1);
}

/// PR が merge された会話は、待機になったらプロセスだけを止める。送れば同じ会話を再開する。
#[tokio::test]
async fn a_merged_session_is_parked_and_resumes_on_the_next_message() {
    let (h, app) = one_slot(Some(24 * 60 * 60)).await;
    let first = started_session(&start(&h, &app, 1).await);
    let closed = |h: &Harness| {
        h.runtime
            .calls()
            .iter()
            .filter(|c| matches!(c, RuntimeCall::Close(id) if id.0 == first))
            .count()
    };
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(closed(&h), 0, "PR がない間は止めない");

    h.works.lock().unwrap().works[0].pr = Some(pr(PrState::Merged));
    h.service.poll_works().unwrap();
    put_state(&h, &first, SessionState::Working);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(closed(&h), 0, "ターンの途中は止めない");
    h.runtime.0.lock().unwrap().background = vec![SessionId(first.clone())];
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(closed(&h), 0, "裏の作業があれば止めない");

    h.runtime.0.lock().unwrap().background.clear();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(closed(&h), 1);
    let state = h.state().await;
    let shown = state.sessions.iter().find(|s| s.id.0 == first).unwrap();
    assert_eq!(shown.state, SessionState::Idle, "終わった会話にはしない");

    let response = h
        .post(
            &format!("/v2/sessions/{first}/messages"),
            &say("直しの続き", "more"),
        )
        .await;
    assert!(response.status().is_success());
    let resumed = h.runtime.calls().into_iter().any(
        |c| matches!(c, RuntimeCall::Start(spec) if spec.start == StartFrom::Resume(SessionId(first.clone()))),
    );
    assert!(resumed, "同じ会話を起こし直す");
}
