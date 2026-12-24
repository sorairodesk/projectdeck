//! Codex へ書く順番（#90 設計 v2.9l 2章）：状態を変えた順に書く、書けなくなったら後ろを捨てて回収する、相手が読まなくても
//! ほかの操作を待たせない。偽のプロセスを動かす（外部通信なし）。

mod codex_support;

use codex_support::*;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswerErrorKind as K,
    ApprovalAnswerOutcome, ApprovalChoice, ApprovalRecovery as R, BotStopRequest,
    ExpiryDeliveryCause, StopOp, StopPort, StopResult,
};
use serde_json::{Value, json};

/// 書き込みの上限を短くした一式。
fn short() -> Opts {
    Opts {
        write_limit: Duration::from_millis(300),
        ..Opts::default()
    }
}

fn card(opts: Opts, rpc: Value) -> (Harness, String, String) {
    let mut h = Harness::try_new(opts).unwrap();
    h.command_request(rpc, "ls", work(), None);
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

fn note(method: &str, params: Value) -> String {
    json!({ "method": method, "params": params }).to_string()
}

fn withdrawn(rpc: Value) -> String {
    let params = json!({ "threadId": "th1", "requestId": rpc });
    note("serverRequest/resolved", params)
}

fn turn_over() -> String {
    let turn = json!({ "id": "tu1", "status": "completed" });
    note("turn/completed", json!({ "threadId": "th1", "turn": turn }))
}

/// 答えを組み立ててから書くまでに起きたことは、許可を止める。答えは1回きりのまま。
#[test]
fn what_arrives_between_the_answer_and_the_write_stops_an_allow() {
    for line in [withdrawn(json!(7)), turn_over(), "{".to_string()] {
        let (mut h, id, fp) = card(Opts::default(), json!(7));
        *h.hook.lock().unwrap() = Hook::Line(line.clone());
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        let out = h.runtime.answer_approval(answer.clone()).unwrap();
        assert_eq!((out.delivery, out.cause), (D::NotSent, C::WriterRejected));
        let again = h.runtime.answer_approval(answer).unwrap_err();
        assert_eq!(again.kind, K::AlreadyConsumed);
        std::thread::sleep(Duration::from_millis(30));
        assert!(h.world().decisions().is_empty(), "{line}");
    }
}

/// 答えを組み立ててから書くまでに回収が始まっても、許可は書かない。
#[test]
fn a_collection_that_starts_before_the_write_stops_an_allow() {
    for choice in [ApprovalChoice::AllowOnce, ApprovalChoice::Deny] {
        let (mut h, id, fp) = card(Opts::default(), json!(7));
        let world = h.world();
        let collect = h.runtime.reap_trigger(&h.session).unwrap();
        *h.hook.lock().unwrap() = Hook::Call(Arc::new(collect));
        let out = h.runtime.answer_approval(h.answer(&id, &fp, choice));
        let out = out.unwrap();
        assert_eq!((out.delivery, out.cause), (D::NotSent, C::WriterRejected));
        wait("回収", || world.closes.load(Ordering::SeqCst) == 1);
        assert!(world.decisions().is_empty());
        assert_eq!(world.count_method("turn/interrupt"), 0);
    }
}

/// 書き始めたあとの取り下げとターンの終わりは、その返信を止めも、2件目や回収を起こしもしない。
#[test]
fn what_arrives_during_the_write_changes_nothing() {
    let (mut h, id, fp) = card(Opts::default(), json!(7));
    let world = h.world();
    *world.unread.lock().unwrap() = Some("decision");
    let answering = std::thread::spawn(move || {
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        let out = h.runtime.answer_approval(answer);
        (h, out)
    });
    wait("書き始め", || world.blocked.load(Ordering::SeqCst));
    world.push(withdrawn(json!(7)));
    world.push(turn_over());
    std::thread::sleep(Duration::from_millis(50));
    *world.unread.lock().unwrap() = None;
    let (h, out) = answering.join().unwrap();
    let written = ApprovalAnswerOutcome::new(D::Written, C::None, R::NotNeeded);
    assert_eq!(out.ok(), written);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(world.decisions(), [(json!(7), "accept".to_string())]);
    assert_eq!(world.count_method("turn/interrupt"), 0);
    assert_eq!(world.closes.load(Ordering::SeqCst), 0);
    drop(h);
}

/// 相手が発言を読まない。その間も、届いた行は読み、操作は待たない。上限を過ぎたら回収する。
#[test]
fn a_peer_that_stops_reading_is_collected_without_blocking_anyone() {
    let opts = Opts {
        prompt: None,
        ..short()
    };
    let mut h = Harness::try_new(opts).unwrap();
    let world = h.world();
    *world.unread.lock().unwrap() = Some("turn/start");
    let started = Instant::now();
    h.runtime.send(&h.session, "first").unwrap();
    h.runtime.send(&h.session, "second").unwrap();
    assert!(started.elapsed() < Duration::from_millis(200), "待たない");
    wait("止まる", || world.blocked.load(Ordering::SeqCst));
    // 書き込みが止まっている間に届いた要求も、カードになる。
    h.command_request(json!(7), "ls", work(), None);
    let (id, fp) = h.card(0);
    assert!(world.blocked.load(Ordering::SeqCst), "まだ止まっている");
    // 後ろに積んだ期限切れの断りは、書かれずに終わる。
    let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    assert_eq!(out.approval_delivery, D::NotSent);
    assert_eq!(out.cause, ExpiryDeliveryCause::ZeroByteWriteFailure);
    wait("回収", || world.closes.load(Ordering::SeqCst) == 1);
    assert!(world.decisions().is_empty());
    assert_eq!(world.count_method("turn/interrupt"), 0);
    assert!(h.runtime.send(&h.session, "third").is_err());
}

/// 相手が答えの行を読まない。届いたか分からないので「不明」。その間も、届いた行は読む。
#[test]
fn an_answer_the_peer_does_not_read_is_unknown() {
    let (mut h, id, fp) = card(short(), json!(7));
    let world = h.world();
    *world.unread.lock().unwrap() = Some("decision");
    let answering = std::thread::spawn(move || {
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        let out = h.runtime.answer_approval(answer).unwrap();
        (h, out)
    });
    wait("書き始め", || world.blocked.load(Ordering::SeqCst));
    world.push(note(
        "item/completed",
        json!({ "threadId": "th1", "item": { "type": "agentMessage", "id": "m", "text": "読んだ" } }),
    ));
    let (mut h, out) = answering.join().unwrap();
    assert_eq!(
        (out.delivery, out.cause),
        (D::Unknown, C::DeliveryUncertain)
    );
    assert_eq!(out.recovery, R::Reaping);
    let read = |event: &deck_api::DeckEvent| matches!(event, deck_api::DeckEvent::MessageAppended(message) if format!("{message:?}").contains("読んだ"));
    h.wait_until("届いた行", |h| h.events.iter().any(read));
    wait("回収", || world.closes.load(Ordering::SeqCst) == 1);
    assert_eq!(world.count_method("turn/interrupt"), 0);
}

/// 溜まりすぎたら、待たずに諦めて回収する。溜めた行は1行も書かない。
#[test]
fn too_many_waiting_lines_break_the_channel_at_once() {
    let h = Harness::try_new(Opts {
        interrupt_timeout: Duration::from_secs(30),
        ..Opts::default()
    })
    .unwrap();
    let world = h.world();
    *world.unread.lock().unwrap() = Some("unsupported request");
    let ask = |n: usize| {
        for id in 0..n {
            world.push_json(json!({ "id": id, "method": "unknown/ask", "params": {} }));
        }
        world.read_all();
    };
    // 1行目は書いている途中で止まる。後ろに、中断の1行と、エラーの返信を溜める。
    ask(1);
    wait("止まる", || world.blocked.load(Ordering::SeqCst));
    let before = world.total_frames();
    let started = Instant::now();
    ask(255);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(world.kills.load(Ordering::SeqCst), 0, "256行まで溜める");
    ask(1);
    wait("回収", || world.closes.load(Ordering::SeqCst) == 1);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(world.total_frames(), before);
}

/// 届いた行への返信と、利用者の発言が同時に走っても、状態を変えた順に書く。1行への返信の間に、ほかの行は入らない。
#[test]
fn lines_are_written_in_the_order_the_state_changed() {
    let mut h = Harness::try_new(Opts {
        interrupt_timeout: Duration::from_secs(30),
        ..Opts::default()
    })
    .unwrap();
    let world = h.world();
    for round in 0..300 {
        let turns = world.count_method("turn/start");
        h.runtime.send(&h.session, "next").unwrap();
        // 断りと中断を返す行。
        let ask = json!({ "id": 1000 + round, "method": "unknown/ask", "params": {} });
        // ターンの終わり（次の発言が始まる）と、利用者の「止める」が、同時に届く。どちらが先でも、中断は1件出る。
        let turn = json!({ "id": format!("tu{turns}"), "status": "completed" });
        let params = json!({ "threadId": "th1", "turn": turn });
        if round % 3 == 0 {
            world.push_json(ask);
            world.settle("turn/interrupt");
        }
        let end = json!({ "method": "turn/completed", "params": params });
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_micros(round * 7 % 90));
                world.push_json(end);
            });
            if round % 3 != 2 {
                // 次は、まだ止めていないターンで断る。
                h.runtime.interrupt(&h.session).unwrap();
            }
        });
        wait("次のターン", || {
            world.count_method("turn/start") > turns
        });
        world.read_all();
    }
    let frames = world.sent();
    let calls: Vec<i64> = frames
        .iter()
        .filter(|frame| frame.get("method").is_some())
        .filter_map(|frame| frame["id"].as_i64())
        .collect();
    assert!(calls.is_sorted_by(|a, b| a < b), "番号を付けた順に書く");
    // 中断は、断りの返信と同じ1行への返信なので、必ずすぐ後ろに続く。
    let interrupts = |at: &usize| frames[*at]["method"] == "turn/interrupt";
    let interrupts: Vec<usize> = (0..frames.len()).filter(interrupts).collect();
    assert!(interrupts.len() >= 100);
    let errors = (0..frames.len()).filter(|at| frames[*at].get("error").is_some());
    let errors: Vec<usize> = errors.collect();
    assert_eq!(errors.len(), 100);
    assert!(errors.iter().all(|at| interrupts.contains(&(at + 1))));
}

/// 子が終わっていれば、発言を積まずに断る。
#[test]
fn a_message_to_a_dead_child_is_refused_before_it_is_queued() {
    for left in [false, true] {
        let mut h = Harness::try_new(Opts::default()).unwrap();
        let world = h.world();
        world.descendants_alive.store(left, Ordering::SeqCst);
        world.gone.store(true, Ordering::SeqCst); // 標準出力は、まだ開いている。
        let before = world.count_method("turn/start");
        for _ in 0..2 {
            let refused = h.runtime.send(&h.session, "after").unwrap_err();
            assert!(matches!(refused, AgentError::Exited { .. }), "{refused:?}");
        }
        assert_eq!(world.count_method("turn/start"), before);
        world.descendants_alive.store(false, Ordering::SeqCst);
        h.wait_until("終わり", |h| {
            h.last_state() == Some(deck_api::SessionState::Failed)
        });
    }
}

/// 親だけが終わって子孫が残る子には、中断を積まない（届かないのに「頼んだ」と答えない）。
#[test]
fn recovery_does_not_ask_a_dead_parent_to_interrupt() {
    let (mut h, id, fp) = card(Opts::default(), json!(7));
    let world = h.world();
    world.descendants_alive.store(true, Ordering::SeqCst);
    world.gone.store(true, Ordering::SeqCst);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
    let out = h.runtime.answer_approval(answer).unwrap();
    assert_eq!(out.recovery, R::Reaping);
    assert_eq!(world.count_method("turn/interrupt"), 0);
    world.descendants_alive.store(false, Ordering::SeqCst);
}

/// 停止ポート（#773）からの中断も、終わった子や、もう読まない子には「受け付けた」と答えない。
#[test]
fn a_stop_port_interrupt_is_not_acknowledged_when_it_cannot_arrive() {
    let interrupt = |port: &StopPort| {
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
        port.request(request, deadline).unwrap().result
    };
    for (dead, want) in [
        (None, StopResult::InterruptAcknowledged),
        (Some(true), StopResult::Unknown),
        (Some(false), StopResult::Unknown),
    ] {
        let opts = short();
        let launcher = launcher(&opts);
        let port = StopPort::new(1);
        let mut runtime = runtime_for(&launcher, &Arc::default(), &Arc::default(), &opts)
            .with_stop_port(port.clone());
        start_ready(&mut runtime, spec(Some("go"))).unwrap();
        let world = launcher.worlds.lock().unwrap()[0].clone();
        world.settle("turn/start");
        let mut before = 0;
        match dead {
            None => before = 1,
            // 親だけが終わり、標準出力は開いたまま。
            Some(true) => world.gone.store(true, Ordering::SeqCst),
            // 前の行を読まず、上限を過ぎた。回収が終わらないよう、子孫を残しておく。
            Some(false) => {
                world.descendants_alive.store(true, Ordering::SeqCst);
                *world.unread.lock().unwrap() = Some("turn/interrupt");
                assert_eq!(interrupt(&port), StopResult::InterruptAcknowledged);
                wait("諦める", || world.kills.load(Ordering::SeqCst) > 0);
            }
        }
        assert_eq!(interrupt(&port), want, "{dead:?}");
        if before == 1 {
            world.settle("turn/interrupt");
        }
        assert_eq!(world.count_method("turn/interrupt"), before);
        world.descendants_alive.store(false, Ordering::SeqCst);
    }
}

/// 作業中に終わらせると、中断を書いてから標準入力を閉じる。
#[test]
fn closing_a_working_session_writes_the_interrupt_first() {
    let mut h = Harness::try_new(Opts::default()).unwrap();
    let world = h.world();
    h.runtime.close(&h.session).unwrap();
    assert_eq!(world.closes.load(Ordering::SeqCst), 1);
    assert_eq!(world.count_method("turn/interrupt"), 1);
}

/// 子が自分で終わったら、書き込みのスレッドも終わる（標準入力が閉じる）。
#[test]
fn the_input_closes_when_the_child_ends_by_itself() {
    let h = Harness::try_new(Opts::default()).unwrap();
    let world = h.world();
    world.crash();
    wait("閉じる", || world.closes.load(Ordering::SeqCst) == 1);
    drop(h);
}
