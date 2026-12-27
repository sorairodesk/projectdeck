//! Codex の起動は待たない。準備ができたら最初の発言を渡し、できなければ理由を出して回収する（#90 設計 v2.9l 7.4）。
//! 偽の子だけを使う。

mod codex_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

use codex_support::*;
use deck_agent::{
    AgentError, AgentRuntime, BotStopRequest, CliRuntime, CodexFaults, ExecutorSignal,
    LaunchGeneration, StopOp, StopPort, StopResult,
};
use deck_api::{DeckEvent, SessionId, SessionState};
use serde_json::json;

const MS: Duration = Duration::from_millis(1);

/// 会話の状態の変化と合図。1回に取り出した分の中では、合図を後に並べる。
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    State(SessionState),
    /// 提供元の会話の ID と、最初の発言を渡したか。
    Ready(String, bool),
    Refused(String),
    Broken(String),
}

struct Bench {
    h: Harness,
    port: StopPort,
    seen: Vec<Seen>,
}

impl Bench {
    /// 起こして、準備を待たずに返す。
    fn start(opts: &Opts) -> Self {
        Self::with(opts, |runtime| runtime)
    }

    fn with(opts: &Opts, set: fn(CliRuntime<Launcher>) -> CliRuntime<Launcher>) -> Self {
        let (launcher, port) = (launcher(opts), StopPort::new(1));
        let runtime = runtime_for(&launcher, &Arc::default(), &Arc::default(), opts)
            .with_stop_port(port.clone());
        let runtime = set(runtime);
        let mut b = Self {
            h: Harness {
                runtime,
                launcher,
                clock: Arc::default(),
                hook: Arc::default(),
                events: Vec::new(),
                session: SessionId(String::new()),
                generation: LaunchGeneration(0),
            },
            port,
            seen: Vec::new(),
        };
        b.another(opts.prompt);
        b
    }

    /// もう1つ起こして、そちらを見る。
    fn another(&mut self, prompt: Option<&str>) {
        let spec = spec(prompt);
        self.h.generation = LaunchGeneration::parse(spec.generation.as_ref().unwrap()).unwrap();
        self.seen.clear();
        let started = quick(|| self.h.runtime.start(spec)).unwrap();
        self.h.session = started.id;
    }

    /// 今の会話の、新しい出来事と合図。合図は、どれも今の世代のもの。
    fn look(&mut self) {
        for event in self.h.runtime.drain_events() {
            if let DeckEvent::SessionUpdated(s) = &event
                && s.id == self.h.session
            {
                self.seen.push(Seen::State(s.state));
            }
            self.h.events.push(event);
        }
        for signal in self.h.runtime.drain_signals() {
            let (session, generation, seen) = match signal {
                ExecutorSignal::Ready {
                    session,
                    generation,
                    thread_id,
                    prompted,
                } => (session, generation, Seen::Ready(thread_id, prompted)),
                ExecutorSignal::Refused {
                    session,
                    generation,
                    reason,
                } => (session, generation, Seen::Refused(reason)),
                ExecutorSignal::Broken {
                    session,
                    generation,
                    reason,
                } => (session, generation, Seen::Broken(reason)),
                other => panic!("試行の合図は頼んでいない: {other:?}"),
            };
            if session == self.h.session {
                assert_eq!(generation, self.h.generation);
                self.seen.push(seen);
            }
        }
    }

    fn wait(&mut self, what: &str, cond: impl Fn(&Self) -> bool) {
        let until = Instant::now() + 5000 * MS;
        loop {
            self.look();
            if cond(self) {
                return;
            }
            assert!(Instant::now() < until, "{what}: {:?}", self.seen);
            std::thread::sleep(MS);
        }
    }

    fn signals(&self) -> Vec<&Seen> {
        let signals = self.seen.iter();
        signals.filter(|s| !matches!(s, Seen::State(_))).collect()
    }

    fn count(&self, state: SessionState) -> usize {
        self.seen
            .iter()
            .filter(|s| **s == Seen::State(state))
            .count()
    }

    fn prompts(&self) -> usize {
        self.h.world().count_method("turn/start")
    }

    /// 断った理由が1回、その後に失敗が1回。最初の発言は渡らず、登録は外れる。
    fn assert_refused(&mut self, reason: &str) {
        self.wait(reason, |b| b.count(SessionState::Failed) > 0);
        assert_eq!(
            self.signals().len(),
            1,
            "理由は、遅くても失敗と同じ回に見える"
        );
        std::thread::sleep(30 * MS);
        self.look();
        let signals = self.signals();
        assert!(
            matches!(signals[..], [Seen::Refused(why)] if why.contains(reason)),
            "{reason}: {:?}",
            self.seen
        );
        for (state, times) in [
            (SessionState::Failed, 1),
            (SessionState::Done, 0),
            (SessionState::Idle, 0),
        ] {
            assert_eq!(self.count(state), times, "{reason}");
        }
        assert_eq!(self.prompts(), 0, "{reason}");
        let id = self.h.session.clone();
        self.wait(reason, |b| !b.h.runtime.unreaped().contains(&id));
        assert!(!self.h.runtime.live_sessions().contains(&id), "{reason}");
    }

    fn stop(&self, op: StopOp) -> BotStopRequest {
        let (registered, _, scope_digest) = self.port.registered().pop().unwrap();
        BotStopRequest {
            request_id: "r".into(),
            stop_generation: 1,
            execution_id: registered.execution_id,
            execution_generation: registered.execution_generation,
            service_boot: registered.service_boot,
            scope_digest,
            op,
        }
    }
}

/// 準備や検査を待たない（どちらの期限の400ミリ秒よりも短い）。
fn quick<T>(act: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let done = act();
    assert!(started.elapsed() < 300 * MS, "{:?}", started.elapsed());
    done
}

/// 初期化に答えない相手。
fn silent() -> Opts {
    let mut opts = Opts::default();
    opts.script.no_init_reply = true;
    opts
}

/// 2回目の読み返しの応答と一緒に `then` を呼ぶ。
fn at_the_second_read(then: impl Fn() + Send + Sync + 'static) -> Opts {
    let mut opts = Opts::default();
    opts.script.settings = Arc::new(move |method, nth, _| {
        if method == "config/read" && nth == 1 {
            then();
        }
    });
    opts
}

/// 準備の間は `Working` で、手が空いたとは言わず、発言も承認の答えも受けない。
#[test]
fn a_session_that_is_not_ready_is_working_and_takes_nothing() {
    let mut b = Bench::start(&silent());
    b.wait("起動", |b| !b.seen.is_empty());
    assert_eq!(b.seen, [Seen::State(SessionState::Working)]);
    let session = b.h.session.clone();
    assert!(!b.h.runtime.can_send_now(&session));
    b.h.runtime.send(&session, "まだ").unwrap_err();
    b.h.runtime.start_turn(&session, "まだ", "a").unwrap_err();
    assert!(!b.h.runtime.can_start_turn(&session));
    assert_eq!(b.h.runtime.generation(&session), None);
    // 版の切り替えは、作業中のターンと同じに待つ。
    assert!(b.h.runtime.pause_view(&session).unwrap().in_turn);
    assert_eq!(b.h.runtime.live_sessions(), std::slice::from_ref(&session));
    b.assert_refused("初期化の期限切れ（Initialize）");
}

/// 答えない相手がいても、別の会話は待たない。断った理由はすぐ出て、失敗は、消えたと証明した後に出る。
#[test]
fn a_silent_start_does_not_hold_up_the_others() {
    let mut opts = silent();
    opts.script.leaves = true;
    // 1つ目の期限が、2つ目の準備より先に来ないようにする。
    let limit = |runtime: CliRuntime<Launcher>| runtime.with_init_timeouts(1500 * MS, 1500 * MS);
    let mut b = Bench::with(&opts, limit);
    let world = b.h.world();
    b.wait("initialize", |_| world.count_method("initialize") == 1);
    let (id, generation) = (b.h.session.clone(), b.h.generation);
    {
        let mut script = b.h.launcher.script.lock().unwrap();
        (script.no_init_reply, script.leaves) = (false, false);
    }
    b.another(None);
    b.wait("準備", |b| b.signals().len() == 1);
    let other = b.h.session.clone();
    quick(|| b.h.runtime.send(&other, "go")).unwrap();
    (b.h.session, b.h.generation) = (id, generation);
    b.seen.clear();
    b.wait("断る", |b| b.signals().len() == 1);
    std::thread::sleep(200 * MS);
    b.look();
    assert_eq!(b.count(SessionState::Failed), 0);
    assert!(b.h.runtime.unreaped().contains(&b.h.session));
    world.descendants_alive.store(false, SeqCst);
    b.wait("失敗", |b| b.count(SessionState::Failed) == 1);
    assert_eq!(b.signals().len(), 1);
    assert_eq!(world.count_method("turn/start"), 0);
}

/// どの段で断っても、理由が1回、失敗が1回。最初の発言は渡らない。
#[test]
fn every_refusal_is_told_once_before_the_failure() {
    type Change = fn(&mut Opts);
    let contract = "契約・版・認証・権限の確認に合わなかった";
    let cases: [(Change, &str); 6] = [
        (|o| o.script.user_agent = None, contract),
        (|o| o.script.account = json!(null), contract),
        (|o| o.script.policy = None, contract),
        (|o| o.script.cwd = Some(json!("/other")), contract),
        (
            |o| o.script.settings = Arc::new(|_, nth, value| *value = json!({ "nth": nth })),
            contract,
        ),
        (
            |o| {
                o.script.settings = Arc::new(|_, nth, value| {
                    if nth == 1 {
                        *value = json!({});
                    }
                });
            },
            contract,
        ),
    ];
    for (change, reason) in cases {
        let mut opts = Opts::default();
        change(&mut opts);
        Bench::start(&opts).assert_refused(reason);
    }
    let mut b = Bench::start(&silent());
    b.h.world().crash();
    b.assert_refused("準備の前にプロセスが終わった");
}

/// 期限は段ごとに計り直す。遅くても、進んでいれば断らない。
#[test]
fn each_step_has_its_own_limit() {
    let mut opts = Opts::default();
    opts.script.settings = Arc::new(|method, _, _| {
        if method == "config/read" {
            std::thread::sleep(600 * MS);
        }
    });
    let launcher = launcher(&opts);
    let second = Duration::from_secs(1);
    let mut runtime = runtime_for(&launcher, &Arc::default(), &Arc::default(), &opts)
        .with_init_timeouts(second, second);
    let started = Instant::now();
    start_ready(&mut runtime, spec(None)).unwrap();
    assert!(started.elapsed() > second);
}

/// 最初の発言は、準備ができた後に1回だけ渡る。発言がなければ、そこで初めて手が空く。
#[test]
fn the_first_prompt_is_sent_once_when_it_is_ready() {
    for prompt in [Some("go"), None] {
        let mut b = Bench::start(&Opts {
            prompt,
            ..Opts::default()
        });
        b.wait("準備", |b| !b.signals().is_empty());
        let first = usize::from(prompt.is_some());
        // 合図が見えた回には、それより前の出来事（手が空いたこと）も見えている。
        assert_eq!(b.count(SessionState::Idle), 1 - first);
        if prompt.is_some() {
            b.h.world().settle("turn/start");
        }
        std::thread::sleep(50 * MS);
        b.look();
        // 発言は、受け付けられてから会話に出る。`Ready` は、渡し始めたことだけを言う。
        let said = |event: &&DeckEvent| matches!(event, DeckEvent::MessageAppended(_));
        assert_eq!(b.h.events.iter().filter(said).count(), first);
        assert_eq!(b.signals(), [&Seen::Ready("th1".into(), prompt.is_some())]);
        assert_eq!(b.prompts(), first);
        assert_eq!(b.count(SessionState::Idle), 1 - first);
        let generation = Some(b.h.generation);
        assert_eq!(b.h.runtime.generation(&b.h.session), generation);
    }
}

static NO_WAY_BACK: AtomicBool = AtomicBool::new(false);
static SLOW: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);
static CANCELLED: AtomicBool = AtomicBool::new(false);
static STRAY: AtomicBool = AtomicBool::new(false);

fn held_by(gate: &AtomicBool) {
    while gate.load(SeqCst) {
        std::thread::sleep(MS);
    }
}

/// 最後の検査が、`gate` を下ろすまで戻らない。
fn held(gate: &'static AtomicBool, before_recheck: fn()) -> Opts {
    Opts {
        faults: CodexFaults {
            before_recheck: Some(before_recheck),
            ..CodexFaults::default()
        },
        ..at_the_second_read(|| gate.store(true, SeqCst))
    }
}

/// 最後の検査が戻らなければ、期限で断る。
#[test]
fn a_check_that_never_returns_is_refused_at_the_limit() {
    let mut b = Bench::start(&held(&NO_WAY_BACK, || held_by(&NO_WAY_BACK)));
    b.assert_refused("初期化の期限切れ（Inputs）");
    NO_WAY_BACK.store(false, SeqCst);
    std::thread::sleep(50 * MS);
    b.look();
    assert_eq!((b.signals().len(), b.prompts()), (1, 0));
}

/// 最後の検査の間も、別の会話の操作と、同じ会話の `close` は待たない。
#[test]
fn a_slow_check_holds_up_nothing() {
    let mut b = Bench::start(&held(&SLOW, || held_by(&SLOW)));
    b.wait("検査", |_| SLOW.load(SeqCst));
    let (checked, world) = (b.h.session.clone(), b.h.world());
    b.h.runtime.send(&checked, "まだ").unwrap_err();
    quick(|| b.h.runtime.close(&checked)).unwrap();
    SLOW.store(false, SeqCst);
    b.wait("終わり", |b| b.count(SessionState::Done) == 1);
    std::thread::sleep(50 * MS);
    b.look();
    assert!(b.signals().is_empty(), "{:?}", b.seen);
    assert_eq!(b.count(SessionState::Failed), 0);
    assert_eq!(world.count_method("turn/start"), 0);
}

/// 最後の検査の間に、頼んでいないターンや承認の要求が来たら、断る。
#[test]
fn a_turn_or_a_request_during_the_check_is_refused() {
    let turn = json!({ "method": "turn/started",
        "params": { "threadId": "th1", "turn": { "id": "tu1" } } });
    let request = json!({ "id": 7, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "ls", "cwd": work() } });
    for line in [turn, request] {
        let mut b = Bench::start(&held(&ASKED, || held_by(&ASKED)));
        b.wait("検査", |_| ASKED.load(SeqCst));
        // 読み返しの残りの応答を読み終えて、検査の段になるまで待つ。
        std::thread::sleep(50 * MS);
        b.h.world().push_json(line);
        b.assert_refused("確認に合わなかった");
        assert!(b.h.cards().is_empty());
        ASKED.store(false, SeqCst);
    }
}

/// 準備の途中で閉じても、停止ポートから止めても、発言は渡らず、終わりは1回。準備ができたとは言わない。
#[test]
fn stopping_before_it_is_ready_sends_no_prompt() {
    let in_the_check = || held(&STOPPED, || held_by(&STOPPED));
    for (opts, method) in [
        (silent(), "initialize"),
        (in_the_check(), "configRequirements/read"),
    ] {
        for close in [true, false] {
            let mut b = Bench::start(&opts);
            let world = b.h.world();
            b.wait(method, |_| world.count_method(method) > 0);
            if close {
                b.h.runtime.close(&b.h.session.clone()).unwrap();
            } else {
                let until = Instant::now() + 5000 * MS;
                b.port.request(b.stop(StopOp::Terminate), until).unwrap();
            }
            let end = |b: &Bench| b.count(SessionState::Done) + b.count(SessionState::Failed);
            b.wait("終わり", |b| end(b) > 0);
            STOPPED.store(false, SeqCst);
            std::thread::sleep(50 * MS);
            b.look();
            assert_eq!(end(&b), 1, "{method} {close}");
            assert_eq!(b.count(SessionState::Done), usize::from(close), "{method}");
            assert_eq!(b.signals().len(), usize::from(!close), "{:?}", b.seen);
            assert!(!b.signals().iter().any(|s| matches!(s, Seen::Ready(..))));
            assert_eq!(world.count_method("turn/start"), 0);
            assert!(b.port.registered().is_empty());
        }
    }
}

/// 準備ができなかった会話も、自分で落ちた会話と同じく、閉じるまで持つ。閉じれば、同じ ID で起こせる。
#[test]
fn a_refused_session_is_kept_until_it_is_closed() {
    let mut b = Bench::start(&silent());
    b.assert_refused("期限切れ");
    let session = b.h.session.clone();
    let refused = b.h.runtime.send(&session, "x").unwrap_err();
    assert!(matches!(refused, AgentError::Exited { .. }), "{refused:?}");
    assert_eq!(b.h.runtime.close(&session), Ok(()));
    let mut again = spec(None);
    again.session_id = Some(session);
    b.h.runtime.start(again).unwrap();
}

/// 準備ができた直後に契約違反が来ても、「断った」とは言わない。最初の発言は、もう渡してある。
#[test]
fn a_violation_right_after_it_is_ready_is_not_a_refusal() {
    for _ in 0..5 {
        let mut opts = Opts::default();
        opts.script.silent_start = true;
        let mut b = Bench::start(&opts);
        let world = b.h.world();
        let until = Instant::now() + 5000 * MS;
        while world.count_method("turn/start") == 0 {
            assert!(Instant::now() < until, "{:?}", b.h.runtime.drain_signals());
            std::thread::yield_now();
        }
        world.push("{");
        b.wait("失敗", |b| b.count(SessionState::Failed) == 1);
        let [Seen::Ready(id, true), Seen::Broken(why)] = &b.signals()[..] else {
            panic!("{:?}", b.seen)
        };
        assert!(id == "th1" && why.contains("正しく読めなかった"), "{why}");
        assert_eq!(b.prompts(), 1);
    }
}

/// 準備の途中の「止める」は、まだ渡していない最初の発言を取り消す。会話は残り、次の発言を受ける。
#[test]
fn an_interrupt_before_it_is_ready_cancels_the_first_prompt() {
    for from_the_port in [false, true] {
        let mut b = Bench::start(&held(&CANCELLED, || held_by(&CANCELLED)));
        b.wait("検査", |_| CANCELLED.load(SeqCst));
        if from_the_port {
            let until = Instant::now() + 5000 * MS;
            let done = b.port.request(b.stop(StopOp::Interrupt), until).unwrap();
            assert_eq!(done.result, StopResult::InterruptAcknowledged);
        } else {
            b.h.runtime.interrupt(&b.h.session).unwrap();
        }
        CANCELLED.store(false, SeqCst);
        b.wait("準備", |b| !b.signals().is_empty());
        std::thread::sleep(50 * MS);
        b.look();
        assert_eq!(b.signals(), [&Seen::Ready("th1".into(), false)]);
        assert_eq!(b.prompts(), 0);
        assert_eq!(b.count(SessionState::Idle), 1);
        b.h.runtime.send(&b.h.session, "次").unwrap();
        b.h.world().settle("turn/start");
        assert_eq!(b.prompts(), 1);
    }
}

/// 標準入力を閉じても終わらない相手は、断った後に止める。その間は「終わる途中」。
#[test]
fn a_refused_child_that_stays_is_killed() {
    let mut b = Bench::start(&silent());
    let world = b.h.world();
    world.stuck.store(true, SeqCst);
    b.wait("断る", |b| !b.signals().is_empty());
    b.wait("止める", |_| world.kills.load(SeqCst) > 0);
    assert_eq!(b.h.last_state(), Some(SessionState::Interrupted));
    let me = std::slice::from_ref(&b.h.session);
    assert_eq!(b.h.runtime.unreaped(), me);
    world.stuck.store(false, SeqCst);
    b.assert_refused("期限切れ");
}

/// 期限と `close` が重なっても、「断って失敗」か「何も言わずに終わり」のどちらか。
#[test]
fn a_limit_and_a_close_at_once_tell_one_story() {
    let limit = |runtime: CliRuntime<Launcher>| runtime.with_init_timeouts(30 * MS, 30 * MS);
    for at in 0..150 {
        let mut b = Bench::with(&silent(), limit);
        std::thread::sleep(28 * MS + MS / 20 * at);
        let _ = b.h.runtime.close(&b.h.session.clone());
        let end = |b: &Bench| b.count(SessionState::Done) + b.count(SessionState::Failed);
        b.wait("終わり", |b| end(b) > 0);
        let told = (b.signals().len(), b.count(SessionState::Failed));
        assert!(told == (0, 0) || told == (1, 1), "{at} {:?}", b.seen);
        assert_eq!(end(&b), 1);
    }
}

/// 準備の途中に、終わったターンの知らせが届いても、手が空いたとは言わない。閉じれば「終わる途中」になる。
#[test]
fn a_stray_turn_end_does_not_make_it_idle() {
    let opts = held(&STRAY, || held_by(&STRAY));
    let mut b = Bench::with(&opts, |runtime| {
        let slow = runtime.with_close_grace(Duration::from_secs(5));
        let slow = slow.with_init_timeouts(Duration::from_secs(5), Duration::from_secs(5));
        slow.with_close_all_limit(50 * MS)
    });
    let world = b.h.world();
    b.wait("検査", |_| STRAY.load(SeqCst));
    // 読み返しの残りの応答を読み終えて、検査の段になるまで待つ。
    std::thread::sleep(50 * MS);
    let turn = json!({ "id": "tu0", "status": "completed" });
    world.push_json(json!({ "method": "turn/completed",
        "params": { "threadId": "th1", "turn": turn } }));
    world.read_all();
    b.look();
    assert_eq!(b.h.last_state(), Some(SessionState::Working));
    assert_eq!(b.count(SessionState::Idle), 0);
    world.stuck.store(true, SeqCst);
    let closed = b.h.runtime.close_all(std::slice::from_ref(&b.h.session));
    assert_eq!(closed, [Err(AgentError::NotReaped)]);
    b.look();
    assert_eq!(b.h.last_state(), Some(SessionState::Interrupted));
    world.stuck.store(false, SeqCst);
    world.crash();
    STRAY.store(false, SeqCst);
    b.wait("終わり", |b| b.count(SessionState::Done) == 1);
    assert!(b.signals().is_empty());
}

/// 準備の途中で閉じ始めた後は、契約違反が来ても、断ったとは言わない。終わりは失敗。
#[test]
fn a_violation_after_the_close_is_not_a_refusal() {
    for _ in 0..10 {
        let mut b = Bench::with(&silent(), |runtime| {
            runtime.with_close_grace(Duration::from_secs(5))
        });
        let world = b.h.world();
        world.stuck.store(true, SeqCst);
        b.h.runtime.begin_close(&b.h.session.clone()).unwrap();
        world.push("{");
        world.read_all();
        std::thread::sleep(20 * MS);
        world.stuck.store(false, SeqCst);
        world.crash();
        b.wait("終わり", |b| b.count(SessionState::Failed) == 1);
        assert!(b.signals().is_empty(), "{:?}", b.seen);
    }
}
