//! 渡そうとした発言の印（#90）。指定のないものは、SQLite と試験用の両方で同じ結果を見る。

use std::path::Path;
use std::sync::atomic::Ordering;

use deck_api::*;
use deck_store::fake::MemoryStore;
use deck_store::{
    Accepted, Attempt, BotMessageState, BotOutboxStore, DeckStore, IdempotentResponse, MarkState,
    MessageEnd, MessageMark, MessageQueue, MessageRef, MessageStore, NewBotMessage, NewMessage,
    QueueTarget, QueuedRecord, Resent, SendQueueStore, SqliteStore, StoreError, StoreLocation,
    StoreWrite,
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

/// SQLite と試験用に、同じ試験を当てる。
fn both(check: impl Fn(&mut dyn DeckStore)) {
    let dir = tempfile::tempdir().unwrap();
    check(&mut sqlite(dir.path()));
    check(&mut MemoryStore::default());
}

fn to(session: &str) -> QueueTarget {
    QueueTarget::Session(SessionId(session.into()))
}

fn user(id: &str) -> MessageRef {
    MessageRef {
        queue: MessageQueue::User,
        id: QueuedMessageId(id.into()),
    }
}

fn bot(id: &str) -> MessageRef {
    MessageRef {
        queue: MessageQueue::Bot,
        ..user(id)
    }
}

/// 送り先 `session` への発言。本文は ID と同じ。
fn message(which: &MessageRef, session: &str) -> NewMessage {
    let id = which.id.clone();
    let (target, text, queued_at) = (to(session), id.0.clone(), at(0));
    match which.queue {
        MessageQueue::User => NewMessage::User(QueuedRecord {
            id,
            target,
            text,
            queued_at,
        }),
        MessageQueue::Bot => NewMessage::Bot(NewBotMessage {
            id,
            target,
            repos: vec![RepoRef {
                owner: "o".into(),
                name: "r".into(),
            }],
            text,
            queued_at,
        }),
    }
}

fn key(name: &str) -> IdempotentResponse {
    IdempotentResponse {
        key: IdempotencyKey(name.into()),
        response: format!("応答 {name}"),
    }
}

fn attempt(name: &str) -> Attempt {
    Attempt {
        generation: "g".into(),
        attempt: name.into(),
    }
}

fn session(store: &mut dyn DeckStore, id: &str, state: SessionState) {
    let mut session: AgentSession = serde_json::from_value(serde_json::json!({
        "id": id, "provider": "codex", "ownership": { "kind": "owned", "data": { "pid": 7 } },
        "state": "idle", "freshness": "fresh", "host": "h",
    }))
    .unwrap();
    session.state = state;
    let events = vec![DeckEvent::SessionUpdated(session)];
    store.commit(at(0), events).unwrap();
}

/// 発言を順に足す。
fn put(store: &mut dyn DeckStore, session: &str, messages: &[&MessageRef]) {
    for which in messages {
        let mut write = StoreWrite::default();
        match message(which, session) {
            NewMessage::User(record) => write.queue.push(record),
            NewMessage::Bot(message) => write.bot_queue.push(message),
        }
        store.write(at(0), write).unwrap();
    }
}

const STATES: [Option<MarkState>; 4] = [
    None,
    Some(MarkState::Sending),
    Some(MarkState::Rejected),
    Some(MarkState::Unknown),
];

/// 発言を足し、試み `a` で `state` の印を付ける。
fn put_marked(
    store: &mut dyn DeckStore,
    session: &str,
    which: &MessageRef,
    state: Option<MarkState>,
) {
    put(store, session, &[which]);
    let Some(state) = state else { return };
    let sent = store.start_message(at(1), which, &attempt("a")).unwrap();
    assert_eq!(sent, Some(message(which, session)));
    let end = match state {
        MarkState::Sending => return,
        MarkState::Rejected => MessageEnd::Rejected("busy".into()),
        MarkState::Unknown => MessageEnd::Unknown("timeout".into()),
    };
    let wrote = store.finish_message(at(2), which, &attempt("a"), &end);
    assert!(wrote.unwrap());
}

fn mark_of(store: &dyn DeckStore, session: &str, which: &MessageRef) -> Option<MessageMark> {
    let marks = store.message_marks(&to(session)).unwrap();
    marks.into_iter().find(|(m, _)| m == which).map(|(_, m)| m)
}

fn state_of(store: &dyn DeckStore, session: &str, which: &MessageRef) -> Option<MarkState> {
    mark_of(store, session, which).map(|mark| mark.state)
}

/// 残っている発言の本文。
fn text_of(store: &dyn DeckStore, which: &MessageRef) -> Option<String> {
    match which.queue {
        MessageQueue::User => store.queued_message(&which.id).unwrap().map(|r| r.text),
        MessageQueue::Bot => {
            let mut all = store.bot_messages().unwrap().into_iter();
            all.find(|m| m.message.id == which.id)
                .map(|m| m.message.text)
        }
    }
}

/// 今ある口で書き直す。
fn edit(store: &mut dyn DeckStore, which: &MessageRef, text: &str) -> Result<bool, StoreError> {
    match which.queue {
        MessageQueue::User => {
            let mut record = store.queued_message(&which.id)?.unwrap();
            record.text = text.into();
            store.put_queued_message(&record).map(|()| true)
        }
        MessageQueue::Bot => store.edit_bot_message(&which.id, text),
    }
}

/// 今ある口で消す。
fn remove(store: &mut dyn DeckStore, which: &MessageRef) -> Result<(), StoreError> {
    match which.queue {
        MessageQueue::User => store
            .remove_queued_message(&which.id)
            .map(|removed| assert!(removed)),
        MessageQueue::Bot => store.remove_bot_messages(std::slice::from_ref(&which.id)),
    }
}

fn is_conflict<T: std::fmt::Debug>(result: Result<T, StoreError>) {
    assert!(matches!(result, Err(StoreError::Conflict(_))), "{result:?}");
}

#[test]
fn a_message_is_accepted_once_for_its_key() {
    both(|store| {
        session(store, "s", SessionState::Working);
        let rev = store.state().unwrap().rev;
        for (which, given) in [
            (user("u1"), Some(key("k1"))),
            (user("u2"), None),
            (bot("b1"), Some(key("k2"))),
            (bot("b2"), None),
        ] {
            let sent = message(&which, "s");
            let accepted = store.accept_message(&sent, given.as_ref());
            assert_eq!(accepted.unwrap(), Accepted::Queued);
        }
        let users = store.queue_rows(&to("s")).unwrap();
        assert!(users.iter().all(|row| row.user));
        let names: Vec<_> = users.iter().map(|row| row.record.id.0.as_str()).collect();
        assert_eq!(names, ["u1", "u2"]);
        let bots = store.bot_messages_for(&to("s")).unwrap();
        assert_eq!(
            NewMessage::Bot(bots[0].message.clone()),
            message(&bot("b1"), "s")
        );
        assert_eq!(bots.len(), 2);
        assert_eq!(bots[0].after_seq, users[1].seq);
        assert_eq!(store.state().unwrap().rev, rev);

        // 送り直しは、間に終わっていても、違う発言が添えてあっても、前の応答を返す。
        session(store, "s", SessionState::Done);
        let again = store.accept_message(&message(&user("u3"), "s"), Some(&key("k1")));
        assert_eq!(again.unwrap(), Accepted::KeyKnown("応答 k1".into()));
        assert_eq!(store.queue_rows(&to("s")).unwrap(), users);
    });
}

#[test]
fn a_message_that_cannot_be_delivered_leaves_nothing() {
    both(|store| {
        session(store, "done", SessionState::Done);
        session(store, "failed", SessionState::Failed);
        for ended in ["done", "failed"] {
            let accepted = store.accept_message(&message(&user("u"), ended), Some(&key("k")));
            assert_eq!(accepted.unwrap(), Accepted::Ended);
        }
        let missing = store.accept_message(&message(&user("u"), "none"), Some(&key("k")));
        assert_eq!(missing, Err(StoreError::NotFound));
        let mut dot = message(&user("u"), "s");
        if let NewMessage::User(record) = &mut dot {
            record.target = QueueTarget::Coordinator(CoordinatorId("global".into()));
        }
        is_conflict(store.accept_message(&dot, Some(&key("k"))));
        // 同じ ID の発言がもうあれば、鍵も残らない。
        session(store, "s", SessionState::Idle);
        for which in [user("same"), bot("same")] {
            put(store, "s", &[&which]);
            let sent = message(&which, "s");
            store.accept_message(&sent, Some(&key("k"))).unwrap_err();
        }
        assert_eq!(store.queue_targets().unwrap(), [to("s")]);
        assert_eq!(store.bot_messages().unwrap().len(), 1);
        assert_eq!(store.idempotent_response(&key("k").key).unwrap(), None);
    });
}

#[test]
fn a_message_whose_key_cannot_be_kept_is_not_accepted() {
    let check = |store: &mut dyn DeckStore, fail: &dyn Fn(bool)| {
        session(store, "s", SessionState::Idle);
        for which in [user("u"), bot("b")] {
            let (sent, key) = (message(&which, "s"), key(&which.id.0));
            fail(true);
            store.accept_message(&sent, Some(&key)).unwrap_err();
            assert_eq!(text_of(store, &which), None);
            fail(false);
            let accepted = store.accept_message(&sent, Some(&key));
            assert_eq!(accepted.unwrap(), Accepted::Queued);
        }
        // もう一度送るときも同じ。印だけが外れることはない。
        put_marked(store, "s", &user("x"), Some(MarkState::Unknown));
        fail(true);
        store.resend_message(&user("x"), &key("r")).unwrap_err();
        assert_eq!(state_of(store, "s", &user("x")), Some(MarkState::Unknown));
        fail(false);
        let resent = store.resend_message(&user("x"), &key("r"));
        assert_eq!(resent.unwrap(), Resent::Ready);
    };
    let mut memory = MemoryStore::default();
    let flag = memory.fail_keyed_writes.clone();
    check(&mut memory, &|on| flag.store(on, Ordering::SeqCst));
    let dir = tempfile::tempdir().unwrap();
    check(&mut sqlite(dir.path()), &|on| {
        raw(
            dir.path(),
            match on {
                true => {
                    "CREATE TRIGGER broken BEFORE INSERT ON idempotency
                     BEGIN SELECT RAISE(ABORT, 'x'); END;"
                }
                false => "DROP TRIGGER broken;",
            },
        );
    });
}

#[test]
fn a_target_has_one_mark_at_a_time() {
    both(|store| {
        assert_eq!(
            store.start_message(at(1), &user("none"), &attempt("a")),
            Ok(None)
        );
        for state in [MarkState::Sending, MarkState::Rejected, MarkState::Unknown] {
            // 後ろの利用者の発言に印があれば、止めていた前の bot の発言が動けるようになっても渡さない。逆も同じ。
            for (n, first, marked) in [
                (0, bot("b"), user("u")),
                (1, user("u"), bot("b")),
                (2, user("u"), user("v")),
                (3, bot("b"), bot("c")),
            ] {
                let target = format!("{state:?}-{n}");
                let named = |which: &MessageRef| MessageRef {
                    queue: which.queue,
                    id: QueuedMessageId(format!("{target}-{}", which.id)),
                };
                let (first, marked) = (named(&first), named(&marked));
                put(store, &target, &[&first]);
                put_marked(store, &target, &marked, Some(state));
                for which in [&first, &marked] {
                    let sent = store.start_message(at(3), which, &attempt("b"));
                    assert_eq!(sent.unwrap(), None, "{target} {which:?}");
                }
                assert_eq!(state_of(store, &target, &first), None);
                let mark = mark_of(store, &target, &marked).unwrap();
                assert_eq!((mark.state, mark.attempt), (state, attempt("a")));
            }
        }
        // 同じ名前の統括への発言は、別の送り先。
        let dot = QueueTarget::Coordinator(CoordinatorId("same".into()));
        for which in [user("dot"), bot("dot")] {
            let mut write = StoreWrite::default();
            match message(&which, "same") {
                NewMessage::User(record) => write.queue.push(QueuedRecord {
                    target: dot.clone(),
                    ..record
                }),
                NewMessage::Bot(message) => write.bot_queue.push(NewBotMessage {
                    target: dot.clone(),
                    ..message
                }),
            }
            store.write(at(0), write).unwrap();
            assert!(store.message_marks(&dot).unwrap().is_empty());
            let sent = store.start_message(at(3), &which, &attempt("a")).unwrap();
            assert!(sent.is_some());
            assert!(store.message_marks(&to("same")).unwrap().is_empty());
            let end = MessageEnd::Accepted;
            store
                .finish_message(at(4), &which, &attempt("a"), &end)
                .unwrap();
        }
        // Claude の道で渡したか分からない bot の発言は、渡し始めない。
        for state in [BotMessageState::Sending, BotMessageState::Unknown] {
            let which = bot(&format!("{state:?}"));
            put(store, "claude", &[&which]);
            let ids = std::slice::from_ref(&which.id);
            store.mark_bot_messages(ids, state).unwrap();
            let sent = store.start_message(at(3), &which, &attempt("b"));
            assert_eq!(sent.unwrap(), None);
        }
    });
}

#[test]
fn the_message_to_hand_over_is_the_one_kept_now() {
    both(|store| {
        for which in [user("u"), bot("b")] {
            put(store, &which.id.0, &[&which]);
            edit(store, &which, "直した").unwrap();
            let sent = store.start_message(at(1), &which, &attempt("a"));
            let mut expected = message(&which, &which.id.0);
            match &mut expected {
                NewMessage::User(record) => record.text = "直した".into(),
                NewMessage::Bot(message) => message.text = "直した".into(),
            }
            assert_eq!(sent.unwrap(), Some(expected));
            let mark = mark_of(store, &which.id.0, &which).unwrap();
            assert_eq!(
                mark,
                MessageMark {
                    state: MarkState::Sending,
                    attempt: attempt("a"),
                    reason: None,
                    at: at(1),
                }
            );
        }
    });
}

#[test]
fn each_end_changes_only_the_marks_it_may() {
    let ends = [
        MessageEnd::Accepted,
        MessageEnd::Rejected("late".into()),
        MessageEnd::Unknown("late".into()),
    ];
    both(|store| {
        let rev = store.state().unwrap().rev;
        for which in [user("m"), bot("m")] {
            for state in STATES {
                for end in &ends {
                    put_marked(store, "s", &which, state);
                    let before = mark_of(store, "s", &which);
                    let wrote = store
                        .finish_message(at(5), &which, &attempt("a"), end)
                        .unwrap();
                    let after = mark_of(store, "s", &which);
                    let open = matches!(state, Some(MarkState::Sending | MarkState::Unknown));
                    let expected = match end {
                        MessageEnd::Accepted if open => {
                            assert!(wrote);
                            assert_eq!((text_of(store, &which), after), (None, None));
                            continue;
                        }
                        MessageEnd::Rejected(_) if open => Some(MarkState::Rejected),
                        MessageEnd::Unknown(_) if state == Some(MarkState::Sending) => {
                            Some(MarkState::Unknown)
                        }
                        _ => None,
                    };
                    assert_eq!(wrote, expected.is_some(), "{state:?} {end:?}");
                    match expected {
                        Some(state) => {
                            let after = after.unwrap();
                            assert_eq!((after.state, after.at), (state, at(5)));
                            assert_eq!(after.reason.as_deref(), Some("late"));
                            assert_eq!(after.attempt, attempt("a"));
                        }
                        None => assert_eq!(after, before),
                    }
                    assert_eq!(text_of(store, &which).as_deref(), Some("m"));
                    if state_of(store, "s", &which) == Some(MarkState::Sending) {
                        panic!("終わったのに返事を待っている");
                    }
                    remove(store, &which).unwrap();
                }
            }
        }
        assert_eq!(store.state().unwrap().rev, rev);
    });
}

#[test]
fn an_answer_to_another_attempt_changes_nothing() {
    both(|store| {
        // 同じ ID の発言が、もう一方の表にもある。
        put_marked(store, "s", &user("m"), Some(MarkState::Sending));
        put(store, "other", &[&bot("m")]);
        let other_generation = Attempt {
            generation: "old".into(),
            ..attempt("a")
        };
        for (which, attempt) in [
            (bot("m"), attempt("a")),
            (user("none"), attempt("a")),
            (user("m"), attempt("b")),
            (user("m"), other_generation),
        ] {
            for end in [
                MessageEnd::Accepted,
                MessageEnd::Rejected("x".into()),
                MessageEnd::Unknown("x".into()),
            ] {
                let wrote = store.finish_message(at(5), &which, &attempt, &end);
                assert!(!wrote.unwrap(), "{which:?} {attempt:?}");
            }
        }
        assert_eq!(state_of(store, "s", &user("m")), Some(MarkState::Sending));
        assert!(text_of(store, &user("m")).is_some() && text_of(store, &bot("m")).is_some());
    });
}

#[test]
fn a_late_answer_does_not_touch_the_message_sent_again() {
    both(|store| {
        let which = user("m");
        put_marked(store, "s", &which, Some(MarkState::Unknown));
        let resent = store.resend_message(&which, &key("r")).unwrap();
        assert_eq!(resent, Resent::Ready);
        let late = |store: &mut dyn DeckStore| {
            for end in [MessageEnd::Accepted, MessageEnd::Rejected("x".into())] {
                let wrote = store.finish_message(at(5), &which, &attempt("a"), &end);
                assert!(!wrote.unwrap());
            }
            assert!(text_of(store, &which).is_some());
        };
        late(store);
        let sent = store.start_message(at(6), &which, &attempt("b")).unwrap();
        assert!(sent.is_some());
        late(store);
        assert_eq!(state_of(store, "s", &which), Some(MarkState::Sending));

        // 同じ要求がもう一度届いても、次の試みの印は外れない。渡し終えた後も、前の応答を返す。
        let end = MessageEnd::Unknown("timeout".into());
        store
            .finish_message(at(7), &which, &attempt("b"), &end)
            .unwrap();
        let known = Resent::KeyKnown("応答 r".into());
        assert_eq!(store.resend_message(&which, &key("r")).unwrap(), known);
        assert_eq!(state_of(store, "s", &which), Some(MarkState::Unknown));
        let accepted = store.finish_message(at(8), &which, &attempt("b"), &MessageEnd::Accepted);
        assert!(accepted.unwrap());
        assert_eq!(text_of(store, &which), None);
        assert_eq!(store.resend_message(&which, &key("r")).unwrap(), known);
    });
}

#[test]
fn only_a_settled_message_can_be_sent_again() {
    both(|store| {
        for which in [user("m"), bot("m")] {
            for state in STATES {
                put_marked(store, "s", &which, state);
                let key = key(&format!("{which:?}{state:?}"));
                let resent = store.resend_message(&which, &key);
                let left = match state {
                    None => {
                        assert_eq!(resent, Ok(Resent::NotMarked));
                        None
                    }
                    Some(MarkState::Sending) => {
                        is_conflict(resent);
                        state
                    }
                    Some(_) => {
                        assert_eq!(resent, Ok(Resent::Ready));
                        None
                    }
                };
                assert_eq!(state_of(store, "s", &which), left);
                let kept = store.idempotent_response(&key.key).unwrap();
                assert_eq!(kept.is_some(), state != Some(MarkState::Sending));
                if left.is_none() {
                    let sent = store.start_message(at(5), &which, &attempt("a"));
                    assert!(sent.unwrap().is_some());
                }
                // 印がないときの要求が後でもう一度届いても、それまでに付いた印は外れない。
                if state.is_none() {
                    let end = MessageEnd::Unknown("x".into());
                    let wrote = store.finish_message(at(5), &which, &attempt("a"), &end);
                    assert!(wrote.unwrap());
                    let again = store.resend_message(&which, &key).unwrap();
                    assert_eq!(again, Resent::KeyKnown(key.response.clone()));
                    assert_eq!(state_of(store, "s", &which), Some(MarkState::Unknown));
                }
                let end = store.finish_message(at(6), &which, &attempt("a"), &MessageEnd::Accepted);
                assert!(end.unwrap());
                let gone = store.resend_message(&which, &self::key("gone"));
                assert_eq!(gone, Err(StoreError::NotFound));
            }
        }
    });
}

#[test]
fn the_old_ways_to_change_a_message_respect_its_mark() {
    both(|store| {
        for which in [user("m"), bot("m")] {
            for state in STATES {
                put_marked(store, "s", &which, state);
                let before = mark_of(store, "s", &which);
                let edited = edit(store, &which, "直した");
                if matches!(state, None | Some(MarkState::Rejected)) {
                    assert!(edited.unwrap());
                    assert_eq!(text_of(store, &which).as_deref(), Some("直した"));
                    assert_eq!(mark_of(store, "s", &which), None);
                    // 書き直すと、まだ渡していない発言に戻る。
                    let sent = store.start_message(at(5), &which, &attempt("b"));
                    assert!(sent.unwrap().is_some());
                    let end = MessageEnd::Rejected("busy".into());
                    store
                        .finish_message(at(6), &which, &attempt("b"), &end)
                        .unwrap();
                } else {
                    is_conflict(edited);
                    assert_eq!(text_of(store, &which).as_deref(), Some("m"));
                    assert_eq!(mark_of(store, "s", &which), before);
                }
                if state == Some(MarkState::Sending) {
                    is_conflict(remove(store, &which));
                    assert_eq!(mark_of(store, "s", &which), before);
                    let end = MessageEnd::Unknown("x".into());
                    store
                        .finish_message(at(6), &which, &attempt("a"), &end)
                        .unwrap();
                }
                remove(store, &which).unwrap();
                assert_eq!(text_of(store, &which), None);
                // 同じ ID で足し直しても、前の印は残っていない。
                put(store, "s", &[&which]);
                assert_eq!(mark_of(store, "s", &which), None);
                remove(store, &which).unwrap();
            }
        }
        // Claude の道で渡したか分からない bot の発言は書き直せず、印も外れない。
        let which = bot("claude");
        put_marked(store, "s", &which, Some(MarkState::Rejected));
        let ids = std::slice::from_ref(&which.id);
        store
            .mark_bot_messages(ids, BotMessageState::Unknown)
            .unwrap();
        assert!(!edit(store, &which, "直した").unwrap());
        assert_eq!(state_of(store, "s", &which), Some(MarkState::Rejected));
        // 古い記録の掃除で発言が消えた後は、返事が届いても何も起きない。
        put_marked(store, "t", &bot("old"), Some(MarkState::Unknown));
        store
            .mark_bot_messages(&[bot("old").id], BotMessageState::Unknown)
            .unwrap();
        store.settle_bot_messages(at(100)).unwrap();
        let late = store.finish_message(at(5), &bot("old"), &attempt("a"), &MessageEnd::Accepted);
        assert!(!late.unwrap());

        // まとめて消すときに、返事を待っているものが混ざれば、どれも消さない。
        put(store, "s", &[&bot("a")]);
        put_marked(store, "s", &bot("b"), Some(MarkState::Sending));
        is_conflict(store.remove_bot_messages(&[bot("a").id, bot("b").id]));
        assert_eq!(store.bot_messages().unwrap().len(), 2);
    });
}

#[test]
fn a_cleanup_leaves_every_marked_message() {
    both(|store| {
        let mut all = vec![user("none")];
        let mut free = Vec::new();
        for (n, state) in STATES.into_iter().enumerate() {
            for which in [user(&format!("u{n}")), bot(&format!("b{n}"))] {
                // 送り先ごとに印は1つなので、別の送り先にする。
                put_marked(store, &format!("{which:?}"), &which, state);
                if state.is_none() {
                    free.push(which.clone());
                }
                all.push(which);
            }
        }
        assert_eq!(store.drop_unmarked(&all).unwrap(), free);
        for which in &all[1..] {
            assert_eq!(text_of(store, which).is_none(), free.contains(which));
            let marked = state_of(store, &format!("{which:?}"), which).is_some();
            assert_eq!(marked, !free.contains(which));
        }
        assert!(store.drop_unmarked(&all).unwrap().is_empty());
    });
}

#[test]
fn only_waiting_sends_become_unknown() {
    both(|store| {
        let marks: Vec<MessageRef> = ["u1", "u2", "u3"]
            .into_iter()
            .zip(&STATES[1..])
            .map(|(id, state)| {
                put_marked(store, id, &user(id), *state);
                user(id)
            })
            .collect();
        put(store, "b", &[&bot("b")]);
        let other = Attempt {
            generation: "g2".into(),
            ..attempt("a")
        };
        store.start_message(at(1), &bot("b"), &other).unwrap();
        let look = |store: &dyn DeckStore| -> Vec<MessageMark> {
            let of = |which: &MessageRef| mark_of(store, &which.id.0, which).unwrap();
            marks.iter().chain([&bot("b")]).map(of).collect()
        };
        let before = look(store);
        assert_eq!(store.lose_messages(at(9), "none", "x").unwrap(), 0);
        assert_eq!(store.lose_messages(at(9), "g", "closed").unwrap(), 1);
        let lost = MessageMark {
            state: MarkState::Unknown,
            reason: Some("closed".into()),
            at: at(9),
            ..before[0].clone()
        };
        let mut after = before.clone();
        after[0] = lost;
        assert_eq!(look(store), after);

        assert_eq!(store.forget_message_sends(at(10)).unwrap(), 1);
        after[3].state = MarkState::Unknown;
        after[3].reason = Some("service_stopped".into());
        after[3].at = at(10);
        assert_eq!(look(store), after);
        assert_eq!(store.forget_message_sends(at(11)).unwrap(), 0);
        assert_eq!(look(store), after);
    });
}

/// 前の版は、印を知らずに発言だけを消す。残った印は、ないのと同じに扱う。
#[test]
fn a_mark_without_its_message_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    put_marked(&mut store, "s", &user("m"), Some(MarkState::Sending));
    put(&mut store, "s", &[&bot("m"), &bot("b")]);
    raw(dir.path(), "DELETE FROM send_queue;");
    assert!(store.message_marks(&to("s")).unwrap().is_empty());
    let late = store.finish_message(at(5), &user("m"), &attempt("a"), &MessageEnd::Accepted);
    assert!(!late.unwrap());
    let sent = store.start_message(at(5), &bot("b"), &attempt("b"));
    assert!(sent.unwrap().is_some());
    // 新しい発言は、残った印を引き継がない。足す口はどれも同じ。
    session(&mut store, "s", SessionState::Idle);
    for add in ["write", "put", "accept"] {
        for which in [user("again"), bot("again")] {
            if (add, which.queue) == ("put", MessageQueue::Bot) {
                continue;
            }
            raw(
                dir.path(),
                "INSERT INTO send_queue_marks VALUES
                     ('send_queue', 'again', 'sending', 'g', 'a', NULL, 1),
                     ('bot_outbox', 'again', 'sending', 'g', 'a', NULL, 1);",
            );
            match (add, message(&which, "s")) {
                ("write", _) => put(&mut store, "s", &[&which]),
                ("put", NewMessage::User(record)) => store.put_queued_message(&record).unwrap(),
                (_, sent) => {
                    let accepted = store.accept_message(&sent, None).unwrap();
                    assert_eq!(accepted, Accepted::Queued);
                }
            }
            assert_eq!(state_of(&store, "s", &which), None, "{add}");
            remove(&mut store, &which).unwrap();
            raw(
                dir.path(),
                "DELETE FROM send_queue_marks WHERE message = 'again';",
            );
        }
    }
    // 起動の整理で、発言のない印だけが消える。
    raw(
        dir.path(),
        "INSERT INTO send_queue_marks VALUES
             ('bot_outbox', 'gone', 'sending', 'g', 'a', NULL, 1);",
    );
    assert_eq!(store.forget_message_sends(at(6)).unwrap(), 1);
    assert_eq!(state_of(&store, "s", &bot("b")), Some(MarkState::Unknown));
    let left: u32 = rusqlite::Connection::open(dir.path().join("deck.sqlite3"))
        .unwrap()
        .query_row("SELECT count(*) FROM send_queue_marks", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(left, 1);
}

/// 行と印は、必ず一緒に変わる。どちらかの文が失敗したら、両方とも前のまま。
#[test]
fn a_message_and_its_mark_change_together() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    let users = [user("m"), user("n")];
    let bots = [bot("m"), bot("n")];
    for [which, plain] in [&users, &bots] {
        for table in ["send_queue", "bot_outbox", "send_queue_marks"] {
            let of_message = match which.queue {
                MessageQueue::User => table != "bot_outbox",
                MessageQueue::Bot => table != "send_queue",
            };
            if !of_message {
                continue;
            }
            for change in ["accept", "edit", "remove", "drop"] {
                let first = MessageRef {
                    queue: which.queue,
                    id: QueuedMessageId("first".into()),
                };
                put(&mut store, "s", &[&first, plain]);
                put_marked(&mut store, "s", which, Some(MarkState::Unknown));
                if change == "edit" {
                    let end = MessageEnd::Rejected("busy".into());
                    store
                        .finish_message(at(3), which, &attempt("a"), &end)
                        .unwrap();
                }
                let run = |store: &mut SqliteStore| match change {
                    "accept" => store
                        .finish_message(at(5), which, &attempt("a"), &MessageEnd::Accepted)
                        .map(|_| ()),
                    "edit" => edit(store, which, "直した").map(|_| ()),
                    "remove" if which.queue == MessageQueue::Bot => {
                        store.remove_bot_messages(&[plain.id.clone(), which.id.clone()])
                    }
                    "remove" => remove(store, which),
                    _ => {
                        // 自動の片付けは印に触らないので、2件目の行で失敗させる。
                        let both = [first.clone(), (*plain).clone()];
                        store.drop_unmarked(&both).map(|_| ())
                    }
                };
                let look = |store: &SqliteStore| {
                    (
                        text_of(store, &first),
                        text_of(store, plain),
                        text_of(store, which),
                        mark_of(store, "s", which),
                    )
                };
                let before = look(&store);
                let broken = |on: &str, name: &str| {
                    let column = match table {
                        "send_queue_marks" => "message",
                        _ => "id",
                    };
                    let id = if change == "drop" {
                        &plain.id
                    } else {
                        &which.id
                    };
                    format!(
                        "CREATE TRIGGER {name} BEFORE {on} ON {table} WHEN OLD.{column} = '{id}'
                         BEGIN SELECT RAISE(ABORT, 'x'); END;"
                    )
                };
                raw(
                    dir.path(),
                    &(broken("DELETE", "broken") + &broken("UPDATE", "broken2")),
                );
                let failed = run(&mut store);
                let after = look(&store);
                raw(dir.path(), "DROP TRIGGER broken; DROP TRIGGER broken2;");
                if change == "drop" && table == "send_queue_marks" {
                    failed.unwrap();
                } else {
                    failed.unwrap_err();
                    assert_eq!(after, before, "{which:?} {table} {change}");
                    run(&mut store).unwrap();
                    assert_ne!(look(&store), before);
                }
                raw(
                    dir.path(),
                    "DELETE FROM send_queue; DELETE FROM bot_outbox; DELETE FROM send_queue_marks;",
                );
            }
        }
    }
}

/// 知らない状態の名前は、「分からない」として読む。
#[test]
fn an_unknown_state_name_is_read_as_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    let which = user("m");
    put_marked(&mut store, "s", &which, Some(MarkState::Sending));
    let rename = "UPDATE send_queue_marks SET state = 'new';";
    raw(dir.path(), rename);
    assert_eq!(state_of(&store, "s", &which), Some(MarkState::Unknown));
    let sent = store.start_message(at(5), &which, &attempt("b")).unwrap();
    assert_eq!(sent, None);
    is_conflict(edit(&mut store, &which, "直した"));
    let end = MessageEnd::Rejected("busy".into());
    let wrote = store.finish_message(at(5), &which, &attempt("a"), &end);
    assert!(wrote.unwrap());
    assert_eq!(state_of(&store, "s", &which), Some(MarkState::Rejected));
    raw(dir.path(), rename);
    let resent = store.resend_message(&which, &key("r")).unwrap();
    assert_eq!(resent, Resent::Ready);
}

/// 表を足す前の版の形では、今ある口は前と同じに動き、印を書く口は断る。
#[test]
fn a_store_before_the_table_takes_no_marks() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStore::create_up_to_version(location(dir.path()), 45).unwrap();
    session(&mut store, "s", SessionState::Idle);
    for which in [user("m"), bot("m")] {
        let accepted = store.accept_message(&message(&which, "s"), None).unwrap();
        assert_eq!(accepted, Accepted::Queued);
        edit(&mut store, &which, "直した").unwrap();
        assert_eq!(text_of(&store, &which).as_deref(), Some("直した"));
        is_conflict(store.start_message(at(1), &which, &attempt("a")));
        is_conflict(store.finish_message(at(1), &which, &attempt("a"), &MessageEnd::Accepted));
        is_conflict(store.resend_message(&which, &key("r")));
        remove(&mut store, &which).unwrap();
        put(&mut store, "s", &[&which]);
        let dropped = store.drop_unmarked(std::slice::from_ref(&which)).unwrap();
        assert_eq!(dropped, [which]);
    }
    is_conflict(store.lose_messages(at(1), "g", "x"));
    is_conflict(store.forget_message_sends(at(1)));
    assert!(store.message_marks(&to("s")).unwrap().is_empty());
}

/// 表か欄が欠けた保存先は開かない。開いた後に欠けたら、消す・書き直すのは失敗する（消したことにしない）。
#[test]
fn a_store_without_its_table_is_refused() {
    for broken in [
        "DROP TABLE send_queue_marks;",
        "DROP TABLE approvals;",
        "DROP TABLE executor_bindings;",
        "ALTER TABLE send_queue_marks DROP COLUMN reason;",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = sqlite(dir.path());
        put(&mut store, "s", &[&user("m"), &bot("m")]);
        raw(dir.path(), broken);
        if broken.starts_with("DROP TABLE send_queue_marks") {
            for which in [user("m"), bot("m")] {
                assert!(matches!(
                    edit(&mut store, &which, "直した"),
                    Err(StoreError::Io(_))
                ));
                assert!(matches!(remove(&mut store, &which), Err(StoreError::Io(_))));
                assert_eq!(text_of(&store, &which).as_deref(), Some("m"));
            }
        }
        drop(store);
        is_conflict(SqliteStore::open(location(dir.path())).map(|_| ()));
    }
    // 表を足す前の版なのに、表がある（開発中の別の形の移行で作った保存先）。
    let dir = tempfile::tempdir().unwrap();
    drop(SqliteStore::create_up_to_version(location(dir.path()), 45).unwrap());
    raw(dir.path(), "CREATE TABLE approvals (attention TEXT);");
    is_conflict(SqliteStore::open(location(dir.path())).map(|_| ()));
}

#[test]
fn marks_are_kept_over_a_restart_and_one_connection_wins() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    put_marked(&mut store, "s", &user("m"), Some(MarkState::Rejected));
    let before = store.message_marks(&to("s")).unwrap();
    drop(store);
    let mut store = sqlite(dir.path());
    assert_eq!(store.message_marks(&to("s")).unwrap(), before);

    for n in 0..20 {
        let which = [user(&format!("u{n}")), bot(&format!("b{n}"))];
        let target = format!("t{n}");
        put(&mut store, &target, &[&which[0], &which[1]]);
        let start = std::sync::Barrier::new(2);
        let run = &|which: &MessageRef| {
            let mut store = sqlite(dir.path());
            start.wait();
            let sent = store.start_message(at(1), which, &attempt("a"));
            usize::from(sent.unwrap().is_some())
        };
        let started: usize = std::thread::scope(|scope| {
            let threads = [&which[0], &which[1]].map(|which| scope.spawn(move || run(which)));
            threads.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(started, 1);
        assert_eq!(store.message_marks(&to(&target)).unwrap().len(), 1);
    }
}
