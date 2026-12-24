//! 作業は終わったのに Done に入らない Track と、後ろで待つ作業（#808）。

use deck_store::{BotMessageState, BotOutboxStore, QueueTarget};

use crate::common::*;

/// 残った Track の知らせの、頭に続く文。
const HEAD: &str = "PR が merge されたまま残っている Track";

fn served(store: impl DeckStore + 'static, dots: Option<PathBuf>) -> Harness {
    harness_full(store, dots, true, None, Devices::none())
}

async fn add_dot(h: &Harness) {
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
}

async fn track_id(h: &Harness, issue: u32) -> TrackId {
    card_of(&h.state().await, issue).track.id
}

async fn move_to(h: &Harness, issue: u32, column: Column, k: &str) {
    let change = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let path = format!("/v2/tracks/{}", track_id(h, issue).await);
    let _: Track = read(h.post(&path, &change).await).await;
}

/// #2 の Track を #1 の Track の後ろに置き、自動で始める。
async fn second_after_first(h: &Harness) {
    let after = SetTrackAfterRequest {
        after: vec![track_id(h, 1).await],
        auto_start: true,
        prompt: Some("2段目の作業".into()),
        idempotency_key: key("after"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(h, 2).await);
    let _: Track = read(h.post(&path, &after).await).await;
}

/// 作業 #1 の PR を `state` にして、取得する。Issue は開いたまま。
fn fetch_pr(h: &Harness, number: u32, state: PrState) {
    let mut found = pr(state);
    found.number = number;
    h.works.lock().unwrap().works[0].pr = Some(found);
    h.service.poll_works().unwrap();
}

/// 作業のセッションの状態を変える（本物の CLI の出来事の代わり）。
fn put_state(h: &Harness, id: &str, state: SessionState) {
    let mut moved = session(id, state);
    moved.role = Some(SessionRole::Work);
    moved.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    h.emit(vec![DeckEvent::SessionUpdated(moved)]);
}

fn sent(h: &Harness, part: &str) -> Vec<String> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            RuntimeCall::Send { text, .. } => Some(text),
            RuntimeCall::Start(spec) => spec.prompt,
            _ => None,
        })
        .filter(|text| text.contains(part))
        .collect()
}

/// 定期の処理の1回。
fn round(h: &Harness) {
    h.service.start_ready_tracks().unwrap();
    h.service.watch_leftover_tracks().unwrap();
    h.service.watch_stalls().unwrap();
    h.service.tick_coordinators();
}

/// #1 の作業を区画 `tracks` で始め、PR #7 を `Refs` のまま merge した Harness。Track は Preview に残る。
async fn merged_by_refs(h: &Harness, app: &Router) -> String {
    set_mode(h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    for issue in [1, 2] {
        move_to(h, issue, Column::Todo, &format!("adopt{issue}")).await;
    }
    let started = begin(h, app, 1).await;
    assert_eq!(started["status"], "done", "{started}");
    let session = started["session"].as_str().unwrap().to_owned();
    h.service.advance_track_progress().unwrap();
    put_state(h, &session, SessionState::Working);
    fetch_pr(h, 7, PrState::Open);
    h.service.advance_track_progress().unwrap();
    assert_eq!(
        card_of(&h.state().await, 1).track.column,
        Column::Preview,
        "Ready の PR で Preview に進む"
    );
    fetch_pr(h, 7, PrState::Merged);
    session
}

/// dot が Issue の作業を、区画 `tracks` で始める。
async fn begin(h: &Harness, app: &Router, issue: u32) -> serde_json::Value {
    let arguments = serde_json::json!({
        "track": track_id(h, issue).await.0,
        "prompt": format!("{issue}段目の作業"),
        "lanes": ["tracks"],
    });
    let (is_error, text) = tool(app, "project-p", "start_track_session", arguments).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// 再現1：PR の開いた前の Track を Done に動かすと、次の定期の処理で後ろの作業が始まる。
#[tokio::test]
async fn a_track_moved_to_done_starts_the_next_one_even_with_an_open_pr() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    for issue in [1, 2] {
        move_to(&h, issue, Column::Todo, &format!("adopt{issue}")).await;
    }
    second_after_first(&h).await;
    fetch_pr(&h, 7, PrState::Open);
    h.service.start_ready_tracks().unwrap();
    assert!(sent(&h, "2段目の作業").is_empty(), "前の Track を待つ");

    move_to(&h, 1, Column::Done, "done").await;
    h.service.start_ready_tracks().unwrap();
    assert_eq!(sent(&h, "2段目の作業").len(), 1);

    // 前の Track を戻しても、もう始まった作業は止めず、もう一度始めもしない。
    move_to(&h, 1, Column::Todo, "back").await;
    let closed = |c: &RuntimeCall| matches!(c, RuntimeCall::Close(_));
    h.service.start_ready_tracks().unwrap();
    assert_eq!(sent(&h, "2段目の作業").len(), 1);
    assert!(!h.runtime.calls().iter().any(closed));
}

/// 再現2：`Refs` の PR だけを merge した Track は残り、止まって30分たったら bot に1回だけ知らせる。bot が
/// Done にすると、同じ区画の次の作業が始まる。
#[tokio::test]
async fn a_track_left_by_a_refs_pr_is_told_once_and_frees_its_lane_when_done() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    let app = mcp_router(h.service.clone());
    let session = merged_by_refs(&h, &app).await;
    let waiting = begin(&h, &app, 2).await;
    assert_eq!(waiting["status"], "waiting", "{waiting}");

    // 作業の会話が動いているあいだは、続きの段かもしれないので数えない。
    round(&h);
    h.advance(60 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty());

    put_state(&h, &session, SessionState::Idle);
    round(&h);
    h.advance(29 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty(), "30分たつまで待つ");
    h.advance(60);
    round(&h);
    let told = sent(&h, HEAD);
    assert_eq!(told.len(), 1, "{told:?}");
    let track = track_id(&h, 1).await;
    for part in [track.0.as_str(), "#7", "#1", "move_track"] {
        assert!(told[0].contains(part), "{part}: {}", told[0]);
    }

    // 途中の段の merge では、Track も区画もそのまま。
    let card = card_of(&h.state().await, 1);
    assert_eq!(card.track.column, Column::Preview);
    assert!(sent(&h, "2段目の作業").is_empty());

    // bot が作業の会話に聞いて、同じ会話が動いて止まっても、繰り返さない。
    put_state(&h, &session, SessionState::Working);
    round(&h);
    put_state(&h, &session, SessionState::Idle);
    for _ in 0..3 {
        h.advance(60 * 60);
        round(&h);
    }
    assert_eq!(sent(&h, HEAD).len(), 1);

    set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Auto, "move").await;
    let done = serde_json::json!({ "track": track.0, "column": "done" });
    let (is_error, text) = tool(&app, "project-p", "move_track", done).await;
    assert!(!is_error, "{text}");
    round(&h);
    assert_eq!(sent(&h, "2段目の作業").len(), 1);
}

/// 新しい PR が出たら、次の段として数え直す。
#[tokio::test]
async fn a_new_pr_makes_the_track_told_again() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    let app = mcp_router(h.service.clone());
    let session = merged_by_refs(&h, &app).await;
    put_state(&h, &session, SessionState::Idle);
    round(&h);
    h.advance(30 * 60);
    round(&h);
    assert_eq!(sent(&h, HEAD).len(), 1);

    fetch_pr(&h, 8, PrState::Open);
    round(&h);
    h.advance(60 * 60);
    round(&h);
    assert_eq!(sent(&h, HEAD).len(), 1, "開いた PR がある");

    fetch_pr(&h, 8, PrState::Merged);
    round(&h);
    assert_eq!(sent(&h, HEAD).len(), 1, "merge から30分待つ");
    h.advance(30 * 60);
    round(&h);
    let told = sent(&h, HEAD);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("#8"), "{}", told[1]);
}

/// 作業中の列の Track は、取り残しの見張り（#49）が同じことを頼むので、重ねて知らせない。
#[tokio::test]
async fn a_wip_track_is_told_by_the_stall_watch_alone() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    let app = mcp_router(h.service.clone());
    let session = merged_by_refs(&h, &app).await;
    move_to(&h, 1, Column::InProgress, "wip").await;
    put_state(&h, &session, SessionState::Idle);
    round(&h);
    h.advance(30 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty());
    assert_eq!(sent(&h, "作業中の列にありますが").len(), 1);
}

/// 2段目の PR まで merge した作業中の Track は、前の段の PR の状態が取れず、止まりの見張りが見ないので、
/// ここで知らせる。
#[tokio::test]
async fn a_wip_track_after_its_second_pr_is_told_once() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    let app = mcp_router(h.service.clone());
    let session = merged_by_refs(&h, &app).await;
    fetch_pr(&h, 8, PrState::Merged);
    move_to(&h, 1, Column::InProgress, "wip").await;
    put_state(&h, &session, SessionState::Idle);
    round(&h);
    for _ in 0..4 {
        h.advance(30 * 60);
        round(&h);
    }
    let told = sent(&h, HEAD).len() + sent(&h, "作業中の列にありますが").len();
    assert_eq!(told, 1);
}

/// `n` 件の Track を、PR が merge されたまま残す。
async fn leave_many(h: &Harness, n: u32) {
    h.works.lock().unwrap().works = (1..=n)
        .map(|issue| {
            let mut work = work_summary(issue, Column::Todo);
            let mut merged = pr(PrState::Merged);
            merged.number = 100 + issue;
            work.pr = Some(merged);
            work
        })
        .collect();
    h.service.poll_works().unwrap();
    for issue in 1..=n {
        move_to(h, issue, Column::Preview, &format!("adopt{issue}")).await;
    }
}

/// bot がまだ受け取っていない知らせの文。
fn queued(store: &SqliteStore) -> Vec<String> {
    let dot = QueueTarget::Coordinator(CoordinatorId("project-p".into()));
    let rows = store.bot_messages_for(&dot).unwrap();
    rows.into_iter()
        .filter(|row| row.state == BotMessageState::Waiting)
        .map(|row| row.message.text)
        .collect()
}

/// 残った Track が多いときは5件ずつ送り、前の分を bot が受け取るまで次を入れない。
#[tokio::test]
async fn many_left_tracks_are_told_five_at_a_time() {
    let (_dir, h, store) = on_disk();
    add_dot(&h).await;
    leave_many(&h, 7).await;
    // bot をターンの途中にして、知らせを受け取れなくする。
    let turn = h
        .say("/v2/coordinators/project-p/messages", "調べて", "say")
        .await;
    h.owned_state(
        &turn.session,
        SessionState::Working,
        SessionRole::Coordinator,
    );
    h.service.watch_leftover_tracks().unwrap();
    h.advance(30 * 60);
    for _ in 0..3 {
        h.service.watch_leftover_tracks().unwrap();
    }
    assert_eq!(queued(&store).len(), 5);
    assert!(sent(&h, HEAD).is_empty());

    // bot が前の5件を受け取ったあとに、残りの2件を入れる。
    h.owned_state(&turn.session, SessionState::Idle, SessionRole::Coordinator);
    h.service.tick_coordinators();
    let bundled = sent(&h, HEAD);
    assert_eq!(bundled.len(), 1);
    assert_eq!(bundled[0].matches(HEAD).count(), 5);
    h.owned_state(
        &turn.session,
        SessionState::Working,
        SessionRole::Coordinator,
    );
    h.service.watch_leftover_tracks().unwrap();
    assert_eq!(queued(&store).len(), 2);
}

/// ファイルのデータベースの Harness と、同じデータベースを読む口。
fn on_disk() -> (tempfile::TempDir, Harness, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let h = served(SqliteStore::open(location.clone()).unwrap(), None);
    h.service.poll_works().unwrap();
    let store = SqliteStore::open(location).unwrap();
    (dir, h, store)
}

/// 止めているあいだは、順番待ちにも入れない（再開したときに古い知らせが届かないように）。
#[tokio::test]
async fn nothing_is_queued_while_the_bot_is_paused() {
    let (_dir, h, store) = on_disk();
    add_dot(&h).await;
    leave_many(&h, 1).await;
    pause(&h);
    h.service.watch_leftover_tracks().unwrap();
    h.advance(40 * 60);
    h.service.watch_leftover_tracks().unwrap();
    assert!(queued(&store).is_empty());
}

/// bot がいないあいだと、止めているあいだは送らずに待つ。
#[tokio::test]
async fn the_notice_waits_for_a_bot_and_for_a_paused_bot() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    move_to(&h, 1, Column::Preview, "adopt").await;
    fetch_pr(&h, 7, PrState::Merged);
    round(&h);
    h.advance(40 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty(), "bot がいない");

    add_dot(&h).await;
    pause(&h);
    round(&h);
    h.advance(40 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty(), "bot を止めている");

    resume(&h);
    round(&h);
    round(&h);
    assert_eq!(sent(&h, HEAD).len(), 1);
}

/// 所有者として、bot の停止か再開を頼む。
fn command(h: &Harness, op: BotOperation, handoff_mode: Option<BotHandoffMode>, k: &str) {
    let command = BotControlCommand {
        op,
        request_id: k.into(),
        expected_revision: h.service.bot_status().unwrap().revision,
        stop_generation: None,
        reason: None,
        note: None,
        handoff_mode,
        scopes: Vec::new(),
        handoff_id: None,
        operation_id: None,
        hold_id: None,
        execution_id: None,
        execution_generation: None,
        run_id: None,
        run_attempt: None,
        approval_id: None,
        approval_kind: None,
        evidence_ref: None,
        link: None,
        confirm: true,
        grant_operation: None,
        subject: None,
    };
    let owner = deck_service::BotActor::Owner("deck".into());
    h.service.bot_command(&owner, "web", command).unwrap();
}

fn pause(h: &Harness) {
    let without = Some(BotHandoffMode::Without);
    command(h, BotOperation::Pause, without, "pause");
    h.service.bot_drive().unwrap();
    assert!(!h.service.bot_running());
}

fn resume(h: &Harness) {
    command(h, BotOperation::Resume, None, "resume");
    assert!(h.service.bot_running());
}

/// 起動の直後は、止まっていたあいだの変化をまだ知らないので、GitHub の取得が1回成功するまで待つ。
#[tokio::test]
async fn the_notice_waits_for_the_first_fetch_after_a_start() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let open = || {
        served(
            SqliteStore::open(location.clone()).unwrap(),
            Some(dir.path().join("coordinators")),
        )
    };
    {
        let h = open();
        h.service.poll_works().unwrap();
        add_dot(&h).await;
        leave_many(&h, 1).await;
        round(&h);
        h.service.shutdown();
    }
    let h = open();
    h.advance(60 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty(), "まだ取得していない");
    // 止まっているあいだに Issue が閉じていた。
    h.works.lock().unwrap().works[0].column = Column::Done;
    h.service.poll_works().unwrap();
    round(&h);
    assert!(sent(&h, HEAD).is_empty());
}

/// 知らせた印は、起こし直しても残る。
#[tokio::test]
async fn the_notice_is_not_repeated_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let open = || {
        served(
            SqliteStore::open(location.clone()).unwrap(),
            Some(dir.path().join("coordinators")),
        )
    };
    {
        let h = open();
        h.service.poll_works().unwrap();
        add_dot(&h).await;
        move_to(&h, 1, Column::Preview, "adopt").await;
        fetch_pr(&h, 7, PrState::Merged);
        round(&h);
        h.advance(30 * 60);
        round(&h);
        assert_eq!(sent(&h, HEAD).len(), 1);
        h.service.shutdown();
    }
    let h = open();
    fetch_pr(&h, 7, PrState::Merged);
    h.advance(2 * 60 * 60);
    round(&h);
    h.advance(60 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty());
}
