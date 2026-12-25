//! 起こす前の予約と、作業フォルダの守りの行（#90）。指定のないものは、SQLite と試験用の両方で同じ結果を見る。

use std::path::Path;
use std::sync::Barrier;

use deck_api::*;
use deck_store::fake::MemoryStore;
use deck_store::{
    Attempt, BotControlCommit, BotTable, DeckStore, ExecutorBinding, ExecutorGuard, ExecutorStore,
    MarkState, MessageMark, MessageQueue, MessageRef, NewBotMessage, NewExecutorBinding,
    NewMessage, QueueTarget, QueuedRecord, Reserved, SessionReservation, SqliteStore, StoreError,
    StoreLocation,
};

fn at(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
}

fn location(dir: &Path) -> StoreLocation {
    StoreLocation {
        database: dir.join("deck.sqlite3"),
        backup_dir: dir.join("backups"),
    }
}

fn sqlite(dir: &Path) -> SqliteStore {
    SqliteStore::open(location(dir)).unwrap()
}

fn raw(dir: &Path, sql: &str) {
    let connection = rusqlite::Connection::open(dir.join("deck.sqlite3")).unwrap();
    connection.execute_batch(sql).unwrap();
}

/// SQLite と試験用に、同じ試験を当てる。起動の記録は1つ（番号は1）。
fn both(check: impl Fn(&mut dyn DeckStore)) {
    let dir = tempfile::tempdir().unwrap();
    for store in [
        &mut sqlite(dir.path()) as &mut dyn DeckStore,
        &mut MemoryStore::default(),
    ] {
        boot(store);
        check(store);
    }
}

fn boot(store: &mut dyn DeckStore) -> u64 {
    store.bot_boot_open(at(0), &|n| n.to_string()).unwrap()
}

fn id(name: &str) -> SessionId {
    SessionId(name.into())
}

fn key(name: &str) -> IdempotencyKey {
    IdempotencyKey(name.into())
}

fn session(name: &str, state: SessionState) -> AgentSession {
    let mut session: AgentSession = serde_json::from_value(serde_json::json!({
        "id": name, "provider": "codex", "ownership": { "kind": "owned", "data": { "pid": 7 } },
        "state": "idle", "freshness": "fresh", "host": "h",
    }))
    .unwrap();
    session.state = state;
    session
}

fn record(name: &str, state: SessionState) -> DeckEvent {
    DeckEvent::SessionUpdated(session(name, state))
}

fn bound(name: &str) -> WorkBinding {
    WorkBinding {
        session: id(name),
        target: BindingTarget::Project(ProjectId("p".into())),
    }
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

fn binding(name: &str) -> NewExecutorBinding {
    NewExecutorBinding {
        session: id(name),
        route: "codex".into(),
        host_id: "h".into(),
        service_boot: 1,
        generation: format!("g-{name}"),
        workdir: "/w".into(),
        worktree: Some("/w/tree".into()),
        codex_home: "/c".into(),
        codex_home_hash: "hash".into(),
        profile: "p".into(),
        profile_version: "3".into(),
        permission_limit: "{\"net\":false}".into(),
    }
}

fn user_message(name: &str) -> NewMessage {
    NewMessage::User(QueuedRecord {
        id: QueuedMessageId(format!("m-{name}")),
        target: QueueTarget::Session(id(name)),
        text: "はじめて".into(),
        queued_at: at(0),
    })
}

fn bot_message(name: &str) -> NewMessage {
    NewMessage::Bot(NewBotMessage {
        id: QueuedMessageId(format!("m-{name}")),
        target: QueueTarget::Session(id(name)),
        repos: vec![repo()],
        text: "はじめて".into(),
        queued_at: at(0),
    })
}

/// 利用者の会話の予約。
fn by_user(name: &str) -> SessionReservation {
    SessionReservation {
        binding: binding(name),
        events: vec![
            record(name, SessionState::Idle),
            DeckEvent::BindingAdded(bound(name)),
        ],
        origin: None,
        first: Some(user_message(name)),
    }
}

/// bot が起こす会話の予約。
fn by_bot(name: &str) -> SessionReservation {
    SessionReservation {
        origin: Some("{\"by\":\"bot\"}".into()),
        first: Some(bot_message(name)),
        ..by_user(name)
    }
}

/// 応答は、保存した後のセッションの JSON。
fn reserve(
    store: &mut dyn DeckStore,
    secs: i64,
    reservation: &SessionReservation,
    key: Option<&IdempotencyKey>,
) -> Result<Reserved, StoreError> {
    store.reserve_session(at(secs), reservation, key, &mut |session| {
        Ok(serde_json::to_string(session).unwrap())
    })
}

fn conflict<T: std::fmt::Debug>(result: Result<T, StoreError>, what: &str) {
    assert!(
        matches!(result, Err(StoreError::Conflict(_))),
        "{what}: {result:?}"
    );
}

/// 利用者の発言。`r`・`s`・`t` 宛てだけを見る。
fn queued(store: &dyn DeckStore) -> Vec<QueuedRecord> {
    let of = |name| store.queued_messages(&QueueTarget::Session(id(name)));
    ["r", "s", "t"].map(|name| of(name).unwrap()).concat()
}

fn marks(store: &dyn DeckStore) -> Vec<(MessageRef, MessageMark)> {
    let of = |name| store.message_marks(&QueueTarget::Session(id(name)));
    ["r", "s", "t"].map(|name| of(name).unwrap()).concat()
}

/// 予約が変えるもの全部。
fn look(store: &dyn DeckStore) -> impl PartialEq + std::fmt::Debug + use<> {
    (
        store.state().unwrap(),
        store.live_executors().unwrap(),
        store.bot_docs(BotTable::SessionOrigins).unwrap(),
        queued(store),
        store.bot_messages().unwrap(),
        store.idempotent_response(&key("k")).unwrap(),
        marks(store),
    )
}

fn live(name: &str, thread: Option<&str>) -> ExecutorBinding {
    ExecutorBinding {
        binding: binding(name),
        guard: ExecutorGuard::Live,
        thread: thread.map(Into::into),
    }
}

#[test]
fn a_reservation_leaves_everything_in_one_write() {
    for bot in [false, true] {
        for first in [false, true] {
            both(|store| {
                let mut new = if bot { by_bot("s") } else { by_user("s") };
                if !first {
                    new.first = None;
                }
                let before = store.state().unwrap().rev;
                let done = reserve(store, 5, &new, Some(&key("k"))).unwrap();
                let rev = Rev(before.0 + 2);
                assert_eq!(done, Reserved::Reserved { rev, count: 2 });

                let state = store.state().unwrap();
                assert_eq!(state.rev, rev);
                let mut saved = session("s", SessionState::Idle);
                saved.started_at = Some(at(5));
                assert_eq!(state.sessions, [saved.clone()]);
                assert_eq!(state.bindings, [bound("s")]);
                assert_eq!(
                    store.executor_binding(&id("s")).unwrap(),
                    Some(live("s", None))
                );
                assert_eq!(store.live_executors().unwrap(), [live("s", None)]);
                let origin = store.bot_doc(BotTable::SessionOrigins, "s").unwrap();
                assert_eq!(origin, new.origin);
                // 応答は、保存した後の形から作る。
                let response = store.idempotent_response(&key("k")).unwrap();
                assert_eq!(response, Some(serde_json::to_string(&saved).unwrap()));

                let users: Vec<_> = queued(store);
                let bots: Vec<_> = store.bot_messages().unwrap();
                match new.first {
                    Some(NewMessage::User(record)) => {
                        assert_eq!((users, bots.len()), (vec![record], 0));
                    }
                    // 対象のリポジトリも残る。
                    Some(NewMessage::Bot(message)) => {
                        assert_eq!((users.len(), &bots[0].message), (0, &message));
                    }
                    None => assert_eq!((users.len(), bots.len()), (0, 0)),
                }
                assert_eq!(marks(store), []);
            });
        }
    }
}

#[test]
fn a_reservation_without_a_key_makes_no_response() {
    both(|store| {
        let done = store.reserve_session(at(1), &by_user("s"), None, &mut |_| {
            panic!("鍵がなければ応答は要らない")
        });
        assert!(matches!(done, Ok(Reserved::Reserved { count: 2, .. })));
    });
}

#[test]
fn a_known_key_reserves_nothing() {
    both(|store| {
        reserve(store, 1, &by_user("s"), Some(&key("k"))).unwrap();
        let response = store.idempotent_response(&key("k")).unwrap().unwrap();
        let check = |store: &mut dyn DeckStore| {
            let before = look(store);
            // 予約してよい形かより先に見る。
            for new in [by_user("s"), by_bot("t"), {
                let mut bad = by_user("t");
                bad.events.clear();
                bad
            }] {
                let again = store.reserve_session(at(2), &new, Some(&key("k")), &mut |_| {
                    panic!("前の応答を返す")
                });
                assert_eq!(again.unwrap(), Reserved::KeyKnown(response.clone()));
            }
            assert_eq!(look(store), before);
        };
        check(store);
        let ended = [record("s", SessionState::Failed)];
        let closed = store.reclaim_executor(at(3), &id("s"), "g-s", "x", &ended);
        assert!(closed.unwrap().is_some());
        boot(store);
        check(store);
    });
}

fn attention() -> AttentionItem {
    serde_json::from_value(serde_json::json!({
        "id": "a", "kind": "permission", "status": "open", "ask": "x", "options": [],
        "multi_select": false, "session": "s", "created_at": "2026-12-01T00:00:00Z",
        "on_timeout": "cancel",
        "permission": { "request_id": "r", "tool_name": "command", "input_preview": "ls" },
    }))
    .unwrap()
}

#[test]
fn a_reservation_of_the_wrong_shape_is_refused() {
    type Break = (&'static str, bool, fn(&mut SessionReservation));
    let broken: [Break; 13] = [
        ("記録がない", false, |r| {
            r.events.remove(0);
        }),
        ("記録が2つ", false, |r| {
            r.events.push(record("s", SessionState::Working));
        }),
        ("終わった", false, |r| {
            r.events[0] = record("s", SessionState::Done)
        }),
        ("失敗した", false, |r| {
            r.events[0] = record("s", SessionState::Failed)
        }),
        ("ほかのセッションの記録だけ", false, |r| {
            r.events[0] = record("t", SessionState::Idle);
        }),
        ("ほかのセッションの記録も", false, |r| {
            r.events.push(record("t", SessionState::Idle));
        }),
        ("ほかの紐づけ", false, |r| {
            r.events.push(DeckEvent::BindingAdded(bound("t")));
        }),
        ("ほかの紐づけを外す", false, |r| {
            r.events.push(DeckEvent::BindingRemoved(bound("t")));
        }),
        ("判断待ち", false, |r| {
            r.events.push(DeckEvent::AttentionOpened(attention()));
        }),
        ("ほかへの発言", false, |r| {
            r.first = Some(user_message("t"))
        }),
        ("bot の発言に起動元がない", true, |r| {
            r.origin = None
        }),
        ("起動元があるのに利用者の発言", true, |r| {
            r.first = Some(user_message("s"));
        }),
        ("利用者の会話に bot の発言", false, |r| {
            r.first = Some(bot_message("s"))
        }),
    ];
    both(|store| {
        let before = look(store);
        for (what, bot, change) in &broken {
            let mut new = if *bot { by_bot("s") } else { by_user("s") };
            change(&mut new);
            conflict(reserve(store, 1, &new, Some(&key("k"))), what);
            assert_eq!(look(store), before, "{what}");
        }
    });
}

/// 前の起動の番号で守ると、次の起動が「もう終わった」と読んで守りを解く。
#[test]
fn only_the_newest_boot_reserves() {
    both(|store| {
        boot(store);
        let before = look(store);
        for (service_boot, fits) in [(0, false), (1, false), (3, false), (2, true)] {
            let mut new = by_user("s");
            new.binding.service_boot = service_boot;
            let done = reserve(store, 1, &new, None);
            assert_eq!(done.is_ok(), fits, "{service_boot}");
            if !fits {
                conflict(done, "起動の番号");
                assert_eq!(look(store), before);
            }
        }
    });
    // 起動の記録が1つもない。
    let dir = tempfile::tempdir().unwrap();
    for store in [
        &mut sqlite(dir.path()) as &mut dyn DeckStore,
        &mut MemoryStore::default(),
    ] {
        for service_boot in [0, 1] {
            let mut new = by_user("s");
            new.binding.service_boot = service_boot;
            conflict(reserve(store, 1, &new, None), "起動の記録がない");
        }
    }
}

#[test]
fn a_session_that_exists_is_not_reserved_again() {
    both(|store| {
        let known = vec![record("known", SessionState::Working)];
        store.commit(at(0), known).unwrap();
        reserve(store, 1, &by_user("live"), None).unwrap();
        reserve(store, 1, &by_user("closed"), None).unwrap();
        let ended = [record("closed", SessionState::Failed)];
        let closed = store.reclaim_executor(at(2), &id("closed"), "g-closed", "x", &ended);
        assert!(closed.unwrap().is_some());
        let origin = BotControlCommit {
            at: at(2),
            expected_revision: 0,
            control: None,
            audit: Vec::new(),
            docs: vec![(BotTable::SessionOrigins, "origin".into(), "{}".into())],
            remove: Vec::new(),
            boots: Vec::new(),
        };
        store.bot_control_commit(&origin).unwrap();
        let before = look(store);
        for name in ["known", "live", "closed", "origin"] {
            for mut new in [by_user(name), by_bot(name)] {
                new.binding.generation = "g2".into();
                conflict(reserve(store, 3, &new, Some(&key("k"))), name);
            }
        }
        assert_eq!(look(store), before);
    });
}

/// どの表に書けなくても、何も残らない。直れば同じ鍵で予約でき、時刻は新しいほうになる。
#[test]
fn a_failure_on_the_way_leaves_nothing() {
    for (table, bot) in [
        ("events", false),
        ("sessions", false),
        ("executor_bindings", false),
        ("bot_session_origins", true),
        ("send_queue", false),
        ("bot_outbox", true),
        ("idempotency", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = sqlite(dir.path());
        boot(&mut store);
        let new = if bot { by_bot("s") } else { by_user("s") };
        let before = look(&store);
        let broken = format!(
            "CREATE TRIGGER broken BEFORE INSERT ON {table}
             BEGIN SELECT RAISE(ABORT, 'x'); END;"
        );
        raw(dir.path(), &broken);
        let failed = reserve(&mut store, 1, &new, Some(&key("k")));
        assert!(
            matches!(failed, Err(StoreError::Io(_))),
            "{table}: {failed:?}"
        );
        assert_eq!(look(&store), before, "{table}");
        raw(dir.path(), "DROP TRIGGER broken;");
        retried(&mut store, &new);
    }
    both(|store| {
        let before = look(store);
        let failed = store.reserve_session(at(1), &by_bot("s"), Some(&key("k")), &mut |_| {
            Err(StoreError::Io("x".into()))
        });
        assert!(matches!(failed, Err(StoreError::Io(_))));
        assert_eq!(look(store), before);
        retried(store, &by_bot("s"));
    });
    let mut memory = MemoryStore::default();
    boot(&mut memory);
    let before = look(&memory);
    memory
        .fail_keyed_writes
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let failed = reserve(&mut memory, 1, &by_user("s"), Some(&key("k")));
    assert!(matches!(failed, Err(StoreError::Io(_))));
    assert_eq!(look(&memory), before);
}

fn retried(store: &mut dyn DeckStore, new: &SessionReservation) {
    let done = reserve(store, 60, new, Some(&key("k"))).unwrap();
    assert!(matches!(done, Reserved::Reserved { .. }));
    let started = store.state().unwrap().sessions[0].started_at;
    assert_eq!(started, Some(at(60)));
    let response = store.idempotent_response(&key("k")).unwrap().unwrap();
    let answered: AgentSession = serde_json::from_str(&response).unwrap();
    assert_eq!(answered.started_at, Some(at(60)));
}

#[test]
fn the_thread_is_kept_once_for_the_reserved_generation() {
    both(|store| {
        reserve(store, 1, &by_user("s"), None).unwrap();
        reserve(store, 1, &by_user("t"), None).unwrap();
        let rev = store.state().unwrap().rev;
        let mut keep = |name: &str, generation: &str, thread: &str| {
            store.keep_thread(at(2), &id(name), generation, thread)
        };
        assert!(!keep("none", "g-s", "1").unwrap());
        assert!(!keep("s", "g-t", "1").unwrap());
        assert!(keep("s", "g-s", "1").unwrap());
        assert!(keep("s", "g-s", "1").unwrap());
        assert!(!keep("s", "g-s", "2").unwrap());
        conflict(keep("t", "g-t", "1"), "ほかのセッションの ID");
        assert_eq!(
            store.live_executors().unwrap(),
            [live("s", Some("1")), live("t", None)]
        );
        assert_eq!(store.state().unwrap().rev, rev);
        for name in ["s", "t"] {
            let done = store.reclaim_executor(at(3), &id(name), &format!("g-{name}"), "x", &[]);
            assert!(done.unwrap().is_some());
            let again = store.keep_thread(at(4), &id(name), &format!("g-{name}"), "1");
            assert!(!again.unwrap(), "{name}");
        }
        let kept = store.executor_binding(&id("s")).unwrap().unwrap();
        assert_eq!(kept.thread.as_deref(), Some("1"));
    });
}

fn message_of(name: &str) -> MessageRef {
    MessageRef {
        queue: MessageQueue::User,
        id: QueuedMessageId(format!("m-{name}")),
    }
}

fn mark_of(store: &dyn DeckStore, name: &str) -> Option<(MarkState, Option<String>)> {
    let found = marks(store)
        .into_iter()
        .find(|(m, _)| *m == message_of(name))?;
    Some((found.1.state, found.1.reason))
}

/// 3つのセッションを予約し、最初の発言を渡しかける。`r` の発言は断られた。
fn three_sending(store: &mut dyn DeckStore) {
    for (name, generation) in [("s", "g"), ("r", "g"), ("t", "other")] {
        let mut new = by_user(name);
        new.binding.generation = generation.into();
        reserve(store, 1, &new, None).unwrap();
        let attempt = Attempt {
            generation: generation.into(),
            attempt: name.into(),
        };
        let started = store.start_message(at(2), &message_of(name), &attempt);
        assert!(started.unwrap().is_some());
        if name == "r" {
            let end = deck_store::MessageEnd::Rejected("だめ".into());
            assert!(
                store
                    .finish_message(at(2), &message_of(name), &attempt, &end)
                    .unwrap()
            );
        }
    }
}

#[test]
fn reclaiming_ends_the_guard_once_with_the_messages_and_the_session() {
    both(|store| {
        three_sending(store);
        let before = look(store);
        let failed = [record("s", SessionState::Failed)];
        for (name, generation) in [("s", "other"), ("none", "g")] {
            let done = store.reclaim_executor(at(3), &id(name), generation, "消えた", &failed);
            assert_eq!(done.unwrap(), None);
        }
        for (what, events) in [
            ("判断待ち", vec![DeckEvent::AttentionOpened(attention())]),
            ("ほかのセッション", vec![record("t", SessionState::Failed)]),
            ("ほかの紐づけ", vec![DeckEvent::BindingRemoved(bound("t"))]),
        ] {
            let refused = store.reclaim_executor(at(3), &id("s"), "g", "消えた", &events);
            conflict(refused, what);
        }
        assert_eq!(look(store), before);

        let rev = store.state().unwrap().rev;
        let done = store.reclaim_executor(at(3), &id("s"), "g", "消えた", &failed);
        assert_eq!(done.unwrap(), Some((Rev(rev.0 + 1), 1)));
        let sessions = store.state().unwrap().sessions;
        let ended = sessions.iter().find(|s| s.id == id("s")).unwrap();
        assert_eq!(ended.state, SessionState::Failed);
        assert_eq!(ended.started_at, Some(at(1)));
        let closed = store.executor_binding(&id("s")).unwrap().unwrap();
        assert_eq!(closed.guard, ExecutorGuard::Reclaimed);
        let live = store.live_executors().unwrap();
        let live: Vec<_> = live.iter().map(|e| e.binding.session.0.as_str()).collect();
        assert_eq!(live, ["r", "t"]);
        let unknown = Some((MarkState::Unknown, Some("消えた".into())));
        assert_eq!(mark_of(store, "s"), unknown);
        assert_eq!(
            mark_of(store, "r"),
            Some((MarkState::Rejected, Some("だめ".into())))
        );
        assert_eq!(mark_of(store, "t"), Some((MarkState::Sending, None)));

        let before = look(store);
        let again = store.reclaim_executor(at(4), &id("s"), "g", "二度目", &failed);
        assert_eq!(again.unwrap(), None);
        assert_eq!(look(store), before);
        // もう終わった記録になっていれば、出来事はなくてよい。
        let rev = store.state().unwrap().rev;
        let done = store.reclaim_executor(at(4), &id("t"), "other", "消えた", &[]);
        assert_eq!(done.unwrap(), Some((rev, 0)));
    });
}

#[test]
fn a_failure_while_reclaiming_keeps_the_guard() {
    for (on, table) in [
        ("UPDATE", "executor_bindings"),
        ("UPDATE", "send_queue_marks"),
        ("INSERT", "events"),
        ("INSERT", "session_versions"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = sqlite(dir.path());
        boot(&mut store);
        three_sending(&mut store);
        let before = look(&store);
        let broken = format!(
            "CREATE TRIGGER broken BEFORE {on} ON {table}
             BEGIN SELECT RAISE(ABORT, 'x'); END;"
        );
        raw(dir.path(), &broken);
        let failed = [record("s", SessionState::Failed)];
        let done = store.reclaim_executor(at(3), &id("s"), "g", "消えた", &failed);
        assert!(matches!(done, Err(StoreError::Io(_))), "{table}: {done:?}");
        assert_eq!(look(&store), before, "{table}");
        raw(dir.path(), "DROP TRIGGER broken;");
        let done = store.reclaim_executor(at(3), &id("s"), "g", "消えた", &failed);
        assert!(done.unwrap().is_some());
    }
}

/// 後の版が足した名前の守りは、守っているものとして読み、同じように終えられる。
#[test]
fn an_unknown_guard_still_guards() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    boot(&mut store);
    for name in ["b", "a"] {
        reserve(&mut store, 1, &by_user(name), None).unwrap();
    }
    raw(dir.path(), "UPDATE executor_bindings SET guard = 'future';");
    assert_eq!(
        store.live_executors().unwrap(),
        [live("b", None), live("a", None)]
    );
    assert!(store.keep_thread(at(2), &id("a"), "g-a", "1").unwrap());
    let done = store.reclaim_executor(at(2), &id("a"), "g-a", "x", &[]);
    assert!(done.unwrap().is_some());
    assert_eq!(store.live_executors().unwrap(), [live("b", None)]);
}

#[test]
fn a_reservation_survives_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    boot(&mut store);
    reserve(&mut store, 1, &by_bot("s"), Some(&key("k"))).unwrap();
    assert!(store.keep_thread(at(2), &id("s"), "g-s", "1").unwrap());
    let before = look(&store);
    drop(store);
    assert_eq!(look(&sqlite(dir.path())), before);
}

/// 表を足す前の版の形の保存先では、読む口は空で、書く口は断る。
#[test]
fn a_store_without_the_table_reads_empty_and_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStore::create_up_to_version(location(dir.path()), 45).unwrap();
    boot(&mut store);
    assert_eq!(store.executor_binding(&id("s")).unwrap(), None);
    assert_eq!(store.live_executors().unwrap(), []);
    conflict(reserve(&mut store, 1, &by_user("s"), None), "予約");
    conflict(store.keep_thread(at(1), &id("s"), "g-s", "1"), "会話の ID");
    conflict(
        store.reclaim_executor(at(1), &id("s"), "g-s", "x", &[]),
        "回収",
    );
    assert_eq!(store.state().unwrap().sessions, []);
}

/// 2つの接続から同時に、同じセッションか、同じ鍵で違うセッションを予約する。片方だけが通る。
#[test]
fn two_connections_never_reserve_the_same_thing() {
    for round in 0..40 {
        let same_key = round % 2 == 0;
        let dir = tempfile::tempdir().unwrap();
        boot(&mut sqlite(dir.path()));
        let gate = Barrier::new(2);
        let done: Vec<_> = std::thread::scope(|scope| {
            let runs: Vec<_> = ["a", "b"]
                .into_iter()
                .map(|name| {
                    let (dir, gate) = (dir.path(), &gate);
                    scope.spawn(move || {
                        let mut store = sqlite(dir);
                        let (new, key) = match same_key {
                            true => (by_user(name), key("k")),
                            false => (by_user("s"), key(name)),
                        };
                        gate.wait();
                        reserve(&mut store, 1, &new, Some(&key))
                    })
                })
                .collect();
            runs.into_iter().map(|run| run.join().unwrap()).collect()
        });
        let count = |fits: fn(&Result<Reserved, StoreError>) -> bool| {
            done.iter().filter(|done| fits(done)).count()
        };
        assert_eq!(
            count(|d| matches!(d, Ok(Reserved::Reserved { .. }))),
            1,
            "{done:?}"
        );
        let other = match same_key {
            true => count(|d| matches!(d, Ok(Reserved::KeyKnown(_)))),
            false => count(|d| matches!(d, Err(StoreError::Conflict(_)))),
        };
        assert_eq!(other, 1, "{done:?}");
        let store = sqlite(dir.path());
        assert_eq!(store.live_executors().unwrap().len(), 1);
        assert_eq!(store.state().unwrap().sessions.len(), 1);
    }
}
