//! V8 から最新の版への移行と、下書き操作の確かめ。

use deck_api::*;
use deck_store::{
    AgentConfigStore, AttentionLimitStore, AttentionPressureStore, BoardSyncStore, BotControlStore,
    DeckStore, EventsSince, IdempotentResponse, SchemaVersion, SqliteStore, StoreError,
    StoreLocation, StoreWrite, TrackRecord,
};

/// いまの最新の版（提案の中身と答えの理由の欄を足す移行）。移行を足すときはここだけ直す。
const LATEST: u32 = 50;
/// 提案の中身と答えの理由の移行（V49）の直前の版。
const BEFORE_SUGGESTION: usize = 48;
/// 影響の印の移行（V44）の直前の版。
const BEFORE_IMPACT_MARK: usize = 43;
/// bot の一時停止の表の移行（V45）の直前の版。
const BEFORE_BOT_CONTROL: usize = 44;
/// Codex のための表の移行（V46）の直前の版。
const BEFORE_EXECUTOR_TABLES: usize = 45;
/// 作業フォルダの守りの版（V47）の直前の版。
const BEFORE_EXECUTOR_GUARD: usize = 46;
/// 守りの行が残っている間の「読める最も古い版」。移行を足しても変わらない。
const GUARD_READER: u32 = 47;
/// 区分を ON にしていない保存先が書く「読める最も古い版」。
const OLDEST_READER: u32 = 22;

fn at() -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400).unwrap()
}

fn at2() -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_500).unwrap()
}

fn at3() -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_600).unwrap()
}

fn project() -> DeckEvent {
    DeckEvent::ProjectUpdated(ProjectSummary {
        active: true,
        icon_version: None,
        id: ProjectId("p".into()),
        name: "企画".into(),
        column: Column::InProgress,
        priority: None,
        tags: vec![],
        kinds: vec![],
        tone: None,
        hue: None,
        repos: vec![],
        updated_at: None,
    })
}

fn report(
    id: &str,
    content_type: &str,
    kind: ReportMediaKind,
    posted_at: Timestamp,
) -> ProgressReport {
    ProgressReport {
        id: ReportId(id.into()),
        project: ProjectId("p".into()),
        title: format!("報告 {id}"),
        summary: format!("本文 {id}"),
        author: Some("agent".into()),
        posted_at,
        media: ReportMedia {
            kind,
            content_type: content_type.into(),
            size_bytes: 100,
            width: 800,
            height: 600,
        },
        links: vec![],
    }
}

#[test]
fn v8_reports_are_migrated_to_v9_threads() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };

    // V8 データベースを作って報告を3件入れる（画像・動画・JPEG）。
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 8).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(8));
        store.commit(at(), vec![project()]).unwrap();
        store
            .commit(
                at(),
                vec![DeckEvent::ReportPosted(report(
                    "r1",
                    "image/png",
                    ReportMediaKind::Image,
                    at(),
                ))],
            )
            .unwrap();
        store
            .commit(
                at2(),
                vec![DeckEvent::ReportPosted(report(
                    "r2",
                    "video/mp4",
                    ReportMediaKind::Video,
                    at2(),
                ))],
            )
            .unwrap();
        store
            .commit(
                at3(),
                vec![DeckEvent::ReportPosted(report(
                    "r3",
                    "image/jpeg",
                    ReportMediaKind::Image,
                    at3(),
                ))],
            )
            .unwrap();
    }

    // V9 移行を当てる（SqliteStore::open は全移行を当てる）。
    let store = SqliteStore::open(location).unwrap();
    assert_eq!(
        store.schema_version().unwrap(),
        SchemaVersion(LATEST),
        "user_version が最新の版になる"
    );

    let state = store.state().unwrap();

    // 報告3件がスレッドになっている。
    assert_eq!(state.threads.len(), 3, "スレッドの数");
    // reports テーブルはそのまま残る（state.reports も 3 件）。
    assert_eq!(state.reports.len(), 3, "元の reports テーブルはそのまま");

    // 各スレッドの中身を確かめる。
    for (id, expected_kind) in [
        ("r1", ReportMediaKind::Image),
        ("r2", ReportMediaKind::Video),
        ("r3", ReportMediaKind::Image),
    ] {
        let page = store.thread(&ThreadId(id.into())).unwrap();
        assert_eq!(page.id.0, id, "スレッド ID");
        assert_eq!(page.project, ProjectId("p".into()), "企画 ID");
        assert_eq!(page.title, format!("報告 {id}"), "スレッドの題");
        assert_eq!(page.posts.len(), 1, "投稿は1件");
        let post = &page.posts[0];
        assert_eq!(post.id.0, id, "投稿 ID（報告の ID と同じ）");
        assert_eq!(post.thread.0, id, "スレッド ID の参照");
        assert_eq!(post.pos, 0, "最初の投稿は 0 番");
        assert_eq!(post.body, format!("本文 {id}"), "summary → body");
        assert_eq!(post.author.as_deref(), Some("agent"), "author");
        let media = post.media.as_ref().expect("メディアがある");
        assert_eq!(media.kind, expected_kind, "メディアの種類");
    }

    // 一覧の最終投稿の新しい順を確かめる（r3 が一番新しい）。
    let list_ids: Vec<_> = state.threads.iter().map(|t| t.id.0.as_str()).collect();
    assert_eq!(list_ids, ["r3", "r2", "r1"], "最終投稿の新しい順");

    // latest_post_id が各スレッド自身の投稿 ID と一致する。
    for item in &state.threads {
        assert_eq!(
            item.latest_post_id.0, item.id.0,
            "latest_post_id = スレッド ID"
        );
    }

    // events_since は元の report_posted 出来事を返す（移行しても出来事は変わらない）。
    let events = match store.events_since(Rev(0), 100).unwrap() {
        EventsSince::Events(events) => events,
        EventsSince::Gap { .. } => panic!("gap が返った"),
    };
    // 企画1 + 報告3 = 4件
    assert_eq!(events.len(), 4);
    let report_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.event, DeckEvent::ReportPosted(_)))
        .collect();
    assert_eq!(report_events.len(), 3, "report_posted 出来事が3件");
}

#[test]
fn thread_created_and_post_added_events_are_in_events_since() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let mut store = SqliteStore::open(location).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));

    // 企画とスレッドを作る。
    store.commit(at(), vec![project()]).unwrap();
    let thread_id = ThreadId("th-test".into());
    let post_id = ThreadPostId("tp-test-0".into());
    let post2_id = ThreadPostId("tp-test-1".into());
    let new_thread = NewThread {
        thread: thread_id.clone(),
        project: ProjectId("p".into()),
        title: "スレッドの題".into(),
        created_at: at(),
        first_post: ThreadPost {
            id: post_id.clone(),
            thread: thread_id.clone(),
            pos: 0,
            body: "最初の投稿".into(),
            author: None,
            media: None,
            draft: None,
            posted_at: at(),
        },
        anchor: None,
    };
    store
        .commit(at(), vec![DeckEvent::ThreadCreated(new_thread)])
        .unwrap();

    // 投稿を追加する。
    let post2 = ThreadPost {
        id: post2_id.clone(),
        thread: thread_id.clone(),
        pos: 1,
        body: "2番目の投稿".into(),
        author: Some("user".into()),
        media: None,
        draft: None,
        posted_at: at2(),
    };
    store
        .commit(at2(), vec![DeckEvent::ThreadPostAdded(post2)])
        .unwrap();

    // events_since でスレッドの出来事が読める。
    let events = match store.events_since(Rev(0), 100).unwrap() {
        EventsSince::Events(events) => events,
        EventsSince::Gap { .. } => panic!("gap"),
    };
    assert_eq!(
        events.len(),
        3,
        "企画1 + thread_created + thread_post_added"
    );

    let thread_event = events
        .iter()
        .find(|e| matches!(e.event, DeckEvent::ThreadCreated(_)))
        .expect("thread_created がある");
    if let DeckEvent::ThreadCreated(ref nt) = thread_event.event {
        assert_eq!(nt.thread, thread_id);
        assert_eq!(nt.first_post.id, post_id);
    }

    let post_event = events
        .iter()
        .find(|e| matches!(e.event, DeckEvent::ThreadPostAdded(_)))
        .expect("thread_post_added がある");
    if let DeckEvent::ThreadPostAdded(ref p) = post_event.event {
        assert_eq!(p.id, post2_id);
        assert_eq!(p.thread, thread_id);
        assert_eq!(p.pos, 1);
        assert_eq!(p.body, "2番目の投稿");
    }
}

#[test]
fn v9_to_v10_adds_thread_post_drafts_table() {
    // V9 データベースを作り、V10 移行が当たることと thread_post_drafts テーブルが使えることを確かめる。
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let mut store = SqliteStore::open(location).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));

    // 投稿を作り、下書きを保存・確認できる。
    let thread_id = ThreadId("th-draft-test".into());
    let post_id = ThreadPostId("tp-draft-test".into());
    let new_thread = NewThread {
        thread: thread_id.clone(),
        project: ProjectId("p".into()),
        title: "下書きのテスト".into(),
        created_at: at(),
        first_post: ThreadPost {
            id: post_id.clone(),
            thread: thread_id.clone(),
            pos: 0,
            body: "最初".into(),
            author: None,
            media: None,
            draft: None,
            posted_at: at(),
        },
        anchor: None,
    };
    store
        .commit(at(), vec![DeckEvent::ThreadCreated(new_thread)])
        .unwrap();

    // 下書きを保存する。
    let with_draft = ThreadPost {
        id: post_id.clone(),
        thread: thread_id.clone(),
        pos: 0,
        body: "最初".into(),
        author: None,
        media: None,
        draft: Some(PostDraft {
            text: "下書きの文".into(),
            state: DraftState::Draft,
            updated_at: at2(),
        }),
        posted_at: at(),
    };
    store
        .commit(at2(), vec![DeckEvent::ThreadPostDraftUpdated(with_draft)])
        .unwrap();

    // 投稿を読み返すと draft が入っている。
    let post = store.thread_post(&post_id).unwrap();
    let draft = post.draft.expect("draft がある");
    assert_eq!(draft.text, "下書きの文");
    assert_eq!(draft.state, DraftState::Draft);

    // 確認状態に更新する。
    let confirmed = ThreadPost {
        id: post_id.clone(),
        thread: thread_id.clone(),
        pos: 0,
        body: "最初".into(),
        author: None,
        media: None,
        draft: Some(PostDraft {
            text: "下書きの文".into(),
            state: DraftState::Confirmed,
            updated_at: at3(),
        }),
        posted_at: at(),
    };
    store
        .commit(at3(), vec![DeckEvent::ThreadPostDraftUpdated(confirmed)])
        .unwrap();

    let post = store.thread_post(&post_id).unwrap();
    assert_eq!(post.draft.as_ref().unwrap().state, DraftState::Confirmed);

    // events_since で thread_post_draft_updated が読める（イベントリプレイ）。
    let events = match store.events_since(Rev(0), 100).unwrap() {
        EventsSince::Events(events) => events,
        EventsSince::Gap { .. } => panic!("gap"),
    };
    let draft_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.event, DeckEvent::ThreadPostDraftUpdated(_)))
        .collect();
    assert_eq!(draft_events.len(), 2, "下書き出来事が2件");
    if let DeckEvent::ThreadPostDraftUpdated(ref p) = draft_events[0].event {
        assert_eq!(p.draft.as_ref().unwrap().state, DraftState::Draft);
    }
    if let DeckEvent::ThreadPostDraftUpdated(ref p) = draft_events[1].event {
        assert_eq!(p.draft.as_ref().unwrap().state, DraftState::Confirmed);
    }
}

#[test]
fn v10_to_v11_keeps_old_data_and_adds_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 10).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(10));
        store.commit(at(), vec![project()]).unwrap();
    }
    let mut store = SqliteStore::open(location).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    let before = store.state().unwrap();
    assert_eq!(before.rev, Rev(1));
    assert_eq!(before.projects.len(), 1);
    assert!(before.tracks.is_empty());

    let id = TrackId("tr1".into());
    let track = Track {
        id: id.clone(),
        project: ProjectId("p".into()),
        title: "Track".into(),
        column: Column::Todo,
        priority: None,
        tags: vec![],
        links: vec![],
        created_at: at2(),
        updated_at: at2(),
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    };
    let binding = WorkBinding {
        target: BindingTarget::Track(id),
        session: SessionId("s".into()),
    };
    store
        .commit(
            at2(),
            vec![
                DeckEvent::TrackUpdated(track.clone()),
                DeckEvent::BindingAdded(binding.clone()),
            ],
        )
        .unwrap();
    let after = store.state().unwrap();
    assert_eq!(after.tracks, vec![track]);
    assert_eq!(after.bindings, vec![binding]);
}

#[test]
fn v15_to_v16_keeps_threads_and_drafts_in_the_project_channel() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 15).unwrap();
        store.commit(at(), vec![project()]).unwrap();
    }
    // 今の書き込みは V16 の列を使うので、V15 までのサービスが残す行は SQL で作る。
    {
        let c = rusqlite::Connection::open(&location.database).unwrap();
        let (created, posted, drafted) = (at().unix_secs(), at2().unix_secs(), at3().unix_secs());
        c.execute_batch(&format!(
            "INSERT INTO events(rev, at, kind) VALUES (2, {created}, 'thread_created');
             INSERT INTO threads(id, created_rev, project, title, created_at)
                 VALUES ('th-old', 2, 'p', '移行前のスレッド', {created});
             INSERT INTO thread_posts(id, event_rev, thread, pos, body, posted_at)
                 VALUES ('tp-old-0', 2, 'th-old', 0, '最初の投稿', {created});
             INSERT INTO events(rev, at, kind) VALUES (3, {posted}, 'thread_post_added');
             INSERT INTO thread_posts(id, event_rev, thread, pos, body, author, posted_at)
                 VALUES ('tp-old-1', 3, 'th-old', 1, '2番目の投稿', 'agent', {posted});
             INSERT INTO events(rev, at, kind) VALUES (4, {drafted}, 'thread_post_draft_updated');
             INSERT INTO thread_post_drafts(event_rev, post_id, text, state, updated_at)
                 VALUES (4, 'tp-old-1', '移行前の下書き', 'confirmed', {drafted});"
        ))
        .unwrap();
    }

    let mut store = SqliteStore::open(location).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    let id = ThreadId("th-old".into());
    let anchor = ThreadAnchor::project(ProjectId("p".into()));

    let page = store.thread(&id).unwrap();
    assert_eq!(page.title, "移行前のスレッド");
    assert_eq!(page.anchor, anchor);
    assert_eq!(page.session, None);
    let bodies: Vec<_> = page.posts.iter().map(|p| p.body.as_str()).collect();
    assert_eq!(bodies, ["最初の投稿", "2番目の投稿"]);
    let draft = page.posts[1].draft.as_ref().expect("下書きが残る");
    assert_eq!(draft.text, "移行前の下書き");
    assert_eq!(draft.state, DraftState::Confirmed);
    let list = store.state().unwrap().threads;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].anchor, anchor);
    assert_eq!(list[0].post_count, 2);
    let events = match store.events_since(Rev(1), 100).unwrap() {
        EventsSince::Events(events) => events,
        EventsSince::Gap { .. } => panic!("gap"),
    };
    assert!(matches!(
        &events[0].event,
        DeckEvent::ThreadCreated(new) if new.anchor.is_none()
    ));
    assert_eq!(events.len(), 3);

    // 移行のあとに、Track のチャンネルの発言からスレッドを作り、セッションを1度だけ決められる。
    let anchor = ThreadAnchor {
        channel: ChannelRef::Track(TrackId("tr1".into())),
        message: Some(MessageRef {
            session: SessionId("s".into()),
            seq: 3,
        }),
    };
    let thread = ThreadId("th-new".into());
    let new_thread = NewThread {
        thread: thread.clone(),
        project: ProjectId("p".into()),
        title: "発言から".into(),
        created_at: at3(),
        first_post: ThreadPost {
            id: ThreadPostId("tp-new-0".into()),
            thread: thread.clone(),
            pos: 0,
            body: String::new(),
            author: None,
            media: None,
            draft: None,
            posted_at: at3(),
        },
        anchor: Some(anchor.clone()),
    };
    let started = DeckEvent::ThreadSessionStarted(ThreadSession {
        thread: thread.clone(),
        session: SessionId("forked".into()),
    });
    let events = vec![DeckEvent::ThreadCreated(new_thread), started.clone()];
    store.commit(at3(), events.clone()).unwrap();
    let page = store.thread(&thread).unwrap();
    assert_eq!(page.anchor, anchor);
    assert_eq!(page.session, Some(SessionId("forked".into())));
    let replayed = match store.events_since(Rev(4), 100).unwrap() {
        EventsSince::Events(events) => events,
        EventsSince::Gap { .. } => panic!("gap"),
    };
    let replayed: Vec<_> = replayed.into_iter().map(|e| e.event).collect();
    assert_eq!(replayed, events);
    assert!(matches!(
        store.commit(at3(), vec![started]),
        Err(StoreError::Conflict(_))
    ));
}

#[test]
fn v17_to_v18_keeps_tracks_without_order_and_stores_the_order() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let plain = |id: &str| Track {
        id: TrackId(id.into()),
        project: ProjectId("p".into()),
        title: format!("Track {id}"),
        column: Column::Todo,
        priority: None,
        tags: vec![],
        links: vec![],
        created_at: at(),
        updated_at: at(),
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    };
    // V17 までのサービスが残す行は SQL で作る（今の書き込みは V18 の列を使う）。
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 17).unwrap();
        store.commit(at(), vec![project()]).unwrap();
        let c = rusqlite::Connection::open(&location.database).unwrap();
        let created = at().unix_secs();
        c.execute_batch(&format!(
            "INSERT INTO events(rev, at, kind) VALUES (2, {created}, 'track_updated');
             INSERT INTO track_versions(rev, id, project, title, board_column, created_at, updated_at)
                 VALUES (2, 'a', 'p', 'Track a', 'todo', {created}, {created});
             INSERT INTO tracks(id, rev) VALUES ('a', 2);"
        ))
        .unwrap();
    }

    let mut store = SqliteStore::open(location).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(store.state().unwrap().tracks, vec![plain("a")]);

    let waiting = Track {
        after: vec![TrackId("a".into()), TrackId("c".into())],
        auto_start: Some(AutoStart {
            prompt: Some("続きを実装する".into()),
            started: None,
        }),
        ..plain("b")
    };
    let started = Track {
        auto_start: Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: at2(),
                session: Some(SessionId("s".into())),
                error: None,
            }),
        }),
        ..waiting.clone()
    };
    let failed = Track {
        auto_start: Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: at3(),
                session: None,
                error: Some("作業フォルダを用意できない".into()),
            }),
        }),
        ..plain("d")
    };
    store
        .commit(
            at2(),
            vec![
                DeckEvent::TrackUpdated(waiting.clone()),
                DeckEvent::TrackUpdated(failed.clone()),
            ],
        )
        .unwrap();
    let tracks = store.state().unwrap().tracks;
    assert!(tracks.contains(&waiting));
    assert!(tracks.contains(&failed));

    store
        .commit(at3(), vec![DeckEvent::TrackUpdated(started.clone())])
        .unwrap();
    let tracks = store.state().unwrap().tracks;
    assert!(tracks.contains(&started));
    assert!(!tracks.contains(&waiting));
}

#[test]
fn v27_to_v28_reads_old_waits_without_a_label() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    // V27 までのサービスが積んだ待ちは、ラベルの列を持たない。
    {
        SqliteStore::create_up_to_version(location.clone(), 27).unwrap();
        let c = rusqlite::Connection::open(&location.database).unwrap();
        c.execute_batch(
            "INSERT INTO board_outbox(board_owner, board_number, owner, repo, number, board_column,
                 attempts, next_at, last_error, enqueued_at)
             VALUES ('example', 2, 'example', 'deck', 7, 'todo', 0, 0, NULL, 0);",
        )
        .unwrap();
    }

    let store = SqliteStore::open(location).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    let outbox = store.outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].column, Column::Todo);
    assert_eq!(outbox[0].label, None);
}

#[test]
fn v38_to_v39_reads_old_tracks_as_imported_and_keeps_new_records() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let track = Track {
        id: TrackId("a".into()),
        project: ProjectId("p".into()),
        title: "Track a".into(),
        column: Column::Idea,
        priority: None,
        tags: vec![],
        links: vec![],
        created_at: at(),
        updated_at: at(),
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    };
    // V38 までのサービスが作った Track には、作った人の記録がない。
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 38).unwrap();
        store
            .commit(
                at(),
                vec![project(), DeckEvent::TrackUpdated(track.clone())],
            )
            .unwrap();
    }

    let mut store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(store.state().unwrap().tracks, vec![track.clone()]);
    let old = store.track_provenance(&track.id).unwrap();
    assert_eq!(old.created_by, TrackActor::Imported);
    assert_eq!(old.created_at, None);
    assert!(old.adoptions.is_empty());

    // 新しい Track の作った人と採用は、Track と同じ書き込みで残る。作った人の2度目は初めのものを残す。
    let mut todo = Track {
        id: TrackId("b".into()),
        column: Column::Todo,
        ..track.clone()
    };
    let adoption = TrackAdoption {
        at: at2(),
        by: TrackActor::Gateway("duet".into()),
        approval: Some("Duet のチャット".into()),
    };
    store
        .write_with_records(
            at2(),
            StoreWrite {
                events: vec![DeckEvent::TrackUpdated(todo.clone())],
                ..StoreWrite::default()
            },
            &[
                TrackRecord::Created {
                    track: todo.id.clone(),
                    by: TrackActor::Dot(CoordinatorId("project-p".into())),
                },
                TrackRecord::Created {
                    track: todo.id.clone(),
                    by: TrackActor::User,
                },
                TrackRecord::Adopted {
                    track: todo.id.clone(),
                    adoption: adoption.clone(),
                },
            ],
            None,
        )
        .unwrap();
    let made = store.track_provenance(&todo.id).unwrap();
    assert_eq!(
        made,
        TrackProvenance {
            track: todo.id.clone(),
            created_by: TrackActor::Dot(CoordinatorId("project-p".into())),
            created_at: Some(at2()),
            adoptions: vec![adoption.clone()],
        }
    );

    // 書き込みが失敗したら（すでに使った再送の鍵）、記録も残らない。
    let key = IdempotencyKey("k".into());
    let respond = |text: &str| StoreWrite {
        response: Some(IdempotentResponse {
            key: key.clone(),
            response: text.into(),
        }),
        ..StoreWrite::default()
    };
    store.write(at3(), respond("1")).unwrap();
    todo.title = "変えた".into();
    let refused = store.write_with_records(
        at3(),
        StoreWrite {
            events: vec![DeckEvent::TrackUpdated(todo.clone())],
            ..respond("2")
        },
        &[TrackRecord::Adopted {
            track: todo.id.clone(),
            adoption: TrackAdoption {
                at: at3(),
                by: TrackActor::User,
                approval: None,
            },
        }],
        None,
    );
    assert!(refused.is_err());
    assert_eq!(store.track_provenance(&todo.id).unwrap(), made);

    // 後の版が足した呼び手の行は、読めなくせずに飛ばす（作った人は取り込みと読む）。
    let c = rusqlite::Connection::open(&location.database).unwrap();
    c.execute_batch(
        r#"INSERT INTO track_creators(track, actor, at) VALUES ('a', '{"kind":"later"}', 0);
           INSERT INTO track_adoptions(track, at, actor, approval)
               VALUES ('b', 0, '{"kind":"later"}', NULL);"#,
    )
    .unwrap();
    assert_eq!(
        store.track_provenance(&track.id).unwrap().created_by,
        TrackActor::Imported
    );
    assert_eq!(store.track_provenance(&todo.id).unwrap(), made);
}

#[test]
fn v39_to_v40_starts_with_no_attention_limits_and_keeps_new_ones() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    // V39 までの保存には企画ごとの判断待ちの上限がない（#272）。全企画が既定の上限で読める。
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 39).unwrap();
        store.commit(at(), vec![project()]).unwrap();
    }

    let mut store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    let before = store.state().unwrap();
    assert!(before.attention_limits.is_empty());

    store
        .set_attention_limit(&ProjectId("p".into()), Some((4, Some(20))), at2())
        .unwrap();
    drop(store);
    let store = SqliteStore::open(location).unwrap();
    let after = store.state().unwrap();
    assert_eq!(after.rev, before.rev, "上限は出来事に書かない");
    assert_eq!(
        after.attention_limits,
        vec![ProjectAttentionLimit {
            project: ProjectId("p".into()),
            hold_limit: 4,
            daily_target: Some(20),
            updated_at: at2(),
        }]
    );
}

#[test]
fn v40_to_v41_reads_old_launches_without_an_account_and_keeps_new_names() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let stamp = |hash: &str, account: Option<&str>| LaunchStamp {
        executor: "claude_code".into(),
        model: Some("sonnet".into()),
        effort: None,
        permission_mode: None,
        settings_hash: hash.into(),
        at: at(),
        model_source: None,
        role_model_saved: false,
        budget_downgraded_from: None,
        cli_version: None,
        claude_account: account.map(Into::into),
        claude_default_login: false,
    };
    let session = SessionId("s".into());
    // V40 までの起動の記録にはアカウントの名前がない（#646）。名前なしで読める。
    {
        drop(SqliteStore::create_up_to_version(location.clone(), 40).unwrap());
        let c = rusqlite::Connection::open(&location.database).unwrap();
        c.execute(
            "INSERT INTO session_launches(session, at, executor, model, settings_hash)
             VALUES ('s', ?1, 'claude_code', 'sonnet', 'h0')",
            [at().unix_secs()],
        )
        .unwrap();
    }

    let mut store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(store.launch_stamps(&session).unwrap(), [stamp("h0", None)]);
    store
        .add_launch_stamp(&session, &stamp("h1", Some("lab")))
        .unwrap();
    // 既定のログインで起こした印も残る（印のない古い行とは分かれる）。
    let default = LaunchStamp {
        claude_default_login: true,
        ..stamp("h2", None)
    };
    store.add_launch_stamp(&session, &default).unwrap();
    drop(store);
    let store = SqliteStore::open(location).unwrap();
    assert_eq!(
        store.launch_stamps(&session).unwrap(),
        [stamp("h0", None), stamp("h1", Some("lab")), default]
    );
}

#[test]
fn v41_to_v42_adds_the_pressure_tables_without_touching_the_legacy_limits() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    // V41 までの保存には新ポリシーの表がない（#272）。旧設定（project_attention_limits）はそのまま読める。
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 41).unwrap();
        store.commit(at(), vec![project()]).unwrap();
        store
            .set_attention_limit(&ProjectId("p".into()), Some((4, Some(20))), at2())
            .unwrap();
    }
    let mut store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(
        store.state().unwrap().attention_limits.len(),
        1,
        "旧設定は唯一の正本のまま"
    );
    let project = ProjectId("p".into());
    assert_eq!(
        store.pressure_record(&project).unwrap(),
        None,
        "行がなければ世代0の未設定 observe"
    );
    assert_eq!(store.pressure_audit(&project).unwrap(), Vec::new());
    let record = deck_api::PressureRecord {
        generation: 1,
        ..Default::default()
    };
    store
        .commit_pressure(deck_store::PressureCommit {
            project: project.clone(),
            record: record.clone(),
            legacy: None,
            idempotency: None,
            older_version_reply: None,
            audit: Vec::new(),
            at: at2(),
            expect: None,
        })
        .unwrap();
    drop(store);
    let store = SqliteStore::open(location).unwrap();
    assert_eq!(store.pressure_record(&project).unwrap(), Some(record));
}

/// #246: 直前の版（V42）の保存先から、V43（判断の説明パック）が正しく適用される。既存のデータは
/// そのまま、足す表は空で、`min_reader` は上げない（区分を初めて ON にした取引で上げる）。
#[test]
fn the_explanation_migration_adds_the_explanation_tables_and_keeps_existing_data() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    {
        drop(SqliteStore::create_up_to_version(location.clone(), 42).unwrap());
        let c = rusqlite::Connection::open(&location.database).unwrap();
        let before: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name LIKE 'decision_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 0, "V42 には説明パックの表がない");
        c.execute(
            "INSERT INTO session_launches(session, at, executor, model, settings_hash)
             VALUES ('s', ?1, 'claude_code', 'sonnet', 'h0')",
            [at().unix_secs()],
        )
        .unwrap();
    }
    let store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(
        store.launch_stamps(&SessionId("s".into())).unwrap().len(),
        1,
        "既存の行は残る"
    );
    drop(store);
    let c = rusqlite::Connection::open(&location.database).unwrap();
    for table in [
        "decision_explanation_scopes",
        "decision_scope_enrollments",
        "decision_presentations",
        "decision_explanation_packs",
        "decision_explanation_receipts",
        "decision_explanation_corrections",
        "decision_closure_causes",
        "decision_answer_deliveries",
    ] {
        let rows: i64 = c
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0, "{table} は空で作られる");
    }
    let floor: u32 = c
        .query_row("SELECT min_reader FROM deck_compat", [], |r| r.get(0))
        .unwrap();
    assert_eq!(floor, OLDEST_READER, "OFF のままでは前の版を締め出さない");
}

fn open_decision(id: &str) -> AttentionItem {
    AttentionItem {
        id: AttentionId(id.into()),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: "どれにするか".into(),
        options: vec!["A".into(), "B".into()],
        multi_select: false,
        recommended: Some(0),
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: at(),
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: None,
        replaces: None,
        resolution: None,
        risk: None,
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: None,
        display: None,
        suggestion: None,
    }
}

/// 名前が `prefix` で始まる表の数。
fn tables_starting_with(location: &StoreLocation, prefix: &str) -> i64 {
    rusqlite::Connection::open(&location.database)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND substr(name, 1, length(?1)) = ?1",
            [prefix],
            |r| r.get(0),
        )
        .unwrap()
}

/// 注意予算（#272、V42）も説明パック（#246、V43）も知らない V41 の保存先を開くと、両方の表ができ、
/// 旧い上限の設定と開いている判断待ちはそのまま残る。
#[test]
fn a_v41_store_gains_the_pressure_and_explanation_tables_and_keeps_limits_and_open_decisions() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let before = {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 41).unwrap();
        store
            .commit(
                at(),
                vec![project(), DeckEvent::AttentionOpened(open_decision("a1"))],
            )
            .unwrap();
        store
            .set_attention_limit(&ProjectId("p".into()), Some((4, Some(20))), at2())
            .unwrap();
        store.state().unwrap()
    };
    assert_eq!(tables_starting_with(&location, "attention_pressure_"), 0);
    assert_eq!(tables_starting_with(&location, "decision_"), 0);

    let store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    let after = store.state().unwrap();
    assert_eq!(after.attention_limits.len(), 1);
    assert_eq!(after.attention_limits, before.attention_limits);
    assert_eq!(after.open_attention.len(), 1);
    assert_eq!(after.open_attention, before.open_attention);
    assert_eq!(tables_starting_with(&location, "attention_pressure_"), 2);
    assert_eq!(
        tables_starting_with(&location, "attention_settings_idempotency"),
        1
    );
    assert_eq!(tables_starting_with(&location, "decision_"), 8);
}

/// 注意予算の設定を入れた V42 の保存先を開くと、設定が残り、説明パックの表が足される。区分を ON に
/// しないままなら、V42 までの版で開き直しても読み書きでき、その書き込みは新しい版でも残る。
#[test]
fn a_v42_store_keeps_its_pressure_policy_and_stays_open_to_v42_while_scopes_are_off() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let p = ProjectId("p".into());
    let commit = |record: &PressureRecord| deck_store::PressureCommit {
        project: p.clone(),
        record: record.clone(),
        legacy: Some(Some((6, None))),
        idempotency: None,
        older_version_reply: None,
        audit: Vec::new(),
        at: at2(),
        expect: None,
    };
    let policy = PressureRecord {
        generation: 1,
        mode: Mode::Enforce,
        l1: Some(StageConfig {
            trigger: 4,
            release: Some(2),
            source: Some(ReleaseSource::Explicit),
        }),
        checked_hold_limit: Some(6),
        ..Default::default()
    };
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 42).unwrap();
        store.commit(at(), vec![project()]).unwrap();
        store.commit_pressure(commit(&policy)).unwrap();
    }
    assert_eq!(tables_starting_with(&location, "decision_"), 0);

    let store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(store.pressure_record(&p).unwrap(), Some(policy.clone()));
    assert_eq!(store.state().unwrap().attention_limits[0].hold_limit, 6);
    assert_eq!(tables_starting_with(&location, "decision_"), 8);
    drop(store);

    let changed = PressureRecord {
        generation: 2,
        mode: Mode::Observe,
        ..policy.clone()
    };
    {
        let mut previous = SqliteStore::create_up_to_version(location.clone(), 42).unwrap();
        assert_eq!(previous.pressure_record(&p).unwrap(), Some(policy));
        previous.commit_pressure(commit(&changed)).unwrap();
        previous
            .commit(at3(), vec![DeckEvent::AttentionOpened(open_decision("a1"))])
            .unwrap();
    }
    let store = SqliteStore::open(location).unwrap();
    assert_eq!(store.pressure_record(&p).unwrap(), Some(changed));
    assert_eq!(
        store.attention(&AttentionId("a1".into())).unwrap().status,
        AttentionStatus::Open
    );
}

fn temp_location(dir: &tempfile::TempDir) -> StoreLocation {
    StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    }
}

/// #773: 直前の版（V44）の保存先を開くと、bot の一時停止の表が空で足され、既存のデータは残る。
/// 読める最も古い版は上げない。
#[test]
fn a_v44_store_gains_the_bot_control_tables_and_keeps_existing_data() {
    let dir = tempfile::tempdir().unwrap();
    let location = temp_location(&dir);
    let before = {
        let mut store =
            SqliteStore::create_up_to_version(location.clone(), BEFORE_BOT_CONTROL).unwrap();
        store
            .commit(
                at(),
                vec![project(), DeckEvent::AttentionOpened(open_decision("a1"))],
            )
            .unwrap();
        store.state().unwrap()
    };
    assert_eq!(tables_starting_with(&location, "bot_"), 0);

    let store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(store.state().unwrap(), before);
    assert_eq!(store.bot_control_load().unwrap(), None);
    assert_eq!(tables_starting_with(&location, "bot_"), 11);
    drop(store);
    let floor: u32 = rusqlite::Connection::open(&location.database)
        .unwrap()
        .query_row("SELECT min_reader FROM deck_compat", [], |r| r.get(0))
        .unwrap();
    assert_eq!(floor, OLDEST_READER);
}

/// #773: 版が 44 以下なのに bot の一時停止の表がある保存先（この機能の開発中の版が作ったもの）は、
/// 移行も写しもせずに断る。表が1つだけ残っていても同じ。
#[test]
fn a_store_made_by_a_development_build_is_refused_without_migrating() {
    for (version, table) in [
        (42, "bot_external_issuance"),
        (43, "bot_control"),
        (41, "bot_session_origins"),
        (43, "bot_test_ideas"),
        (44, "bot_control"),
        (44, "bot_outbox"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let location = temp_location(&dir);
        drop(SqliteStore::create_up_to_version(location.clone(), version).unwrap());
        rusqlite::Connection::open(&location.database)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE {table} (id TEXT PRIMARY KEY, body TEXT NOT NULL, updated_at INTEGER NOT NULL)"
            ))
            .unwrap();

        let Err(StoreError::Conflict(message)) = SqliteStore::open(location.clone()) else {
            panic!("版 {version} の {table} を開いた");
        };
        assert!(message.contains("開発中の版"), "{message}");
        assert!(message.contains(table), "{message}");
        let c = rusqlite::Connection::open(&location.database).unwrap();
        let after: u32 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(after as usize, version, "移行していない");
        assert!(!location.backup_dir.exists(), "写しも作らない");
    }
}

/// #773: 版は 45 でも、V45 の表か欄が欠けている保存先（表を足す前の開発中の版が作ったもの）は断る。
#[test]
fn a_v45_store_missing_a_bot_table_or_column_is_refused() {
    for (damage, missing) in [
        ("DROP TABLE bot_service_boots", "bot_service_boots"),
        ("DROP TABLE bot_test_ideas", "bot_test_ideas"),
        (
            "ALTER TABLE bot_control_audit DROP COLUMN body",
            "bot_control_audit.body",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let location = temp_location(&dir);
        drop(SqliteStore::open(location.clone()).unwrap());
        drop(SqliteStore::open(location.clone()).unwrap());
        rusqlite::Connection::open(&location.database)
            .unwrap()
            .execute_batch(damage)
            .unwrap();
        let Err(StoreError::Conflict(message)) = SqliteStore::open(location) else {
            panic!("{missing} が欠けた保存先を開いた");
        };
        assert!(message.contains("開発中の版"), "{message}");
        assert!(message.contains(missing), "{message}");
    }
}

/// #829: V43 で開いた質問は、印の列が足されても「かかわるか分からない」（`None`）のまま読める。新しい版で
/// 付けた印は残り、`min_reader` は上がらない。前の版（V43 までの移行だけを知るコード）でも開け、前の版が
/// 開いた質問は、戻ってきたときに印なしになる。
#[test]
fn a_v43_store_gains_the_impact_mark_and_stays_open_to_v43() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let marks = |store: &SqliteStore| -> Vec<(String, Option<bool>)> {
        let open = store.state().unwrap().open_attention;
        open.into_iter().map(|a| (a.id.0, a.high_impact)).collect()
    };
    let mark = |id: &str, high_impact| {
        let mut item = open_decision(id);
        item.high_impact = high_impact;
        DeckEvent::AttentionOpened(item)
    };
    {
        let mut old =
            SqliteStore::create_up_to_version(location.clone(), BEFORE_IMPACT_MARK).unwrap();
        old.commit(at(), vec![project(), mark("old", None)])
            .unwrap();
    }
    {
        let mut store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
        assert_eq!(marks(&store), [("old".to_string(), None)]);
        let marked = vec![mark("yes", Some(true)), mark("no", Some(false))];
        store.commit(at2(), marked).unwrap();
    }
    let floor: u32 = rusqlite::Connection::open(&location.database)
        .unwrap()
        .query_row("SELECT min_reader FROM deck_compat", [], |r| r.get(0))
        .unwrap();
    assert_eq!(floor, OLDEST_READER);
    {
        let mut back =
            SqliteStore::create_up_to_version(location.clone(), BEFORE_IMPACT_MARK).unwrap();
        back.commit(at2(), vec![mark("from-old", None)]).unwrap();
    }
    let mut read = marks(&SqliteStore::open(location).unwrap());
    read.sort();
    let expect = [
        ("from-old", None),
        ("no", Some(false)),
        ("old", None),
        ("yes", Some(true)),
    ];
    assert_eq!(read, expect.map(|(id, mark)| (id.to_string(), mark)));
}

/// 開いた判断待ち `id` を、`reason` を添えた答えで閉じる出来事。
fn answered(id: &str, reason: Option<&str>) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId(id.into()),
        status: AttentionStatus::Answered,
        answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: reason.map(Into::into),
        })),
        resolved_at: at2(),
        resolution: None,
    })
}

/// 判断待ち `id` の、提案の中身と答えの理由。
fn suggestion_and_reason(
    store: &SqliteStore,
    id: &str,
) -> (Option<IdeaSuggestion>, Option<String>) {
    let item = store.attention(&AttentionId(id.into())).unwrap();
    let reason = match item.answer {
        Some(AttentionAnswer::Choice(choice)) => choice.reason,
        _ => None,
    };
    (item.suggestion, reason)
}

/// #203: V48 の保存先を開くと、前の判断待ちと答えは提案も理由も「ない」と読める。新しい版で書いた提案と理由は
/// 読み戻せて、`min_reader` は上がらない。前の版（V48 までの移行だけを知るコード）でも開いて読み書きでき、
/// 戻ってきても提案と理由は残り、前の版が書いた行は「ない」と読める。
#[test]
fn a_v48_store_gains_suggestions_and_reasons_and_stays_open_to_v48() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let suggestion = IdeaSuggestion {
        track: TrackId("t".into()),
        confidence: 40,
        recommend: IdeaRecommendation::Hold,
        rationale_markdown: "手間が読めない".into(),
    };
    let suggested = |id: &str| {
        let mut item = open_decision(id);
        item.suggestion = Some(suggestion.clone());
        DeckEvent::AttentionOpened(item)
    };
    let plain = |id: &str| DeckEvent::AttentionOpened(open_decision(id));
    {
        let mut old =
            SqliteStore::create_up_to_version(location.clone(), BEFORE_SUGGESTION).unwrap();
        old.commit(at(), vec![project(), plain("old")]).unwrap();
        old.commit(at2(), vec![answered("old", None)]).unwrap();
    }
    {
        let mut store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
        assert_eq!(suggestion_and_reason(&store, "old"), (None, None));
        store
            .commit(at(), vec![suggested("new"), suggested("waiting")])
            .unwrap();
        store
            .commit(at2(), vec![answered("new", Some("あとで"))])
            .unwrap();
    }
    assert_eq!(
        number(&raw(&location), "SELECT min_reader FROM deck_compat"),
        i64::from(OLDEST_READER)
    );
    {
        let mut back =
            SqliteStore::create_up_to_version(location.clone(), BEFORE_SUGGESTION).unwrap();
        assert_eq!(back.state().unwrap().open_attention.len(), 1);
        back.commit(at(), vec![plain("from-old")]).unwrap();
        back.commit(at2(), vec![answered("from-old", None)])
            .unwrap();
    }
    let store = SqliteStore::open(location).unwrap();
    let kept = Some(suggestion);
    assert_eq!(suggestion_and_reason(&store, "old"), (None, None));
    assert_eq!(suggestion_and_reason(&store, "from-old"), (None, None));
    assert_eq!(
        suggestion_and_reason(&store, "new"),
        (kept.clone(), Some("あとで".to_string()))
    );
    assert_eq!(suggestion_and_reason(&store, "waiting"), (kept, None));
    assert_eq!(store.state().unwrap().open_attention.len(), 1);
}

/// V46（#90）が足す表。
const EXECUTOR_TABLES: [&str; 3] = ["approvals", "send_queue_marks", "executor_bindings"];

fn raw(location: &StoreLocation) -> rusqlite::Connection {
    rusqlite::Connection::open(&location.database).unwrap()
}

fn number(c: &rusqlite::Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn backups_in(location: &StoreLocation) -> Vec<std::path::PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(&location.backup_dir)
        .map(|dir| dir.map(|entry| entry.unwrap().path()).collect())
        .unwrap_or_default();
    found.sort();
    found
}

/// 利用者の発言1つを、`origin` を知らない版（V44 まで）と同じ形で足す。
fn queue_like_an_old_version(c: &rusqlite::Connection, id: &str) {
    c.execute(
        "INSERT INTO send_queue(id, target_kind, target, text, queued_at)
         VALUES (?1, 'session', 's', '続けて', 0)",
        [id],
    )
    .unwrap();
}

fn queued(c: &rusqlite::Connection) -> Vec<String> {
    let mut statement = c.prepare("SELECT id FROM send_queue ORDER BY seq").unwrap();
    let rows = statement.query_map([], |r| r.get(0)).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

/// 途中の版 `version` までの保存先に、企画と順番待ちの発言を入れる（V44 からは、開いている判断待ちも。今の
/// コードは、それより前の版の判断待ちを書けない）。
fn store_with_work(location: &StoreLocation, version: usize) {
    let mut store = SqliteStore::create_up_to_version(location.clone(), version).unwrap();
    let mut events = vec![project()];
    if version >= BEFORE_BOT_CONTROL {
        events.push(DeckEvent::AttentionOpened(open_decision("a1")));
    }
    store.commit(at(), events).unwrap();
    queue_like_an_old_version(&raw(location), "m1");
}

/// 出来事・企画・開いている判断待ち・順番待ちの発言。今のコードが読めない古い版でも比べられるよう、表から読む。
fn work_in(location: &StoreLocation) -> Vec<String> {
    let c = raw(location);
    let mut statement = c
        .prepare(
            "SELECT 'event ' || rev || ' ' || at || ' ' || kind FROM events
             UNION ALL SELECT 'project ' || p.id || ' ' || v.name
                 FROM projects p JOIN project_versions v ON v.rev = p.rev
             UNION ALL SELECT 'attention ' || id || ' ' || status || ' ' || ask FROM attention
             UNION ALL SELECT 'queued ' || seq || ' ' || id || ' ' || text FROM send_queue
             ORDER BY 1",
        )
        .unwrap();
    let rows = statement.query_map([], |r| r.get(0)).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

/// #90: 前の版（直前の V45 と、もっと古い V36）の保存先を開くと、Codex のための表が空で足され、既存のデータは
/// 残る。読める最も古い版は上げない。移行の前の写しが1つでき、前の版のまま開ける。
#[test]
fn older_stores_gain_the_executor_tables_and_keep_existing_data() {
    for version in [BEFORE_EXECUTOR_TABLES, 36] {
        let dir = tempfile::tempdir().unwrap();
        let location = temp_location(&dir);
        store_with_work(&location, version);
        let before = work_in(&location);

        let store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
        assert_eq!(store.state().unwrap().projects.len(), 1);
        drop(store);
        assert_eq!(work_in(&location), before);
        let c = raw(&location);
        for table in EXECUTOR_TABLES {
            assert_eq!(number(&c, &format!("SELECT count(*) FROM {table}")), 0);
            // 前の版の削除が、知らない表の制約で失敗しない。
            let keys = format!("SELECT count(*) FROM pragma_foreign_key_list('{table}')");
            assert_eq!(number(&c, &keys), 0, "{table}");
        }
        let floor = number(&c, "SELECT min_reader FROM deck_compat");
        assert_eq!(floor, i64::from(OLDEST_READER));

        let copies = backups_in(&location);
        assert_eq!(copies.len(), 1, "{copies:?}");
        let name = copies[0].file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(&format!("deck-v{version}-")), "{name}");
        let copy = StoreLocation {
            database: copies[0].clone(),
            backup_dir: dir.path().join("unused"),
        };
        let old = SqliteStore::create_up_to_version(copy.clone(), version).unwrap();
        assert_eq!(old.schema_version().unwrap(), SchemaVersion(version as u32));
        assert_eq!(work_in(&copy), before);
    }
}

/// #90: 守りを知らない版は、前の Codex が残っているかもしれない間だけ保存先を開けない。移行は、行を変えない。
#[test]
fn older_versions_stay_out_only_while_a_folder_is_guarded() {
    use deck_store::ExecutorStore;
    let dir = tempfile::tempdir().unwrap();
    let location = temp_location(&dir);
    store_with_work(&location, BEFORE_EXECUTOR_GUARD);
    raw(&location)
        .execute_batch(
            "INSERT INTO executor_bindings VALUES
                 ('s', 'codex', 'h', 1, 'g', 'live', '/w', NULL, '/c', 'x', 'p', '1', '{}',
                  NULL, 0, 0);",
        )
        .unwrap();
    let before = work_in(&location);
    let old = |version| SqliteStore::create_up_to_version(location.clone(), version);
    {
        let mut store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
        assert_eq!(store.live_executors().unwrap().len(), 1);
        assert_eq!(store.refresh_min_reader(at()).unwrap(), GUARD_READER);
    }
    assert_eq!(work_in(&location), before);
    for version in [BEFORE_EXECUTOR_GUARD, BEFORE_EXECUTOR_TABLES, 36] {
        assert!(old(version).is_err(), "V{version} が開いた");
    }
    {
        let mut store = SqliteStore::open(location.clone()).unwrap();
        store.set_bot_reader_rule(|_, _| false);
        let id = SessionId("s".into());
        store.reclaim_executor(at2(), &id, "g", "x", &[]).unwrap();
    }
    for version in [BEFORE_EXECUTOR_GUARD, BEFORE_EXECUTOR_TABLES, 36] {
        let store = old(version).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    }
}

/// #90: Codex のための表に行がある保存先を、前の版（V45 までと V36 まで）で開いて読み書きできる。前の版は印の
/// 付いた発言も消せる。新しい版に戻すと、前の版の書き込みも、足した表の行も残っている。
#[test]
fn a_store_with_executor_rows_stays_open_to_older_versions() {
    for version in [BEFORE_EXECUTOR_TABLES, 36] {
        let dir = tempfile::tempdir().unwrap();
        let location = temp_location(&dir);
        store_with_work(&location, version);
        drop(SqliteStore::open(location.clone()).unwrap());
        raw(&location)
            .execute_batch(
                "INSERT INTO bot_outbox
                     (id, target_kind, target, repos, text, queued_at, state, after_seq)
                     VALUES ('b1', 'session', 's', '', '続けて', 0, 'waiting', 0);
                 INSERT INTO approvals VALUES
                     ('a1', 'codex', 's', 'g', 'f', '[\"deny\"]', NULL, NULL, NULL, NULL, 0, 0);
                 INSERT INTO send_queue_marks VALUES
                     ('send_queue', 'm1', 'unknown', 'g', 't1', NULL, 0),
                     ('bot_outbox', 'b1', 'rejected', 'g', 't2', NULL, 0);
                 INSERT INTO executor_bindings VALUES
                     ('s', 'codex', 'h', 1, 'g', 'live', '/w', NULL, '/c', 'x', 'p', '1', '{}',
                      NULL, 0, 0);",
            )
            .unwrap();

        let after = {
            let mut old = SqliteStore::create_up_to_version(location.clone(), version).unwrap();
            assert_eq!(old.schema_version().unwrap(), SchemaVersion(LATEST));
            assert_eq!(old.state().unwrap().projects.len(), 1);
            old.commit(at2(), vec![DeckEvent::AttentionOpened(open_decision("a2"))])
                .unwrap();
            old.state().unwrap()
        };
        let c = raw(&location);
        c.pragma_update(None, "foreign_keys", true).unwrap();
        c.execute_batch("DELETE FROM send_queue WHERE id = 'm1'; DELETE FROM bot_outbox;")
            .unwrap();
        queue_like_an_old_version(&c, "m2");
        drop(c);

        let store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
        assert_eq!(store.state().unwrap(), after);
        let c = raw(&location);
        assert_eq!(queued(&c), ["m2"]);
        assert_eq!(number(&c, "SELECT count(*) FROM approvals"), 1);
        assert_eq!(number(&c, "SELECT count(*) FROM send_queue_marks"), 2);
        assert_eq!(number(&c, "SELECT count(*) FROM executor_bindings"), 1);
    }
}

/// #90: 移行の途中（表を1つ・2つ・3つ作った所）で落ちた保存先を開くと、巻き戻ってから移行し直す。落ちた時点の
/// ファイルは、確定する前の本体と `-journal` を写し取って作る。
#[test]
fn a_store_that_stopped_in_the_middle_of_the_migration_is_migrated_on_the_next_open() {
    // 移行の SQL は、できあがった保存先に残っている定義から取る。
    let made = tempfile::tempdir().unwrap();
    let made = temp_location(&made);
    drop(SqliteStore::open(made.clone()).unwrap());
    let statements: Vec<String> = EXECUTOR_TABLES
        .iter()
        .map(|table| {
            let sql = "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1";
            raw(&made).query_row(sql, [table], |r| r.get(0)).unwrap()
        })
        .collect();

    for done in 1..=statements.len() {
        let dir = tempfile::tempdir().unwrap();
        let location = temp_location(&dir);
        store_with_work(&location, BEFORE_EXECUTOR_TABLES);
        let before = work_in(&location);
        let whole = std::fs::read(&location.database).unwrap();

        let stopped_dir = tempfile::tempdir().unwrap();
        let stopped = temp_location(&stopped_dir);
        let journal = |location: &StoreLocation| {
            let mut name = location.database.clone().into_os_string();
            name.push("-journal");
            std::path::PathBuf::from(name)
        };
        {
            let mut c = raw(&location);
            // 確定の前に、変えたページを本体へ書かせる。
            c.pragma_update(None, "cache_size", 1).unwrap();
            let tx = c.transaction().unwrap();
            for sql in &statements[..done] {
                tx.execute_batch(sql).unwrap();
            }
            std::fs::copy(&location.database, &stopped.database).unwrap();
            std::fs::copy(journal(&location), journal(&stopped)).unwrap();
        }
        let torn = std::fs::read(&stopped.database).unwrap();
        assert_ne!(torn[..whole.len()], whole[..], "本体が途中まで変わっている");
        let head = std::fs::read(journal(&stopped)).unwrap();
        assert_ne!(head[..8], [0; 8], "巻き戻しの記録がある");

        let store = SqliteStore::open(stopped.clone()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
        assert_eq!(store.state().unwrap().open_attention.len(), 1);
        assert_eq!(work_in(&stopped), before);
        // 移行の前の写しは、落ちる前の中身。
        let copies = backups_in(&stopped);
        assert_eq!(copies.len(), 1, "{copies:?}");
        let copy = StoreLocation {
            database: copies[0].clone(),
            backup_dir: stopped_dir.path().join("unused"),
        };
        for table in EXECUTOR_TABLES {
            assert_eq!(tables_starting_with(&copy, table), 0, "{table}");
        }
        assert_eq!(work_in(&copy), before);
    }
}

/// #90: いくつもの移行を続けて当てる途中（V41 まで確定した所）で落ちた保存先を開くと、残りだけを当てる。
#[test]
fn a_store_that_stopped_between_migrations_goes_on_from_there() {
    let dir = tempfile::tempdir().unwrap();
    let location = temp_location(&dir);
    store_with_work(&location, 36);
    let before = work_in(&location);
    drop(SqliteStore::create_up_to_version(location.clone(), 41).unwrap());
    let store = SqliteStore::open(location.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SchemaVersion(LATEST));
    assert_eq!(work_in(&location), before);
    let names: Vec<String> = backups_in(&location)
        .iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap()[..9].to_owned())
        .collect();
    assert_eq!(names, ["deck-v36-", "deck-v41-"]);
}

/// #90: 入ったあとは直せない制約。同じ thread を2つのセッションに結べない（準備の前は空でよい）。発言の印は、
/// 表が違えば同じ ID を持てる。鍵は空にできない。
#[test]
fn the_executor_tables_keep_their_keys() {
    let dir = tempfile::tempdir().unwrap();
    let location = temp_location(&dir);
    drop(SqliteStore::open(location.clone()).unwrap());
    let c = raw(&location);
    let bind = |session: Option<&str>, thread: Option<&str>| {
        c.execute(
            "INSERT INTO executor_bindings VALUES
                 (?1, 'codex', 'h', 1, 'g', 'live', '/w', NULL, '/c', 'x', 'p', '1', '{}', ?2, 0, 0)",
            rusqlite::params![session, thread],
        )
    };
    bind(Some("s1"), None).unwrap();
    bind(Some("s2"), None).unwrap();
    bind(Some("s3"), Some("t")).unwrap();
    assert!(bind(Some("s4"), Some("t")).is_err(), "同じ thread");
    assert!(bind(Some("s1"), Some("t1")).is_err(), "同じセッション");
    assert!(bind(None, None).is_err(), "空のセッション");

    let mark = |queue: &str, message: &str| {
        c.execute(
            "INSERT INTO send_queue_marks VALUES (?1, ?2, 'sending', 'g', 't', NULL, 0)",
            [queue, message],
        )
    };
    mark("send_queue", "m").unwrap();
    mark("bot_outbox", "m").unwrap();
    assert!(mark("send_queue", "m").is_err(), "同じ発言");

    let approve = |attention: Option<&str>| {
        c.execute(
            "INSERT INTO approvals VALUES
                 (?1, 'codex', 's', 'g', 'f', '[]', NULL, NULL, NULL, NULL, 0, 0)",
            [attention],
        )
    };
    approve(Some("a")).unwrap();
    assert!(approve(Some("a")).is_err(), "同じ判断待ち");
    assert!(approve(None).is_err(), "空の判断待ち");
}

/// 本番にかかわるかの申告（`touches_main`）と、確認の時の作業フォルダ（`cwd`）がない版の保存先にある
/// 判断待ちは、どちらも「分からない」（`None`）として読む（#3129）。
#[test]
fn a_permission_saved_by_an_older_store_has_no_working_folder_and_no_production_mark() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let mut item = open_decision("a1");
    item.kind = AttentionKind::Permission;
    item.permission = Some(PermissionRequest {
        request_id: "r1".into(),
        tool_name: "Bash".into(),
        tool_use_id: None,
        block_id: None,
        input_preview: "{\"command\":\"git push origin feature/x\"}".into(),
        truncation: None,
        blocked_path: None,
        cwd: None,
        approval: None,
    });
    {
        let mut store = SqliteStore::create_up_to_version(location.clone(), 41).unwrap();
        store
            .commit(at(), vec![project(), DeckEvent::AttentionOpened(item)])
            .unwrap();
    }

    let store = SqliteStore::open(location).unwrap();
    let open = store.state().unwrap().open_attention;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].touches_main, None);
    assert_eq!(open[0].permission.as_ref().unwrap().cwd, None);
}
