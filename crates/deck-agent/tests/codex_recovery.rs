//! 出さなかった答えの後始末（#90 設計 v2.9l 2.7）：対象のターンが終わっているか、要求が取り下げられていれば、会話を
//! 残す。まだ止めるものが残るとき、通信路が壊れたとき、子が残るときは、今までどおり止めて回収する。

mod codex_support;

use codex_support::*;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswerOutcome, ApprovalChoice,
    ApprovalExpiryOutcome, ApprovalRecovery as R, ExpiryDeliveryCause as XC, ExpiryPlanKind as XP,
};
use serde_json::{Value, json};

fn card(decisions: Option<Value>) -> (Harness, String, String) {
    let mut h = Harness::new();
    h.command_request(json!(7), "ls", work(), decisions);
    let (id, fingerprint) = h.card(0);
    (h, id, fingerprint)
}

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(Instant::now() < deadline, "待ちきれなかった: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn withdrawn() -> Hook {
    let params = json!({ "threadId": "th1", "requestId": 7 });
    Hook::Line(json!({ "method": "serverRequest/resolved", "params": params }).to_string())
}

fn turn_over() -> Hook {
    let turn = json!({ "id": "tu1", "status": "completed" });
    let params = json!({ "threadId": "th1", "turn": turn });
    Hook::Line(json!({ "method": "turn/completed", "params": params }).to_string())
}

fn later(hook: Hook) -> Hook {
    Hook::AtRecovery(Box::new(hook))
}

/// 何も止めず、会話が続いている。`over`：ターンが終わったので、次の発言が渡る。終わっていなければ、終わってから渡る。
fn assert_alive(h: &mut Harness, over: bool) {
    std::thread::sleep(Duration::from_millis(30));
    let world = h.world();
    assert!(world.decisions().is_empty());
    assert_eq!(world.count_method("turn/interrupt"), 0);
    assert_eq!(world.closes.load(Ordering::SeqCst), 0);
    assert_eq!(world.kills.load(Ordering::SeqCst), 0);
    let before = world.count_method("turn/start");
    if !over {
        h.runtime.send(&h.session, "next").unwrap_err();
        assert_eq!(world.count_method("turn/start"), before);
        let turn = json!({ "id": "tu1", "status": "completed" });
        let params = json!({ "threadId": "th1", "turn": turn });
        world.push_json(json!({ "method": "turn/completed", "params": params }));
    }
    start_turn(&mut h.runtime, &h.session, "next");
    wait("次の発言", || {
        world.count_method("turn/start") == before + 1
    });
}

fn answered(d: D, c: C, r: R) -> ApprovalAnswerOutcome {
    ApprovalAnswerOutcome::new(d, c, r).expect("表にある組")
}

fn expired(p: XP, d: D, c: XC, r: R) -> ApprovalExpiryOutcome {
    ApprovalExpiryOutcome::new(p, d, c, r).expect("表にある組")
}

/// 答えを組み立ててから書くまでに、ターンが終わるか、要求が取り下げられた。返信は出さず、会話を残す。
#[test]
fn an_answer_that_became_pointless_keeps_the_conversation() {
    for over in [true, false] {
        let happen = || if over { turn_over() } else { withdrawn() };
        for choice in [ApprovalChoice::AllowOnce, ApprovalChoice::Deny] {
            let (mut h, id, fp) = card(None);
            *h.hook.lock().unwrap() = happen();
            let out = h.runtime.answer_approval(h.answer(&id, &fp, choice));
            let want = answered(D::NotSent, C::WriterRejected, R::NotNeeded);
            assert_eq!(out.unwrap(), want, "{over} {choice:?}");
            assert_alive(&mut h, over);
        }
        let (mut h, id, fp) = card(None);
        *h.hook.lock().unwrap() = happen();
        let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
        let want = expired(XP::Decline, D::NotSent, XC::WriterRejected, R::NotNeeded);
        assert_eq!(out, want, "{over}");
        assert_alive(&mut h, over);
    }
}

/// 期限を過ぎた答え・範囲の外の許可・表せない断りも、後始末を決める時にターンが終わっていれば、会話を残す。
#[test]
fn every_unsent_answer_is_settled_by_the_end_of_the_turn() {
    for cause in [C::DeadlineAtAssembly, C::DeadlineAtWriter] {
        let (mut h, id, fp) = card(None);
        *h.hook.lock().unwrap() = later(turn_over());
        if cause == C::DeadlineAtAssembly {
            h.clock.store(DEADLINE, Ordering::SeqCst);
        } else {
            // 書く直前に期限が来て、そのあとターンが終わる。
            let late = Hook::AdvanceClockTo(DEADLINE);
            *h.hook.lock().unwrap() = Hook::Many(vec![late, later(turn_over())]);
        }
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        let out = h.runtime.answer_approval(answer).unwrap();
        assert_eq!(out, answered(D::NotSent, cause, R::NotNeeded));
        assert_alive(&mut h, true);
    }
    let cases = [
        (
            json!(["accept"]),
            ApprovalChoice::Cancel,
            C::CancelUnrepresentable,
        ),
        (
            json!(["decline"]),
            ApprovalChoice::AllowOnce,
            C::ScopeRevokedAtAssembly,
        ),
    ];
    for (decisions, choice, cause) in cases {
        let (mut h, id, fp) = card(Some(decisions));
        *h.hook.lock().unwrap() = later(turn_over());
        let out = h.runtime.answer_approval(h.answer(&id, &fp, choice));
        assert_eq!(out.unwrap(), answered(D::NotSent, cause, R::NotNeeded));
        assert_alive(&mut h, true);
    }
    let (mut h, id, fp) = card(Some(json!(["accept"])));
    *h.hook.lock().unwrap() = later(turn_over());
    let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    let plan = XP::InterruptUnrepresentable;
    let want = expired(plan, D::NotSent, XC::DeclineUnrepresentable, R::NotNeeded);
    assert_eq!(out, want);
    assert_alive(&mut h, true);
}

/// 取消は、ターンを止めるために選ばれる。要求が取り下げられただけでは、止まっていない。
#[test]
fn a_cancel_still_stops_the_turn_when_only_the_request_is_gone() {
    for (decisions, late, cause) in [
        (json!(["accept"]), false, C::CancelUnrepresentable),
        (json!(["accept", "cancel"]), true, C::DeadlineAtAssembly),
        (json!(["accept", "cancel"]), false, C::WriterRejected),
    ] {
        let (mut h, id, fp) = card(Some(decisions));
        let at_writer = cause == C::WriterRejected;
        *h.hook.lock().unwrap() = if at_writer {
            withdrawn()
        } else {
            later(withdrawn())
        };
        if late {
            h.clock.store(DEADLINE, Ordering::SeqCst);
        }
        let answer = h.answer(&id, &fp, ApprovalChoice::Cancel);
        let out = h.runtime.answer_approval(answer).unwrap();
        assert_eq!(out, answered(D::NotSent, cause, R::InterruptRequested));
        h.world().settle("turn/interrupt");
        assert_eq!(h.world().count_method("turn/interrupt"), 1);
    }
}

/// 止めるものが残り得るときは、ターンの終わりが重なっても回収する。
#[test]
fn a_broken_channel_or_a_leftover_child_is_still_collected() {
    // 0バイトの書き込み障害。
    let (mut h, id, fp) = card(None);
    let world = h.world();
    *world.fault.lock().unwrap() = Some(Fault::ZeroBytes);
    *h.hook.lock().unwrap() = later(turn_over());
    let answer = h.answer(&id, &fp, ApprovalChoice::Deny);
    let out = h.runtime.answer_approval(answer).unwrap();
    assert_eq!(out, answered(D::NotSent, C::WriterRejected, R::Reaping));

    // 契約違反／回収の開始／親だけが終わって子孫が残る。
    for case in 0..3 {
        let (mut h, id, fp) = card(None);
        h.clock.store(DEADLINE, Ordering::SeqCst);
        let world = h.world();
        let mut happen = vec![turn_over()];
        match case {
            0 => happen.push(Hook::Line("{".into())),
            1 => {
                // 回収がすぐ終わって「もういない」にならないよう、子孫を残しておく。
                world.descendants_alive.store(true, Ordering::SeqCst);
                let collect = h.runtime.reap_trigger(&h.session).unwrap();
                happen.push(Hook::Call(Arc::new(collect)));
            }
            _ => {
                world.descendants_alive.store(true, Ordering::SeqCst);
                world.gone.store(true, Ordering::SeqCst);
            }
        }
        *h.hook.lock().unwrap() = later(Hook::Many(happen));
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        let out = h.runtime.answer_approval(answer).unwrap();
        assert_eq!(
            out,
            answered(D::NotSent, C::DeadlineAtAssembly, R::Reaping),
            "{case}"
        );
        world.descendants_alive.store(false, Ordering::SeqCst);
    }
}

/// 書いている途中でターンが終わった断りは、書いたとして扱う。
#[test]
fn a_refusal_being_written_when_the_turn_ends_is_written_once() {
    let (mut h, id, fp) = card(None);
    let world = h.world();
    *world.unread.lock().unwrap() = Some("decision");
    let answering = std::thread::spawn(move || {
        let answer = h.answer(&id, &fp, ApprovalChoice::Deny);
        let out = h.runtime.answer_approval(answer).unwrap();
        (h, out)
    });
    wait("書き始め", || world.blocked.load(Ordering::SeqCst));
    let Hook::Line(line) = turn_over() else {
        unreachable!()
    };
    world.push(line);
    std::thread::sleep(Duration::from_millis(30));
    *world.unread.lock().unwrap() = None;
    let (_h, out) = answering.join().unwrap();
    assert_eq!(out, answered(D::Written, C::None, R::NotNeeded));
    assert_eq!(world.decisions(), [(json!(7), "decline".to_string())]);
    assert_eq!(world.closes.load(Ordering::SeqCst), 0);
}
