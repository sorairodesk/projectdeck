//! 止める信号でも消えない子・起動の失敗で残った子（#90）。[`ClaudeRuntime`] は、終わったと確かめるまで子を
//! 持ち続け、待つ時間に上限を付ける。[`ProcessPool`] は、その間は実行枠を空けない。偽の子だけを使う。

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ClaudeCodeExecutor, ClaudeRuntime, CliChild, CliInput, CliLauncher,
    CliReader, CliWriter, Executor, ExecutorSession, Fence, HeldChild, LaunchFailure, LaunchSpec,
    PoolLimits, ProcessExit, ProcessPool, StartFrom, StartedBy, StopPort,
};
use deck_api::{DeckEvent, HostId, SessionId, SessionState, Timestamp};
use serde_json::{Value, json};

const GRACE: Duration = Duration::from_millis(50);
const LIMIT: Duration = Duration::from_millis(400);

/// 偽の子。`stuck` の間は、標準入力を閉じても、止める信号を送っても終わらない。
#[derive(Default)]
struct Child {
    spec: Option<LaunchSpec>,
    /// 標準入力で受け取った発言。
    said: Mutex<Vec<String>>,
    stdout: Mutex<Option<Sender<String>>>,
    exit: Mutex<Option<ProcessExit>>,
    stuck: AtomicBool,
    /// 標準入力を閉じただけでは終わらない（止める信号では終わる）。
    ignores_eof: AtomicBool,
    /// あと何回、OS の呼び出しが失敗するか。
    try_wait_fails: AtomicU32,
    kill_fails: AtomicU32,
    /// 残っている子孫を消すまでに、あと何回、終了を送る必要があるか。
    descendants: AtomicU32,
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
    let n = left.load(SeqCst);
    if n == 0 {
        return Ok(());
    }
    // 途中で 0 に書き換えられたら、減らさない。
    let _ = left.compare_exchange(n, n - 1, SeqCst, SeqCst);
    Err(AgentError::Io("OS の呼び出しの失敗".into()))
}

/// 子を起こしたあとの、どこで起動を失敗させるか。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fail {
    /// 起動役が、回収を確かめられない子を返す。
    Launch,
    /// 止めておいた子の開始を許可できない。
    Release,
    /// 持ったあと、最初の発言を書けない。
    Write,
}

/// 次に起こす子の振る舞い。変えるまで続く。
#[derive(Debug, Clone, Copy, Default)]
struct Plan {
    stuck: bool,
    fail: Option<Fail>,
    /// 子孫まで待つ実行役にして、直接の子が消えても、この回数だけ終了を送るまで子孫を残す。
    descendants: Option<u32>,
}

#[derive(Clone, Default)]
struct Launcher {
    children: Arc<Mutex<Vec<Arc<Child>>>>,
    plan: Plans,
}

impl Launcher {
    fn plan(&self, plan: Plan) {
        *self.plan.0.lock().unwrap() = plan;
    }

    fn plan_failure(&self, fail: Fail) {
        self.plan(Plan {
            stuck: true,
            fail: Some(fail),
            ..Plan::default()
        });
    }

    /// 子ごとの、受け取った発言。
    fn said(&self) -> Vec<Vec<String>> {
        let children = self.children.lock().unwrap();
        let said = children.iter().map(|c| c.said.lock().unwrap().clone());
        said.collect()
    }

    fn child(&self, index: usize) -> Arc<Child> {
        Arc::clone(&self.children.lock().unwrap()[index])
    }

    fn launched(&self) -> usize {
        self.children.lock().unwrap().len()
    }
}

/// Claude Code の実行役。子孫を見張るかを、台本で決める。
#[derive(Debug, Clone, Default)]
struct Plans(Arc<Mutex<Plan>>);

impl Executor for Plans {
    fn name(&self) -> &'static str {
        ClaudeCodeExecutor.name()
    }
    fn default_program(&self) -> &'static str {
        ClaudeCodeExecutor.default_program()
    }
    fn args(&self, spec: &LaunchSpec) -> Result<Vec<String>, AgentError> {
        ClaudeCodeExecutor.args(spec)
    }
    fn launch_env(&self) -> &'static [(&'static str, &'static str)] {
        ClaudeCodeExecutor.launch_env()
    }
    fn supervise_descendants(&self) -> bool {
        self.0.lock().unwrap().descendants.is_some()
    }
    fn session(
        &self,
        spec: &LaunchSpec,
        id: SessionId,
        host: HostId,
        pid: u32,
    ) -> Box<dyn ExecutorSession> {
        ClaudeCodeExecutor.session(spec, id, host, pid)
    }
}

struct Writer(Arc<Child>, Plan);
struct Input(Arc<Child>, Plan);
struct Reader(Receiver<String>);

impl CliLauncher for Launcher {
    type Writer = Writer;
    type Reader = Reader;

    fn executor(&self) -> &dyn Executor {
        &self.plan
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<CliChild<Writer, Reader>, AgentError> {
        let plan = *self.plan.0.lock().unwrap();
        let (sender, receiver) = mpsc::channel();
        let child = Arc::new(Child {
            spec: Some(spec.clone()),
            stdout: Mutex::new(Some(sender)),
            stuck: AtomicBool::new(plan.stuck),
            descendants: AtomicU32::new(plan.descendants.unwrap_or(0)),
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
        Some(Box::new(Input(Arc::clone(&self.0), self.1)))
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

    fn kill_group(&mut self) -> Result<(), AgentError> {
        if self.0.exit.lock().unwrap().is_some() {
            let _ = fails(&self.0.descendants);
        }
        self.kill()
    }

    fn descendants_gone(&mut self) -> bool {
        self.0.descendants.load(SeqCst) == 0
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
    fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
        // 起動のあとに聞く技能の一覧（#2431）は、この試験の台本の外。
        if line.contains(r#""subtype":"initialize""#) {
            return Ok(());
        }
        if self.1.fail == Some(Fail::Write) {
            return Err(AgentError::Io("台本の失敗".into()));
        }
        let line: Value = serde_json::from_str(line).unwrap();
        if let Some(text) = line["message"]["content"].as_str() {
            self.0.said.lock().unwrap().push(text.into());
        }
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
    descendants: None,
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

/// 止める信号を送れなかった子にも、確かめ直すときに送り直すので、いつか消える。
#[test]
fn the_kill_is_sent_again_until_it_works() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let id = runtime.start(LaunchSpec::work("/work")).unwrap().id;
    let child = launcher.child(0);
    child.ignores_eof.store(true, SeqCst);
    child.kill_fails.store(u32::MAX, SeqCst);
    assert_eq!(runtime.close(&id), Err(AgentError::NotReaped));
    child.kill_fails.store(0, SeqCst);
    let events = drain_until(&mut runtime, |runtime| runtime.unreaped().is_empty());
    assert_eq!(ends(&events, &id), 1);
}

/// 待たない終わりの口も、Claude では `close` と同じ。回収待ちの子は、確かめ直して手放す。
#[test]
fn beginning_to_close_a_claude_is_the_same_as_closing_it() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let id = runtime.start(LaunchSpec::work("/work")).unwrap().id;
    let child = launcher.child(0);
    child.ignores_eof.store(true, SeqCst);
    child.kill_fails.store(u32::MAX, SeqCst);
    assert_eq!(runtime.begin_close(&id), Err(AgentError::NotReaped));
    child.kill_fails.store(0, SeqCst);
    let deadline = Instant::now() + Duration::from_secs(5);
    while runtime.begin_close(&id).is_err() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(ends(&runtime.drain_events(), &id), 1);
}

/// 直接の子が消えて子孫だけが残ったときも、確かめ直すたびに送り直す。起動の途中で失敗した子には、読み取りの
/// スレッドがないので、ほかに送るものがない。
#[test]
fn the_kill_is_sent_again_to_descendants_left_behind() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    launcher.plan(Plan {
        fail: Some(Fail::Launch),
        descendants: Some(2),
        ..Plan::default()
    });
    assert!(runtime.start(LaunchSpec::work("/work")).is_err());
    assert_eq!(runtime.unreaped().len(), 1);
    drain_until(&mut runtime, |runtime| runtime.unreaped().is_empty());
}

/// 発言を書くときに子の終わりを知っても、子孫が残っている間は終わりを出さない（#1550）。
#[test]
fn an_end_noticed_by_a_send_waits_for_the_descendants() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    launcher.plan(Plan {
        descendants: Some(2),
        ..Plan::default()
    });
    let id = runtime.start(LaunchSpec::work("/work")).unwrap().id;
    // 子孫が標準出力を持っているので、読み取りのスレッドは終わりに気づかない。
    *launcher.child(0).exit.lock().unwrap() = Some(ProcessExit { code: Some(0) });
    let gone = Err(AgentError::Exited { code: Some(0) });
    assert_eq!(runtime.send(&id, "続き").map(|_| ()), gone);
    assert_eq!(ends(&runtime.drain_events(), &id), 0);
    assert_eq!(runtime.unreaped(), std::slice::from_ref(&id));
    let events = drain_until(&mut runtime, |runtime| runtime.unreaped().is_empty());
    assert_eq!(ends(&events, &id), 1);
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

/// 子孫が残るセッションが何個あっても、まとめて終わらせる時間は1つ分。全部の上限も超えない。後で消えれば、終わりが1回出る。
#[test]
fn closing_together_shares_the_wait_for_descendants() {
    let ms = Duration::from_millis;
    for (grace, all) in [(ms(300), ms(10_000)), (ms(5000), ms(400))] {
        let launcher = Launcher::default();
        let mut runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
            .with_close_grace(grace)
            .with_close_all_limit(all);
        launcher.plan(Plan {
            descendants: Some(u32::MAX),
            ..Plan::default()
        });
        let ids: Vec<_> = (0..8)
            .map(|_| runtime.start(LaunchSpec::work("/work")).unwrap().id)
            .collect();
        let started = Instant::now();
        let closed = runtime.close_all(&ids);
        assert!(started.elapsed() < ms(1000), "{:?}", started.elapsed());
        assert_eq!(closed, vec![Err(AgentError::DescendantsRunning); 8]);
        assert_eq!(runtime.unreaped().len(), 8);
        for at in 0..8 {
            launcher.child(at).descendants.store(0, SeqCst);
        }
        let events = drain_until(&mut runtime, |r| r.live_sessions().is_empty());
        assert!(ids.iter().all(|id| ends(&events, id) == 1), "{events:?}");
    }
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
            launcher.plan_failure(fail);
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

// ---- 実行枠 ----

type Pool = ProcessPool<ClaudeRuntime<Launcher>>;

fn pool(launcher: &Launcher, max: u32, idle_stop_secs: Option<u32>) -> (Pool, Arc<AtomicI64>) {
    pool_on(runtime(launcher), max, idle_stop_secs)
}

fn pool_on(
    runtime: ClaudeRuntime<Launcher>,
    max: u32,
    idle_stop_secs: Option<u32>,
) -> (Pool, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let time = Arc::clone(&clock);
    let limits = PoolLimits {
        max_live_processes: Some(max),
        idle_stop_secs,
    };
    let runtime = runtime.with_reap_limit(Duration::from_millis(100));
    let pool = ProcessPool::new(runtime, limits, HostId("host".into()))
        .with_clock(move || Timestamp::from_unix_secs(time.load(SeqCst)).unwrap());
    (pool, clock)
}

fn chat(prompt: &str) -> LaunchSpec {
    let mut spec = LaunchSpec::chat("/work");
    spec.prompt = Some(prompt.into());
    spec
}

fn resume(id: &SessionId) -> LaunchSpec {
    let mut spec = LaunchSpec::chat("/work");
    spec.start = StartFrom::Resume(id.clone());
    spec
}

fn print(child: &Child, line: Value) {
    let stdout = child.stdout.lock().unwrap();
    stdout.as_ref().unwrap().send(line.to_string()).unwrap();
}

/// 今のターンを終わらせ、待機になるまで待つ。
fn finish_turn(pool: &mut Pool, id: &SessionId, child: &Child) -> Vec<DeckEvent> {
    // 起動した直後の「待機」と取り違えないよう、先に取り出しておく。
    let mut events = pool.drain_events();
    let before = events.len();
    print(
        child,
        json!({ "type": "result", "subtype": "success", "is_error": false }),
    );
    let idle = json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" });
    print(child, idle);
    let until = Instant::now() + Duration::from_secs(3);
    while count(&events[before..], id, SessionState::Idle) == 0 {
        assert!(Instant::now() < until, "待機にならない: {events:?}");
        events.extend(pool.drain_events());
        std::thread::sleep(Duration::from_millis(5));
    }
    events
}

/// 会話を1つ起こし、最初のターンを終えて待機にする。子は `index` 番目。
fn idle_chat(pool: &mut Pool, launcher: &Launcher, index: usize) -> SessionId {
    let id = pool.start(chat("最初")).unwrap().id;
    finish_turn(pool, &id, &launcher.child(index));
    id
}

fn state(events: &[DeckEvent], id: &SessionId) -> Option<SessionState> {
    events.iter().rev().find_map(|event| match event {
        DeckEvent::SessionUpdated(s) if &s.id == id => Some(s.state),
        _ => None,
    })
}

/// 起動に失敗して子が残っている間は、上限1なら2本目を起こさない。消えたら起きる。
#[test]
fn a_child_left_by_a_failed_start_keeps_its_slot() {
    // 最初の発言まで送るのは、すぐ起こす道だけ。
    let fails = [Fail::Launch, Fail::Release, Fail::Write];
    a_left_child_keeps_its_slot("start", &fails);
}

#[test]
fn a_child_left_by_a_queued_start_keeps_its_slot() {
    a_left_child_keeps_its_slot("queue", &[Fail::Launch, Fail::Release]);
}

#[test]
fn a_child_left_by_waking_a_parked_chat_keeps_its_slot() {
    a_left_child_keeps_its_slot("send", &[Fail::Launch, Fail::Release]);
}

fn a_left_child_keeps_its_slot(path: &str, fails: &[Fail]) {
    for fail in fails.iter().copied() {
        let case = format!("{path} {fail:?}");
        let launcher = Launcher::default();
        let (mut pool, clock) = pool(&launcher, 1, None);
        let failed = match path {
            "start" => {
                launcher.plan_failure(fail);
                assert!(pool.start(chat("a")).is_err(), "{case}");
                None
            }
            "queue" => {
                let first = pool.start(chat("最初")).unwrap().id;
                let second = pool.start(chat("a")).unwrap().id;
                launcher.plan_failure(fail);
                pool.close(&first).unwrap();
                let events = pool.drain_events();
                assert_eq!(
                    state(&events, &second),
                    Some(SessionState::Failed),
                    "{case}"
                );
                assert!(!pool.parked_sessions().contains(&second), "{case}");
                assert_eq!(pool.send(&second, "b"), Err(AgentError::NotReaped));
                Some(second)
            }
            _ => {
                let id = idle_chat(&mut pool, &launcher, 0);
                clock.fetch_add(60, SeqCst);
                assert!(pool.park(&id));
                pool.drain_events();
                launcher.plan_failure(fail);
                assert!(pool.send(&id, "a").is_err(), "{case}");
                assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
                None
            }
        };
        let left = launcher.launched();
        launcher.plan(Plan::default());
        let next = pool.start(chat("次")).unwrap();
        assert_eq!(next.pid, 0, "{case}: 残っているのに起こした");
        assert!(!pool.can_run_now(&SessionId("other".into())), "{case}");
        let events = drain_for(&mut pool, Duration::from_millis(100));
        assert_eq!(launcher.launched(), left, "{case}");
        assert_eq!(count(&events, &next.id, SessionState::Working), 0, "{case}");

        launcher.child(left - 1).vanish();
        let events = drain_until(&mut pool, |_| launcher.launched() > left);
        assert_eq!(launcher.said()[left], ["次"], "{case}");
        assert_eq!(state(&events, &next.id), Some(SessionState::Working));
        if let Some(failed) = failed {
            assert_eq!(ends(&events, &failed), 0, "{case}: 終わりを2回見せた");
        }
        if path == "send" {
            // 止めた会話のまま。終わりは見せない。
            let parked = pool.parked_sessions();
            assert_eq!(parked.len(), 1, "{case}");
            assert_eq!(ends(&events, &parked[0]), 0, "{case}: {events:?}");
        }
    }
}

/// 無操作で止めたのに消えない会話は、枠を空けず、その間の発言をためる。消えたら、終わりは見せずに起こし直し、
/// 発言を1回だけ届ける。
#[test]
fn an_idle_chat_that_would_not_die_goes_on_as_if_nothing_happened() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, 1, Some(60));
    launcher.plan(STUCK);
    let id = idle_chat(&mut pool, &launcher, 0);
    launcher.plan(Plan::default());
    clock.fetch_add(60, SeqCst);
    let mut events = pool.drain_events();
    assert_eq!(pool.unreaped(), std::slice::from_ref(&id));
    let other = pool.start(chat("別")).unwrap();
    assert_eq!(other.pid, 0, "枠が空いていないのに起こした");
    assert!(!pool.can_run_now(&id));
    assert!(!pool.park(&id));
    assert_eq!(pool.stop_if_idle(&id, 0), Ok(false));
    assert_eq!(pool.set_pausing(&id, true), Ok(()));
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
    assert!(pool.send(&id, "取り消す").unwrap().queued);
    pool.interrupt(&id).unwrap();
    assert!(!pool.unstarted_sessions().contains(&id));
    assert!(pool.send(&id, "続き").unwrap().queued);
    assert!(pool.unstarted_sessions().contains(&id));
    events.extend(drain_for(&mut pool, Duration::from_millis(100)));
    assert_eq!(launcher.launched(), 1);

    launcher.child(0).vanish();
    events.extend(drain_until(&mut pool, |_| launcher.launched() == 2));
    assert_eq!(launcher.said()[1], ["別"], "先に待っていた方から起こす");
    events.extend(finish_turn(&mut pool, &other.id, &launcher.child(1)));
    clock.fetch_add(5, SeqCst);
    events.extend(drain_until(&mut pool, |_| launcher.launched() == 3));
    assert_eq!(launcher.said()[2], ["続き"]);
    let spec = launcher.child(2).spec.clone().unwrap();
    assert_eq!(spec.start, StartFrom::Resume(id.clone()));
    assert_eq!(ends(&events, &id), 0, "{events:?}");
    assert_eq!(state(&events, &id), Some(SessionState::Working));
}

/// 止めた子が消えるのを待っている会話に、Deck の画面の人が話しかけたら、消えたあと、bot の停止中も起きる。ほかの発言
/// だけなら、再開を待つ（#1455）。
#[test]
fn a_persons_message_wakes_a_chat_being_stopped_even_while_paused() {
    // `row` は、画面の人の発言を呼ぶ側が持っている形。
    for (person, row) in [(false, false), (true, false), (true, true)] {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let (mut pool, clock) =
            pool_on(runtime(&launcher).with_stop_port(port.clone()), 1, Some(60));
        launcher.plan(STUCK);
        let mut users = chat("最初");
        users.started_by = StartedBy::Manual;
        let id = pool.start(users).unwrap().id;
        finish_turn(&mut pool, &id, &launcher.child(0));
        launcher.plan(Plan::default());
        clock.fetch_add(60, SeqCst);
        pool.drain_events();
        assert_eq!(pool.unreaped(), std::slice::from_ref(&id));
        let sent = match person && !row {
            true => pool.send_by_person(&id, "続き", false),
            false => pool.send(&id, "続き"),
        };
        assert!(sent.unwrap().queued);
        port.set_fence(Fence::Paused);
        pool.note_person_waits(&id, row);
        launcher.child(0).vanish();
        drain_until(&mut pool, |pool| pool.unreaped().is_empty());
        drain_for(&mut pool, Duration::from_millis(100));
        assert_eq!(launcher.launched(), 1 + usize::from(person));
        if person {
            assert_eq!(launcher.said()[1], ["続き"]);
        }
    }
}

/// 止めた子が消えるのを待っている会話に、画面の人の発言のあとから画面の外の発言が加わっても、bot の停止中に起きる
/// （#1809）。
#[test]
fn a_later_message_from_elsewhere_keeps_the_mark_of_a_chat_being_stopped() {
    // `held` は、画面の人の発言を呼ぶ側が持っていて、その前の発言をプールに渡した形。
    for held in [false, true] {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let (mut pool, clock) =
            pool_on(runtime(&launcher).with_stop_port(port.clone()), 1, Some(60));
        launcher.plan(STUCK);
        let mut users = chat("最初");
        users.started_by = StartedBy::Manual;
        let id = pool.start(users).unwrap().id;
        finish_turn(&mut pool, &id, &launcher.child(0));
        launcher.plan(Plan::default());
        clock.fetch_add(60, SeqCst);
        pool.drain_events();
        assert_eq!(pool.unreaped(), std::slice::from_ref(&id));
        let first = match held {
            true => pool.send_before_person(&id, "先"),
            false => pool.send_by_person(&id, "先", false),
        };
        assert!(first.unwrap().queued);
        assert!(pool.send(&id, "画面の外").unwrap().queued);
        port.set_fence(Fence::Paused);
        launcher.child(0).vanish();
        drain_until(&mut pool, |pool| pool.unreaped().is_empty());
        drain_for(&mut pool, Duration::from_millis(100));
        assert_eq!(launcher.launched(), 2, "held: {held}");
        assert_eq!(launcher.said()[1], ["先", "画面の外"]);
    }
}

/// 続きから起こすのに失敗して子が残っている間は、同じ会話を、中の runtime に頼まずに断る。
#[test]
fn a_resume_that_left_a_child_is_refused_until_it_is_gone() {
    let launcher = Launcher::default();
    let (mut pool, _) = pool(&launcher, 2, None);
    let id = SessionId("s1".into());
    launcher.plan_failure(Fail::Launch);
    assert!(pool.start(resume(&id)).is_err());
    launcher.plan(Plan::default());
    assert_eq!(pool.start(resume(&id)), Err(AgentError::NotReaped));
    assert_eq!(launcher.launched(), 1);
    launcher.child(0).vanish();
    let events = drain_until(&mut pool, |pool| pool.unreaped().is_empty());
    assert!(events.is_empty(), "{events:?}");

    assert_ne!(pool.start(resume(&id)).unwrap().pid, 0);
    pool.send(&id, "続き").unwrap();
    drain_for(&mut pool, Duration::from_millis(100));
    assert_eq!(launcher.said(), [vec![], vec!["続き".to_string()]]);
    // 枠は1つだけ使っている。
    assert_ne!(pool.start(chat("2本目")).unwrap().pid, 0);
    assert_eq!(pool.start(chat("3本目")).unwrap().pid, 0);
}

/// 新しい会話が最初の発言で失敗して子が残っても、作業中のまま残さず、「失敗」を1回だけ見せる。
#[test]
fn a_failed_first_message_is_shown_once() {
    let launcher = Launcher::default();
    let (mut pool, _) = pool(&launcher, 1, None);
    launcher.plan_failure(Fail::Write);
    let mut spec = chat("a");
    let id = SessionId("s1".into());
    spec.session_id = Some(id.clone());
    assert!(pool.start(spec).is_err());
    let events = pool.drain_events();
    assert_eq!(
        state(&events, &id),
        Some(SessionState::Failed),
        "{events:?}"
    );
    assert_eq!(ends(&events, &id), 1);
    // 版の切り替えで、続きを頼む相手に数えない。
    assert_eq!(pool.unreaped(), std::slice::from_ref(&id));
    assert!(pool.live_sessions().is_empty());
    assert!(pool.parked_sessions().is_empty());
    launcher.child(0).vanish();
    let events = drain_until(&mut pool, |pool| pool.unreaped().is_empty());
    assert_eq!(state(&events, &id), None, "{events:?}");
    assert!(pool.live_sessions().is_empty());
}

/// 版を切り替えるとき、止めている途中の会話にためた発言は取り出せる。会話は「止めてある」に入り、終わりにする
/// 順番待ちとは数えない。
#[test]
fn messages_for_a_chat_being_stopped_are_handed_back() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, 1, Some(60));
    launcher.plan(STUCK);
    let id = idle_chat(&mut pool, &launcher, 0);
    clock.fetch_add(60, SeqCst);
    pool.drain_events();
    pool.send(&id, "続き").unwrap();
    let taken = pool.take_waiting();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].session, id);
    assert_eq!(taken[0].messages, [("続き".to_string(), vec![])]);
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
    assert_eq!(pool.unreaped(), std::slice::from_ref(&id));
    let closing = Instant::now();
    let closed = pool.close_all(std::slice::from_ref(&id));
    assert_eq!(closed, [Err(AgentError::NotReaped)]);
    assert!(closing.elapsed() < Duration::from_millis(100), "待った");
    launcher.child(0).vanish();
    let events = drain_until(&mut pool, |pool| pool.unreaped().is_empty());
    assert_eq!(count(&events, &id, SessionState::Done), 1);
    assert_eq!(launcher.launched(), 1, "取り出した発言で起こした");
}

/// 置き忘れの裏の作業を止め損ねても、消えたときに「中断」と1回だけ見せる。
#[test]
fn lost_background_work_is_told_once_the_child_is_gone() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, 1, None);
    launcher.plan(STUCK);
    let id = pool.start(chat("a")).unwrap().id;
    let task = json!({ "task_id": "b1", "task_type": "local_bash", "description": "dev server" });
    print(
        &launcher.child(0),
        json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [task] }),
    );
    finish_turn(&mut pool, &id, &launcher.child(0));
    assert_eq!(pool.background_sessions(), std::slice::from_ref(&id));
    launcher.plan(Plan::default());
    clock.fetch_add(3600, SeqCst);
    let next = pool.start(chat("次")).unwrap().id;
    clock.fetch_add(300, SeqCst);
    let events = pool.drain_events();
    assert_eq!(pool.unreaped(), std::slice::from_ref(&id));
    assert_eq!(count(&events, &id, SessionState::Interrupted), 0);
    launcher.child(0).vanish();
    let events = drain_until(&mut pool, |_| launcher.launched() == 2);
    assert_eq!(
        count(&events, &id, SessionState::Interrupted),
        1,
        "{events:?}"
    );
    assert_eq!(state(&events, &id), Some(SessionState::Interrupted));
    assert_eq!(state(&events, &next), Some(SessionState::Working));
    assert_eq!(pool.parked_sessions(), [id]);
}

/// 場所を空けるために止めた会話が消えなければ、その回はほかの会話を止めない。次の回に、次を止めて空ける。
#[test]
fn one_round_does_not_stop_every_idle_chat_when_the_first_will_not_die() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, 3, None);
    launcher.plan(STUCK);
    let mut ids = vec![idle_chat(&mut pool, &launcher, 0)];
    launcher.plan(Plan::default());
    for index in 1..3 {
        clock.fetch_add(10, SeqCst);
        ids.push(idle_chat(&mut pool, &launcher, index));
    }
    clock.fetch_add(10, SeqCst);
    let next = pool.start(chat("次")).unwrap();
    assert_eq!(next.pid, 0);
    assert_eq!(pool.unreaped(), [ids[0].clone()]);
    assert_eq!(pool.parked_sessions(), [ids[0].clone()]);
    pool.drain_events();
    assert_eq!(launcher.said().last().unwrap(), &["次"]);
    let mut parked = pool.parked_sessions();
    parked.sort_by_key(|id| ids.iter().position(|known| known == id));
    assert_eq!(parked, ids[..2]);
    assert!(pool.live_sessions().contains(&ids[2]));
}

/// 止めた会話が消えなかった回は、送るもののない順番待ちの後ろのためにも、ほかの会話を止めない。
#[test]
fn a_silent_wait_does_not_stop_a_second_chat_in_the_same_round() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, 2, None);
    launcher.plan(STUCK);
    let stuck = pool.start(chat("a")).unwrap().id;
    launcher.plan(Plan::default());
    let other = pool.start(chat("b")).unwrap().id;
    let mut empty = chat("");
    empty.prompt = None;
    pool.start(empty).unwrap();
    pool.start(chat("待つ")).unwrap();
    finish_turn(&mut pool, &stuck, &launcher.child(0));
    clock.fetch_add(1, SeqCst);
    finish_turn(&mut pool, &other, &launcher.child(1));
    clock.fetch_add(5, SeqCst);
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), [stuck]);
    assert_eq!(launcher.launched(), 2);
}

/// 利用者が終わらせた会話は、消えるまで発言を断り、消えたら終わりを1回見せる。無操作で止めている途中のものを
/// 終わらせたら、ためた発言は捨てて、起こし直さない。
#[test]
fn a_chat_the_user_closed_ends_once_and_never_comes_back() {
    for idle_first in [false, true] {
        let launcher = Launcher::default();
        let (mut pool, clock) = pool(&launcher, 1, Some(60));
        launcher.plan(STUCK);
        let id = idle_chat(&mut pool, &launcher, 0);
        launcher.plan(Plan::default());
        if idle_first {
            clock.fetch_add(60, SeqCst);
            pool.drain_events();
            assert!(pool.send(&id, "続き").unwrap().queued);
        }
        assert_eq!(pool.close(&id), Err(AgentError::NotReaped));
        assert_eq!(pool.send(&id, "まだ"), Err(AgentError::NotReaped));
        assert!(pool.unstarted_sessions().is_empty());
        assert_eq!(ends(&pool.drain_events(), &id), 0);
        launcher.child(0).vanish();
        let events = drain_until(&mut pool, |pool| pool.unreaped().is_empty());
        assert_eq!(count(&events, &id, SessionState::Done), 1, "{events:?}");
        assert_eq!(ends(&events, &id), 1);
        assert_eq!(launcher.launched(), 1);
        assert!(pool.parked_sessions().is_empty());
    }
}

/// 起こすのに失敗して残った会話を閉じても、消えたときに終わりを1回見せる（中の runtime は終わりを出さない）。
#[test]
fn closing_a_chat_whose_wake_left_a_child_still_ends_it() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, 1, None);
    let id = idle_chat(&mut pool, &launcher, 0);
    clock.fetch_add(60, SeqCst);
    assert!(pool.park(&id));
    launcher.plan_failure(Fail::Release);
    assert!(pool.send(&id, "a").is_err());
    assert_eq!(pool.close(&id), Err(AgentError::NotReaped));
    launcher.child(1).vanish();
    let events = drain_until(&mut pool, |pool| pool.unreaped().is_empty());
    assert_eq!(count(&events, &id, SessionState::Done), 1, "{events:?}");
}

/// サービスを止める直前には、利用者が終わらせた会話だけを、消えるのを待たずに終わったものとして出す。
#[test]
fn only_closed_chats_are_finished_before_their_child_is_gone() {
    for closed in [true, false] {
        let launcher = Launcher::default();
        let (mut pool, clock) = pool(&launcher, 1, Some(60));
        launcher.plan(STUCK);
        let id = idle_chat(&mut pool, &launcher, 0);
        if closed {
            assert_eq!(pool.close(&id), Err(AgentError::NotReaped));
        } else {
            clock.fetch_add(60, SeqCst);
        }
        pool.drain_events();
        assert_eq!(pool.unreaped(), std::slice::from_ref(&id));
        pool.finish_closing();
        pool.finish_closing();
        let events = pool.drain_events();
        assert_eq!(count(&events, &id, SessionState::Done), usize::from(closed));
        let held = [pool.live_sessions(), pool.parked_sessions()].concat();
        assert_eq!(held.contains(&id), !closed);
        // 枠は、消えるまで空かない。
        assert!(!pool.can_run_now(&SessionId("other".into())));
        launcher.child(0).vanish();
        drain_until(&mut pool, |pool| pool.unreaped().is_empty());
        assert!(pool.can_run_now(&SessionId("other".into())));
    }
}
