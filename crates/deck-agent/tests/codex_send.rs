//! Codex へ書く順番（#90 設計 v2.9l 2章）：状態を変えた順に書く、書けなくなったら後ろを捨てて回収する、相手が読まなくても
//! ほかの操作を待たせない。偽のプロセスを動かす（外部通信なし）。

mod codex_support;

use codex_support::*;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswerErrorKind as K,
    ApprovalAnswerOutcome, ApprovalChoice, ApprovalRecovery as R, BotStopRequest, ExecutorSignal,
    ExpiryDeliveryCause, StopOp, StopPort, StopResult,
};
use deck_api::{DeckEvent, SessionState};
use serde_json::{Value, json};

/// 書き込みの上限を短くした一式。
fn short() -> Opts {
    Opts {
        write_limit: Duration::from_millis(300),
        ..Opts::default()
    }
}

/// ほかの期限で回収されない一式。
fn patient() -> Opts {
    Opts {
        interrupt_timeout: Duration::from_secs(30),
        rpc_timeout: Duration::from_secs(30),
        ..Opts::default()
    }
}

/// `turn/start` に答えない相手。応答は試験が流す。
fn silent(opts: Opts) -> Harness {
    let mut opts = Opts {
        prompt: None,
        ..opts
    };
    opts.script.silent_start = true;
    Harness::try_new(opts).unwrap()
}

/// 試行の ID と結果。`Err` は断りの文。
type Signals = Vec<(String, Result<(), String>)>;

/// もう取り出した出来事と一緒に届いた、試行の合図。
fn signals(h: &mut Harness) -> Signals {
    let signals = h.runtime.drain_signals().into_iter();
    // 会話を片付けたわけは、試行の結果ではない。
    let signals = signals.filter(|signal| !matches!(signal, ExecutorSignal::Broken { .. }));
    let signals = signals.map(|signal| {
        let (session, generation, attempt, result) = match signal {
            ExecutorSignal::TurnAccepted {
                session,
                generation,
                attempt,
            } => (session, generation, attempt, Ok(())),
            ExecutorSignal::TurnRejected {
                session,
                generation,
                attempt,
                reason,
            } => (session, generation, attempt, Err(reason)),
            other => panic!("{other:?}"),
        };
        assert_eq!((&session, generation), (&h.session, h.generation));
        (attempt, result)
    });
    signals.collect()
}

/// 会話に出た発言の数と、新しい合図。
fn results(h: &mut Harness) -> (usize, Signals) {
    let said = |event: &&DeckEvent| matches!(event, DeckEvent::MessageAppended(_));
    let said = h.drain().iter().filter(said).count();
    (said, signals(h))
}

fn turn_ends(h: &Harness) -> usize {
    let over = |event: &&DeckEvent| matches!(event, DeckEvent::TurnFinished(_));
    h.events.iter().filter(over).count()
}

/// 最後の `turn/start` に答える。`turn` が `None` なら断る。
fn respond(world: &World, turn: Option<&str>) {
    let starts = |frame: &&Value| frame["method"] == "turn/start";
    let id = world.sent().iter().rfind(starts).unwrap()["id"].clone();
    world.push_json(match turn {
        Some(turn) => json!({ "id": id, "result": { "turn": { "id": turn } } }),
        None => json!({ "id": id, "error": { "code": 1, "message": "no" } }),
    });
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
        // 応答の期限より、書き込みの上限が先に来るようにする。
        rpc_timeout: Duration::from_secs(30),
        ..short()
    };
    let mut h = Harness::try_new(opts).unwrap();
    let world = h.world();
    *world.unread.lock().unwrap() = Some("turn/start");
    let started = Instant::now();
    h.runtime.start_turn(&h.session, "first", "a").unwrap();
    h.runtime.start_turn(&h.session, "second", "b").unwrap_err();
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
    h.runtime.start_turn(&h.session, "third", "c").unwrap_err();
    // 要求が届いているので、発言は会話に出ている。受け付けられたとは言わない。
    assert_eq!(results(&mut h), (1, vec![]));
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

/// 届いた行への返信と、利用者の操作が同時に走っても、状態を変えた順に書く。1行への返信の間に、ほかの行は入らない。
#[test]
fn lines_are_written_in_the_order_the_state_changed() {
    let mut h = Harness::try_new(patient()).unwrap();
    let world = h.world();
    for round in 0..300 {
        let turns = world.count_method("turn/start");
        // 断りと中断を返す行。
        let ask = json!({ "id": 1000 + round, "method": "unknown/ask", "params": {} });
        let turn = format!("tu{turns}");
        if round % 3 == 0 {
            world.push_json(ask);
            world.settle("turn/interrupt");
        }
        let stops = round % 3 != 2;
        if stops {
            let item = json!({ "type": "commandExecution", "id": format!("c{round}") });
            let params = json!({ "threadId": "th1", "turnId": turn, "item": item });
            world.push(note("item/started", params));
            world.read_all();
        }
        // ターンの終わりと、利用者の「止める」が、同時に届く。どちらが先でも、残ったコマンドを止める `clean` が、
        // 読む側か頼んだ側から1件出る。
        let turn = json!({ "id": turn, "status": "completed" });
        let end = note("turn/completed", json!({ "threadId": "th1", "turn": turn }));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_micros(round * 7 % 90));
                world.push(end);
            });
            if stops {
                h.runtime.interrupt(&h.session).unwrap();
            }
        });
        // 片づくまでは断られ、片づけば渡る。
        start_turn(&mut h.runtime, &h.session, "next");
        wait("次のターン", || {
            world.count_method("turn/start") > turns
        });
        world.settle("turn/start");
    }
    let frames = world.sent();
    let calls: Vec<i64> = frames
        .iter()
        .filter(|frame| frame.get("method").is_some())
        .filter_map(|frame| frame["id"].as_i64())
        .collect();
    assert!(calls.is_sorted_by(|a, b| a < b), "番号を付けた順に書く");
    // 中断は、断りの返信と同じ1行への返信なので、必ずすぐ後ろに続く。
    assert_eq!(world.count_method("turn/start"), 301);
    let clean = "thread/backgroundTerminals/clean";
    assert_eq!(world.count_method(clean), 200);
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
            let refused = h.runtime.start_turn(&h.session, "after", "a").unwrap_err();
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

/// 渡した試行ごとに、結果の合図が1つ返る。断られた後は、すぐ次を渡せる。
#[test]
fn each_attempt_gets_one_result() {
    let mut h = silent(patient());
    let world = h.world();
    for (n, turn) in [(1, None), (2, Some("tu1")), (3, None), (4, Some("tu2"))] {
        let attempt = format!("a{n}");
        let said = results(&mut h).0;
        h.runtime.start_turn(&h.session, "go", &attempt).unwrap();
        wait("渡る", || world.count_method("turn/start") == n);
        h.runtime.start_turn(&h.session, "x", "x").unwrap_err();
        assert_eq!(results(&mut h), (said, vec![]), "応答の前");
        respond(&world, turn);
        world.read_all();
        let result = turn.map(|_| ()).ok_or("no".to_string());
        let said = said + usize::from(turn.is_some());
        assert_eq!(results(&mut h), (said, vec![(attempt, result)]));
        if let Some(turn) = turn {
            let turn = json!({ "id": turn, "status": "completed" });
            let params = json!({ "threadId": "th1", "turn": turn });
            world.push(note("turn/completed", params));
            world.read_all();
        }
    }
    assert_eq!(world.count_method("turn/start"), 4);
    assert_eq!(world.closes.load(Ordering::SeqCst), 0);
    h.drain();
    assert_eq!(turn_ends(&h), 2);
}

/// 応答が期限までに来なければ回収する。届いたか分からないので、結果の合図は出さない。始まったと分かっていても、合図を
/// 待つ者がいない試行でも同じ。
#[test]
fn an_attempt_without_a_response_is_collected_at_the_limit() {
    for (started, with_id) in [(false, true), (true, true), (false, false)] {
        let mut h = silent(Opts::default());
        let world = h.world();
        let began = Instant::now();
        if with_id {
            h.runtime.start_turn(&h.session, "go", "a").unwrap();
        } else {
            h.runtime.send(&h.session, "go").unwrap();
        }
        world.settle("turn/start");
        if started {
            let turn = json!({ "id": "tu1" });
            let params = json!({ "threadId": "th1", "turn": turn });
            world.push(note("turn/started", params));
        }
        wait("回収", || world.closes.load(Ordering::SeqCst) == 1);
        assert!(began.elapsed() >= Duration::from_millis(400), "早すぎる");
        h.wait_until("終わり", |h| {
            h.last_state() == Some(SessionState::Failed)
        });
        assert_eq!(results(&mut h), (usize::from(started), vec![]));
        assert_eq!(turn_ends(&h), usize::from(started));
        h.runtime.start_turn(&h.session, "x", "x").unwrap_err();
        assert_eq!(world.count_method("turn/start"), 1);
    }
}

/// 期限は試行ごとに計る。前の試行の期限が来ても、応答を待っている次の試行を回収しない。
#[test]
fn the_limit_of_an_answered_attempt_does_not_end_the_next_one() {
    let mut h = silent(Opts {
        rpc_timeout: Duration::from_millis(1000),
        ..Opts::default()
    });
    let world = h.world();
    h.runtime.start_turn(&h.session, "go", "a").unwrap();
    world.settle("turn/start");
    std::thread::sleep(Duration::from_millis(600));
    // 断られてすぐ次を渡すので、見張りから見ると、ずっと応答を待っている。
    respond(&world, None);
    start_turn(&mut h.runtime, &h.session, "b");
    // 1つ目の期限は過ぎたが、2つ目の期限はまだ。
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(world.closes.load(Ordering::SeqCst), 0);
    assert_eq!(world.kills.load(Ordering::SeqCst), 0);
    respond(&world, Some("tu1"));
    world.read_all();
    let want = [("a", Err("no".to_string())), ("b", Ok(()))];
    let want = want.map(|(attempt, result)| (attempt.to_string(), result));
    assert_eq!(results(&mut h), (1, want.to_vec()));
}

/// 期限ちょうどに応答が来た。回収が始まっていても、合図は多くて1つで、出たら発言も出ている。合図がなければ回収する。
#[test]
fn a_response_at_the_limit_gives_at_most_one_result() {
    for (at, turn) in [
        (380, Some("tu1")),
        (395, None),
        (400, Some("tu1")),
        (405, None),
    ] {
        let mut h = silent(Opts::default());
        let world = h.world();
        let began = Instant::now();
        h.runtime.start_turn(&h.session, "go", "a").unwrap();
        world.settle("turn/start");
        let limit = Duration::from_millis(at);
        std::thread::sleep(limit.saturating_sub(began.elapsed()));
        respond(&world, turn);
        std::thread::sleep(Duration::from_millis(200));
        let collected = world.closes.load(Ordering::SeqCst) == 1;
        let (said, signals) = results(&mut h);
        match &signals[..] {
            [] => assert!(collected && said == 0, "{at}"),
            [(_, result)] => {
                assert_eq!(result.is_ok(), turn.is_some(), "{at}");
                assert_eq!(said, usize::from(turn.is_some()), "{at}");
            }
            _ => panic!("{at}: {signals:?}"),
        }
    }
}

/// 応答を待つ間に止めた。断られれば中断を出さず、受け付けられれば、合図の後に中断が1件出る。
#[test]
fn a_stop_before_the_response_keeps_the_result() {
    for turn in [None, Some("tu1")] {
        let mut h = silent(patient());
        let world = h.world();
        h.runtime.start_turn(&h.session, "go", "a").unwrap();
        world.settle("turn/start");
        h.runtime.interrupt(&h.session).unwrap();
        respond(&world, turn);
        world.read_all();
        let result = turn.map(|_| ()).ok_or("no".to_string());
        let said = usize::from(turn.is_some());
        assert_eq!(results(&mut h), (said, vec![("a".into(), result)]));
        assert_eq!(world.count_method("turn/interrupt"), 0);
        if turn.is_none() {
            start_turn(&mut h.runtime, &h.session, "b");
            continue;
        }
        h.runtime.start_turn(&h.session, "b", "b").unwrap_err();
        let params = json!({ "threadId": "th1", "turn": { "id": "tu1" } });
        world.push(note("turn/started", params));
        world.settle("turn/interrupt");
        assert_eq!(world.count_method("turn/interrupt"), 1);
    }
}

/// 画像は渡せないので断る。黙って捨てて、本文だけを渡さない。
#[test]
fn a_message_with_images_is_not_sent_without_them() {
    let mut h = silent(patient());
    let image = deck_agent::ImageInput {
        media_type: "image/png".into(),
        bytes: vec![0],
    };
    let sent = h.runtime.send_with_images(&h.session, "go", &[image]);
    sent.unwrap_err();
    assert_eq!(h.world().count_method("turn/start"), 0);
    start_turn(&mut h.runtime, &h.session, "go");
}
