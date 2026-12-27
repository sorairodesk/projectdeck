//! Codex の終わりは、子孫も含めて消えたと証明できた後にだけ出る（#90 設計 v2.9l 6.1・6.2）。偽の子だけを使う。

mod codex_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

use codex_support::*;
use deck_agent::{
    AgentError, AgentRuntime, ApprovalChoice, BotStopRequest, CliRuntime, ExecutorRoute,
    ExecutorSignal, StopOp, StopPort,
};
use deck_api::{DeckEvent, HostId, SessionId, SessionState};
use serde_json::json;

const MS: Duration = Duration::from_millis(1);
/// 終わらない子を待つのを諦める長さ（猶予の100ミリ秒に足す）。
const LIMIT: Duration = Duration::from_millis(300);

fn runtime(launcher: &Launcher, opts: &Opts, port: &StopPort) -> CliRuntime<Launcher> {
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(T0));
    runtime_for(launcher, &clock, &Arc::default(), opts)
        .with_stop_port(port.clone())
        .with_reap_limit(LIMIT)
}

/// 出た終わり。
fn ends(events: &[DeckEvent]) -> Vec<SessionState> {
    let states = events.iter().filter_map(|event| match event {
        DeckEvent::SessionUpdated(s) => Some(s.state),
        _ => None,
    });
    states
        .filter(|s| matches!(s, SessionState::Done | SessionState::Failed))
        .collect()
}

struct Bench {
    h: Harness,
    port: StopPort,
}

impl Bench {
    fn new(opts: Opts) -> Self {
        Self::with(opts, |runtime| runtime)
    }

    fn with(opts: Opts, set: fn(CliRuntime<Launcher>) -> CliRuntime<Launcher>) -> Self {
        let (launcher, port) = (launcher(&opts), StopPort::new(1));
        let mut runtime = set(runtime(&launcher, &opts, &port));
        let (started, events) = start_ready(&mut runtime, spec(opts.prompt)).unwrap();
        let h = Harness {
            generation: runtime.generation(&started.id).unwrap(),
            runtime,
            launcher,
            clock: Arc::default(),
            hook: Arc::default(),
            events,
            session: started.id,
        };
        if opts.prompt.is_some() {
            h.world().settle("turn/start");
        }
        Self { h, port }
    }

    /// 承認の要求が1つ開いた、作業中の会話。
    fn asking(opts: Opts) -> Self {
        let mut b = Self::new(opts);
        b.h.command_request(json!(7), "ls", work(), None);
        b.h.card(0);
        b
    }

    /// 終わる途中：ターンも判断待ちも閉じたが、まだ動いているものとして数える。
    fn assert_ending(&mut self, what: &str) {
        self.h
            .wait_until(what, |h| h.last_state() == Some(SessionState::Interrupted));
        std::thread::sleep(300 * MS);
        self.h.drain();
        assert_eq!(
            self.h.last_state(),
            Some(SessionState::Interrupted),
            "{what}"
        );
        assert_eq!(self.h.resolved().len(), self.h.cards().len(), "{what}");
        assert_eq!(self.turns().len(), 1, "{what}");
        let me = std::slice::from_ref(&self.h.session);
        assert_eq!(self.h.runtime.unreaped(), me, "{what}");
        assert_eq!(self.h.runtime.live_sessions(), me, "{what}");
        assert_eq!(self.port.registered().len(), 1, "{what}");
        assert!(!self.h.runtime.left_nothing(&self.h.session), "{what}");
        assert_eq!(self.again(), Err(AgentError::NotReaped), "{what}");
    }

    /// 終わったターンが、失敗だったか。
    fn turns(&self) -> Vec<bool> {
        let turns = self.h.events.iter().filter_map(|event| match event {
            DeckEvent::TurnFinished(turn) => Some(turn.is_error),
            _ => None,
        });
        turns.collect()
    }

    /// 今の世代の会話を片付けた、と知らされたわけ。
    fn broken(&mut self) -> Vec<String> {
        let mine = (self.h.session.clone(), self.h.generation);
        let signals = self.h.runtime.drain_signals().into_iter();
        let told = signals.filter_map(|signal| match signal {
            ExecutorSignal::Broken {
                session,
                generation,
                reason,
            } => {
                assert_eq!((session, generation), mine);
                Some(reason)
            }
            _ => None,
        });
        told.collect()
    }

    /// 同じ ID で起こす。
    fn again(&mut self) -> Result<(), AgentError> {
        let mut spec = spec(None);
        spec.session_id = Some(self.h.session.clone());
        self.h.runtime.start(spec).map(drop)
    }

    /// 残りが全部消えて、終わりが1回だけ出る。
    fn assert_ends(&mut self, want: SessionState, what: &str) {
        self.h.world().descendants_alive.store(false, SeqCst);
        self.h.wait_until(what, |h| h.last_state() == Some(want));
        self.h.wait_until(what, |h| h.runtime.unreaped().is_empty());
        std::thread::sleep(100 * MS);
        self.h.drain();
        assert_eq!(ends(&self.h.events), [want], "{what}");
        assert!(self.h.runtime.live_sessions().is_empty(), "{what}");
        assert!(self.port.registered().is_empty(), "{what}");
        assert!(self.h.runtime.left_nothing(&self.h.session), "{what}");
        assert_eq!(self.h.runtime.generation(&self.h.session), None, "{what}");
    }
}

/// 会話がこわれる道は、どれも同じ：ターンと判断待ちをすぐ閉じ、孫が消えるまで終わりを出さない。わけは1回だけ知らせる。
#[test]
fn a_broken_session_is_ending_until_everything_is_gone() {
    type Break = fn(&mut Bench);
    let ways: [(&str, &str, Break); 6] = [
        ("契約違反", "正しく読めなかった", |b| {
            b.h.world().push("{")
        }),
        ("出力の終わり", "プロセスが終わった", |b| {
            b.h.world().crash()
        }),
        (
            "孫が出力を持ったまま、親が終わる",
            "プロセスが終わった",
            |b| b.h.world().gone.store(true, SeqCst),
        ),
        (
            "書こうとして、親の終わりを知る",
            "プロセスが終わった",
            |b| {
                b.h.world().gone.store(true, SeqCst);
                let refused = b.h.runtime.send(&b.h.session, "x").unwrap_err();
                assert_eq!(refused, AgentError::Exited { code: Some(0) });
            },
        ),
        (
            "中断の期限",
            "中断が時間内に終わらなかった",
            |b| b.h.runtime.interrupt(&b.h.session).unwrap(),
        ),
        (
            "書き込みが詰まる",
            "書き込めなくなった",
            |b| {
                *b.h.world().unread.lock().unwrap() = Some("turn/interrupt");
                b.h.runtime.interrupt(&b.h.session).unwrap();
            },
        ),
    ];
    std::thread::scope(|scope| {
        for (what, why, broken) in ways {
            scope.spawn(move || {
                let mut b = Bench::asking(Opts {
                    write_limit: 100 * MS,
                    ..Opts::default()
                });
                b.h.world().descendants_alive.store(true, SeqCst);
                broken(&mut b);
                b.assert_ending(what);
                b.assert_ends(SessionState::Failed, what);
                assert_eq!(b.turns(), [true], "{what}");
                let told = b.broken();
                assert!(told.len() == 1 && told[0].contains(why), "{what}: {told:?}");
                // 自分で終わった会話は、閉じるまで持つ。
                let refused = b.h.runtime.send(&b.h.session, "x").unwrap_err();
                assert_eq!(refused, AgentError::Exited { code: Some(0) }, "{what}");
                assert_eq!(b.h.runtime.close(&b.h.session), Ok(()), "{what}");
                assert_eq!(b.again(), Ok(()), "{what}");
            });
        }
    });
}

/// 親がまだ動いていても、もう信用しない会話の判断待ちは、猶予を待たずに閉じる。
#[test]
fn the_cards_close_while_the_child_is_still_running() {
    let mut b = Bench::with(Opts::default(), |runtime| {
        runtime.with_close_grace(Duration::from_secs(5))
    });
    let world = b.h.world();
    b.h.command_request(json!(7), "ls", work(), None);
    b.h.card(0);
    // 中断を読まないので、標準入力が閉じず、猶予の間は動き続ける。
    *world.unread.lock().unwrap() = Some("turn/interrupt");
    b.h.runtime.interrupt(&b.h.session).unwrap();
    b.assert_ending("中断の期限");
    assert!(!world.gone.load(SeqCst));
    // もう読まない。閉じたターンの続きが来ても、カードも状態も戻らない。
    b.h.command_request(json!(8), "ls", work(), None);
    world.read_all();
    b.assert_ending("終わる途中の要求");
    assert_eq!(b.h.cards().len(), 1);
    world.crash();
    b.assert_ends(SessionState::Failed, "中断の期限");
}

/// 証明できても、終わりの出来事を取り出すまでは「動いている」。出来事より先に、枠も ID も空かない。
#[test]
fn nothing_is_released_before_the_end_is_drained() {
    let mut b = Bench::new(Opts::default());
    b.h.world().crash();
    let until = Instant::now() + 5000 * MS;
    while !b.port.registered().is_empty() {
        assert!(Instant::now() < until);
        std::thread::sleep(MS);
    }
    std::thread::sleep(50 * MS);
    let me = std::slice::from_ref(&b.h.session);
    assert_eq!(b.h.runtime.unreaped(), me);
    assert_eq!(b.h.runtime.live_sessions(), me);
    assert!(!b.h.runtime.left_nothing(&b.h.session));
    assert_eq!(b.again(), Err(AgentError::NotReaped));
    b.h.wait_until("放す", |h| h.runtime.unreaped().is_empty());
    assert_eq!(ends(&b.h.events), [SessionState::Failed]);
    assert!(b.h.runtime.live_sessions().is_empty());
    assert_eq!(b.again(), Ok(()));
}

/// 続けて落ちても、終わりを渡す前に放す会話はない。
#[test]
fn many_ends_in_a_row_are_each_told_before_the_release() {
    const N: usize = 60;
    for _ in 0..5 {
        let (opts, port) = (Opts::default(), StopPort::new(1));
        let launcher = launcher(&opts);
        let mut runtime = runtime(&launcher, &opts, &port);
        for _ in 0..N {
            runtime.start(spec(None)).unwrap();
        }
        let (mut ready, until) = (0, Instant::now() + 10_000 * MS);
        while ready < N {
            assert!(Instant::now() < until, "{ready}");
            runtime.drain_events();
            ready += runtime.drain_signals().len();
            std::thread::sleep(MS);
        }
        let worlds = launcher.worlds.lock().unwrap().clone();
        let crash = std::thread::spawn(move || {
            for world in worlds {
                world.crash();
                std::thread::sleep(MS);
            }
        });
        let (mut told, until) = (0, Instant::now() + 10_000 * MS);
        while told < N {
            assert!(Instant::now() < until, "{told}");
            told += ends(&runtime.drain_events()).len();
            let kept = runtime.live_sessions().len();
            assert!(told + kept >= N, "終わりを渡す前に放した");
        }
        crash.join().unwrap();
    }
}

/// 出来事を集めた直後に証明が済んでも、その回では放さない。
#[test]
fn a_proof_that_lands_after_the_collection_waits_for_the_next_one() {
    let (opts, port) = (Opts::default(), StopPort::new(1));
    let launcher = launcher(&opts);
    let (worlds, seen) = (Arc::clone(&launcher.worlds), port.clone());
    let armed = Arc::new(AtomicBool::new(false));
    let hooked = Arc::clone(&armed);
    let mut runtime = runtime(&launcher, &opts, &port).with_after_collect_hook(move || {
        if !hooked.swap(false, SeqCst) {
            return;
        }
        worlds.lock().unwrap()[0].crash();
        while !seen.registered().is_empty() {
            std::thread::sleep(MS);
        }
        std::thread::sleep(20 * MS);
    });
    let id = start_ready(&mut runtime, spec(None)).unwrap().0.id;
    armed.store(true, SeqCst);
    let mut events = runtime.drain_events();
    assert_eq!(ends(&events), []);
    assert_eq!(runtime.unreaped(), [id]);
    let until = Instant::now() + 5000 * MS;
    while !runtime.unreaped().is_empty() {
        assert!(Instant::now() < until);
        events.extend(runtime.drain_events());
    }
    assert_eq!(ends(&events), [SessionState::Failed]);
}

/// 止まらない子を閉じても、判断待ちとターンは閉じ、「手が空いた」にはならない。確かめるのに失敗する間も、終わりは出ない。
#[test]
fn closing_a_child_that_never_dies_still_closes_its_turn() {
    for blind in [false, true] {
        let mut b = Bench::asking(Opts::default());
        let (id, fingerprint) = b.h.card(0);
        let world = b.h.world();
        world.stuck.store(true, SeqCst);
        world.unseen.store(blind, SeqCst);
        let closed = b.h.runtime.close(&b.h.session);
        assert_eq!(closed, Err(AgentError::NotReaped));
        // 判断待ちは、待たずに閉じている。
        b.h.drain();
        assert_eq!(b.h.resolved().len(), 1);
        let answer = b.h.answer(&id, &fingerprint, ApprovalChoice::Deny);
        assert!(b.h.runtime.answer_approval(answer).is_err());
        b.assert_ending("止まらない");
        world.stuck.store(false, SeqCst);
        world.unseen.store(false, SeqCst);
        b.assert_ends(SessionState::Done, "止まらない");
    }
}

/// 閉じるのを頼んだ時の状態が、すぐ出る。何もしていない会話も、回収を待つ間は「手が空いた」とは言わない。判断待ちだけが
/// 閉じ、ターンが残っていれば、まだ作業中。
#[test]
fn closing_tells_the_state_before_the_child_is_gone() {
    for (asking, want) in [
        (false, SessionState::Interrupted),
        (true, SessionState::Working),
    ] {
        let mut opts = Opts::default();
        if !asking {
            opts.prompt = None;
        }
        let mut b = Bench::with(opts, |runtime| {
            let slow = runtime.with_close_grace(Duration::from_secs(5));
            slow.with_close_all_limit(50 * MS)
        });
        let world = b.h.world();
        if asking {
            b.h.command_request(json!(7), "ls", work(), None);
            b.h.card(0);
        }
        b.h.drain();
        b.h.events.clear();
        world.stuck.store(true, SeqCst);
        let closed = b.h.runtime.close_all(std::slice::from_ref(&b.h.session));
        assert_eq!(closed, [Err(AgentError::NotReaped)]);
        b.h.drain();
        assert_eq!(b.h.last_state(), Some(want));
        assert_eq!(b.h.resolved().len(), usize::from(asking));
        // 行が届いても、手が空いたとは言わない。
        let item = json!({ "type": "agentMessage", "id": "m", "text": "まだ" });
        let params = json!({ "threadId": "th1", "turnId": "tu1", "item": item });
        world.push_json(json!({ "method": "item/completed", "params": params }));
        world.read_all();
        b.h.drain();
        assert_eq!(b.h.last_state(), Some(want));
        world.stuck.store(false, SeqCst);
        world.crash();
        b.h.wait_until("終わり", |h| h.runtime.unreaped().is_empty());
        assert_eq!(ends(&b.h.events), [SessionState::Done]);
    }
}

/// グループが空かが分からない間は、親も子孫も見えなくても、終わりにしない。
#[test]
fn an_unknown_group_is_not_a_proof() {
    let mut b = Bench::asking(Opts::default());
    b.h.world().group_unknown.store(true, SeqCst);
    b.h.world().crash();
    b.assert_ending("分からない");
    b.h.world().group_unknown.store(false, SeqCst);
    b.assert_ends(SessionState::Failed, "分からない");
}

/// 落ちる直前の行は、終わりより前に出る。終わりに先に気づいても、読み残しを捨てない。
#[test]
fn the_last_words_come_before_the_end() {
    for noticed in [false, true].repeat(20) {
        let mut b = Bench::new(Opts::default());
        let world = b.h.world();
        for at in 0..50 {
            let item =
                json!({ "type": "agentMessage", "id": format!("m{at}"), "text": at.to_string() });
            let params = json!({ "threadId": "th1", "turnId": "tu1", "item": item });
            world.push_json(json!({ "method": "item/completed", "params": params }));
        }
        if noticed {
            world.gone.store(true, SeqCst);
            b.h.runtime.send(&b.h.session, "x").unwrap_err();
        }
        world.crash();
        b.h.wait_until("終わり", |h| {
            h.last_state() == Some(SessionState::Failed)
        });
        let words = b.h.events.iter().filter(|event| {
            matches!(event, DeckEvent::MessageAppended(m) if m.role == deck_api::MessageRole::Assistant)
        });
        assert_eq!(words.count(), 50, "{noticed}");
    }
}

/// `close` は決めた長さだけ待ち、残っていれば持ち続ける。2回目は待たない。消えたら `Done` が1回出る。
#[test]
fn a_close_waits_once_and_the_end_comes_when_the_rest_is_gone() {
    let mut b = Bench::asking(Opts::default());
    let world = b.h.world();
    world.descendants_alive.store(true, SeqCst);
    let mut close = || {
        let started = Instant::now();
        let closed = b.h.runtime.close(&b.h.session);
        (closed, started.elapsed())
    };
    let left = Err(AgentError::DescendantsRunning);
    let (closed, took) = close();
    assert!(closed == left && took < 1500 * MS, "{closed:?} {took:?}");
    let (closed, took) = close();
    assert!(closed == left && took < 200 * MS, "{closed:?} {took:?}");
    assert_eq!(world.count_method("turn/interrupt"), 1, "中断は1回届く");
    b.assert_ending("閉じた");
    b.assert_ends(SessionState::Done, "閉じた");
    let gone = AgentError::NotOwned(b.h.session.clone());
    assert_eq!(b.h.runtime.close(&b.h.session), Err(gone));
}

/// `begin_close` は待たない。止まらない子でもすぐ戻り、消えたら `Done` が1回出て、持ち物を手放す。
#[test]
fn a_close_that_does_not_wait_ends_later() {
    let mut b = Bench::asking(Opts::default());
    let world = b.h.world();
    world.descendants_alive.store(true, SeqCst);
    let session = b.h.session.clone();
    for _ in 0..3 {
        let started = Instant::now();
        assert_eq!(b.h.runtime.begin_close(&session), Ok(()));
        assert!(started.elapsed() < 50 * MS, "{:?}", started.elapsed());
    }
    b.assert_ending("待たずに閉じた");
    assert_eq!(world.count_method("turn/interrupt"), 1);
    b.assert_ends(SessionState::Done, "待たずに閉じた");
    let gone = Err(AgentError::NotOwned(session.clone()));
    assert_eq!(b.h.runtime.begin_close(&session), gone);
}

/// 自分で落ちて、終わりも渡した会話は、`begin_close` でも手放す。
#[test]
fn closing_what_has_already_ended_lets_go_of_it() {
    let mut b = Bench::new(Opts::default());
    let session = b.h.session.clone();
    b.h.world().crash();
    b.assert_ends(SessionState::Failed, "落ちた");
    assert_eq!(b.h.runtime.begin_close(&session), Ok(()));
    let gone = Err(AgentError::NotOwned(session.clone()));
    assert_eq!(b.h.runtime.close(&session), gone);
    b.h.drain();
    assert_eq!(ends(&b.h.events), [SessionState::Failed]);
}

/// 経路の違う起動は、何も起こさずに断る。
#[test]
fn a_launch_of_another_route_is_refused() {
    let (opts, port) = (Opts::default(), StopPort::new(1));
    let launcher = launcher(&opts);
    let mut codex = runtime(&launcher, &opts, &port);
    let mut other = spec(None);
    other.route = ExecutorRoute::ClaudeCode;
    codex.start(other).unwrap_err();
    assert_eq!(launcher.launches.load(SeqCst), 0);
    let claude = deck_agent::fake::FakeCliLauncher::default();
    let mut runtime = CliRuntime::new(claude, HostId("h".into()));
    let refused = runtime.start(spec(None)).unwrap_err();
    assert!(refused.to_string().contains("経路"), "{refused}");
}

/// まとめて閉じるときも、待つのは1つ分で、全部の上限を超えない。
#[test]
fn closing_together_shares_the_limit() {
    let (opts, port) = (Opts::default(), StopPort::new(1));
    let launcher = launcher(&opts);
    let mut runtime = runtime(&launcher, &opts, &port)
        .with_reap_limit(Duration::from_secs(30))
        .with_close_all_limit(400 * MS);
    let start = |_| start_ready(&mut runtime, spec(None)).unwrap().0.id;
    let ids: Vec<SessionId> = (0..5).map(start).collect();
    let worlds = launcher.worlds.lock().unwrap().clone();
    for world in &worlds[..4] {
        world.descendants_alive.store(true, SeqCst);
    }
    let started = Instant::now();
    let closed = runtime.close_all(&ids);
    assert!(started.elapsed() < 1000 * MS, "{:?}", started.elapsed());
    let left = Err(AgentError::DescendantsRunning);
    assert_eq!(closed, [vec![left; 4], vec![Ok(())]].concat());
    assert_eq!(runtime.unreaped().len(), 4);
}

/// 終わり方は、閉じ始めたときに決まる。落ちた会話を後から閉じても、閉じる途中で契約に合わない行が来ても、失敗のまま。
#[test]
fn how_it_ended_is_decided_once() {
    let mut b = Bench::new(Opts::default());
    let world = b.h.world();
    world.descendants_alive.store(true, SeqCst);
    world.gone.store(true, SeqCst);
    b.h.runtime.close(&b.h.session).unwrap_err();
    b.assert_ends(SessionState::Failed, "落ちてから閉じた");

    for (line, want) in [("{", SessionState::Failed), ("{}", SessionState::Done)] {
        let mut b = Bench::new(Opts::default());
        let world = b.h.world();
        // 中断を読まないので、標準入力が閉じず、猶予の間は動き続ける。
        *world.unread.lock().unwrap() = Some("turn/interrupt");
        let pushed = std::thread::spawn(move || {
            while !world.blocked.load(SeqCst) {
                std::thread::sleep(MS);
            }
            world.push(line);
        });
        b.h.runtime.close(&b.h.session).unwrap();
        pushed.join().unwrap();
        b.assert_ends(want, line);
    }
}

/// 閉じるのと、落ちるのが重なっても、わけを知らせるのは失敗で終わったときだけ（#2173）。
#[test]
fn a_crash_and_a_close_at_once_tell_one_story() {
    for at in 0..200u32 {
        let mut b = Bench::new(Opts::default());
        let world = b.h.world();
        let crash = std::thread::spawn(move || {
            std::thread::sleep(MS / 1000 * (at % 50) * 4);
            world.crash();
        });
        let _ = b.h.runtime.close(&b.h.session);
        crash.join().unwrap();
        let over = |h: &Harness| !ends(&h.events).is_empty();
        b.h.wait_until("終わり", over);
        let failed = ends(&b.h.events) == [SessionState::Failed];
        assert_eq!(b.broken().len(), usize::from(failed), "{at}");
    }
}

/// 閉じている間も、子が終わるまでは読む。ターンの終わりは記録し、答えられない判断待ちは開かない。
#[test]
fn a_closing_session_is_read_but_asks_nothing_new() {
    let mut b = Bench::new(Opts::default());
    let world = b.h.world();
    b.h.drain();
    b.h.events.clear();
    *world.unread.lock().unwrap() = Some("turn/interrupt");
    let pushed = std::thread::spawn(move || {
        while !world.blocked.load(SeqCst) {
            std::thread::sleep(MS);
        }
        let params = json!({ "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "ls", "cwd": work() });
        world.push_json(
            json!({ "id": 9, "method": "item/commandExecution/requestApproval", "params": params }),
        );
        let turn = json!({ "id": "tu1", "status": "completed" });
        let params = json!({ "threadId": "th1", "turn": turn });
        world.push_json(json!({ "method": "turn/completed", "params": params }));
        world.read_all();
    });
    b.h.runtime.close(&b.h.session).unwrap();
    pushed.join().unwrap();
    b.h.drain();
    assert_eq!((b.h.cards().len(), b.turns()), (0, vec![false]));
    // ターンが終わっても、終わるのを待つ間を「手が空いた」とは言わず、発言も受けない。
    let next = b.h.runtime.start_turn(&b.h.session, "次の発言", "a");
    next.unwrap_err();
    assert_eq!(b.h.world().count_method("turn/start"), 1);
    let idle = |event: &DeckEvent| matches!(event, DeckEvent::SessionUpdated(s) if s.state == SessionState::Idle);
    assert!(!b.h.events.iter().any(idle));
    assert_eq!(ends(&b.h.events), [SessionState::Done]);
}

/// 会話になる前に失敗した子も、消えたと証明できるまで残し、同じ ID では起こさない。
#[test]
fn a_child_without_a_session_is_kept_until_it_is_proven_gone() {
    kept_without_a_session(false);
}

/// 開始を許可しなかった子（起こした直後に停止が来た）も同じ。
#[test]
fn a_child_that_was_never_released_is_kept_until_it_is_proven_gone() {
    kept_without_a_session(true);
}

fn kept_without_a_session(fenced: bool) {
    let (mut opts, port) = (Opts::default(), StopPort::new(1));
    opts.script.leaves = true;
    let mut launcher = launcher(&opts);
    launcher.fails_after_launch = !fenced;
    launcher.fences_after_launch = fenced.then(|| port.clone());
    let mut runtime = runtime(&launcher, &opts, &port);
    let session = SessionId("s1".into());
    let mut start = || {
        let mut spec = spec(None);
        spec.session_id = Some(session.clone());
        runtime.start(spec).unwrap_err()
    };
    let launched = matches!(start(), AgentError::LaunchedThenFailed { .. });
    assert_eq!(launched, !fenced);
    let left = start();
    assert!(matches!(
        left,
        AgentError::NotReaped | AgentError::DescendantsRunning
    ));
    let world = launcher.worlds.lock().unwrap()[0].clone();
    world.crash();
    assert_eq!(start(), AgentError::DescendantsRunning);
    // 子孫がいないように見えても、停止ポートの証明がなければ残す。
    world.group_unknown.store(true, SeqCst);
    world.descendants_alive.store(false, SeqCst);
    assert_eq!(start(), AgentError::DescendantsRunning);
    assert_eq!((runtime.unreaped().len(), port.registered().len()), (1, 1));
    assert_eq!(runtime.begin_close(&session), Err(AgentError::NotReaped));
    world.group_unknown.store(false, SeqCst);
    let until = Instant::now() + 5000 * MS;
    while !runtime.unreaped().is_empty() {
        assert!(Instant::now() < until);
        assert!(runtime.drain_events().is_empty());
        std::thread::sleep(MS);
    }
    assert!(port.registered().is_empty());
}

/// 停止ポートがなければ、終わりを証明できないので起こさない。
#[test]
fn codex_is_not_started_without_a_stop_port() {
    let launcher = launcher(&Opts::default());
    let mut runtime = CliRuntime::new(launcher.clone(), HostId("h".into()));
    let refused = runtime.start(spec(None)).unwrap_err();
    assert!(refused.to_string().contains("停止ポート"), "{refused}");
    assert_eq!(launcher.launches.load(SeqCst), 0);
}

/// 停止ポートからの停止、`close`、中断の期限が重なっても、終わりは1回。
#[test]
fn several_stops_at_once_end_it_once() {
    for at in 0..20 {
        let mut b = Bench::asking(Opts {
            interrupt_timeout: MS * at,
            ..Opts::default()
        });
        let (registered, _, scope_digest) = b.port.registered().pop().unwrap();
        let request = BotStopRequest {
            request_id: "r".into(),
            stop_generation: 1,
            execution_id: registered.execution_id,
            execution_generation: registered.execution_generation,
            service_boot: registered.service_boot,
            scope_digest,
            op: StopOp::Terminate,
        };
        let port = b.port.clone();
        let _ = b.h.runtime.interrupt(&b.h.session);
        let stopped = std::thread::spawn(move || {
            std::thread::sleep(MS * (at % 7));
            port.request(request, Instant::now() + 5000 * MS)
        });
        b.h.runtime.close(&b.h.session).unwrap();
        assert!(stopped.join().unwrap().unwrap().proves_no_write());
        std::thread::sleep(50 * MS);
        b.h.drain();
        assert_eq!(ends(&b.h.events).len(), 1, "{at}");
        assert_eq!(b.turns().len(), 1, "{at}");
        assert!(b.port.registered().is_empty());
    }
}

/// runtime を捨てた後に子が消えても、登録が外れる。
#[test]
fn a_dropped_runtime_still_retires_the_child() {
    let b = Bench::asking(Opts::default());
    let (world, port) = (b.h.world(), b.port.clone());
    world.descendants_alive.store(true, SeqCst);
    drop(b);
    assert_eq!(port.registered().len(), 1);
    world.descendants_alive.store(false, SeqCst);
    let until = Instant::now() + 5000 * MS;
    while !port.registered().is_empty() {
        assert!(Instant::now() < until);
        std::thread::sleep(MS);
    }
}

/// 閉じている途中の会話に、答えは届かない。
#[test]
fn an_answer_does_not_reach_a_session_that_is_ending() {
    let mut b = Bench::asking(Opts::default());
    let (id, fingerprint) = b.h.card(0);
    let world = b.h.world();
    world.descendants_alive.store(true, SeqCst);
    world.push("{");
    b.assert_ending("契約違反");
    let answer = b.h.answer(&id, &fingerprint, ApprovalChoice::AllowOnce);
    assert!(b.h.runtime.answer_approval(answer).is_err());
    assert!(world.decisions().is_empty());
    b.assert_ends(SessionState::Failed, "契約違反");
}
