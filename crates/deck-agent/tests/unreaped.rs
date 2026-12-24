//! 止める信号でも消えない子・起動の失敗で残った子（#90）。[`ClaudeRuntime`] は、終わったと確かめるまで子を
//! 持ち続け、待つ時間に上限を付ける。偽の子だけを使う。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ClaudeCodeExecutor, ClaudeRuntime, CliChild, CliInput, CliLauncher,
    CliReader, CliWriter, HeldChild, LaunchFailure, LaunchSpec, ProcessExit, StartFrom, StopPort,
};
use deck_api::{DeckEvent, HostId, SessionId, SessionState};

const GRACE: Duration = Duration::from_millis(50);
const LIMIT: Duration = Duration::from_millis(400);

/// 偽の子。`stuck` の間は、標準入力を閉じても、止める信号を送っても終わらない。
#[derive(Default)]
struct Child {
    stdout: Mutex<Option<Sender<String>>>,
    exit: Mutex<Option<ProcessExit>>,
    stuck: AtomicBool,
    /// 標準入力を閉じただけでは終わらない（止める信号では終わる）。
    ignores_eof: AtomicBool,
    /// あと何回、OS の呼び出しが失敗するか。
    try_wait_fails: AtomicU32,
    kill_fails: AtomicU32,
}

impl Child {
    fn end(&self, code: Option<i32>) {
        if !self.stuck.load(SeqCst) {
            let mut exit = self.exit.lock().unwrap();
            exit.get_or_insert(ProcessExit { code });
            self.hang_up();
        }
    }

    /// 標準出力だけを閉じる。
    fn hang_up(&self) {
        self.stdout.lock().unwrap().take();
    }

    /// 消えずにいた子が、ようやく消える。
    fn vanish(&self) {
        self.stuck.store(false, SeqCst);
        self.end(None);
    }
}

fn fails(left: &AtomicU32) -> Result<(), AgentError> {
    match left.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)) {
        Ok(_) => Err(AgentError::Io("OS の呼び出しの失敗".into())),
        Err(_) => Ok(()),
    }
}

/// 子を起こしたあとの、どこで起動を失敗させるか。
#[derive(Clone, Copy, PartialEq)]
enum Fail {
    /// 起動役が、回収を確かめられない子を返す。
    Launch,
    /// 止めておいた子の開始を許可できない。
    Release,
}

/// 次に起こす子の振る舞い。変えるまで続く。
#[derive(Clone, Copy, Default)]
struct Plan {
    stuck: bool,
    fail: Option<Fail>,
}

#[derive(Clone, Default)]
struct Launcher {
    children: Arc<Mutex<Vec<Arc<Child>>>>,
    plan: Arc<Mutex<Plan>>,
}

impl Launcher {
    fn plan(&self, plan: Plan) {
        *self.plan.lock().unwrap() = plan;
    }

    fn child(&self, index: usize) -> Arc<Child> {
        Arc::clone(&self.children.lock().unwrap()[index])
    }

    fn launched(&self) -> usize {
        self.children.lock().unwrap().len()
    }
}

struct Writer(Arc<Child>, Plan);
struct Input(Arc<Child>);
struct Reader(Receiver<String>);

impl CliLauncher for Launcher {
    type Writer = Writer;
    type Reader = Reader;

    fn executor(&self) -> &dyn deck_agent::Executor {
        &ClaudeCodeExecutor
    }

    fn launch(&self, _: &LaunchSpec) -> Result<CliChild<Writer, Reader>, AgentError> {
        let plan = *self.plan.lock().unwrap();
        let (sender, receiver) = mpsc::channel();
        let child = Arc::new(Child {
            stdout: Mutex::new(Some(sender)),
            stuck: AtomicBool::new(plan.stuck),
            ..Default::default()
        });
        self.children.lock().unwrap().push(Arc::clone(&child));
        Ok(CliChild {
            pid: 100,
            stdin: Writer(child, plan),
            stdout: Reader(receiver),
        })
    }

    fn launch_held(&self, spec: &LaunchSpec) -> HeldChild<Writer, Reader> {
        let mut child = self.launch(spec)?;
        if child.stdin.1.fail != Some(Fail::Launch) {
            return Ok(child);
        }
        let _ = child.stdin.kill();
        Err(LaunchFailure {
            error: AgentError::LaunchedThenFailed {
                reason: "台本の失敗".into(),
                group: Some(4242),
                reaped: false,
            },
            child: Some(Box::new(child.stdin)),
        })
    }
}

impl CliWriter for Writer {
    fn take_input(&mut self) -> Option<Box<dyn CliInput>> {
        Some(Box::new(Input(Arc::clone(&self.0))))
    }

    fn release(&mut self) -> Result<(), AgentError> {
        match self.1.fail {
            Some(Fail::Release) => Err(AgentError::Io("止めた子を動かせない".into())),
            _ => Ok(()),
        }
    }

    fn kill(&mut self) -> Result<(), AgentError> {
        fails(&self.0.kill_fails)?;
        self.0.end(None);
        Ok(())
    }

    fn try_wait(&mut self) -> Result<Option<ProcessExit>, AgentError> {
        fails(&self.0.try_wait_fails)?;
        Ok(*self.0.exit.lock().unwrap())
    }

    fn wait(&mut self) -> Result<ProcessExit, AgentError> {
        self.try_wait()?
            .ok_or_else(|| panic!("終わっていない子を、上限なく待った"))
    }

    fn process_group(&self) -> Option<u32> {
        Some(4242)
    }

    fn group_empty(&self) -> Option<bool> {
        Some(self.0.exit.lock().unwrap().is_some())
    }
}

impl CliInput for Input {
    fn write_line(&mut self, _: &str) -> Result<(), AgentError> {
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if !self.0.ignores_eof.load(SeqCst) {
            self.0.end(Some(0));
        }
    }
}

impl CliReader for Reader {
    fn read_line(&mut self) -> Result<Option<String>, AgentError> {
        Ok(self.0.recv().ok())
    }
}

const STUCK: Plan = Plan {
    stuck: true,
    fail: None,
};

fn runtime(launcher: &Launcher) -> ClaudeRuntime<Launcher> {
    ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
        .with_close_grace(GRACE)
        .with_reap_limit(LIMIT)
}

/// `time` の間、出来事を取り出し続ける。
fn drain_for(runtime: &mut impl AgentRuntime, time: Duration) -> Vec<DeckEvent> {
    let until = Instant::now() + time;
    let mut events = Vec::new();
    while Instant::now() < until {
        events.extend(runtime.drain_events());
        std::thread::sleep(Duration::from_millis(5));
    }
    events
}

/// `done` になるまで取り出し、そのあと少し待って、遅れて届くものも集める。
fn drain_until<R: AgentRuntime>(runtime: &mut R, done: impl Fn(&R) -> bool) -> Vec<DeckEvent> {
    let until = Instant::now() + Duration::from_secs(3);
    let mut events = Vec::new();
    while !done(runtime) {
        assert!(Instant::now() < until, "待ちきれない: {events:?}");
        events.extend(runtime.drain_events());
        std::thread::sleep(Duration::from_millis(5));
    }
    events.extend(drain_for(runtime, Duration::from_millis(100)));
    events
}

fn count(events: &[DeckEvent], id: &SessionId, state: SessionState) -> usize {
    let is = |event: &&DeckEvent| matches!(event, DeckEvent::SessionUpdated(s) if &s.id == id && s.state == state);
    events.iter().filter(is).count()
}

fn ends(events: &[DeckEvent], id: &SessionId) -> usize {
    count(events, id, SessionState::Done) + count(events, id, SessionState::Failed)
}

/// 消えない子がいても、`close` も drop も上限までに戻り、ほかの会話は動く。
#[test]
fn a_child_that_never_dies_holds_neither_close_nor_drop() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    launcher.plan(STUCK);
    let stuck: Vec<_> = (0..3)
        .map(|_| runtime.start(LaunchSpec::work("/work")).unwrap().id)
        .collect();
    launcher.plan(Plan::default());
    let other = runtime.start(LaunchSpec::work("/work")).unwrap().id;

    let started = Instant::now();
    assert_eq!(runtime.close(&stuck[0]), Err(AgentError::NotReaped));
    assert!(started.elapsed() < GRACE + LIMIT + Duration::from_millis(300));
    assert_eq!(runtime.unreaped(), [stuck[0].clone()]);
    assert_eq!(ends(&runtime.drain_events(), &stuck[0]), 0);
    runtime.send(&other, "続き").unwrap();
    // もう1度閉じても、待たずに答える。
    let again = Instant::now();
    assert_eq!(runtime.close(&stuck[0]), Err(AgentError::NotReaped));
    assert!(again.elapsed() < LIMIT);

    let dropping = Instant::now();
    drop(runtime);
    assert!(dropping.elapsed() < LIMIT * 2, "{:?}", dropping.elapsed());
    assert!(launcher.child(3).exit.lock().unwrap().is_some());
}

/// まとめて閉じるとき、消えない子の数だけ待ち時間が延びない。消える子は、いつもどおり終わる。
#[test]
fn closing_together_shares_the_limit_too() {
    let launcher = Launcher::default();
    let mut runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
        .with_close_grace(GRACE)
        .with_reap_limit(Duration::from_millis(1500));
    launcher.plan(STUCK);
    let mut ids: Vec<_> = (0..2)
        .map(|_| runtime.start(LaunchSpec::work("/work")).unwrap().id)
        .collect();
    launcher.plan(Plan::default());
    ids.push(runtime.start(LaunchSpec::work("/work")).unwrap().id);
    launcher.child(2).ignores_eof.store(true, SeqCst);
    let started = Instant::now();
    let closed = runtime.close_all(&ids);
    assert!(started.elapsed() < Duration::from_millis(2900));
    let left = Err(AgentError::NotReaped);
    assert_eq!(closed, [left.clone(), left, Ok(())]);
    assert_eq!(ends(&runtime.drain_events(), &ids[2]), 1);
}

/// 標準出力だけを閉じた子は、`close` を呼ばなくても、消えるまで終わりにしない。
#[test]
fn an_end_is_told_only_after_the_child_is_gone_even_without_a_close() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    launcher.plan(STUCK);
    let id = runtime.start(LaunchSpec::work("/work")).unwrap().id;
    launcher.child(0).hang_up();
    let events = drain_for(&mut runtime, GRACE + LIMIT + Duration::from_millis(300));
    assert_eq!(ends(&events, &id), 0, "{events:?}");
    assert_eq!(runtime.live_sessions(), std::slice::from_ref(&id));
    launcher.child(0).vanish();
    let events = drain_until(&mut runtime, |r| r.live_sessions().is_empty());
    assert_eq!(ends(&events, &id), 1, "{events:?}");
}

/// OS の呼び出しが1回失敗しただけなら「まだ分からない」として見直し、確かめてから終わりを1回だけ出す。
#[test]
fn one_failed_call_neither_ends_nor_abandons_the_child() {
    for kill in [false, true] {
        let launcher = Launcher::default();
        let mut runtime = runtime(&launcher);
        let id = runtime.start(LaunchSpec::work("/work")).unwrap().id;
        let child = launcher.child(0);
        child.ignores_eof.store(true, SeqCst);
        let failing = if kill {
            &child.kill_fails
        } else {
            &child.try_wait_fails
        };
        failing.store(1, SeqCst);
        assert_eq!(runtime.close(&id), Ok(()), "kill={kill}");
        assert!(child.exit.lock().unwrap().is_some(), "子を残した");
        let events = drain_for(&mut runtime, Duration::from_millis(100));
        assert_eq!(ends(&events, &id), 1, "kill={kill}: {events:?}");
    }
}

/// 「回収待ち」の子の終わりは、孫が標準出力を開いたままでも、確かめ直しで分かる。
#[test]
fn the_end_of_a_kept_child_does_not_wait_for_its_stdout() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    launcher.plan(STUCK);
    let id = runtime.start(LaunchSpec::work("/work")).unwrap().id;
    assert_eq!(runtime.close(&id), Err(AgentError::NotReaped));
    // 直接の子だけが消えた。標準出力は閉じない。
    *launcher.child(0).exit.lock().unwrap() = Some(ProcessExit { code: None });
    let gone = Instant::now();
    let events = drain_until(&mut runtime, |r| r.unreaped().is_empty());
    assert!(gone.elapsed() < Duration::from_millis(1800));
    assert_eq!(count(&events, &id, SessionState::Done), 1, "{events:?}");
    assert_eq!(ends(&events, &id), 1);
    assert!(runtime.live_sessions().is_empty());
}

/// 起こしたあと、持つ前に失敗して残った子も持ち続ける。停止ポートも、子が消えるまでは「終わった」と言わない。
#[test]
fn a_child_left_by_a_failed_launch_is_kept_until_it_is_gone() {
    for fail in [Fail::Launch, Fail::Release] {
        for with_port in [false, true] {
            let launcher = Launcher::default();
            let port = StopPort::new(1);
            let mut runtime = runtime(&launcher);
            if with_port {
                runtime = runtime.with_stop_port(port.clone());
            }
            launcher.plan(Plan {
                stuck: true,
                fail: Some(fail),
            });
            let id = SessionId("s1".into());
            let mut spec = LaunchSpec::work("/work");
            spec.start = StartFrom::Resume(id.clone());
            assert!(runtime.start(spec.clone()).is_err());
            assert_eq!(runtime.unreaped(), std::slice::from_ref(&id));
            assert_eq!(port.registered().len(), usize::from(with_port));
            if with_port {
                assert!(!ended_by(&port));
            }
            // 残っている間は、同じ会話を起こさない。
            launcher.plan(Plan::default());
            assert_eq!(runtime.start(spec.clone()), Err(AgentError::NotReaped));
            assert_eq!(launcher.launched(), 1);

            launcher.child(0).vanish();
            if with_port {
                assert!(ended_by(&port));
            }
            let events = drain_until(&mut runtime, |r| r.unreaped().is_empty());
            assert!(events.is_empty(), "{events:?}");
            assert!(port.registered().is_empty());
            runtime.start(spec).unwrap();
        }
    }
}

/// 停止ポートが、実行は終わったと答えるか。
fn ended_by(port: &StopPort) -> bool {
    let (registered, _, scope_digest) = port.known().pop().unwrap();
    let request = deck_agent::BotStopRequest {
        request_id: "r".into(),
        stop_generation: 1,
        execution_id: registered.execution_id,
        execution_generation: registered.execution_generation,
        service_boot: registered.service_boot,
        scope_digest,
        op: deck_agent::StopOp::CapabilityCheck,
    };
    let answer = port.request(request, Instant::now() + Duration::from_secs(5));
    answer.unwrap().exit_observed()
}
