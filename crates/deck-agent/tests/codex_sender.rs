//! 承認の答えの送り口（#90 設計 v2.9l 4章）：`runtime` を持たずに送る、取った時の世代にだけ送る、検査の後の「止める」を
//! 見落とさない。偽のプロセスを動かす（外部通信なし）。

mod codex_support;

use codex_support::*;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use deck_agent::fake::FakeCliLauncher;
use deck_agent::{
    AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswerErrorKind as K,
    ApprovalAnswerOutcome, ApprovalChoice, ApprovalRecovery as R, ApprovalValidationError as V,
    ClaudeRuntime, ExecutorRoute, ExpireApprovalErrorKind as XK, LaunchGeneration, LaunchSpec,
};
use deck_api::{AttentionStatus, HostId, SessionId, SessionState};
use serde_json::{Value, json};

const CODEX: ExecutorRoute = ExecutorRoute::CodexAppServer;

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(Instant::now() < deadline, "待ちきれなかった: {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// カードを `n` 件開く。
fn cards(opts: Opts, n: usize) -> (Harness, Vec<(String, String)>) {
    let mut h = Harness::try_new(opts).unwrap();
    for rpc in 0..n {
        h.command_request(json!(rpc), "ls", work(), None);
    }
    let cards = (0..n).map(|at| h.card(at)).collect();
    (h, cards)
}

/// 「止める」の期限で回収されない設定。
fn patient() -> Opts {
    Opts {
        interrupt_timeout: Duration::from_secs(30),
        ..Opts::default()
    }
}

/// 許可の1行を相手が読まず、答えが戻らない所まで進める。
fn stuck(h: &mut Harness, card: &(String, String)) -> thread::JoinHandle<ApprovalAnswerOutcome> {
    let world = h.world();
    *world.unread.lock().unwrap() = Some("decision");
    let sender = h.sender();
    let answer = h.answer(&card.0, &card.1, ApprovalChoice::AllowOnce);
    let answering = thread::spawn(move || sender.answer(answer).unwrap());
    wait("書き始め", || world.blocked.load(Ordering::SeqCst));
    answering
}

#[test]
fn a_stuck_answer_does_not_hold_up_other_sessions() {
    let (mut h, card) = cards(patient(), 1);
    let world = h.world();
    let answering = stuck(&mut h, &card[0]);
    let quick = |what: &str, act: &mut dyn FnMut()| {
        let started = Instant::now();
        act();
        assert!(started.elapsed() < Duration::from_secs(1), "{what}");
    };
    quick("起動", &mut || {
        let (started, events) = start_ready(&mut h.runtime, spec(Some("go"))).unwrap();
        h.events.extend(events);
        h.session = started.id;
        h.world().settle("turn/start");
    });
    h.generation = h.runtime.generation(&h.session).unwrap();
    h.command_request(json!(9), "ls", work(), None);
    let (id, fp) = h.card(1);
    quick("答え", &mut || {
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        assert_eq!(h.sender().answer(answer).unwrap().delivery, D::Written);
    });
    quick("発言", &mut || {
        // ターンの途中なので断る。断るのも待たない。
        h.runtime.send(&h.session, "next").unwrap_err();
        let turn = json!({ "id": "tu1", "status": "completed" });
        let params = json!({ "threadId": "th1", "turn": turn });
        h.world()
            .push_json(json!({ "method": "turn/completed", "params": params }));
        start_turn(&mut h.runtime, &h.session, "next");
    });
    quick("中断", &mut || h.runtime.interrupt(&h.session).unwrap());
    quick("終了", &mut || h.runtime.close(&h.session).unwrap());
    assert!(world.blocked.load(Ordering::SeqCst) && !answering.is_finished());
    *world.unread.lock().unwrap() = None;
    assert_eq!(answering.join().unwrap().delivery, D::Written);
}

/// 同じ会話を終わらせても、runtime を捨てても、待たされない。答えは「届いたか分からない」になる。
#[test]
fn a_stuck_answer_does_not_hold_up_the_end_of_its_session() {
    for drop_all in [false, true] {
        let (mut h, card) = cards(patient(), 1);
        let answering = stuck(&mut h, &card[0]);
        let started = Instant::now();
        if drop_all {
            drop(h);
        } else {
            h.runtime.close(&h.session).unwrap();
        }
        let out = answering.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "{drop_all}");
        assert_eq!(
            (out.delivery, out.cause),
            (D::Unknown, C::DeliveryUncertain)
        );
        assert_eq!(out.recovery, R::AlreadyGone);
    }
}

/// 詰まっている間に「止める」。書き始めた許可は取り消せないので、期限で回収する。後ろに積んだ許可は書かない。
#[test]
fn a_stop_during_a_stuck_answer_drops_the_next_allow() {
    let (mut h, card) = cards(Opts::default(), 2);
    let world = h.world();
    let first = stuck(&mut h, &card[0]);
    let sender = h.sender();
    let answer = h.answer(&card[1].0, &card[1].1, ApprovalChoice::AllowOnce);
    let second = thread::spawn(move || sender.answer(answer).unwrap());
    let sender = h.sender();
    wait("2件目の消費", || {
        sender.choices(&card[1].0).unwrap().is_empty()
    });
    h.runtime.interrupt(&h.session).unwrap();
    let first = first.join().unwrap();
    assert_eq!(first.delivery, D::Unknown);
    let second = second.join().unwrap();
    assert_eq!(
        (second.delivery, second.cause),
        (D::NotSent, C::WriterRejected)
    );
    assert!(world.decisions().is_empty());
}

/// 送るのと同時に終わらせる。中断の後ろに許可が出ることはない。
#[test]
fn an_allow_never_follows_the_interrupt_of_a_close() {
    // 一度に起こしすぎると、重い機械では準備が期限に間に合わない。
    for first in (0..32_u64).step_by(8) {
        thread::scope(|scope| {
            for round in first..first + 8 {
                scope.spawn(move || {
                    let (mut h, card) = cards(patient(), 1);
                    let world = h.world();
                    let sender = h.sender();
                    let answer = h.answer(&card[0].0, &card[0].1, ApprovalChoice::AllowOnce);
                    let answering = thread::spawn(move || {
                        thread::sleep(Duration::from_micros(round * 20 % 300));
                        sender.answer(answer)
                    });
                    h.runtime.close(&h.session).unwrap();
                    let _ = answering.join().unwrap();
                    let frames = world.sent();
                    let at = |found: &dyn Fn(&Value) -> bool| frames.iter().position(found);
                    let interrupt = at(&|frame| frame["method"] == "turn/interrupt");
                    let allow = at(&|frame| frame.pointer("/result/decision").is_some());
                    if let (Some(interrupt), Some(allow)) = (interrupt, allow) {
                        assert!(allow < interrupt, "{frames:?}");
                    }
                });
            }
        });
    }
}

#[test]
fn an_old_sender_never_reaches_the_next_generation() {
    let mut h = Harness::new();
    let mut spec = spec(Some("go"));
    spec.session_id = Some(SessionId("same".into()));
    let mut start = |h: &mut Harness| {
        spec.generation = Some(new_generation());
        let (started, events) = start_ready(&mut h.runtime, spec.clone()).unwrap();
        h.events.extend(events);
        h.session = started.id;
        h.generation = h.runtime.generation(&h.session).unwrap();
        h.world().settle("turn/start");
        h.command_request(json!(7), "ls", work(), None);
    };
    start(&mut h);
    let old = h.card(0);
    let (sender, world) = (h.sender(), h.world());
    let allow = h.answer(&old.0, &old.1, ApprovalChoice::AllowOnce);
    let expiry = h.expiry(&old.0, &old.1);
    h.runtime.close(&h.session).unwrap();
    for again in [false, true] {
        if again {
            start(&mut h);
            h.card(1);
        }
        assert_eq!(sender.validate(&allow), Err(V::RpcBindingMissing));
        let error = sender.answer(allow.clone()).unwrap_err();
        assert_eq!(
            (error.kind, error.recovery),
            (K::RpcBindingMissing, R::NotNeeded)
        );
        let error = sender.expire(expiry.clone()).unwrap_err();
        assert_eq!(
            (error.kind, error.recovery),
            (XK::RpcBindingMissing, R::NotNeeded)
        );
    }
    thread::sleep(Duration::from_millis(30));
    assert!(world.decisions().is_empty() && h.world().decisions().is_empty());
    assert_eq!(h.last_state(), Some(SessionState::WaitingPermission));
    assert!(!h.sender().choices(&h.cards()[1]).unwrap().is_empty());
}

/// 検査 → 頼んでいないターン → 止める → 元のターンに戻る → 答え。許可は出さない。断りは出す。
#[test]
fn an_allow_checked_before_a_stop_is_not_written_after_it() {
    for choice in [ApprovalChoice::AllowOnce, ApprovalChoice::Deny] {
        let (mut h, card) = cards(patient(), 1);
        let world = h.world();
        let sender = h.sender();
        let mut answer = h.answer(&card[0].0, &card[0].1, choice);
        let stamp = sender.validate(&answer).unwrap();
        assert_eq!(sender.validate(&answer), Ok(stamp.clone()));
        let turn = |id: &str| {
            let params = json!({ "threadId": "th1", "turn": { "id": id } });
            world.push_json(json!({ "method": "turn/started", "params": params }));
            world.read_all();
        };
        // 検査し直しても選べるが、証票は変わっている。もう止めているターンを、また止めたときも同じ。
        let mut last = stamp.clone();
        for _ in 0..2 {
            turn("tu9");
            h.runtime.interrupt(&h.session).unwrap();
            turn("tu1");
            let next = sender.validate(&answer).unwrap();
            assert_ne!(next, last);
            last = next;
        }
        answer.stamp = Some(stamp);
        let out = sender.answer(answer).unwrap();
        if choice == ApprovalChoice::Deny {
            assert_eq!(out.delivery, D::Written);
            continue;
        }
        assert_eq!(
            (out.delivery, out.cause),
            (D::NotSent, C::ScopeRevokedAtAssembly)
        );
        world.settle("turn/interrupt");
        assert!(world.decisions().is_empty());
        h.assert_closed(&card[0].0);
    }
}

/// 状態のロックが空かなければ、長く待たずに「調べられなかった」とする。
#[test]
fn a_check_does_not_wait_long_for_a_busy_session() {
    let (mut h, card) = cards(patient(), 2);
    let (held, holding) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    *h.hook.lock().unwrap() = Hook::Call(Arc::new(move || {
        held.send(()).unwrap();
        let _ = released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3));
    }));
    let sender = h.sender();
    let first = h.answer(&card[0].0, &card[0].1, ApprovalChoice::AllowOnce);
    let answering = thread::spawn(move || sender.answer(first).unwrap());
    let sender = h.sender();
    let answer = h.answer(&card[1].0, &card[1].1, ApprovalChoice::AllowOnce);
    // 仕掛けは、書き込みのスレッドで、状態のロックを持ったまま動く。
    holding.recv_timeout(Duration::from_secs(5)).unwrap();
    let started = Instant::now();
    assert_eq!(sender.validate(&answer), Err(V::Unavailable));
    assert_eq!(sender.choices(&card[1].0), Err(V::Unavailable));
    assert!(started.elapsed() < Duration::from_secs(1));
    drop(release);
    assert_eq!(answering.join().unwrap().delivery, D::Written);
    assert!(sender.validate(&answer).is_ok());
    let choices = sender.choices(&card[1].0).unwrap();
    assert!(choices.contains(&ApprovalChoice::AllowOnce));
}

/// 書く直前に断られた答えでも、出来事なしで閉じる。待ちが2件なら、1件を閉じても待ったまま。
#[test]
fn an_answered_request_is_closed_without_an_event() {
    for hook in [Hook::AdvanceClockTo(DEADLINE), Hook::BumpGeneration] {
        let (mut h, card) = cards(patient(), 1);
        *h.hook.lock().unwrap() = hook;
        let answer = h.answer(&card[0].0, &card[0].1, ApprovalChoice::AllowOnce);
        assert_eq!(h.sender().answer(answer).unwrap().delivery, D::NotSent);
        h.assert_closed(&card[0].0);
    }
    // 期限、断り、組み立てる時の期限切れ（A2）、断りを表せない要求（A5）、範囲の外の許可（A7）。
    for case in 0..5 {
        let mut h = Harness::try_new(patient()).unwrap();
        for rpc in 0..2 {
            let cwd = if case == 4 { "/elsewhere" } else { work() };
            let decisions = (case == 3).then(|| json!(["accept"]));
            h.command_request(json!(rpc), "ls", cwd, decisions);
        }
        let card = [h.card(0), h.card(1)];
        if case == 2 {
            h.clock.store(DEADLINE, Ordering::SeqCst);
        }
        for (at, (id, fp)) in card.iter().enumerate() {
            let sender = h.sender();
            if case == 0 {
                sender.expire(h.expiry(id, fp)).unwrap();
            } else {
                let choice = match case {
                    1 | 3 => ApprovalChoice::Deny,
                    _ => ApprovalChoice::AllowOnce,
                };
                let out = sender.answer(h.answer(id, fp, choice)).unwrap();
                let cause = match case {
                    1 => C::None,
                    2 => C::DeadlineAtAssembly,
                    3 => C::CancelUnrepresentable,
                    _ => C::ScopeRevokedAtAssembly,
                };
                assert_eq!(out.cause, cause);
            }
            if at == 0 {
                h.drain();
                assert_eq!(h.last_state(), Some(SessionState::WaitingPermission));
                assert_eq!(sender.choices(id), Ok(Vec::new()));
            }
        }
        h.assert_closed(&card[1].0);
        let written = if case < 2 { 2 } else { 0 };
        assert_eq!(h.world().decisions().len(), written);
        // 答えた後に届く「解決した」の知らせでも、出さない。
        let world = h.world();
        for rpc in 0..2 {
            let params = json!({ "threadId": "th1", "requestId": rpc });
            world.push_json(json!({ "method": "serverRequest/resolved", "params": params }));
        }
        world.read_all();
        h.drain();
        assert!(h.resolved().is_empty());
    }
}

/// 答えないままターンが終わったカードは、今までどおり出来事で閉じる。
#[test]
fn a_card_left_at_the_end_of_its_turn_is_dismissed() {
    let (mut h, card) = cards(patient(), 1);
    let turn = json!({ "id": "tu1", "status": "completed" });
    let params = json!({ "threadId": "th1", "turn": turn });
    let world = h.world();
    world.push_json(json!({ "method": "turn/completed", "params": params }));
    world.read_all();
    h.drain();
    let closed: Vec<_> = h.resolved().iter().map(|r| r.status).collect();
    assert_eq!(closed, [AttentionStatus::Dismissed]);
    assert_eq!(h.sender().choices(&card[0].0), Ok(Vec::new()));
}

#[test]
fn claude_has_no_sender() {
    let launcher = FakeCliLauncher::with_scripts(vec![vec![]]);
    let mut runtime = ClaudeRuntime::new(launcher, HostId("host".into()));
    let id = runtime.start(LaunchSpec::work("/work")).unwrap().id;
    let generation = LaunchGeneration(1);
    let refused = runtime.approval_sender(CODEX, &id, generation).err();
    assert_eq!(refused, Some(K::WrongRoute));
    let gone = SessionId("gone".into());
    let refused = runtime.approval_sender(CODEX, &gone, generation).err();
    assert_eq!(refused, Some(K::StaleGeneration));
}
