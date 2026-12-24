//! 作業は終わったのに Done に入らない Track と、後ろで待つ作業（#808）。

use crate::common::*;

const DOT: &str = "project-p";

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

/// dot に届いた Todo の知らせのうち、merge 済みの印があるもの。
fn marked_todo(h: &Harness) -> Vec<String> {
    let mut notices = sent(h, "［Deck からの Todo の知らせ］");
    notices.retain(|text| text.contains("PR #7 は merge 済み"));
    notices
}

/// Todo に戻した Track で作業の会話が終わっていれば、Todo の知らせだけが、merge 済みの印を付けて頼む。
/// 「始めて」と「Done にするか」は別々に届かない（#1485）。
#[tokio::test]
async fn a_todo_track_with_a_merged_pr_gets_the_todo_notice_alone() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    let app = mcp_router(h.service.clone());
    let session = merged_by_refs(&h, &app).await;
    put_state(&h, &session, SessionState::Done);
    move_to(&h, 1, Column::Todo, "back").await;
    for _ in 0..4 {
        h.service.notify_todo_tracks().unwrap();
        round(&h);
        h.advance(20 * 60);
    }
    assert!(sent(&h, HEAD).is_empty());
    assert!(!marked_todo(&h).is_empty());
}

/// 作業の開始に承認が要る企画では Todo の知らせが出ないので、今までどおりここで知らせる。
#[tokio::test]
async fn a_todo_track_the_bot_cannot_start_is_still_told_here() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    move_to(&h, 1, Column::Todo, "adopt").await;
    fetch_pr(&h, 7, PrState::Merged);
    for _ in 0..4 {
        h.service.notify_todo_tracks().unwrap();
        round(&h);
        h.advance(20 * 60);
    }
    assert_eq!(sent(&h, HEAD).len(), 1);
    assert!(marked_todo(&h).is_empty());
}

/// 作業の開始に承認が要る企画で、Deck のセッションが1つもない Track。作業中の列なら、人が外で次の段を進めて
/// いるかもしれないので、止まりの見張りもここも知らせない。Preview まで進んでいれば、ここで知らせる（#1485）。
#[tokio::test]
async fn a_track_worked_outside_is_told_in_preview_but_not_in_wip() {
    for (column, told) in [(Column::InProgress, 0), (Column::Preview, 1)] {
        let h = served(MemoryStore::default(), None);
        h.service.poll_works().unwrap();
        add_dot(&h).await;
        move_to(&h, 1, column, "outside").await;
        fetch_pr(&h, 7, PrState::Merged);
        for _ in 0..4 {
            round(&h);
            h.advance(30 * 60);
        }
        assert_eq!(sent(&h, HEAD).len(), told, "{column:?}");
        assert!(sent(&h, "作業中の列にありますが").is_empty());
        let state = h.state().await;
        assert!(state.attention.is_empty(), "{:?}", state.attention);
    }
}

/// bot を長く止めるか、切り替えの準備（ドレイン）で待ったあとに再開しても、止めていた時間を「止まり」と数えて
/// 利用者に知らせない（#1703）。再開してからの長さが足りれば、知らせる。
#[tokio::test]
async fn time_spent_paused_is_not_a_stall() {
    for drained in [false, true] {
        let h = served(MemoryStore::default(), None);
        h.works.lock().unwrap().projects[0].repos = vec![work_ref(1).repo];
        h.service.poll_works().unwrap();
        add_dot(&h).await;
        let app = mcp_router(h.service.clone());
        set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
        move_to(&h, 1, Column::Todo, "adopt").await;
        let started = begin(&h, &app, 1).await;
        let session = started["session"].as_str().unwrap().to_owned();
        put_state(&h, &session, SessionState::Idle);
        move_to(&h, 1, Column::InProgress, "wip1").await;
        let rounds = |n: u32| {
            for _ in 0..n {
                h.advance(5 * 60);
                round(&h);
            }
        };
        rounds(8);
        assert_eq!(sent(&h, "作業中の列にありますが").len(), 1);
        // もう1つの Track の PR は、いま CI が通った。
        move_to(&h, 2, Column::InProgress, "wip2").await;
        {
            let mut found = pr(PrState::Open);
            found.number = 9;
            found.head_sha = Some("abcdef1234".into());
            found.ci = Some(CiState::Passed);
            h.works.lock().unwrap().works[1].pr = Some(found);
        }
        h.service.poll_works().unwrap();
        rounds(1);
        match drained {
            true => drop(h.service.start_drain(4 * 3600, false).unwrap()),
            false => pause_bot(&h),
        }
        rounds(36);
        match drained {
            true => drop(h.service.stop_drain().unwrap()),
            false => resume_bot(&h),
        }
        let stalls = async || {
            let open = h.state().await.attention;
            open.iter()
                .filter(|a| a.id.0.starts_with("stall:"))
                .map(|a| a.ask.clone())
                .collect::<Vec<_>>()
        };
        rounds(2);
        assert!(stalls().await.is_empty(), "{:?}", stalls().await);
        rounds(12);
        let told = stalls().await;
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told.iter().any(|t| t.contains("o/r#9")), "{told:?}");
        assert!(told.iter().any(|t| t.contains("動かない")), "{told:?}");
    }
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

/// 残った Track が多いときは5件ずつ送り、前の分を bot が受け取るまで次を入れない。
#[tokio::test]
async fn many_left_tracks_are_told_five_at_a_time() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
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
    assert_eq!(h.coordinator_queue(DOT).await.len(), 5);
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
    assert_eq!(h.coordinator_queue(DOT).await.len(), 2);
}

/// 止めているあいだは、順番待ちにも入れない（再開したときに古い知らせが届かないように）。
#[tokio::test]
async fn nothing_is_queued_while_the_bot_is_paused() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    leave_many(&h, 1).await;
    pause_bot(&h);
    h.service.watch_leftover_tracks().unwrap();
    h.advance(40 * 60);
    h.service.watch_leftover_tracks().unwrap();
    assert!(h.coordinator_queue(DOT).await.is_empty());
}

/// ドレインと、リポジトリの保護のあいだも、順番待ちに入れない。解けたら知らせる。
#[tokio::test]
async fn nothing_is_queued_while_draining_or_while_the_repository_is_protected() {
    let h = served(MemoryStore::default(), None);
    h.service.poll_works().unwrap();
    add_dot(&h).await;
    leave_many(&h, 1).await;
    let live = h.start(SessionRole::Work, "live").await.session.id;
    h.service.watch_leftover_tracks().unwrap();
    h.advance(30 * 60);

    h.service.start_drain(600, false).unwrap();
    h.service.watch_leftover_tracks().unwrap();
    assert!(h.coordinator_queue(DOT).await.is_empty(), "ドレイン");
    h.service.stop_drain().unwrap();

    register_sessions(&h, Some(&live));
    pause_bot(&h);
    cancel_bot_pause(&h);
    assert!(h.service.bot_running());
    h.service.watch_leftover_tracks().unwrap();
    assert!(h.coordinator_queue(DOT).await.is_empty(), "保護");

    register_sessions(&h, None);
    h.service.bot_drive().unwrap();
    resolve_bot_holds(&h).unwrap();
    round(&h);
    assert_eq!(sent(&h, HEAD).len(), 1);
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
    pause_bot(&h);
    round(&h);
    h.advance(40 * 60);
    round(&h);
    assert!(sent(&h, HEAD).is_empty(), "bot を止めている");

    resume_bot(&h);
    round(&h);
    round(&h);
    assert_eq!(sent(&h, HEAD).len(), 1);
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
    // 取得が成功しないままでも、いつまでも待たない。
    let failing = open();
    round(&failing);
    failing.advance(60 * 60);
    round(&failing);
    assert_eq!(sent(&failing, HEAD).len(), 1);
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
