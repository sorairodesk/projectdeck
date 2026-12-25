//! 版を確かめて答える権限の確認（#90）の、確定と送達。指定のないものは、SQLite と試験用の両方で同じ結果を見る。

use std::path::Path;
use std::time::Duration;

use deck_api::*;
use deck_store::fake::MemoryStore;
use deck_store::{
    ApprovalEnd, ApprovalEndState, ApprovalHooks, ApprovalMismatch, ApprovalOpening,
    ApprovalResolution, ApprovalStore, ApprovalWinner, DeckStore, EventsSince, HumanApproval,
    IdempotentResponse, SqliteStore, StoreError, StoreLocation, StoreWrite, plan_repair,
};

const DEADLINE: i64 = 600;

fn at(offset: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400 + offset).unwrap()
}

fn id(name: &str) -> AttentionId {
    AttentionId(name.into())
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

/// 別の接続。書き込みを待たない。
fn raw(dir: &Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(dir.join("deck.sqlite3")).unwrap();
    connection.busy_timeout(Duration::ZERO).unwrap();
    connection
}

/// SQLite と試験用に、同じ試験を当てる。
fn both(check: impl Fn(&mut dyn DeckStore)) {
    let dir = tempfile::tempdir().unwrap();
    check(&mut sqlite(dir.path()));
    check(&mut MemoryStore::default());
}

/// 既定でない値の入ったセッション。
fn session() -> AgentSession {
    serde_json::from_value(serde_json::json!({
        "id": "s", "provider": "codex", "role": "work", "ownership": { "kind": "owned", "data": { "pid": 7 } },
        "state": "waiting_permission", "freshness": "fresh", "host": "h", "cwd": "/tmp/ws",
        "observed": { "at": "2026-12-01T00:00:00Z", "source": "hook" },
        "name": "n", "model": "m", "effort": "high", "permission_mode": "default",
        "cli_version": "1", "context_tokens": 5, "last_message_preview": "p",
        "usage": { "input_tokens": 1, "output_tokens": 2, "cache_read_tokens": 3, "cost_usd": 0.5 },
        "restart_handling": { "at": "2026-12-01T00:00:00Z", "action": "resumed", "reason": "r" },
    }))
    .unwrap()
}

fn ask(name: &str, choices: Option<&[&str]>) -> AttentionItem {
    let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
        "id": name, "kind": "permission", "status": "open", "ask": "x", "options": [],
        "multi_select": false, "session": "s", "created_at": "2026-12-01T00:00:00Z",
        "on_timeout": "cancel",
        "permission": { "request_id": format!("r-{name}"), "tool_name": "command", "input_preview": "ls" },
    }))
    .unwrap();
    item.deadline = Some(at(DEADLINE));
    item.permission.as_mut().unwrap().approval = choices.map(|choices| ApprovalOffer {
        generation: "g".into(),
        fingerprint: "f".into(),
        choices: choices.iter().map(|choice| (*choice).into()).collect(),
        delivery: None,
    });
    item
}

fn opening(item: &AttentionItem) -> StoreWrite {
    StoreWrite {
        events: vec![DeckEvent::AttentionOpened(item.clone())],
        approvals: vec![ApprovalOpening {
            attention: item.id.clone(),
            route: "codex".into(),
        }],
        ..StoreWrite::default()
    }
}

const ALL: &[&str] = &["allow_once", "deny", "cancel"];

fn open(store: &mut dyn DeckStore, name: &str) -> AttentionItem {
    open_with(store, name, ALL)
}

fn open_with(store: &mut dyn DeckStore, name: &str, choices: &[&str]) -> AttentionItem {
    if store.session_rev(&SessionId("s".into())).unwrap().is_none() {
        let events = vec![DeckEvent::SessionUpdated(session())];
        store.commit(at(0), events).unwrap();
    }
    let item = ask(name, Some(choices));
    store.write(at(0), opening(&item)).unwrap();
    item
}

fn allow() -> AttentionAnswer {
    AttentionAnswer::Allow(AllowAnswer {
        remember: false,
        edited_input: None,
        edited_risk: None,
    })
}

fn deny() -> AttentionAnswer {
    AttentionAnswer::Deny(DenyAnswer {
        message: "だめ".into(),
    })
}

fn human(key: &str, choice: ApprovalChoice) -> HumanApproval {
    HumanApproval {
        route: "codex".into(),
        seen: ApprovalRef {
            generation: "g".into(),
            fingerprint: "f".into(),
            choice,
        },
        answer: match choice {
            ApprovalChoice::AllowOnce => allow(),
            _ => deny(),
        },
        key: IdempotencyKey(key.into()),
    }
}

/// 時計を `now` に止めた、確定の書き込みで呼ばれるもの。
struct Hooks {
    now: Timestamp,
    asked: usize,
    events: Vec<DeckEvent>,
    response: Result<String, StoreError>,
    seen: Vec<(AttentionItem, ApprovalWinner)>,
}

fn hooks(offset: i64) -> Hooks {
    let mut waiting = session();
    waiting.state = SessionState::Working;
    Hooks {
        now: at(offset),
        asked: 0,
        events: vec![
            DeckEvent::TimelineAppended(TimelineEntry {
                rev: Rev(0),
                at: at(0),
                kind: TimelineKind::AttentionAnswered,
                summary: "決まった".into(),
                work: None,
                session: None,
            }),
            DeckEvent::SessionUpdated(waiting),
        ],
        response: Ok("応答".into()),
        seen: Vec::new(),
    }
}

impl ApprovalHooks for Hooks {
    fn now(&mut self) -> Timestamp {
        self.asked += 1;
        self.now
    }

    fn events(
        &mut self,
        item: &AttentionItem,
        by: ApprovalWinner,
        at: Timestamp,
    ) -> Vec<DeckEvent> {
        assert_eq!(at, self.now);
        self.seen.push((item.clone(), by));
        self.events.clone()
    }

    fn response(&mut self, item: &AttentionItem) -> Result<String, StoreError> {
        assert_eq!(item, &self.seen.last().unwrap().0);
        self.response.clone()
    }
}

/// 人の答えで確定する。
fn answer(
    store: &mut dyn DeckStore,
    name: &str,
    human: &HumanApproval,
    offset: i64,
) -> ApprovalResolution {
    store
        .resolve_approval(&id(name), Some(human), &mut hooks(offset))
        .unwrap()
}

fn expire(store: &mut dyn DeckStore, name: &str, offset: i64) -> ApprovalResolution {
    store
        .resolve_approval(&id(name), None, &mut hooks(offset))
        .unwrap()
}

fn closed(resolution: Option<AttentionResolution>) -> ApprovalResolution {
    ApprovalResolution::Closed {
        status: AttentionStatus::Answered,
        resolution,
    }
}

fn delivery_of(item: &AttentionItem) -> Option<ApprovalDelivery> {
    let permission = item.permission.as_ref().unwrap();
    permission.approval.as_ref().unwrap().delivery.clone()
}

fn events_of(store: &dyn DeckStore, since: Rev) -> Vec<DeckEvent> {
    match store.events_since(since, 100).unwrap() {
        EventsSince::Events(events) => events.into_iter().map(|e| e.event).collect(),
        gap => panic!("{gap:?}"),
    }
}

/// `check` の前と後で、保存先が何も変わらないこと。
fn unchanged(store: &mut dyn DeckStore, name: &str, check: impl FnOnce(&mut dyn DeckStore)) {
    let look = |store: &dyn DeckStore| {
        (
            store.state().unwrap(),
            store.attention(&id(name)).ok(),
            store.approval(&id(name)).unwrap(),
        )
    };
    let before = look(store);
    check(store);
    assert_eq!(look(store), before);
}

fn is_conflict<T: std::fmt::Debug>(result: Result<T, StoreError>) {
    assert!(matches!(result, Err(StoreError::Conflict(_))), "{result:?}");
}

#[test]
fn an_opened_approval_is_read_back_with_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let check = |store: &mut dyn DeckStore| {
        let item = open(store, "a");
        let plain = ask("claude", None);
        let events = vec![DeckEvent::AttentionOpened(plain.clone())];
        store.commit(at(0), events).unwrap();
        for (name, item) in [("a", &item), ("claude", &plain)] {
            assert_eq!(&store.attention(&id(name)).unwrap(), item);
            assert!(store.state().unwrap().open_attention.contains(item));
            assert!(
                events_of(store, Rev(0)).contains(&DeckEvent::AttentionOpened(item.clone())),
                "{name}"
            );
        }
        assert_eq!(store.approval(&id("claude")).unwrap(), None);
        let record = store.approval(&id("a")).unwrap().unwrap();
        assert_eq!((&*record.route, &*record.session.0), ("codex", "s"));
        assert_eq!((&record.choice, &record.delivery), (&None, &None));

        // 確定した後は、閉じた一覧にだけ送達が出る。
        answer(store, "a", &human("k", ApprovalChoice::AllowOnce), 1);
        let listed = store.closed_attention(10).unwrap();
        assert_eq!(delivery_of(&listed[0]).unwrap().state, "pending");
        assert!(events_of(store, Rev(0)).contains(&DeckEvent::AttentionOpened(item)));
    };
    let mut store = sqlite(dir.path());
    check(&mut store);
    check(&mut MemoryStore::default());
    let before = store.attention(&id("a")).unwrap();
    drop(store);
    assert_eq!(sqlite(dir.path()).attention(&id("a")).unwrap(), before);
}

#[test]
fn an_approval_that_cannot_be_checked_is_not_opened() {
    both(|store| {
        open(store, "first");
        let item = ask("a", Some(ALL));
        let changed = |change: &dyn Fn(&mut AttentionItem)| {
            let mut item = item.clone();
            change(&mut item);
            opening(&item)
        };
        let mut writes = vec![
            changed(&|item| item.kind = AttentionKind::Decision),
            changed(&|item| item.session = None),
            changed(&|item| item.deadline = None),
            changed(&|item| item.status = AttentionStatus::Answered),
            changed(&|item| item.answer = Some(allow())),
            changed(&|item| item.resolved_at = Some(at(1))),
            changed(&|item| item.resolution = Some(AttentionResolution::Expired)),
            changed(&|item| item.by_policy = Some(true)),
            changed(&|item| {
                let permission = item.permission.as_mut().unwrap();
                permission.approval.as_mut().unwrap().delivery = Some(ApprovalDelivery {
                    state: "written".into(),
                    reason: None,
                });
            }),
            // 経路だけがある
            changed(&|item| item.permission.as_mut().unwrap().approval = None),
        ];
        // 経路がない・2つある・開かない確認の経路がある・もうある確認
        let mut none = opening(&item);
        none.approvals.clear();
        let mut twice = opening(&item);
        twice.approvals.push(twice.approvals[0].clone());
        let mut other = opening(&item);
        other.approvals.push(ApprovalOpening {
            attention: id("other"),
            route: "codex".into(),
        });
        // 同じ書き込みの中で、開いてすぐ答えたことにする
        let mut answered = opening(&item);
        answered
            .events
            .push(resolved("a", AttentionStatus::Answered));
        writes.extend([
            none,
            twice,
            other,
            answered,
            opening(&ask("first", Some(ALL))),
        ]);
        for write in writes {
            unchanged(store, "a", |store| {
                is_conflict(store.write(at(1), write.clone()));
            });
        }
        store.write(at(1), opening(&item)).unwrap();
    });
}

fn resolved(name: &str, status: AttentionStatus) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: id(name),
        status,
        answer: (status == AttentionStatus::Answered).then(allow),
        resolved_at: at(2),
        resolution: None,
    })
}

#[test]
fn a_human_answer_is_recorded_with_its_key_and_the_start_of_the_send() {
    both(|store| {
        for (name, choice) in [
            ("allow", ApprovalChoice::AllowOnce),
            ("deny", ApprovalChoice::Deny),
            ("cancel", ApprovalChoice::Cancel),
        ] {
            open(store, name);
            let before = store.state().unwrap().rev;
            let human = human(name, choice);
            let mut hooks = hooks(5);
            let result = store.resolve_approval(&id(name), Some(&human), &mut hooks);
            let ApprovalResolution::Decided {
                by,
                at: decided,
                rev,
                count,
                item,
            } = result.unwrap()
            else {
                panic!("{name}");
            };
            assert_eq!((by, decided, count), (ApprovalWinner::Human, at(5), 3));
            assert_eq!((hooks.asked, hooks.seen.len()), (1, 1));
            assert_eq!(hooks.seen[0], ((*item).clone(), ApprovalWinner::Human));
            assert_eq!(rev, Rev(before.0 + 3));
            assert_eq!(store.state().unwrap().rev, rev);
            assert_eq!(store.attention(&id(name)).unwrap(), *item);
            assert_eq!(item.status, AttentionStatus::Answered);
            assert_eq!(item.answer.as_ref(), Some(&human.answer));
            assert_eq!((item.resolved_at, item.resolution), (Some(at(5)), None));
            assert_eq!(delivery_of(&item).unwrap().state, "pending");
            let record = store.approval(&id(name)).unwrap().unwrap();
            assert_eq!(record.choice.as_deref(), Some(choice.name()));
            assert_eq!(
                store.idempotent_response(&human.key).unwrap().as_deref(),
                Some("応答")
            );
            // 閉じる出来事が先で、渡した出来事が後。
            let events = events_of(store, before);
            assert!(matches!(&events[0], DeckEvent::AttentionResolved(r) if r.id == id(name)));
            assert!(
                matches!(&events[1], DeckEvent::TimelineAppended(e) if e.at == at(5) && e.rev == Rev(before.0 + 2))
            );
            assert!(
                matches!(&events[2], DeckEvent::SessionUpdated(s) if s.state == SessionState::Working)
            );
        }
    });
}

#[test]
fn the_deadline_wins_from_its_exact_second() {
    both(|store| {
        open(store, "early");
        open(store, "exact");
        open_with(store, "refused", &["deny"]);
        let allow = |key: &str| human(key, ApprovalChoice::AllowOnce);
        assert!(matches!(
            answer(store, "early", &allow("k1"), DEADLINE - 1),
            ApprovalResolution::Decided {
                by: ApprovalWinner::Human,
                ..
            }
        ));
        // 選べない答えでも、期限が先。
        for (name, key) in [("exact", "k2"), ("refused", "k3")] {
            let ApprovalResolution::Decided {
                by, count, item, ..
            } = answer(store, name, &allow(key), DEADLINE)
            else {
                panic!("{name}");
            };
            assert_eq!((by, count), (ApprovalWinner::Deadline, 3));
            assert_eq!(item.resolution, Some(AttentionResolution::Expired));
            assert!(matches!(&item.answer, Some(AttentionAnswer::Deny(d)) if d.message.is_empty()));
            assert_eq!(store.attention(&id(name)).unwrap(), *item);
            assert_eq!(delivery_of(&item).unwrap().state, "pending");
            assert_eq!(store.approval(&id(name)).unwrap().unwrap().choice, None);
            // 答えの鍵は残らない。同じ鍵でも別の鍵でも、毎回「期限切れで閉じた」。
            for key in [key, "other"] {
                assert_eq!(
                    answer(store, name, &allow(key), 1),
                    closed(Some(AttentionResolution::Expired))
                );
                let key = IdempotencyKey(key.into());
                assert_eq!(store.idempotent_response(&key).unwrap(), None);
            }
        }
    });
}

#[test]
fn the_deadline_pass_closes_once_and_not_before() {
    both(|store| {
        open_with(store, "a", &["deny"]);
        unchanged(store, "a", |store| {
            assert_eq!(
                expire(store, "a", DEADLINE - 1),
                ApprovalResolution::TooEarly
            );
        });
        assert!(matches!(
            expire(store, "a", DEADLINE),
            ApprovalResolution::Decided {
                by: ApprovalWinner::Deadline,
                ..
            }
        ));
        unchanged(store, "a", |store| {
            assert_eq!(
                expire(store, "a", DEADLINE),
                closed(Some(AttentionResolution::Expired))
            );
        });
    });
}

#[test]
fn a_known_key_returns_what_was_kept_and_nothing_is_decided_again() {
    both(|store| {
        open(store, "a");
        open(store, "b");
        let first = human("k", ApprovalChoice::AllowOnce);
        answer(store, "a", &first, 1);
        let mut changed = first.clone();
        changed.seen.generation = "other".into();
        let kept = ApprovalResolution::KeyKnown("応答".into());
        for (name, human) in [("a", &first), ("a", &changed), ("b", &first)] {
            unchanged(store, name, |store| {
                assert_eq!(answer(store, name, human, DEADLINE), kept);
            });
        }
        unchanged(store, "a", |store| {
            assert_eq!(
                answer(store, "a", &human("k2", ApprovalChoice::Deny), 1),
                closed(None)
            );
        });
        // ふつうの書き込みで残した鍵も同じ。
        let write = StoreWrite {
            response: Some(IdempotentResponse {
                key: IdempotencyKey("plain".into()),
                response: "別の応答".into(),
            }),
            ..StoreWrite::default()
        };
        store.write(at(1), write).unwrap();
        assert_eq!(
            answer(store, "b", &human("plain", ApprovalChoice::Deny), 1),
            ApprovalResolution::KeyKnown("別の応答".into())
        );
    });
}

#[test]
fn an_answer_to_another_version_changes_nothing() {
    both(|store| {
        open(store, "a");
        let same = human("k", ApprovalChoice::AllowOnce);
        let mut route = same.clone();
        route.route = "other".into();
        let mut generation = same.clone();
        generation.seen.generation = "other".into();
        let mut fingerprint = same.clone();
        fingerprint.seen.fingerprint = "other".into();
        let cases = [
            (route, ApprovalMismatch::Route),
            (generation, ApprovalMismatch::Generation),
            (fingerprint, ApprovalMismatch::Fingerprint),
        ];
        // 期限の前・過ぎた後・閉じた後。どこでも同じで、時計は見ない。
        for (offset, close) in [(1, false), (DEADLINE, false), (DEADLINE, true)] {
            if close {
                expire(store, "a", DEADLINE);
            }
            for (human, mismatch) in &cases {
                unchanged(store, "a", |store| {
                    let mut hooks = hooks(offset);
                    assert_eq!(
                        store
                            .resolve_approval(&id("a"), Some(human), &mut hooks)
                            .unwrap(),
                        ApprovalResolution::Mismatch(*mismatch)
                    );
                    assert_eq!(hooks.asked, 0);
                });
            }
        }
    });
}

#[test]
fn only_an_offered_answer_that_fits_its_choice_is_taken() {
    both(|store| {
        open_with(store, "a", &["allow_once", "deny"]);
        open_with(store, "deny", &["deny", "new"]);
        let with = |choice, answer| {
            let mut human = human("k", choice);
            human.answer = answer;
            human
        };
        let allow_with = |remember, edited_input: Option<&str>| {
            AttentionAnswer::Allow(AllowAnswer {
                remember,
                edited_input: edited_input.map(Into::into),
                edited_risk: None,
            })
        };
        use ApprovalChoice::{AllowOnce, Cancel, Deny};
        for (name, human) in [
            ("deny", with(AllowOnce, allow())),
            ("a", with(Cancel, deny())),
            ("a", with(AllowOnce, deny())),
            ("a", with(Deny, allow())),
            ("a", with(AllowOnce, allow_with(true, None))),
            ("a", with(AllowOnce, allow_with(false, Some("{}")))),
            (
                "a",
                with(
                    Deny,
                    AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
                ),
            ),
        ] {
            unchanged(store, name, |store| {
                assert_eq!(
                    answer(store, name, &human, 1),
                    ApprovalResolution::NotOffered,
                    "{human:?}"
                );
            });
        }
        // 開いたままなので、選べる答えなら通る。
        assert!(matches!(
            answer(store, "a", &with(Deny, deny()), 1),
            ApprovalResolution::Decided { .. }
        ));
    });
}

#[test]
fn an_unknown_or_unversioned_confirmation_is_told_apart() {
    both(|store| {
        open(store, "a");
        let events = vec![DeckEvent::AttentionOpened(ask("claude", None))];
        store.commit(at(0), events).unwrap();
        let human = human("k", ApprovalChoice::AllowOnce);
        unchanged(store, "claude", |store| {
            assert_eq!(
                answer(store, "claude", &human, DEADLINE),
                ApprovalResolution::NotVersioned
            );
            assert_eq!(
                store.resolve_approval(&id("none"), Some(&human), &mut hooks(1)),
                Err(StoreError::NotFound)
            );
        });
    });
}

/// 途中で失敗したら、何も残らない。もう一度呼べば確定する。
fn fails_then_succeeds(store: &mut dyn DeckStore, human: &HumanApproval, mut broken: Hooks) {
    unchanged(store, "a", |store| {
        store
            .resolve_approval(&id("a"), Some(human), &mut broken)
            .unwrap_err();
        assert_eq!(store.idempotent_response(&human.key).unwrap(), None);
    });
}

#[test]
fn a_failure_on_the_way_leaves_nothing() {
    let human = human("k", ApprovalChoice::AllowOnce);
    let done = |store: &mut dyn DeckStore| {
        assert!(matches!(
            answer(store, "a", &human, 1),
            ApprovalResolution::Decided { .. }
        ));
    };
    both(|store| {
        open(store, "a");
        let events = vec![DeckEvent::AttentionOpened(ask("claude", None))];
        store.commit(at(0), events).unwrap();
        for event in [
            resolved("claude", AttentionStatus::Dismissed),
            DeckEvent::AttentionOpened(ask("b", None)),
        ] {
            let mut broken = hooks(1);
            broken.events.push(event);
            fails_then_succeeds(store, &human, broken);
        }
        let mut broken = hooks(1);
        broken.response = Err(StoreError::Io("応答を作れない".into()));
        fails_then_succeeds(store, &human, broken);
        done(store);
    });

    let mut memory = MemoryStore::default();
    open(&mut memory, "a");
    let fail = memory.fail_keyed_writes.clone();
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    fails_then_succeeds(&mut memory, &human, hooks(1));
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    done(&mut memory);

    // SQLite では、書く表ごとに失敗させる。
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    open(&mut store, "a");
    for (on, table) in [
        ("INSERT", "idempotency"),
        ("UPDATE", "approvals"),
        ("INSERT", "attention_resolutions"),
        ("INSERT", "timeline"),
    ] {
        let run = |sql: String| raw(dir.path()).execute_batch(&sql).unwrap();
        run(format!(
            "CREATE TRIGGER broken BEFORE {on} ON {table} BEGIN SELECT RAISE(ABORT, 'x'); END;"
        ));
        fails_then_succeeds(&mut store, &human, hooks(1));
        run("DROP TRIGGER broken;".into());
    }
    done(&mut store);
}

/// 時計は、書き込みの鍵を持ったまま読む。読んだ後に、ほかの書き込みが先に入ることはない。
#[test]
fn the_clock_is_read_inside_the_write() {
    struct Clock<'a>(&'a Path, bool);
    impl ApprovalHooks for Clock<'_> {
        fn now(&mut self) -> Timestamp {
            let write = raw(self.0).execute_batch("BEGIN IMMEDIATE");
            self.1 = matches!(
                write,
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::DatabaseBusy
            );
            at(1)
        }
        fn events(&mut self, _: &AttentionItem, _: ApprovalWinner, _: Timestamp) -> Vec<DeckEvent> {
            Vec::new()
        }
        fn response(&mut self, _: &AttentionItem) -> Result<String, StoreError> {
            Ok(String::new())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    open(&mut store, "a");
    let mut clock = Clock(dir.path(), false);
    let human = human("k", ApprovalChoice::AllowOnce);
    store
        .resolve_approval(&id("a"), Some(&human), &mut clock)
        .unwrap();
    assert!(clock.1, "時計を読む間に、別の接続が書き込みを始められた");
}

fn end(state: ApprovalEndState) -> ApprovalEnd {
    ApprovalEnd {
        state,
        reason: (state != ApprovalEndState::Written).then(|| "deadline_at_writer".into()),
        recovery: "not_needed".into(),
    }
}

#[test]
fn the_end_of_a_send_is_written_once() {
    both(|store| {
        for (name, state, shown) in [
            ("w", ApprovalEndState::Written, "written"),
            ("n", ApprovalEndState::NotSent, "not_sent"),
            ("u", ApprovalEndState::Unknown, "unknown"),
        ] {
            open(store, name);
            // 確定の前は書けない。
            unchanged(store, name, |store| {
                assert_eq!(
                    store
                        .finish_approval(at(1), &id(name), &end(state))
                        .unwrap(),
                    None
                );
            });
            answer(store, name, &human(name, ApprovalChoice::AllowOnce), 2);
            let observed = SessionObservation {
                at: at(3),
                source: ObservationSource::Hook,
            };
            let session = SessionId("s".into());
            store.observe(&session, observed).unwrap();
            let before = store.state().unwrap();
            let wrote = store
                .finish_approval(at(4), &id(name), &end(state))
                .unwrap();
            let after = store.state().unwrap();
            assert_eq!(wrote, Some((Rev(before.rev.0 + 1), 1)));
            assert_eq!(after.rev, Rev(before.rev.0 + 1));
            // セッションの行は、観測の時刻も含めて同じ。
            assert_eq!(after.sessions, before.sessions);
            let events = events_of(store, before.rev);
            assert!(
                matches!(&events[..], [DeckEvent::SessionUpdated(s)] if s.observed == before.sessions[0].observed
                    && s.usage == before.sessions[0].usage && s.effort == before.sessions[0].effort)
            );
            let delivery = delivery_of(&store.attention(&id(name)).unwrap()).unwrap();
            assert_eq!(delivery.state, shown);
            assert_eq!(delivery.reason, end(state).reason);
            assert_eq!(
                delivery_of(&store.closed_attention(1).unwrap()[0]).unwrap(),
                delivery
            );
            let record = store.approval(&id(name)).unwrap().unwrap();
            assert_eq!(record.recovery.as_deref(), Some("not_needed"));
            // 2回目は、違う結果でも何も書かない。
            unchanged(store, name, |store| {
                for state in [ApprovalEndState::Written, ApprovalEndState::Unknown] {
                    let again = store.finish_approval(at(5), &id(name), &end(state));
                    assert_eq!(again.unwrap(), None);
                }
            });
        }
    });
}

#[test]
fn the_end_of_a_send_without_its_session_is_still_written() {
    both(|store| {
        let item = ask("a", Some(ALL));
        store.write(at(0), opening(&item)).unwrap();
        let mut hooks = hooks(1);
        hooks.events.clear();
        let human = human("k", ApprovalChoice::AllowOnce);
        store
            .resolve_approval(&id("a"), Some(&human), &mut hooks)
            .unwrap();
        let rev = store.state().unwrap().rev;
        let end = end(ApprovalEndState::Written);
        assert_eq!(
            store.finish_approval(at(2), &id("a"), &end).unwrap(),
            Some((rev, 0))
        );
    });
}

/// 選べる答えの書き直しは、開いている今の世代の確認だけ。版と期限は変えず、同じ値では `rev` も進めない。
#[test]
fn the_choices_of_an_open_confirmation_are_rewritten() {
    let names = |choices: &[&str]| -> Vec<String> { choices.iter().map(|c| (*c).into()).collect() };
    both(|store| {
        let item = open(store, "a");
        let offer = item.permission.unwrap().approval.unwrap();
        let generation = offer.generation.as_str();
        let less = names(&["deny"]);
        let update = |store: &mut dyn DeckStore, name: &str, generation: &str, to: &[String]| {
            store
                .update_approval_choices(at(1), &id(name), generation, to)
                .unwrap()
        };
        unchanged(store, "a", |store| {
            assert_eq!(update(store, "a", generation, &offer.choices), None);
            assert_eq!(update(store, "a", "other", &less), None);
            assert_eq!(update(store, "missing", generation, &less), None);
        });
        let before = store.state().unwrap();
        let old = store.attention(&id("a")).unwrap();
        for choices in [&less, &offer.choices, &less] {
            let rev = store.state().unwrap().rev;
            let wrote = update(store, "a", generation, choices);
            assert_eq!(wrote, Some((Rev(rev.0 + 1), 1)));
            let events = events_of(store, rev);
            assert!(matches!(&events[..], [DeckEvent::SessionUpdated(_)]));
            // 変わるのは、選べる答えだけ。
            let mut want = old.clone();
            let permission = want.permission.as_mut().unwrap();
            permission.approval.as_mut().unwrap().choices = choices.clone();
            assert_eq!(store.attention(&id("a")).unwrap(), want);
            let state = store.state().unwrap();
            assert!(state.open_attention.contains(&want));
            assert_eq!(state.sessions, before.sessions);
            assert_eq!(&store.approval(&id("a")).unwrap().unwrap().choices, choices);
        }
        // 書き直した後の答えだけを選べる。
        assert_eq!(
            answer(store, "a", &human("k", ApprovalChoice::AllowOnce), 2),
            ApprovalResolution::NotOffered
        );

        // 答えた確認と、取り下げた確認は変えない。
        answer(store, "a", &human("k2", ApprovalChoice::Deny), 2);
        open(store, "b");
        let withdrawn = vec![resolved("b", AttentionStatus::Dismissed)];
        store.commit(at(2), withdrawn).unwrap();
        for name in ["a", "b"] {
            unchanged(store, name, |store| {
                assert_eq!(update(store, name, generation, &names(&["cancel"])), None);
            });
        }
    });
}

#[test]
fn a_restart_turns_only_unfinished_sends_into_unknown() {
    both(|store| {
        for name in ["sending", "written", "open"] {
            open(store, name);
        }
        for name in ["sending", "written"] {
            answer(store, name, &human(name, ApprovalChoice::AllowOnce), 1);
        }
        let written = end(ApprovalEndState::Written);
        store
            .finish_approval(at(2), &id("written"), &written)
            .unwrap();
        let rev = store.state().unwrap().rev;
        assert_eq!(store.forget_approval_sends(at(3)).unwrap(), 1);
        assert_eq!(store.forget_approval_sends(at(3)).unwrap(), 0);
        assert_eq!(store.state().unwrap().rev, rev);
        let shown = |name| delivery_of(&store.attention(&id(name)).unwrap());
        assert_eq!(
            shown("sending"),
            Some(ApprovalDelivery {
                state: "unknown".into(),
                reason: Some("service_stopped".into())
            })
        );
        assert_eq!(shown("written").unwrap().state, "written");
        assert_eq!(shown("open"), None);
        // 人の確定は残る。
        let record = store.approval(&id("sending")).unwrap().unwrap();
        assert_eq!(record.choice.as_deref(), Some("allow_once"));
        assert_eq!(
            store
                .finish_approval(at(4), &id("sending"), &written)
                .unwrap(),
            None
        );
    });
}

#[test]
fn an_unchecked_answer_cannot_close_a_versioned_confirmation() {
    both(|store| {
        open(store, "a");
        unchanged(store, "a", |store| {
            is_conflict(store.commit(at(1), vec![resolved("a", AttentionStatus::Answered)]));
        });
        // 提供元の都合で閉じるのは通る。答えも送達も付かない。
        let events = vec![resolved("a", AttentionStatus::Dismissed)];
        store.commit(at(1), events).unwrap();
        let record = store.approval(&id("a")).unwrap().unwrap();
        assert_eq!((record.choice, record.delivery), (None, None));
        let end = end(ApprovalEndState::Unknown);
        assert_eq!(store.finish_approval(at(2), &id("a"), &end).unwrap(), None);
        assert_eq!(
            answer(store, "a", &human("k", ApprovalChoice::AllowOnce), 1),
            ApprovalResolution::Closed {
                status: AttentionStatus::Dismissed,
                resolution: None
            }
        );
    });
}

#[test]
fn a_store_without_its_table_is_an_error_and_unreadable_values_are_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = sqlite(dir.path());
    open(&mut store, "a");
    open(&mut store, "b");
    raw(dir.path())
        .execute_batch(
            "UPDATE approvals SET choices = '壊れた' WHERE attention = 'a';
             UPDATE approvals SET delivery = 'new', reason = 'why' WHERE attention = 'b';",
        )
        .unwrap();
    let open_items = store.state().unwrap().open_attention;
    let offer = |i: usize| {
        let permission: &PermissionRequest = open_items[i].permission.as_ref().unwrap();
        permission.approval.clone().unwrap()
    };
    assert!(offer(0).choices.is_empty());
    assert_eq!(offer(1).delivery.unwrap().state, "new");
    // 知らない送達が入っていても、確かめずに答えたことにはできない。
    is_conflict(store.commit(at(1), vec![resolved("b", AttentionStatus::Answered)]));

    raw(dir.path())
        .execute_batch("DROP TABLE approvals;")
        .unwrap();
    assert!(matches!(store.state(), Err(StoreError::Io(_))));
    let close = resolved("a", AttentionStatus::Answered);
    assert!(matches!(
        store.commit(at(1), vec![close]),
        Err(StoreError::Io(_))
    ));
}

/// 表のない版の保存先では、権限の確認を今までどおり読み、閉じる。
#[test]
fn a_store_before_the_table_reads_and_closes_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStore::create_up_to_version(location(dir.path()), 45).unwrap();
    let item = ask("a", None);
    store
        .commit(at(0), vec![DeckEvent::AttentionOpened(item.clone())])
        .unwrap();
    assert_eq!(store.attention(&id("a")).unwrap(), item);
    assert_eq!(store.state().unwrap().open_attention, [item]);
    store
        .commit(at(1), vec![resolved("a", AttentionStatus::Answered)])
        .unwrap();
    assert_eq!(store.closed_attention(1).unwrap()[0].answer, Some(allow()));
}

/// 監査の修復は、版のある確認を取り下げ、ほかの直しも一緒に通す。
#[test]
fn a_repair_dismisses_a_versioned_confirmation_with_the_rest() {
    both(|store| {
        let binding = WorkBinding {
            session: SessionId("s".into()),
            target: BindingTarget::Project(ProjectId("p".into())),
        };
        let mut write = opening(&ask("a", Some(ALL)));
        write.events.extend([
            DeckEvent::BindingAdded(binding),
            DeckEvent::AttentionOpened(ask("claude", None)),
        ]);
        store.write(at(0), write).unwrap();
        let checks = ["binding_without_session", "open_attention_without_session"];
        let plan = plan_repair(&store.state().unwrap(), &checks, at(1));
        store.commit(at(1), plan.events).unwrap();
        let state = store.state().unwrap();
        assert!(state.bindings.is_empty() && state.open_attention.is_empty());
        let status = |name| store.attention(&id(name)).unwrap().status;
        assert_eq!(status("a"), AttentionStatus::Dismissed);
        assert_eq!(status("claude"), AttentionStatus::Answered);
    });
}
