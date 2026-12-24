//! 「止める」の期限と回収（#90 設計 v2.9l 2.6）。最初に頼んだときから数え、対象のターンの終わりを確かめられなければ、
//! どこから頼んだ中断でも世代を回収する。

mod codex_support;

use codex_support::*;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, AnswerCause as C, ApprovalChoice, ApprovalRecovery as R, BotStopRequest, StopOp,
    StopPort, StopResult,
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

/// 止まったと分かれば、会話は残り、次の発言が進む。期限が過ぎても回収しない。
#[test]
fn a_stop_that_ends_keeps_the_conversation() {
    let mut opts = Opts::default();
    opts.script.ack_interrupt = true;
    let mut h = Harness::try_new(opts).unwrap();
    let world = h.world();
    h.runtime.interrupt(&h.session).unwrap();
    h.runtime.send(&h.session, "next").unwrap();
    wait("次の発言", || world.count_method("turn/start") == 2);
    std::thread::sleep(Duration::from_millis(250));
    assert!(!collected(&world));
    assert_eq!(world.count_method("turn/interrupt"), 1);
}

/// 利用者の「止める」のあとの取消は、二重には止めず、止めている途中と答える。
#[test]
fn a_cancel_during_a_stop_does_not_interrupt_twice() {
    let mut h = Harness::try_new(Opts::default()).unwrap();
    h.command_request(json!(7), "ls", work(), Some(json!(["accept"])));
    let (id, fp) = h.card(0);
    let world = h.world();
    h.runtime.interrupt(&h.session).unwrap();
    let answer = h.answer(&id, &fp, ApprovalChoice::Cancel);
    let out = h.runtime.answer_approval(answer).unwrap();
    assert_eq!(out.cause, C::CancelUnrepresentable);
    assert_eq!(out.recovery, R::InterruptRequested);
    wait("回収", || collected(&world));
    assert_eq!(world.count_method("turn/interrupt"), 1);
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
        runtime.start(spec(opts.prompt)).unwrap();
        let world = launcher.worlds.lock().unwrap()[0].clone();
        if prompt.is_some() {
            world.settle("turn/start");
        }
        let (registered, _, scope_digest) = port.registered().pop().unwrap();
        let request = BotStopRequest {
            request_id: "r".into(),
            stop_generation: 1,
            execution_id: registered.execution_id,
            execution_generation: registered.execution_generation,
            service_boot: registered.service_boot,
            scope_digest,
            op: StopOp::Interrupt,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let done = port.request(request, deadline).unwrap();
        assert_eq!(done.result, StopResult::InterruptAcknowledged);
        if prompt.is_some() {
            wait("回収", || collected(&world));
            assert_eq!(world.count_method("turn/interrupt"), 1);
        } else {
            std::thread::sleep(Duration::from_millis(250));
            assert!(!collected(&world));
            assert_eq!(world.count_method("turn/interrupt"), 0);
        }
    }
}
