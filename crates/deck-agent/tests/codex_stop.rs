//! 「止める」の期限と回収（#90 設計 v2.9l 2.6）。最初に頼んだときから数え、対象のターンの終わりを確かめられなければ、
//! どこから頼んだ中断でも世代を回収する。

mod codex_support;

use codex_support::*;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, AnswerCause as C, ApprovalChoice, ApprovalRecovery as R, BotStopRequest,
    ExecutorSignal, StopOp, StopPort, StopResult,
};
use serde_json::json;

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(Instant::now() < deadline, "待ちきれなかった: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn collected(world: &World) -> bool {
    world.closes.load(Ordering::SeqCst) == 1
}

/// 終わりが来ない。もう一度止めても、期限は延びず、中断も増えない。
#[test]
fn a_stop_without_an_end_is_collected_from_the_first_request() {
    for silent in [false, true] {
        let mut opts = Opts {
            interrupt_timeout: Duration::from_millis(1000),
            // 応答の期限より、「止める」の期限が先に来るようにする。
            rpc_timeout: Duration::from_secs(30),
            prompt: (!silent).then_some("go"),
            ..Opts::default()
        };
        opts.script.silent_start = silent;
        let mut h = Harness::try_new(opts).unwrap();
        let world = h.world();
        if silent {
            // 始まったことも分からないまま。
            h.runtime.send(&h.session, "go").unwrap();
        }
        let first = Instant::now();
        h.runtime.interrupt(&h.session).unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert!(!collected(&world));
        h.runtime.interrupt(&h.session).unwrap();
        wait("回収", || collected(&world));
        assert!(
            first.elapsed() < Duration::from_millis(1750),
            "2回目から数えない"
        );
        assert_eq!(world.count_method("turn/interrupt"), usize::from(!silent));
    }
}

/// 止まったと分かれば、会話は残り、次の発言が渡る。期限が過ぎても回収しない。
#[test]
fn a_stop_that_ends_keeps_the_conversation() {
    let mut opts = Opts::default();
    opts.script.ack_interrupt = true;
    let mut h = Harness::try_new(opts).unwrap();
    let world = h.world();
    h.runtime.interrupt(&h.session).unwrap();
    start_turn(&mut h.runtime, &h.session, "next");
    wait("次の発言", || world.count_method("turn/start") == 2);
    std::thread::sleep(Duration::from_millis(250));
    assert!(!collected(&world));
    assert_eq!(world.count_method("turn/interrupt"), 1);
}

/// 利用者の「止める」のあとの答えは、二重には止めず、止めている途中と答える。
#[test]
fn an_answer_during_a_stop_does_not_interrupt_twice() {
    // 許可も、もう書けない。答えのすぐ後に、提供元が要求を取り下げても同じ。
    let cancel = (ApprovalChoice::Cancel, C::CancelUnrepresentable);
    let allow = (ApprovalChoice::AllowOnce, C::ScopeRevokedAtAssembly);
    for ((choice, cause), withdrawn) in [(cancel, false), (allow, false), (allow, true)] {
        let mut h = Harness::try_new(Opts {
            interrupt_timeout: Duration::from_secs(1),
            ..Opts::default()
        })
        .unwrap();
        h.command_request(json!(7), "ls", work(), Some(json!(["accept"])));
        let (id, fp) = h.card(0);
        let world = h.world();
        h.runtime.interrupt(&h.session).unwrap();
        if withdrawn {
            let params = json!({ "threadId": "th1", "requestId": 7 });
            let line = json!({ "method": "serverRequest/resolved", "params": params });
            *h.hook.lock().unwrap() = Hook::AtRecovery(Box::new(Hook::Line(line.to_string())));
        }
        let answer = h.answer(&id, &fp, choice);
        let out = h.runtime.answer_approval(answer).unwrap();
        assert_eq!(out.cause, cause);
        assert_eq!(out.recovery, R::InterruptRequested, "{withdrawn}");
        wait("回収", || collected(&world));
        assert_eq!(world.count_method("turn/interrupt"), 1);
    }
}

/// 対応していない要求で止めたターンも、終わりが来なければ回収する。
#[test]
fn an_interrupt_the_deck_sent_by_itself_has_the_same_limit() {
    let h = Harness::try_new(Opts::default()).unwrap();
    let world = h.world();
    world.push_json(json!({ "id": 1, "method": "unknown/ask", "params": {} }));
    wait("回収", || collected(&world));
    assert_eq!(world.count_method("turn/interrupt"), 1);
}

/// 止めているターンが2つあれば、2つ目が終わっても、1つ目の期限で回収する。
#[test]
fn the_first_of_two_stops_keeps_its_own_limit() {
    let mut h = Harness::try_new(Opts {
        interrupt_timeout: Duration::from_millis(1000),
        ..Opts::default()
    })
    .unwrap();
    let world = h.world();
    let notice = |method: &str, status: &str| {
        let turn = json!({ "id": "tu2", "status": status });
        world.push_json(json!({ "method": method, "params": { "threadId": "th1", "turn": turn } }));
        world.read_all();
    };
    let first = Instant::now();
    h.runtime.interrupt(&h.session).unwrap();
    notice("turn/started", "inProgress");
    std::thread::sleep(Duration::from_millis(700));
    h.runtime.interrupt(&h.session).unwrap();
    world.settle("turn/interrupt");
    notice("turn/completed", "interrupted");
    assert!(!collected(&world));
    wait("回収", || collected(&world));
    assert!(first.elapsed() < Duration::from_millis(1650));
    assert_eq!(world.count_method("turn/interrupt"), 2);
}

/// 持ち主の分からないカードが残る間は、次の発言を始めない。答えても、止めたことを確かめられないので、中断を向けずに回収する。
/// 応答を待つ間に要求が来ていたのに断られたときも、どのターンのものか分からないので回収する。
#[test]
fn a_leftover_card_never_interrupts_the_next_message() {
    for asked_while_starting in [false, true] {
        let mut opts = Opts {
            prompt: None,
            rpc_timeout: Duration::from_secs(30),
            ..Opts::default()
        };
        opts.script.silent_start = true;
        let mut h = Harness::try_new(opts).unwrap();
        let world = h.world();
        if asked_while_starting {
            h.runtime.start_turn(&h.session, "a", "a").unwrap();
            world.settle("turn/start");
        }
        h.command_request(json!(7), "ls", work(), None);
        let (id, fp) = h.card(0);
        h.runtime.start_turn(&h.session, "b", "b").unwrap_err();
        if asked_while_starting {
            let calls = |frame: &&serde_json::Value| frame["method"] == "turn/start";
            let call = world.sent().iter().find(calls).unwrap()["id"].clone();
            world.push_json(json!({ "id": call, "error": { "code": 1, "message": "no" } }));
        } else {
            let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
            let out = h.runtime.answer_approval(answer).unwrap();
            assert_eq!(out.cause, C::ScopeRevokedAtAssembly);
            assert_eq!(out.recovery, R::Reaping);
        }
        wait("回収", || collected(&world));
        assert_eq!(world.count_method("turn/interrupt"), 0);
        let starts = world.count_method("turn/start");
        assert_eq!(starts, usize::from(asked_while_starting));
        // 知らせてよいのは、準備ができたことと、会話を片付けたことだけ。
        let told = |signal: &ExecutorSignal| {
            let known = |s| {
                matches!(
                    s,
                    &ExecutorSignal::Ready { .. } | &ExecutorSignal::Broken { .. }
                )
            };
            !known(signal)
        };
        h.drain();
        assert!(!h.runtime.drain_signals().iter().any(told));
    }
}

/// 止めたターンが裏にコマンドを残した。確かめ直しても消えなければ回収し、消えれば会話を残す。
#[test]
fn a_leftover_command_is_cleaned_or_collected() {
    for gone in [false, true] {
        let mut opts = Opts {
            interrupt_timeout: Duration::from_millis(1000),
            ..Opts::default()
        };
        opts.script.ack_interrupt = true;
        opts.script.terminals = vec!["c".into()];
        let mut h = Harness::try_new(opts).unwrap();
        let world = h.world();
        // 裏の端末の口は、これを有効にしないと使えない。
        let capabilities = json!({ "experimentalApi": true });
        assert_eq!(world.sent()[0]["params"]["capabilities"], capabilities);
        let item = json!({ "type": "commandExecution", "id": "c" });
        let params = json!({ "threadId": "th1", "turnId": "tu1", "item": item });
        world.push_json(json!({ "method": "item/started", "params": params }));
        world.read_all();
        let started = Instant::now();
        h.runtime.interrupt(&h.session).unwrap();
        world.settle("turn/interrupt");
        let list = "thread/backgroundTerminals/list";
        wait("確かめ直す", || world.count_method(list) >= 3);
        h.runtime.start_turn(&h.session, "x", "x").unwrap_err();
        assert_eq!(world.count_method("turn/start"), 1);
        if gone {
            world.script.lock().unwrap().terminals.clear();
            start_turn(&mut h.runtime, &h.session, "next");
            wait("次の発言", || world.count_method("turn/start") == 2);
            std::thread::sleep(Duration::from_millis(1100));
            assert!(!collected(&world));
        } else {
            wait("回収", || collected(&world));
            assert!(started.elapsed() >= Duration::from_millis(1000));
            assert!(world.count_method(list) <= 10);
        }
        assert_eq!(world.count_method("thread/backgroundTerminals/clean"), 1);
        assert_eq!(world.count_method("turn/interrupt"), 1);
    }
}

/// 停止ポート（#773）の中断も同じ。動いているターンがなければ、何も送らずに成功する。
#[test]
fn a_stop_port_interrupt_has_the_same_limit() {
    for prompt in [Some("go"), None] {
        let opts = Opts {
            prompt,
            ..Opts::default()
        };
        let launcher = launcher(&opts);
        let port = StopPort::new(1);
        let mut runtime = runtime_for(&launcher, &Arc::default(), &Arc::default(), &opts)
            .with_stop_port(port.clone());
        start_ready(&mut runtime, spec(opts.prompt)).unwrap();
        let world = launcher.worlds.lock().unwrap()[0].clone();
        if prompt.is_some() {
            world.settle("turn/start");
        }
        let (registered, _, scope_digest) = port.registered().pop().unwrap();
        let request = |id: &str| BotStopRequest {
            request_id: id.into(),
            stop_generation: 1,
            execution_id: registered.execution_id.clone(),
            execution_generation: registered.execution_generation,
            service_boot: registered.service_boot,
            scope_digest: scope_digest.clone(),
            op: StopOp::Interrupt,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        world
            .descendants_alive
            .store(prompt.is_some(), Ordering::SeqCst);
        let done = port.request(request("1"), deadline).unwrap();
        assert_eq!(done.result, StopResult::InterruptAcknowledged);
        if prompt.is_some() {
            // 回収を始めたあとは、届かないので、成功とは答えない。
            wait("回収の始まり", || {
                world.kills.load(Ordering::SeqCst) > 0
            });
            let late = port.request(request("2"), deadline).unwrap();
            assert_eq!(late.result, StopResult::Unknown);
            world.descendants_alive.store(false, Ordering::SeqCst);
            wait("回収", || collected(&world));
            assert_eq!(world.count_method("turn/interrupt"), 1);
        } else {
            std::thread::sleep(Duration::from_millis(250));
            assert!(!collected(&world));
            assert_eq!(world.count_method("turn/interrupt"), 0);
        }
    }
}
