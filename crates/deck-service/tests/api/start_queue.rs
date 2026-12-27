//! 作業の枠と、ホストの空きを待つ作業（#807）。

use crate::common::*;

/// サービスの PC で同時に動かす作業を1件に限った、企画の dot がいる Harness。`idle_stop_secs` を渡すと、
/// 本番と同じ `ProcessPool` でプロセスを止める。
pub(crate) async fn one_slot(idle_stop_secs: Option<u32>) -> (Harness, Router) {
    let devices = Devices::in_memory(Vec::new())
        .serving(HostId("server".into()), Vec::new())
        .limiting([(HostId("server".into()), 1)].into());
    let (h, app) = open_queue_with(devices, idle_stop_secs).await;
    // `deck_state` が空きを測るとき、試験を動かしている機械の本物の重さを読まないようにする。
    monitor(&h, ROOMY);
    (h, app)
}

pub(crate) async fn open_queue(devices: Devices) -> (Harness, Router) {
    open_queue_with(devices, None).await
}

/// 作業を承認なしに始められる dot と、Todo の Track（#1・#2）がある Harness。
pub(crate) async fn open_queue_with(
    devices: Devices,
    idle_stop_secs: Option<u32>,
) -> (Harness, Router) {
    open_queue_in(MemoryStore::default(), devices, idle_stop_secs).await
}

pub(crate) async fn open_queue_in(
    store: impl deck_store::DeckStore + 'static,
    devices: Devices,
    idle_stop_secs: Option<u32>,
) -> (Harness, Router) {
    queue_on(harness_full(store, None, true, idle_stop_secs, devices)).await
}

/// `h` に、[`open_queue_with`] の dot と Track を置く。
pub(crate) async fn queue_on(h: Harness) -> (Harness, Router) {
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

pub(crate) async fn track_id(h: &Harness, issue: u32) -> String {
    card_of(&h.state().await, issue).track.id.0
}

/// dot が Issue の作業を始める。結果の JSON を返す。
pub(crate) async fn start(h: &Harness, app: &Router, issue: u32) -> serde_json::Value {
    start_on(h, app, issue, None).await
}

async fn start_on(h: &Harness, app: &Router, issue: u32, host: Option<&str>) -> serde_json::Value {
    let mut arguments = serde_json::json!({
        "track": track_id(h, issue).await,
        "prompt": format!("#{issue} を実装する"),
        "model": "opus",
    });
    if let Some(host) = host {
        arguments["host"] = host.into();
    }
    let (is_error, text) = tool(app, "project-p", "start_track_session", arguments).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

pub(crate) fn started_session(value: &serde_json::Value) -> String {
    assert_eq!(value["status"], "done", "{value}");
    value["session"].as_str().unwrap().to_owned()
}

/// 作業のセッションの状態を変える（本物の CLI の出来事の代わり）。
pub(crate) fn put_state(h: &Harness, id: &str, state: SessionState) {
    let mut moved = session(id, state);
    moved.role = Some(SessionRole::Work);
    moved.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    h.runtime.push(DeckEvent::SessionUpdated(moved));
    h.service.pump_runtime();
}

/// `text` を最初の指示に含む起動。
pub(crate) fn starts(h: &Harness, text: &str) -> Vec<LaunchSpec> {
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

pub(crate) async fn badge(h: &Harness, issue: u32) -> Option<String> {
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
    let lines = dropped_lines(&h).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].summary.contains("採用の列"), "{lines:?}");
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
    assert_eq!(closed(&h), 0, "待機になってすぐは止めない");
    h.advance(60);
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

/// 決まった値を返す稼働状況。
#[derive(Clone, Copy)]
pub(crate) struct FixedProbe {
    cores: u32,
    free_mib: u32,
    load: u32,
}

/// 空き 200 MiB・load 50 の、重い4コアの機械。
pub(crate) const HEAVY: FixedProbe = FixedProbe {
    cores: 4,
    free_mib: 200,
    load: 5_000,
};

/// 空いている16コアの機械。
pub(crate) const ROOMY: FixedProbe = FixedProbe {
    cores: 16,
    free_mib: 64_000,
    load: 0,
};

impl deck_service::HostProbe for FixedProbe {
    fn sample(&mut self, _fresh: bool) -> deck_service::HostSample {
        deck_service::HostSample {
            cores: self.cores,
            memory_total_mib: 64_000,
            memory_used_mib: 64_000 - self.free_mib,
            load_1m_centi: Some(self.load),
            ..Default::default()
        }
    }
}

pub(crate) fn monitor(h: &Harness, probe: FixedProbe) {
    h.service
        .enable_host_monitor(deck_service::HostMonitor::new(Box::new(probe), None))
        .unwrap();
}

/// 件数の上限がなく、Todo の Track が6件ある企画。`fixed` なら作業の PC をサービスの PC に決める。`probe` が
/// なければ、ホストの重さはまだ測れていない。
pub(crate) async fn open_house(fixed: bool, probe: Option<FixedProbe>) -> (Harness, Router) {
    open_house_in(fixed, probe, MemoryStore::default(), None).await
}

async fn open_house_in(
    fixed: bool,
    probe: Option<FixedProbe>,
    store: impl deck_store::DeckStore + 'static,
    dots: Option<PathBuf>,
) -> (Harness, Router) {
    let devices = Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new());
    let h = harness_full(store, dots, true, None, devices);
    {
        let mut works = h.works.lock().unwrap();
        for n in 10..16 {
            let mut w = works.works[0].clone();
            w.work.issue = IssueNumber(n);
            works.works.push(w);
        }
    }
    h.service.poll_works().unwrap();
    if let Some(probe) = probe {
        monitor(&h, probe);
        h.service.refresh_host_capacity();
    }
    if fixed {
        let set = SetProjectHostsRequest {
            work: Some(WorkHostChoice::Service),
            data: None,
        };
        let _: ProjectHosts = read(h.post("/v2/projects/p/hosts", &set).await).await;
    }
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    for issue in 10..16 {
        let id = track_id(&h, issue).await;
        adopt(&h, &id, &format!("adopt-{issue}")).await;
    }
    let app = mcp_router(h.service.clone());
    (h, app)
}

/// dot が6件を続けて始める。始まった数を返す。
async fn start_six(h: &Harness, app: &Router) -> usize {
    let mut n = 0;
    for issue in 10..16 {
        let r = start(h, app, issue).await;
        if r["status"] == "done" {
            put_state(h, &started_session(&r), SessionState::Working);
            n += 1;
        }
    }
    n
}

/// 重い機械では1件だけ始まり、残りは待つ。作業の PC を決めた企画でも同じ。
#[tokio::test]
async fn a_heavy_host_holds_new_work_even_when_the_project_chose_it() {
    for fixed in [false, true] {
        let (h, app) = open_house(fixed, Some(HEAVY)).await;
        assert_eq!(start_six(&h, &app).await, 1, "PC を決めた: {fixed}");
    }
}

/// 利用者が画面から始めるときは、機械が重くても断らない。
#[tokio::test]
async fn the_user_can_start_work_on_a_heavy_host() {
    let (h, app) = open_house(false, Some(HEAVY)).await;
    assert_eq!(start_six(&h, &app).await, 1);
    for issue in [14, 15] {
        let request = StartSessionRequest {
            target: BindingTarget::Work(work_ref(issue)),
            ..start_request(SessionRole::Work, &format!("by-user-{issue}"))
        };
        let response = h.post("/v2/sessions", &request).await;
        assert!(response.status().is_success(), "{issue}");
    }
}

/// まだ重さを測れていないホストでも、続けて始めるのは2分に2件まで。
#[tokio::test]
async fn an_unmeasured_host_starts_two_and_holds_the_rest() {
    let (h, app) = open_house(false, None).await;
    assert_eq!(start_six(&h, &app).await, 2);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "を実装する").len(), 2);
    h.advance(120);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "を実装する").len(), 4);
}

/// 判断待ちが上限に届いて止めている企画の作業は、待ったまま始めない。上限が下がれば始める。
#[tokio::test]
async fn the_queue_waits_while_the_project_is_held_for_attention() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    let items = (0..10)
        .map(|i| {
            DeckEvent::AttentionOpened(attention(
                &format!("dot-ask:project-p:held{i}"),
                AttentionKind::Question,
            ))
        })
        .collect();
    h.emit(items);
    let listed: AttentionLimits = read(h.get("/v2/attention-limits").await).await;
    assert_eq!(listed.held.len(), 1, "止めている");
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(
        starts(&h, "#2 を実装する").is_empty(),
        "止めている企画で新しい作業が始まった"
    );
    assert!(badge(&h, 2).await.is_some(), "待ちは消さない");

    let limit = SetAttentionLimitRequest {
        project: ProjectId("p".into()),
        hold_limit: Some(20),
        daily_target: None,
        idempotency_key: key("limit"),
    };
    let response = h.post("/v2/attention-limits", &limit).await;
    assert!(response.status().is_success());
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#2 を実装する").len(), 1);
}

/// 待つ間に区画がふさがったら、区画の待ちに移り、引き継がないものを dot に知らせる。
#[tokio::test]
async fn waiting_work_moves_to_the_lane_wait_and_tells_the_dot() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    for issue in [1, 2] {
        let mut track = card_of(&h.state().await, issue).track;
        track.lanes = vec!["tracks".into()];
        h.emit(vec![DeckEvent::TrackUpdated(track)]);
    }

    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty());
    let auto = card_of(&h.state().await, 2).track.auto_start.unwrap();
    assert_eq!(auto.prompt.as_deref(), Some("#2 を実装する"));
    let told = h.runtime.calls().into_iter().any(|call| {
        let text = match call {
            RuntimeCall::Send { text, .. } => Some(text),
            RuntimeCall::Start(spec) => spec.prompt,
            _ => None,
        };
        text.is_some_and(|t| t.contains("区画の待ちに移りました") && t.contains("モデル"))
    });
    assert!(told);
    assert!(dropped_lines(&h).await.is_empty(), "待ちは続いている");
}

/// 選んだ端末につながらない間も、待っている作業は消えず、つながったら始まる。
#[cfg(unix)]
#[tokio::test]
async fn waiting_work_survives_an_unreachable_device() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let away = dir.path().join("away");
    let ssh = dir.path().join("ssh");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\n[ -e '{}' ] && exit 255\nprintf 'cores 8\\nload 0.1\\ndisk 400000000 300000000 /\\n'\n",
            away.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mac = HostId("macbook".into());
    let devices = devices().limiting([(mac.clone(), 1)].into()).measuring(
        &ssh,
        dir.path().to_path_buf(),
        Default::default(),
    );
    let (h, app) = open_queue(devices).await;
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    h.service.refresh_host_capacity();

    let first = started_session(&start_on(&h, &app, 1, Some("macbook")).await);
    let mut moved = session(&first, SessionState::Working);
    moved.role = Some(SessionRole::Work);
    moved.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    moved.host = mac;
    h.runtime.push(DeckEvent::SessionUpdated(moved.clone()));
    h.service.pump_runtime();
    let held = start_on(&h, &app, 2, Some("macbook")).await;
    assert_eq!(held["status"], "waiting", "{held}");

    std::fs::write(&away, "").unwrap();
    h.service.refresh_host_capacity();
    moved.state = SessionState::Idle;
    h.runtime.push(DeckEvent::SessionUpdated(moved));
    h.service.pump_runtime();
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty());
    assert_eq!(
        badge(&h, 2).await.as_deref(),
        Some("端末につながらない（つながったら自動で開始）")
    );

    // 24時間つながらなければ、利用者に1回だけ知らせる（#1594）。判断待ちの上限が1でも、この知らせで企画を止めて、
    // 知らせを閉じたり、つながっても始まらなくなったりしない。
    let limit = SetAttentionLimitRequest {
        project: ProjectId("p".into()),
        hold_limit: Some(1),
        daily_target: None,
        idempotency_key: key("limit"),
    };
    let set = h.post("/v2/attention-limits", &limit).await;
    assert!(set.status().is_success());
    let stalls = async || {
        let open = h.state().await.attention.into_iter();
        let open = open.filter(|a| a.id.0.starts_with("stall:start:p:"));
        open.map(|a| a.ask).collect::<Vec<_>>()
    };
    for (secs, told) in [(23 * 3600, 0), (3600, 1), (300, 1), (3600, 1)] {
        h.advance(secs);
        h.service.refresh_host_capacity();
        h.service.start_ready_tracks().unwrap();
        h.service.watch_stalls().unwrap();
        assert_eq!(stalls().await.len(), told, "{secs}");
    }
    assert!(stalls().await[0].contains("（#2）: 動かす端末につながらない"));

    std::fs::remove_file(&away).unwrap();
    h.service.refresh_host_capacity();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#2 を実装する").len(), 1);
    // 始まったら閉じる。
    h.advance(300);
    h.service.watch_stalls().unwrap();
    assert!(stalls().await.is_empty());
}

/// 5件待っているときに再起動しても、一度には始まらない。測る前の回でも2件まで、重いと測れていれば1件で
/// 止まる。空いていれば、1回に2件ずつ全部始まる。
#[tokio::test]
async fn a_restart_does_not_start_the_whole_queue_at_once() {
    for (probe, measured, expected) in [
        (HEAVY, false, [2, 2, 2]),
        (HEAVY, true, [1, 1, 1]),
        (ROOMY, true, [2, 4, 5]),
    ] {
        assert_eq!(started_after_a_restart(probe, measured).await, expected);
    }
}

/// 5件待たせてから再起動し、始まった数を定期の処理の1〜3回目ごとに返す。
async fn started_after_a_restart(probe: FixedProbe, measured: bool) -> [usize; 3] {
    let dir = tempfile::tempdir().unwrap();
    let db = StoreLocation {
        database: dir.path().join("deck.db"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("dots");
    {
        let store = SqliteStore::open(db.clone()).unwrap();
        let (h, app) = open_house_in(false, Some(HEAVY), store, Some(dots.clone())).await;
        assert_eq!(start_six(&h, &app).await, 1);
        h.service.start_ready_tracks().unwrap();
        assert_eq!(starts(&h, "を実装する").len(), 1, "重いので待っている");
    }
    let devices = Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new());
    let store = SqliteStore::open(db).unwrap();
    let h = harness_full(store, Some(dots), true, None, devices);
    monitor(&h, probe);
    if measured {
        // 本番の定期の処理（`spawn_background`）は、最初の回の前にこれを呼ぶ。
        h.service.measure_before_first_start();
    }
    [(); 3].map(|()| {
        h.service.start_ready_tracks().unwrap();
        starts(&h, "を実装する").len()
    })
}

/// 作業フォルダの用意が失敗する（SSH が切れている）ことがある Mac と、サービスの PC。
pub(crate) fn failing_mac(away: Arc<std::sync::atomic::AtomicBool>, limit: Option<u32>) -> Devices {
    let mac = DeviceSettings {
        id: HostId("macbook".into()),
        name: "MacBook".into(),
        kind: DeviceKind::Mac,
        remote: Some(RemoteDevice {
            ssh: "user@macbook".into(),
            keys: SshKeys::default(),
            program: "/Users/user/.local/bin/claude".into(),
            workspaces: Arc::new(move |_, _, _| match away.load(Ordering::SeqCst) {
                true => Err("user@macbook に SSH でつながらない".into()),
                false => Ok(PathBuf::from("/Users/user/wt")),
            }),
        }),
        mounts: Vec::new(),
    };
    let devices = Devices::in_memory(vec![mac]).serving(HostId("server".into()), Vec::new());
    match limit {
        Some(n) => devices.limiting([(HostId("macbook".into()), n)].into()),
        None => devices,
    }
}

pub(crate) fn put_on_mac(h: &Harness, id: &str, state: SessionState) {
    let mut moved = session(id, state);
    moved.role = Some(SessionRole::Work);
    moved.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    moved.host = HostId("macbook".into());
    h.runtime.push(DeckEvent::SessionUpdated(moved));
    h.service.pump_runtime();
}

/// 端末に作業フォルダを用意できなくても、1回は待ってやり直す。2回続けば、待ちをやめて dot に知らせる。
#[tokio::test]
async fn a_folder_failure_on_a_device_is_retried_before_giving_up() {
    let away = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (h, app) = open_queue(failing_mac(away.clone(), Some(1))).await;
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let set = SetProjectHostsRequest {
        work: Some(WorkHostChoice::Device(HostId("macbook".into()))),
        data: None,
    };
    let _: ProjectHosts = read(h.post("/v2/projects/p/hosts", &set).await).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_on_mac(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    away.store(true, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(
        badge(&h, 2).await.is_some(),
        "つながらない1回で待ちが消えた"
    );
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 2).await.is_some(), "まだやり直さない");
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 2).await.is_none());
}

/// 待っている Track を、端末につながらない間に dot が頼み直しても、前の待ちは消えない。
#[cfg(unix)]
#[tokio::test]
async fn asking_again_while_unreachable_keeps_the_wait() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let away = dir.path().join("away");
    let ssh = dir.path().join("ssh");
    std::fs::write(&ssh, format!("#!/bin/sh\n[ -e '{}' ] && exit 255\nprintf 'cores 8\\nload 0.1\\ndisk 400000000 300000000 /\\n'\n", away.display())).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let devices = devices()
        .limiting([(HostId("macbook".into()), 1)].into())
        .measuring(&ssh, dir.path().to_path_buf(), Default::default());
    let (h, app) = open_queue(devices).await;
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    h.service.refresh_host_capacity();
    let first = started_session(&start_on(&h, &app, 1, Some("macbook")).await);
    put_on_mac(&h, &first, SessionState::Working);
    assert_eq!(
        start_on(&h, &app, 2, Some("macbook")).await["status"],
        "waiting"
    );
    std::fs::write(&away, "").unwrap();
    h.service.refresh_host_capacity();
    let arguments = serde_json::json!({ "track": track_id(&h, 2).await, "prompt": "#2 を実装する（直した指示）", "model": "opus", "host": "macbook" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
    assert!(is_error && text.contains("順番待ちに残って"), "{text}");
    assert!(
        badge(&h, 2).await.is_some(),
        "頼み直しで、前からの待ちが消えた"
    );
}

/// 途中で値を変えられる稼働状況。
#[derive(Clone)]
struct ChangingProbe(Arc<Mutex<FixedProbe>>);

impl deck_service::HostProbe for ChangingProbe {
    fn sample(&mut self, fresh: bool) -> deck_service::HostSample {
        let mut now = *self.0.lock().unwrap();
        now.sample(fresh)
    }
}

/// 再起動のあとに続きを頼んだ作業も「続けて始めた数」に入り、待ち行列をその上に重ねない。
#[tokio::test]
async fn work_resumed_after_a_restart_counts_as_just_started() {
    let dir = tempfile::tempdir().unwrap();
    let db = StoreLocation {
        database: dir.path().join("deck.db"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("dots");
    {
        let store = SqliteStore::open(db.clone()).unwrap();
        let (h, app) = open_house_in(false, None, store, Some(dots.clone())).await;
        let probe = Arc::new(Mutex::new(ROOMY));
        h.service
            .enable_host_monitor(deck_service::HostMonitor::new(
                Box::new(ChangingProbe(probe.clone())),
                None,
            ))
            .unwrap();
        h.service.refresh_host_capacity();
        for issue in [1, 2] {
            let id = track_id(&h, issue).await;
            adopt(&h, &id, &format!("adopt-{issue}")).await;
        }
        for issue in 10..14 {
            let id = started_session(&start(&h, &app, issue).await);
            put_state(&h, &id, SessionState::Working);
        }
        // 4件がビルドに入って重くなり、残りの4件は待つ。
        *probe.lock().unwrap() = HEAVY;
        std::thread::sleep(Duration::from_secs(4)); // 稼働状況は少しの間、前の値を返す
        h.service.refresh_host_capacity();
        for issue in [14, 15, 1, 2] {
            assert_eq!(start(&h, &app, issue).await["status"], "waiting");
        }
        h.runtime.0.lock().unwrap().silent_start = true;
        h.service.shutdown();
    }
    let devices = Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new());
    let h = harness_full(
        SqliteStore::open(db).unwrap(),
        Some(dots),
        true,
        None,
        devices,
    );
    // 止まった直後なので、4コア・空き 8 GiB に見える。
    monitor(
        &h,
        FixedProbe {
            cores: 4,
            free_mib: 8_192,
            load: 0,
        },
    );
    h.service.measure_before_first_start();
    // 待ち行列の回が先に回っても、止めた作業の続き（1回に2件まで）を先に頼む（#1237）。
    for _ in 0..3 {
        h.service.start_ready_tracks().unwrap();
        h.service.tick_coordinators();
    }
    h.service.start_ready_tracks().unwrap();
    let calls = h.runtime.calls();
    let resumed = calls
        .iter()
        .filter(|c| matches!(c, RuntimeCall::Start(s) if s.role == SessionRole::Work && matches!(s.start, StartFrom::Resume(_))))
        .count();
    let new = starts(&h, "を実装する").len();
    assert_eq!(resumed, 4);
    assert_eq!(
        new, 0,
        "{resumed} 件を起こし直した直後に、さらに {new} 件始めた（4コアの決まりは2分に2件）"
    );
}

/// 本物と同じく、測るのに 400 ms ほどかかる稼働状況。
struct SlowProbe(FixedProbe);

impl deck_service::HostProbe for SlowProbe {
    fn sample(&mut self, fresh: bool) -> deck_service::HostSample {
        std::thread::sleep(Duration::from_millis(400));
        self.0.sample(fresh)
    }
}

/// 定期の処理は、起動した直後でも重さを測ってから始めるので、重い機械では1件で止まる。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_periodic_start_measures_the_host_first() {
    let dir = tempfile::tempdir().unwrap();
    let db = StoreLocation {
        database: dir.path().join("deck.db"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("dots");
    {
        let store = SqliteStore::open(db.clone()).unwrap();
        let (h, app) = open_house_in(false, Some(HEAVY), store, Some(dots.clone())).await;
        assert_eq!(start_six(&h, &app).await, 1);
    }
    let devices = Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new());
    let h = harness_full(
        SqliteStore::open(db).unwrap(),
        Some(dots),
        true,
        None,
        devices,
    );
    h.service
        .enable_host_monitor(deck_service::HostMonitor::new(
            Box::new(SlowProbe(HEAVY)),
            None,
        ))
        .unwrap();
    let tasks = deck_service::spawn_background(
        h.service.clone(),
        deck_service::Intervals {
            coordinators: Duration::from_millis(100),
            ..Default::default()
        },
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    for t in tasks {
        t.abort();
    }
    let n = starts(&h, "を実装する").len();
    assert_eq!(n, 1, "{n} 件始めた");
}

/// 待つ間に利用者が画面から始めたら、待ちは消えて二重には始まらない。
#[tokio::test]
async fn a_start_by_the_user_replaces_the_wait() {
    let (h, app) = open_house(false, Some(HEAVY)).await;
    assert_eq!(start_six(&h, &app).await, 1);
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(12)),
        ..start_request(SessionRole::Work, "by-user-12")
    };
    assert!(h.post("/v2/sessions", &request).await.status().is_success());
    assert!(badge(&h, 12).await.is_some());
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 12).await.is_none(), "待ちが残っている");
    assert!(starts(&h, "#12 を実装する").is_empty());
}

/// 前の Track が終わって始まる自動の開始も、1回に2件まで。
#[tokio::test]
async fn automatic_starts_are_two_at_a_time() {
    let (h, _app) = open_house(false, Some(ROOMY)).await;
    let create = CreateTrackRequest {
        column: Column::Done,
        ..new_track("先に終わるもの", vec![], "before")
    };
    let before: Track = read(h.post("/v2/tracks", &create).await).await;
    for issue in 10..16 {
        let after = SetTrackAfterRequest {
            after: vec![before.id.clone()],
            auto_start: true,
            prompt: Some("続きの作業".into()),
            idempotency_key: key(&format!("after-{issue}")),
        };
        let path = format!("/v2/tracks/{}/after", track_id(&h, issue).await);
        let _: Track = read(h.post(&path, &after).await).await;
    }
    h.service.start_ready_tracks().unwrap();
    let n = starts(&h, "続きの作業").len();
    assert!(n <= 2, "1回に {n} 件始めた");
}

/// UTF-8 として読めない待ち行列も、別の名前で残す。
#[tokio::test]
async fn a_queue_that_is_not_utf8_is_kept_aside() {
    let dir = tempfile::tempdir().unwrap();
    let dots = dir.path().join("dots");
    std::fs::create_dir_all(&dots).unwrap();
    std::fs::write(
        dots.join("start_queue.json"),
        b"{\"version\":1,\"waiting\":[\xff\xfe]}",
    )
    .unwrap();
    let (h, app) = open_house_in(
        false,
        Some(HEAVY),
        MemoryStore::default(),
        Some(dots.clone()),
    )
    .await;
    assert_eq!(start_six(&h, &app).await, 1);
    assert!(
        dots.join("start_queue.json.broken").exists(),
        "中身が残らず、次の保存で上書きされた"
    );
}

async fn wait_after(h: &Harness, issue: u32, before: &Track) {
    let after = SetTrackAfterRequest {
        after: vec![before.id.clone()],
        auto_start: true,
        prompt: Some("続きの作業".into()),
        idempotency_key: key(&format!("after-{issue}")),
    };
    let path = format!("/v2/tracks/{}/after", track_id(h, issue).await);
    let _: Track = read(h.post(&path, &after).await).await;
}

/// Issue の Track を、もう終わっている Track の後ろに並べ、自動で始めることにする。
pub(crate) async fn wait_after_done(h: &Harness, issue: u32) {
    let before = done_track(h).await;
    wait_after(h, issue, &before).await;
}

async fn done_track(h: &Harness) -> Track {
    let create = CreateTrackRequest {
        column: Column::Done,
        ..new_track("先に終わるもの", vec![], "before")
    };
    read(h.post("/v2/tracks", &create).await).await
}

pub(crate) async fn choose_mac(h: &Harness) {
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let set = SetProjectHostsRequest {
        work: Some(WorkHostChoice::Device(HostId("macbook".into()))),
        data: None,
    };
    let _: ProjectHosts = read(h.post("/v2/projects/p/hosts", &set).await).await;
}

/// `away` がある間は 255 で終わる ssh。
#[cfg(unix)]
fn switchable_ssh(dir: &std::path::Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let away = dir.join("away");
    let ssh = dir.join("ssh");
    std::fs::write(&ssh, format!("#!/bin/sh\n[ -e '{}' ] && exit 255\nprintf 'cores 8\\nload 0.1\\ndisk 400000000 300000000 /\\n'\n", away.display())).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    (ssh, away)
}

/// 企画で決めた端末につながらないと測れている間に、前の Track が終わった自動の開始は、失敗にせずに待ち、つながったら始める。
#[cfg(unix)]
#[tokio::test]
async fn automatic_starts_wait_while_the_chosen_device_is_unreachable() {
    let dir = tempfile::tempdir().unwrap();
    let (ssh, away) = switchable_ssh(dir.path());
    let devices = devices().measuring(&ssh, dir.path().to_path_buf(), Default::default());
    let (h, _app) = open_queue(devices).await;
    choose_mac(&h).await;
    let before = done_track(&h).await;
    wait_after(&h, 2, &before).await;
    std::fs::write(&away, "").unwrap();
    h.service.refresh_host_capacity();
    h.service.start_ready_tracks().unwrap();
    let auto = card_of(&h.state().await, 2).track.auto_start.unwrap();
    assert_eq!(auto.started, None);
    // つながるようになった。
    std::fs::remove_file(&away).unwrap();
    h.service.refresh_host_capacity();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "続きの作業").len(), 1, "つながっても始まらない");
}

/// もうつながるのに、まだ測り直していない間も、失敗にせずに待つ。
#[cfg(unix)]
#[tokio::test]
async fn automatic_starts_survive_a_device_that_just_came_back() {
    let dir = tempfile::tempdir().unwrap();
    let (ssh, away) = switchable_ssh(dir.path());
    let devices = devices().measuring(&ssh, dir.path().to_path_buf(), Default::default());
    let (h, _app) = open_queue(devices).await;
    choose_mac(&h).await;
    let before = done_track(&h).await;
    wait_after(&h, 2, &before).await;
    std::fs::write(&away, "").unwrap();
    h.service.refresh_host_capacity();
    std::fs::remove_file(&away).unwrap(); // もうつながるが、まだ測り直していない
    h.service.start_ready_tracks().unwrap();
    h.service.refresh_host_capacity();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "続きの作業").len(), 1);
}

/// 測る前に SSH が切れた端末へ、待っている Track を dot が頼み直しても、前の待ちは残る。
#[tokio::test]
async fn asking_again_when_the_folder_fails_keeps_the_wait() {
    let away = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (h, app) = open_queue(failing_mac(away.clone(), Some(1))).await;
    choose_mac(&h).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_on_mac(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    away.store(true, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Idle);
    let arguments = serde_json::json!({ "track": track_id(&h, 2).await, "prompt": "#2 を実装する", "model": "opus" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
    assert!(is_error && text.contains("順番待ちに残って"), "{text}");
    assert!(
        badge(&h, 2).await.is_some(),
        "頼み直しで、前からの待ちが消えた"
    );
}

/// 端末の SSH が切れた直後の回に、つなごうとするのは1件だけ（1件ごとに SSH の時間切れを待たない）。
#[tokio::test]
async fn a_dead_device_is_tried_once_per_round() {
    let away = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (gone, count) = (away.clone(), tried.clone());
    let mac = DeviceSettings {
        id: HostId("macbook".into()),
        name: "MacBook".into(),
        kind: DeviceKind::Mac,
        remote: Some(RemoteDevice {
            ssh: "user@macbook".into(),
            keys: SshKeys::default(),
            program: "/Users/user/.local/bin/claude".into(),
            workspaces: Arc::new(move |_, _, _| {
                count.fetch_add(1, Ordering::SeqCst);
                match gone.load(Ordering::SeqCst) {
                    true => Err("SSH でつながらない".into()),
                    false => Ok(PathBuf::from("/Users/user/wt")),
                }
            }),
        }),
        mounts: Vec::new(),
    };
    let devices = Devices::in_memory(vec![mac])
        .serving(HostId("server".into()), Vec::new())
        .limiting([(HostId("macbook".into()), 1)].into());
    let h = harness_full(MemoryStore::default(), None, true, None, devices);
    {
        let mut works = h.works.lock().unwrap();
        for n in 10..16 {
            let mut w = works.works[0].clone();
            w.work.issue = IssueNumber(n);
            works.works.push(w);
        }
    }
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    choose_mac(&h).await;
    for issue in 10..16 {
        let id = track_id(&h, issue).await;
        adopt(&h, &id, &format!("adopt-{issue}")).await;
    }
    let app = mcp_router(h.service.clone());
    let first = started_session(&start(&h, &app, 10).await);
    put_on_mac(&h, &first, SessionState::Working);
    for issue in 11..16 {
        assert_eq!(start(&h, &app, issue).await["status"], "waiting");
    }
    away.store(true, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Idle);
    tried.store(0, Ordering::SeqCst);
    h.service.start_ready_tracks().unwrap();
    let n = tried.load(Ordering::SeqCst);
    assert!(n <= 1, "1回に {n} 回つなごうとした");
}

/// 一度やり直しになった待ちは、ずっとあとにまた切れても、その1回では消えない。
#[tokio::test]
async fn a_second_outage_much_later_keeps_the_wait() {
    let away = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (h, app) = open_queue(failing_mac(away.clone(), Some(1))).await;
    choose_mac(&h).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_on_mac(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    // 1回目：少しの間だけ切れた。
    away.store(true, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 2).await.is_some());
    // つながって、前の作業が続きで枠を使う。
    away.store(false, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Working);
    h.advance(24 * 60 * 60);
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 2).await.is_some());
    // 翌日、また少しの間だけ切れた。
    away.store(true, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(
        badge(&h, 2).await.is_some(),
        "翌日の1回の失敗で待ちが消えた"
    );
}

/// 利用者が、プロセスを止めた作業の会話に続きを送って起こしたものも、続けて始めた数に入る。
#[tokio::test]
async fn messages_that_wake_parked_work_count_as_starts() {
    let devices = Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new());
    let (h, app) = open_queue_with(devices, Some(60)).await;
    {
        let mut works = h.works.lock().unwrap();
        for n in 10..14 {
            let mut w = works.works[0].clone();
            w.work.issue = IssueNumber(n);
            works.works.push(w);
        }
    }
    h.service.poll_works().unwrap();
    for issue in 10..14 {
        let id = track_id(&h, issue).await;
        adopt(&h, &id, &format!("adopt-{issue}")).await;
    }
    monitor(
        &h,
        FixedProbe {
            cores: 4,
            free_mib: 64_000,
            load: 0,
        },
    );
    h.service.refresh_host_capacity();
    let mut parked = Vec::new();
    for issue in [10, 11, 12] {
        let id = started_session(&start(&h, &app, issue).await);
        put_state(&h, &id, SessionState::Working);
        put_state(&h, &id, SessionState::Idle);
        h.advance(130);
        parked.push(id);
    }
    for _ in 0..4 {
        h.service.pump_runtime();
    }
    h.advance(130);
    for _ in 0..4 {
        h.service.pump_runtime();
    }
    let before = h.runtime.calls().len();
    for id in &parked {
        let sent = h
            .post(
                &format!("/v2/sessions/{id}/messages"),
                &say("続き", &format!("m-{id}")),
            )
            .await;
        assert!(sent.status().is_success());
    }
    let woken = h.runtime.calls()[before..]
        .iter()
        .filter(|c| matches!(c, RuntimeCall::Start(s) if matches!(s.start, StartFrom::Resume(_))))
        .count();
    // 起きたことは、出来事を取り出す次の回（本番では 250 ms ごと）に分かる。
    h.service.pump_runtime();
    let next = start(&h, &app, 13).await;
    assert_eq!(woken, 3);
    assert_eq!(
        next["status"], "waiting",
        "{woken} 件を起こした直後に、新しい作業が始まった"
    );
}

/// 停止中は、枠が空いても待っている作業を始めず、頼み直しても増やさない。再開したら、優先度の順に続ける。
#[tokio::test]
async fn waiting_work_stays_put_while_the_bot_is_paused_and_continues_in_order() {
    let (h, app) = one_slot(None).await;
    add_issue(&h, 3).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    for issue in [2, 3] {
        assert_eq!(start(&h, &app, issue).await["status"], "waiting");
        h.advance(1);
    }
    let mut urgent = card_of(&h.state().await, 3).track;
    urgent.priority = Some(Priority::P1);
    h.emit(vec![DeckEvent::TrackUpdated(urgent)]);
    crate::bot_control::pause(&h.service);
    put_state(&h, &first, SessionState::Idle);
    for _ in 0..3 {
        h.service.start_ready_tracks().unwrap();
        h.advance(60);
    }
    let again =
        serde_json::json!({ "track": track_id(&h, 2).await, "prompt": "#2 を直した指示で" });
    let (failed, text) = tool(&app, "project-p", "start_track_session", again).await;
    assert!(failed && text.contains("bot_pause_fenced"), "{text}");
    assert!(starts(&h, "#2 ").is_empty() && starts(&h, "#3 ").is_empty());
    assert!(badge(&h, 2).await.is_some() && badge(&h, 3).await.is_some());

    crate::bot_control::carry_on(&h.service);
    h.service.start_ready_tracks().unwrap();
    let launched: Vec<_> = starts(&h, "を実装する").split_off(1);
    let prompts: Vec<_> = launched.iter().filter_map(|s| s.prompt.clone()).collect();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[0].contains("#3 "), "優先度の高いほうから始める");
    assert!(prompts[1].contains("#2 を実装する"), "前の指示のまま");
    assert!(
        launched
            .iter()
            .all(|s| s.started_by == deck_agent::StartedBy::Bot)
    );
    assert!(badge(&h, 2).await.is_none() && badge(&h, 3).await.is_none());
}

/// 停止中に、作業の開始の頼みを利用者が承認しても、始めも並べもしない。判断待ちは開いたまま残り、再開した
/// あとに承認し直せる。
#[tokio::test]
async fn approving_a_start_while_the_bot_is_paused_does_not_queue_it() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
    let asked = start(&h, &app, 2).await;
    let ask = AttentionId(asked["attention"].as_str().expect("判断待ち").into());
    crate::bot_control::pause(&h.service);
    let refused = error(
        answer(&h, &ask, allow(), "a1").await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(refused.message.contains("bot_pause_fenced"), "{refused:?}");
    assert!(badge(&h, 2).await.is_none(), "停止中に並べた");
    crate::bot_control::carry_on(&h.service);
    let item: AttentionItem = read(answer(&h, &ask, allow(), "a2").await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    assert!(badge(&h, 2).await.is_some(), "枠が空くのを待つ");
}

/// 作業フォルダを用意するたびに、`hook` があれば1回だけ呼ぶ Mac。同時に動かす作業は1件まで。用意した回数も返す。
fn hooked_mac(hook: PrReadHook) -> (Devices, Arc<AtomicUsize>) {
    let made = Arc::new(AtomicUsize::new(0));
    let count = made.clone();
    let mac = DeviceSettings {
        id: HostId("macbook".into()),
        name: "MacBook".into(),
        kind: DeviceKind::Mac,
        remote: Some(RemoteDevice {
            ssh: "user@macbook".into(),
            keys: SshKeys::default(),
            program: "/Users/user/.local/bin/claude".into(),
            workspaces: Arc::new(move |_, _, _| {
                count.fetch_add(1, Ordering::SeqCst);
                let hook = hook.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
                Ok(PathBuf::from("/Users/user/wt"))
            }),
        }),
        mounts: Vec::new(),
    };
    let devices = Devices::in_memory(vec![mac])
        .serving(HostId("server".into()), Vec::new())
        .limiting([(HostId("macbook".into()), 1)].into());
    (devices, made)
}

/// #1 を Mac で終えて、#2・#3 が空きを待っている。
async fn two_waiting_for_the_mac(hook: &PrReadHook) -> (Harness, Router, Arc<AtomicUsize>) {
    let (devices, made) = hooked_mac(hook.clone());
    let (h, app) = open_queue(devices).await;
    choose_mac(&h).await;
    add_issue(&h, 3).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_on_mac(&h, &first, SessionState::Working);
    for issue in [2, 3] {
        assert_eq!(start(&h, &app, issue).await["status"], "waiting");
    }
    put_on_mac(&h, &first, SessionState::Idle);
    // 始めたばかりの作業の数（重さの決まり）で待たないようにする。
    h.advance(300);
    made.store(0, Ordering::SeqCst);
    let service = h.service.clone();
    *hook.lock().unwrap() = Some(Box::new(move || crate::bot_control::pause(&service)));
    (h, app, made)
}

/// 1件目の作業フォルダを用意している間に停止したら、その作業も残りも始めず、待ったまま残す。
#[tokio::test]
async fn a_pause_in_the_middle_of_a_round_keeps_everything_waiting() {
    let hook = PrReadHook::default();
    let (h, _app, made) = two_waiting_for_the_mac(&hook).await;
    h.service.start_ready_tracks().unwrap();
    assert_eq!(made.load(Ordering::SeqCst), 1, "2件目の用意は始めない");
    assert_eq!(starts(&h, "を実装する").len(), 1, "停止のあとに始めた");
    assert!(badge(&h, 2).await.is_some() && badge(&h, 3).await.is_some());
    crate::bot_control::carry_on(&h.service);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "を実装する").len(), 3, "再開した回に始める");
}

/// 待っている作業を dot が頼み直して、始めようとしている間に停止しても、前の待ちは消えない。
#[tokio::test]
async fn a_pause_while_asking_again_keeps_the_wait() {
    let hook = PrReadHook::default();
    let (h, app, made) = two_waiting_for_the_mac(&hook).await;
    let again =
        serde_json::json!({ "track": track_id(&h, 2).await, "prompt": "#2 を直した指示で" });
    let (failed, text) = tool(&app, "project-p", "start_track_session", again).await;
    assert!(failed && text.contains("bot_pause_fenced"), "{text}");
    assert_eq!(made.load(Ordering::SeqCst), 1);
    assert!(badge(&h, 2).await.is_some(), "前の待ちが消えた");
}

/// 前の Track を待つ自動の開始も、用意している間に停止したら、失敗と記録せずに待つ。
#[tokio::test]
async fn a_pause_in_the_middle_of_an_automatic_start_is_not_a_failure() {
    let hook = PrReadHook::default();
    let (h, _app) = open_queue(hooked_mac(hook.clone()).0).await;
    choose_mac(&h).await;
    let before = done_track(&h).await;
    for issue in [1, 2] {
        wait_after(&h, issue, &before).await;
    }
    let service = h.service.clone();
    *hook.lock().unwrap() = Some(Box::new(move || crate::bot_control::pause(&service)));
    h.service.start_ready_tracks().unwrap();
    assert!(hook.lock().unwrap().is_none(), "用意まで進んでいない");
    assert!(starts(&h, "続きの作業").is_empty(), "停止のあとに始めた");
    let state = h.state().await;
    for issue in [1, 2] {
        let auto = card_of(&state, issue).track.auto_start.unwrap();
        assert_eq!(auto.started, None, "#{issue}");
    }
    crate::bot_control::carry_on(&h.service);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "続きの作業").len(), 2, "再開した回に始める");
}

/// 採用した Todo の Track を1件足す。
async fn add_issue(h: &Harness, issue: u32) {
    {
        let mut works = h.works.lock().unwrap();
        let mut work = works.works[0].clone();
        work.work.issue = IssueNumber(issue);
        works.works.push(work);
    }
    h.advance(61);
    h.service.poll_works().unwrap();
    let id = track_id(h, issue).await;
    adopt(h, &id, &format!("adopt-{issue}")).await;
}

/// stdout に出す行を試験が送る、自分では終わらない偽の `claude`。
#[derive(Clone, Default)]
pub(crate) struct OpenCli {
    pub(crate) script: Arc<deck_agent::fake::FakeCliLauncher>,
    /// 起こした順の `claude`。
    pub(crate) opened: Arc<Mutex<Vec<Opened>>>,
}

/// 起こした `claude` 1つの、stdout の送り口。
pub(crate) struct Opened {
    sender: std::sync::mpsc::Sender<String>,
    sent: usize,
    /// 読む側が、行を読みに来た回数。`sent + 1` になれば、送った行はすべて読み終えている。
    asked: Arc<AtomicUsize>,
}

impl OpenCli {
    /// 最後に起こした `claude` の番号。
    pub(crate) fn last(&self) -> usize {
        self.opened.lock().unwrap().len() - 1
    }

    /// `index` の `claude` のターンを終える。読む側が行を受け取り終えるまで待つので、あとで時計を進めても
    /// 遅れて届く行はない。
    pub(crate) fn finish_turn(&self, index: usize) {
        self.tell(index, [
            serde_json::json!({ "type": "result", "subtype": "success", "is_error": false }),
            serde_json::json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }),
        ]);
    }

    /// `index` の `claude` が出力した行を、読む側が受け取り終えるまで待つ。
    pub(crate) fn tell<const N: usize>(&self, index: usize, lines: [serde_json::Value; N]) {
        let mut opened = self.opened.lock().unwrap();
        let cli = &mut opened[index];
        for line in lines {
            cli.sender.send(line.to_string()).unwrap();
            cli.sent += 1;
        }
        for _ in 0..1_000 {
            if cli.asked.load(Ordering::SeqCst) > cli.sent {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("行を読み終えない");
    }
}

pub(crate) struct OpenLines(std::sync::mpsc::Receiver<String>, Arc<AtomicUsize>);

impl deck_agent::CliReader for OpenLines {
    fn read_line(&mut self) -> Result<Option<String>, deck_agent::AgentError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(self.0.recv().ok())
    }
}

impl deck_agent::CliLauncher for OpenCli {
    type Writer = deck_agent::fake::FakeCliWriter;
    type Reader = OpenLines;

    fn executor(&self) -> &dyn deck_agent::Executor {
        &deck_agent::ClaudeCodeExecutor
    }

    fn launch(
        &self,
        spec: &LaunchSpec,
    ) -> Result<deck_agent::CliChild<Self::Writer, OpenLines>, deck_agent::AgentError> {
        self.script.scripts.lock().unwrap().push_back(Vec::new());
        let child = self.script.launch(spec)?;
        let (sender, receiver) = std::sync::mpsc::channel();
        let asked = Arc::new(AtomicUsize::new(0));
        self.opened.lock().unwrap().push(Opened {
            sender,
            sent: 0,
            asked: asked.clone(),
        });
        Ok(deck_agent::CliChild {
            pid: child.pid,
            stdin: child.stdin,
            stdout: OpenLines(receiver, asked),
        })
    }
}

/// 本番（`bin/deck-service.rs`）と同じつなぎ方：停止ポートを付けた `ClaudeRuntime` を `ProcessPool` で包み、
/// 同じポートを Service に渡す。無操作の上限は既定の15分。
fn wired() -> (Harness, OpenCli, Arc<std::sync::atomic::AtomicI64>) {
    let cli = OpenCli::default();
    let port = deck_agent::StopPort::new(0);
    let time = Arc::new(std::sync::atomic::AtomicI64::new(T0));
    let clock = time.clone();
    let runtime = deck_agent::ClaudeRuntime::new(cli.clone(), HostId("deck-server".into()))
        .with_stop_port(port.clone())
        .with_close_grace(std::time::Duration::from_millis(10));
    let limits = deck_agent::PoolLimits {
        max_live_processes: None,
        idle_stop_secs: Some(900),
    };
    let pool = deck_agent::ProcessPool::new(runtime, limits, HostId("deck-server".into()))
        .with_clock(move || at(clock.load(Ordering::SeqCst)));
    let h = harness_on(Box::new(pool));
    h.service.set_bot_stop_port(port);
    (h, cli, time)
}

/// 停止中は、画面の人と分からない要求では、新しいプロセスを1つも起こさない。再開すれば始まる。画面の人の要求は
/// `start_while_paused.rs` で見る。
#[tokio::test]
async fn nothing_new_starts_while_paused_without_a_person_at_the_screen() {
    let (h, _cli, _) = wired();
    crate::bot_control::pause(&h.service);
    let request = start_request(SessionRole::Work, "paused");
    let refused = error(
        h.post("/v2/sessions", &request).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(refused.message.contains("bot_pause_fenced"), "{refused:?}");
    crate::bot_control::carry_on(&h.service);
    let again = start_request(SessionRole::Work, "after");
    assert!(h.post("/v2/sessions", &again).await.status().is_success());
}

/// 利用者が始めた会話は、停止中は無操作でも止めないので、続きを送れる。
#[tokio::test]
async fn the_user_can_continue_an_idle_session_while_paused() {
    let (h, cli, time) = wired();
    let request = StartSessionRequest {
        prompt: Some("始める".into()),
        ..start_request(SessionRole::Work, "mine")
    };
    let mine: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let id = mine.session.id.0;
    crate::bot_control::pause(&h.service);
    cli.finish_turn(cli.last());
    h.service.pump_runtime();
    let detail = h.service.session(&SessionId(id.clone())).unwrap();
    assert_eq!(detail.session.state, SessionState::Idle);
    time.fetch_add(3_600, Ordering::SeqCst);
    h.service.pump_runtime();
    let send = SendRequest {
        text: "続き".into(),
        interrupt: false,
        idempotency_key: key("more"),
        attachments: Vec::new(),
    };
    let response = h.post(&format!("/v2/sessions/{id}/messages"), &send).await;
    let status = response.status();
    let body = String::from_utf8(bytes(response).await).unwrap();
    assert!(status.is_success(), "{status} {body}");
}

/// 停止の直前に利用者が画面から始めて、停止中に終えた作業を、再開したあとに bot がもう一度始めない。
#[tokio::test]
async fn work_the_user_finished_during_the_pause_is_not_started_again() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    put_state(&h, &first, SessionState::Idle);
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(2)),
        prompt: Some("利用者の指示".into()),
        ..start_request(SessionRole::Work, "by-user")
    };
    let mine: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let launched = starts(&h, "利用者の指示");
    assert_eq!(launched[0].started_by, deck_agent::StartedBy::Manual);
    crate::bot_control::pause(&h.service);
    put_state(&h, &mine.session.id.0, SessionState::Working);
    put_state(&h, &mine.session.id.0, SessionState::Done);
    h.advance(600);
    crate::bot_control::carry_on(&h.service);
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty(), "二重に始めた");
    assert!(badge(&h, 2).await.is_none(), "待ちが残っている");
}

/// 待っている作業の用意の途中で版の切り替えの準備（ドレイン）に入っても、待ちは残る。
#[tokio::test]
async fn a_drain_in_the_middle_of_a_round_keeps_everything_waiting() {
    let hook = PrReadHook::default();
    let (h, _app, made) = two_waiting_for_the_mac(&hook).await;
    let service = h.service.clone();
    *hook.lock().unwrap() = Some(Box::new(move || {
        service.start_drain(600, false).unwrap();
    }));
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "を実装する").len(), 1, "ドレインのあとに始めた");
    assert_eq!(made.load(Ordering::SeqCst), 1, "2件目の用意は始めない");
    let left = [badge(&h, 2).await.is_some(), badge(&h, 3).await.is_some()];
    assert_eq!(left, [true, true], "待ちが消えた");
}

/// ドレインの間に dot が頼み直しても、前の待ちは残る。
#[tokio::test]
async fn asking_again_while_draining_keeps_the_wait() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    put_state(&h, &first, SessionState::Idle);
    h.service.start_drain(600, false).unwrap();
    let again = serde_json::json!({ "track": track_id(&h, 2).await, "prompt": "もう一度" });
    let (failed, text) = tool(&app, "project-p", "start_track_session", again).await;
    assert!(failed, "{text}");
    assert!(badge(&h, 2).await.is_some(), "待ちが消えた: {text}");
}

/// 自動の開始の用意の途中でドレインに入っても、失敗と記録しない。
#[tokio::test]
async fn a_drain_in_the_middle_of_an_automatic_start_is_not_a_failure() {
    let hook = PrReadHook::default();
    let (devices, made) = hooked_mac(hook.clone());
    let (h, _app) = open_queue(devices).await;
    choose_mac(&h).await;
    let before = done_track(&h).await;
    for issue in [1, 2] {
        wait_after(&h, issue, &before).await;
    }
    let service = h.service.clone();
    *hook.lock().unwrap() = Some(Box::new(move || {
        service.start_drain(600, false).unwrap();
    }));
    h.service.start_ready_tracks().unwrap();
    assert_eq!(made.load(Ordering::SeqCst), 1, "2件目の用意は始めない");
    let state = h.state().await;
    for issue in [1, 2] {
        let auto = card_of(&state, issue).track.auto_start.unwrap();
        assert_eq!(auto.started, None, "#{issue}");
    }
}

/// 前の Codex が作業フォルダに残っているかもしれない間も、失敗と記録せずに待ち、解けたら始める。その Codex がこの作業の
/// ものなら、札にわけを出す（#90）。
#[tokio::test]
async fn an_automatic_start_waits_for_a_guarded_folder() {
    let (guard, h) = crate::executor_guards::Guarded::on("/tmp/ws-work");
    h.service.poll_works().unwrap();
    adopt(&h, &track_id(&h, 1).await, "adopt-1").await;
    wait_after_done(&h, 1).await;
    for _ in 0..8 {
        h.advance(60);
        h.service.start_ready_tracks().unwrap();
    }
    assert!(starts(&h, "続きの作業").is_empty());
    let auto = card_of(&h.state().await, 1).track.auto_start.unwrap();
    assert_eq!(auto.started, None, "失敗と記録した");
    let label = badge(&h, 1).await.unwrap();
    assert!(label.contains("まだ作業フォルダを用意できない"), "{label}");
    h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
        target: BindingTarget::Work(work_ref(1)),
        session: SessionId("c".into()),
    })]);
    let label = badge(&h, 1).await.unwrap();
    assert!(label.contains("前の Codex が残っていないと"), "{label}");
    guard.lift(&h);
    h.advance(60);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "続きの作業").len(), 1);
}

/// 利用者が Codex で作業している Issue は、すぐ渡せるまで、送りもせず、2つ目も始めずに待ち、終わったら始める。先に始めた
/// Claude の会話が残っていても送らない。Codex がもう終わるところなら、Claude に送る（#90）。
#[tokio::test]
async fn an_automatic_start_waits_for_work_on_codex() {
    use crate::{codex_messages::as_codex, limit_move::in_state};
    use SessionState::{Idle, Interrupted, WaitingPermission, Working};
    // Claude の会話（なければ `None`）と、それより新しい Codex の会話。偽の Codex は、準備ができたと言わない。
    let cases = [
        (None, Working),
        (None, Idle),
        (Some(Idle), Working),
        (Some(Idle), WaitingPermission),
        (Some(Idle), Idle),
        (Some(Working), Working),
        (Some(Idle), Interrupted),
    ];
    for (claude, codex) in cases {
        let case = format!("{claude:?} {codex:?}");
        let with_claude = codex == Interrupted;
        let h = harness_built(MemoryStore::default(), None, true, None);
        h.service.poll_works().unwrap();
        adopt(&h, &track_id(&h, 1).await, "adopt-1").await;
        let track = card_of(&h.state().await, 1).track.id;
        let mut open = Vec::new();
        for k in ["claude", "codex"] {
            h.advance(1);
            let id = h.start(SessionRole::Work, k).await.session.id;
            h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Track(track.clone()),
                session: id.clone(),
            })]);
            open.push(id);
        }
        h.emit(vec![as_codex(&open[1], codex)]);
        match claude {
            Some(state) => h.emit(vec![in_state(&open[0], state)]),
            None => h.service.close_session(&open[0]).map(drop).unwrap(),
        }
        wait_after_done(&h, 1).await;
        for _ in 0..3 {
            h.advance(60);
            h.service.start_ready_tracks().unwrap();
        }
        let of = |id: &SessionId| h.sent_to(id).join("\n").matches("続きの作業").count();
        assert_eq!(of(&open[1]), 0);
        assert!(starts(&h, "続きの作業").is_empty());
        let auto = card_of(&h.state().await, 1).track.auto_start.unwrap();
        assert_eq!(
            (of(&open[0]) == 1, auto.started.is_some()),
            (with_claude, with_claude),
            "{case}"
        );
        if with_claude {
            continue;
        }
        h.emit(vec![as_codex(&open[1], SessionState::Done)]);
        h.advance(60);
        h.service.start_ready_tracks().unwrap();
        // Claude が残っていれば、続きはそこへ送る。作業中なら、手が空くまで並んで待つ。
        let resumed = usize::from(claude.is_some());
        let waiting = h.session_queue(&open[0]).await.join("\n");
        let told = of(&open[0]) + waiting.matches("続きの作業").count();
        assert_eq!(told, resumed, "{case}");
        assert_eq!(starts(&h, "続きの作業").len(), 1 - resumed, "{case}");
    }
}

/// Issue の Track を、待つ順の先頭にする。
async fn put_first(h: &Harness, issue: u32) {
    let first = UpdateTrackRequest {
        priority: Some(Priority::P1),
        ..track_change("first")
    };
    let path = format!("/v2/tracks/{}", track_id(h, issue).await);
    let _: Track = read(h.post(&path, &first).await).await;
}

/// 守っている作業フォルダの作業が先に並んでいても、別のフォルダの作業は待たせずに始める（#90）。
#[tokio::test]
async fn a_guarded_folder_holds_only_its_own_work() {
    let (_guard, h) = crate::executor_guards::Guarded::on("/tmp/ws-work");
    let before = done_track(&h).await;
    for issue in [1, 2] {
        let id = track_id(&h, issue).await;
        adopt(&h, &id, &format!("adopt-{issue}")).await;
        wait_after(&h, issue, &before).await;
    }
    put_first(&h, 1).await;
    h.service.start_ready_tracks().unwrap();
    let state = h.state().await;
    let started = [1, 2].map(|issue| card_of(&state, issue).track.auto_start.unwrap().started);
    assert_eq!(started[0], None);
    assert!(started[1].is_some());
    assert_eq!(starts(&h, "続きの作業").len(), 1);
}

/// bot が頼んで待っている作業も、守りの間は、何回断られても待ちをやめない。別のフォルダの作業は始まる（#90）。
#[tokio::test]
async fn waiting_work_outlasts_a_guarded_folder() {
    let mut store = MemoryStore::default();
    crate::executor_guards::leave_codex_in(&mut store, "/tmp/ws-work");
    let devices = Devices::in_memory(Vec::new())
        .serving(HostId("server".into()), Vec::new())
        .limiting([(HostId("server".into()), 1)].into());
    let h = harness_full(store, None, true, None, devices);
    let app = crate::dot::set_up_dot(&h, "1").await;
    monitor(&h, ROOMY);
    put_first(&h, 1).await;
    h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
        target: BindingTarget::Work(work_ref(1)),
        session: SessionId("c".into()),
    })]);
    put_state(&h, "busy", SessionState::Working);
    for issue in [1, 2] {
        assert_eq!(start(&h, &app, issue).await["status"], "waiting");
    }
    // フォルダのほかのわけで待っている間は、そのわけのまま。
    let host = badge(&h, 1).await.unwrap();
    assert!(host.contains("ホストの空き待ち"), "{host}");
    put_state(&h, "busy", SessionState::Idle);
    for _ in 0..8 {
        h.advance(130);
        h.service.start_ready_tracks().unwrap();
    }
    assert!(starts(&h, "#1 を実装する").is_empty());
    let left = badge(&h, 1).await.expect("待ちをやめた");
    assert!(left.contains("前の Codex が残っていないと"), "{left}");
    assert_eq!(starts(&h, "#2 を実装する").len(), 1);
}

/// 版の切り替えで止めた作業のうち、守っているフォルダのものが何件あっても、ほかの作業の続きと、新しい作業の開始は
/// 進む（#90）。
#[tokio::test]
async fn paused_work_in_a_guarded_folder_does_not_hold_the_rest() {
    use crate::bot_boots::host;
    use crate::executor_guards::{Place, seeing};
    use deck_agent::{ExecMode, ProcessState, TreeState};
    let (guarded, free) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let folder = |dir: &tempfile::TempDir| dir.path().to_string_lossy().into_owned();
    let place = Place::new();
    place.crash_with("c", &folder(&guarded));
    let mut stopped = Vec::new();
    {
        let (h, _port) = place.start(&host("b1", ExecMode::Ready, "/b.service", 20));
        h.service.poll_works().unwrap();
        for (k, dir) in [("a", &guarded), ("b", &guarded), ("c", &free)] {
            let id = h.start(SessionRole::Work, k).await.session.id;
            let mut busy = session(&id.0, SessionState::Working);
            busy.role = Some(SessionRole::Work);
            busy.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
            busy.cwd = Some(folder(dir));
            h.emit(vec![DeckEvent::SessionUpdated(busy)]);
            stopped.push(id);
        }
        h.runtime.0.lock().unwrap().silent_start = true;
        h.service.shutdown();
    }
    let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Populated));
    h.service.poll_works().unwrap();
    adopt(&h, &track_id(&h, 1).await, "adopt-1").await;
    wait_after_done(&h, 1).await;
    for _ in 0..10 {
        h.advance(60);
        h.service.tick_coordinators();
        h.service.start_ready_tracks().unwrap();
    }
    let asked = stopped.iter().map(|id| h.sent_to(id).len());
    assert_eq!(asked.collect::<Vec<_>>(), [0, 0, 1], "{:?}", h.sent());
    assert_eq!(starts(&h, "続きの作業").len(), 1);
}

/// 待っている Track に、前に作業を終えた Issue をつないでも（2つの Track をまとめるなど）、待ちは残る。
#[tokio::test]
async fn linking_an_issue_with_finished_work_keeps_the_wait() {
    let (h, app) = one_slot(None).await;
    add_issue(&h, 3).await;
    // #3 の作業は、#2 を頼む前に終わっている。
    let old = started_session(&start(&h, &app, 3).await);
    put_state(&h, &old, SessionState::Working);
    put_state(&h, &old, SessionState::Done);
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    h.advance(600);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    let item3 = TrackItem::Issue(item(3));
    let from = track_id(&h, 3).await;
    let to = track_id(&h, 2).await;
    let remove = TrackLinkRequest {
        item: item3.clone(),
        idempotency_key: key("rm3"),
    };
    let _: Track = read(
        h.post(&format!("/v2/tracks/{from}/links/remove"), &remove)
            .await,
    )
    .await;
    let add = TrackLinkRequest {
        item: item3,
        idempotency_key: key("add3"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{to}/links"), &add).await).await;
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 2).await.is_some(), "待ちが消えた");
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#2 を実装する").len(), 1, "始まらない");
}

/// 待つ間に利用者が画面から始めて、すぐ失敗した（claude が起きなかった）ら、待ちは残って、あとで始まる。
#[tokio::test]
async fn a_manual_start_that_failed_at_once_keeps_the_wait() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    put_state(&h, &first, SessionState::Idle);
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(2)),
        prompt: Some("利用者の指示".into()),
        ..start_request(SessionRole::Work, "by-user")
    };
    let mine: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    put_state(&h, &mine.session.id.0, SessionState::Failed);
    h.advance(300);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#2 を実装する").len(), 1, "待ちが消えた");
}

/// ドレインを取り消したら、待っている作業が同じ順で続く。
#[tokio::test]
async fn a_cancelled_drain_continues_the_round() {
    let hook = PrReadHook::default();
    let (h, _app, made) = two_waiting_for_the_mac(&hook).await;
    let service = h.service.clone();
    *hook.lock().unwrap() = Some(Box::new(move || {
        service.start_drain(600, false).unwrap();
    }));
    h.service.start_ready_tracks().unwrap();
    assert_eq!(made.load(Ordering::SeqCst), 1);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(made.load(Ordering::SeqCst), 1, "ドレインの間は用意しない");
    h.service.stop_drain().unwrap();
    h.service.start_ready_tracks().unwrap();
    let all = starts(&h, "を実装する");
    assert_eq!(all.len(), 3);
    assert!(all[1].prompt.as_ref().unwrap().contains("#2 を実装する"));
}

/// ドレインが期限で解けたあと、自動の開始が続く。
#[tokio::test]
async fn an_expired_drain_continues_the_automatic_start() {
    let hook = PrReadHook::default();
    let (devices, _made) = hooked_mac(hook.clone());
    let (h, _app) = open_queue(devices).await;
    choose_mac(&h).await;
    let before = done_track(&h).await;
    for issue in [1, 2] {
        wait_after(&h, issue, &before).await;
    }
    let service = h.service.clone();
    *hook.lock().unwrap() = Some(Box::new(move || {
        service.start_drain(600, false).unwrap();
    }));
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "続きの作業").is_empty());
    h.advance(601);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "続きの作業").len(), 2);
}

/// ドレインの間に頼み直して断られたあと、再起動した版が前の頼みを始める。
#[tokio::test]
async fn the_wait_survives_a_drain_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("dots");
    let slot = || {
        Devices::in_memory(Vec::new())
            .serving(HostId("server".into()), Vec::new())
            .limiting([(HostId("server".into()), 1)].into())
    };
    let h = harness_full(
        SqliteStore::open(store.clone()).unwrap(),
        Some(dots.clone()),
        true,
        None,
        slot(),
    );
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
    // #2 には前に終えた作業がある。
    let old = started_session(&start(&h, &app, 2).await);
    put_state(&h, &old, SessionState::Working);
    put_state(&h, &old, SessionState::Done);
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    put_state(&h, &first, SessionState::Idle);
    h.advance(300);
    h.service.start_drain(600, false).unwrap();
    let again = serde_json::json!({ "track": track_id(&h, 2).await, "prompt": "もう一度" });
    let (failed, text) = tool(&app, "project-p", "start_track_session", again).await;
    assert!(failed, "{text}");
    drop(app);
    drop(h);
    let h = harness_full(
        SqliteStore::open(store).unwrap(),
        Some(dots),
        true,
        None,
        slot(),
    );
    h.service.poll_works().unwrap();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#2 を実装する").len(), 1);
}

/// 利用者が始めて、dot が仕事を頼んだ会話は、停止を始めて60秒で終える。利用者だけの会話は残る。再開した
/// あとは、いつもどおり無操作で止める。
#[tokio::test]
async fn a_manual_session_with_bot_work_is_still_ended_by_the_pause() {
    let (h, cli, time) = wired();
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "auto").await;
    let app = mcp_router(h.service.clone());
    let (mut ids, mut opened) = (Vec::new(), Vec::new());
    for issue in [1, 2] {
        let request = StartSessionRequest {
            prompt: Some("始める".into()),
            ..start_request(SessionRole::Work, &format!("mine-{issue}"))
        };
        let mine: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
        ids.push(mine.session.id.0);
        opened.push(cli.last());
    }
    let settle = |h: &Harness, i: usize| {
        cli.finish_turn(opened[i]);
        h.service.pump_runtime();
        let detail = h.service.session(&SessionId(ids[i].clone())).unwrap();
        assert_eq!(detail.session.state, SessionState::Idle);
    };
    settle(&h, 0);
    settle(&h, 1);
    let send = serde_json::json!({ "session": ids[0], "text": "bot の頼み" });
    let (failed, text) = tool(&app, "project-p", "send_to_session", send).await;
    assert!(!failed, "{text}");
    h.service.pump_runtime();
    settle(&h, 0);
    crate::bot_control::pause(&h.service);
    time.fetch_add(61, Ordering::SeqCst);
    h.advance(61);
    h.service.pump_runtime();
    let more = |id: &str, k: &str| {
        (
            format!("/v2/sessions/{id}/messages"),
            SendRequest {
                text: "続き".into(),
                interrupt: false,
                idempotency_key: key(k),
                attachments: Vec::new(),
            },
        )
    };
    let (path, body) = more(&ids[0], "m0");
    let refused = h.post(&path, &body).await;
    assert_eq!(refused.status(), 409, "停止で終えていない");
    time.fetch_add(3_600, Ordering::SeqCst);
    h.service.pump_runtime();
    let (path, body) = more(&ids[1], "m1");
    assert!(h.post(&path, &body).await.status().is_success());
    // 再開したら、いつもどおり止める。
    h.service.pump_runtime();
    settle(&h, 1);
    crate::bot_control::carry_on(&h.service);
    let closed = || cli.script.written.lock().unwrap().len();
    let before = closed();
    time.fetch_add(901, Ordering::SeqCst);
    h.service.pump_runtime();
    let (path, body) = more(&ids[1], "m2");
    assert!(h.post(&path, &body).await.status().is_success());
    assert_eq!(closed(), before + 1, "無操作で止まり、起こし直していない");
}

/// 全体の流れに出た、順番待ちをやめた行。
pub(crate) async fn dropped_lines(h: &Harness) -> Vec<TimelineEntry> {
    let page: TimelinePage = read(h.get("/v2/timeline?limit=100").await).await;
    let mut lines = page.entries;
    lines.retain(|e| e.summary.contains("順番待ちをやめた"));
    lines
}

/// 待ちが消えたら、わけを企画の動きに1行だけ出す。始まったときは出さない。
#[tokio::test]
async fn a_dropped_wait_is_told_once_in_the_project_activity() {
    let (h, app) = one_slot(None).await;
    add_issue(&h, 3).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    for issue in [2, 3] {
        assert_eq!(start(&h, &app, issue).await["status"], "waiting");
    }
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(2)),
        ..start_request(SessionRole::Work, "by-user")
    };
    h.advance(1);
    put_state(&h, &first, SessionState::Idle);
    let mine: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    put_state(&h, &mine.session.id.0, SessionState::Working);
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 2).await.is_none());
    let lines = dropped_lines(&h).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].work, Some(work_ref(2)));
    assert!(lines[0].summary.contains("もう始まっている"), "{lines:?}");

    put_state(&h, &mine.session.id.0, SessionState::Idle);
    // 始めたばかりの作業の数（重さの決まり）で待たないようにする。
    h.advance(300);
    h.service.start_ready_tracks().unwrap();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#3 を実装する").len(), 1);
    assert_eq!(dropped_lines(&h).await.len(), 1, "始まったものは出さない");
}

/// 始められないわけで待ちをやめたときも、企画の動きに出す。
#[tokio::test]
async fn a_wait_that_cannot_start_is_told_in_the_project_activity() {
    let away = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (h, app) = open_queue(failing_mac(away.clone(), Some(1))).await;
    choose_mac(&h).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_on_mac(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    away.store(true, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert!(dropped_lines(&h).await.is_empty(), "1回目はやり直す");
    h.advance(120);
    h.service.start_ready_tracks().unwrap();
    let lines = dropped_lines(&h).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].summary.contains("端末に作業フォルダ"), "{lines:?}");
}

/// 待っている作業を dot が頼み直して、待っても解けないわけで断られたときも、待ちをやめたことを出す。
/// 待っていなかった頼みの失敗では出さない。
#[tokio::test]
async fn a_wait_dropped_by_asking_again_is_told() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    put_state(&h, &first, SessionState::Idle);
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let again = async || {
        let track = track_id(&h, 2).await;
        let args = serde_json::json!({ "track": track, "prompt": "もう一度" });
        tool(&app, "project-p", "start_track_session", args).await
    };
    let (failed, text) = again().await;
    assert!(failed, "{text}");
    assert!(badge(&h, 2).await.is_none());
    assert_eq!(dropped_lines(&h).await.len(), 1);
    let (failed, _) = again().await;
    assert!(failed);
    assert_eq!(dropped_lines(&h).await.len(), 1, "待っていなかった");
}

/// 作業中の Track の続きが順番待ちにあれば、カードは「セッションがない」と赤くしない。待つのをやめたら、また出す
/// （#1594）。
#[tokio::test]
async fn a_queued_track_in_progress_is_not_shown_as_left() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    let path = format!("/v2/tracks/{}", track_id(&h, 2).await);
    let put = async |column, key: &str| {
        let change = UpdateTrackRequest {
            column: Some(column),
            ..track_change(key)
        };
        read::<Track>(h.post(&path, &change).await).await;
    };
    let agent = async || card_of(&h.state().await, 2).display.agent.label;
    put(Column::InProgress, "wip").await;
    assert_eq!(agent().await, "Agent 未着手");
    assert!(badge(&h, 2).await.unwrap().contains("待ち"));

    put(Column::Idea, "back").await;
    h.service.start_ready_tracks().unwrap();
    put(Column::InProgress, "again").await;
    let left = "作業中だが、この作業に紐づいたセッションがない";
    assert_eq!(agent().await, left);
}

/// 見張りが取り残しと見たあとで順番待ちに入れば、次の見張りを待たずに、カードの赤い札を消す（#1594）。
#[tokio::test]
async fn a_left_track_that_is_queued_loses_its_red_badge_at_once() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    let change = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("wip")
    };
    let path = format!("/v2/tracks/{}", track_id(&h, 2).await);
    read::<Track>(h.post(&path, &change).await).await;
    h.service.watch_stalls().unwrap();
    h.advance(1800);
    h.service.watch_stalls().unwrap();
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    let agent = card_of(&h.state().await, 2).display.agent;
    assert_eq!(agent.label, "Agent 未着手");
}
