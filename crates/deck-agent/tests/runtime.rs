//! [`ClaudeRuntime`] を、台本を後から足せる偽の子プロセスで動かす。本物の `claude` は呼ばない。

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ClaudeRuntime, CliChild, CliLauncher, CliReader, CliWriter,
    ImageInput, LaunchSpec, PermissionDecision, PoolLimits, ProcessExit, ProcessPool, StartFrom,
};
use deck_api::{DeckEvent, HostId, SessionId, SessionState, Timestamp};
use serde_json::{Value, json};

/// 偽の子プロセスを外から操作する口。
#[derive(Clone)]
struct Process {
    spec: LaunchSpec,
    stdout: Arc<Mutex<Option<Sender<String>>>>,
    written: Arc<Mutex<Vec<Value>>>,
    exit: Arc<Mutex<Option<ProcessExit>>>,
    killed: Arc<Mutex<bool>>,
}

impl Process {
    fn print(&self, line: impl ToString) {
        let stdout = self.stdout.lock().unwrap();
        stdout.as_ref().unwrap().send(line.to_string()).unwrap();
    }

    fn die(&self, code: Option<i32>) {
        self.exit
            .lock()
            .unwrap()
            .get_or_insert(ProcessExit { code });
        self.stdout.lock().unwrap().take();
    }
}

#[derive(Default, Clone)]
struct Launcher {
    processes: Arc<Mutex<Vec<Process>>>,
    /// stdin を閉じても終わらない子プロセスにする。
    ignores_eof: bool,
}

struct Writer {
    process: Process,
    ignores_eof: bool,
}

struct Reader(Receiver<String>);

impl CliWriter for Writer {
    fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
        if let Some(exit) = *self.process.exit.lock().unwrap() {
            return Err(AgentError::Exited { code: exit.code });
        }
        let value = serde_json::from_str(line).unwrap();
        self.process.written.lock().unwrap().push(value);
        Ok(())
    }

    fn close_stdin(&mut self) -> Result<(), AgentError> {
        if !self.ignores_eof {
            self.process.die(Some(0));
        }
        Ok(())
    }

    fn kill(&mut self) -> Result<(), AgentError> {
        *self.process.killed.lock().unwrap() = true;
        self.process.die(None);
        Ok(())
    }

    fn try_wait(&mut self) -> Result<Option<ProcessExit>, AgentError> {
        Ok(*self.process.exit.lock().unwrap())
    }

    fn wait(&mut self) -> Result<ProcessExit, AgentError> {
        Ok(self.process.exit.lock().unwrap().expect("終わっていない"))
    }
}

impl CliReader for Reader {
    fn read_line(&mut self) -> Result<Option<String>, AgentError> {
        Ok(self.0.recv().ok())
    }
}

impl CliLauncher for Launcher {
    type Writer = Writer;
    type Reader = Reader;

    fn executor(&self) -> &dyn deck_agent::Executor {
        &deck_agent::ClaudeCodeExecutor
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<CliChild<Writer, Reader>, AgentError> {
        let (sender, receiver) = mpsc::channel();
        let process = Process {
            spec: spec.clone(),
            stdout: Arc::new(Mutex::new(Some(sender))),
            written: Arc::default(),
            exit: Arc::default(),
            killed: Arc::default(),
        };
        self.processes.lock().unwrap().push(process.clone());
        Ok(CliChild {
            pid: 100,
            stdin: Writer {
                process,
                ignores_eof: self.ignores_eof,
            },
            stdout: Reader(receiver),
        })
    }
}

impl Launcher {
    fn process(&self, index: usize) -> Process {
        self.processes.lock().unwrap()[index].clone()
    }
}

fn runtime(launcher: &Launcher) -> ClaudeRuntime<Launcher> {
    ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
        .with_close_grace(Duration::from_millis(100))
}

/// `done` を満たす出来事が届くまで取り出す。
fn events_until(
    runtime: &mut impl AgentRuntime,
    done: impl Fn(&DeckEvent) -> bool,
) -> Vec<DeckEvent> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(runtime.drain_events());
        if events.iter().any(&done) {
            return events;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("出来事が届かない: {events:?}");
}

fn state_is(state: SessionState) -> impl Fn(&DeckEvent) -> bool {
    move |event| matches!(event, DeckEvent::SessionUpdated(s) if s.state == state)
}

#[test]
fn start_send_answer_interrupt_close() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let mut spec = LaunchSpec::work("/work");
    spec.prompt = Some("最初の発言".into());
    let started = runtime.start(spec).unwrap();
    let process = launcher.process(0);
    assert_eq!(process.spec.session_id.as_ref(), Some(&started.id));
    assert_eq!(started.id.0.len(), 36, "UUID");
    assert_eq!(
        process.written.lock().unwrap()[0]["message"]["content"],
        "最初の発言"
    );

    process.print(
        json!({ "type": "control_request", "request_id": "req-1", "request": {
        "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" } } }),
    );
    events_until(&mut runtime, |e| matches!(e, DeckEvent::AttentionOpened(_)));
    runtime
        .answer_permission(
            &started.id,
            "req-1",
            PermissionDecision::Allow {
                remember: false,
                updated_input: None,
            },
        )
        .unwrap();
    assert_eq!(
        process.written.lock().unwrap()[1]["response"]["response"]["behavior"],
        "allow"
    );

    assert!(runtime.send(&started.id, "あとで").unwrap().queued);
    runtime.interrupt(&started.id).unwrap();
    assert_eq!(
        process.written.lock().unwrap()[3]["request"]["subtype"],
        "interrupt"
    );
    process
        .print(json!({ "type": "result", "subtype": "error_during_execution", "is_error": true }));
    process.print(json!({ "type": "result", "subtype": "success", "is_error": false }));
    process.print(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));
    events_until(&mut runtime, state_is(SessionState::Idle));
    assert!(
        runtime.send(&started.id, "続けて").is_ok(),
        "中断後も使える"
    );

    runtime.close(&started.id).unwrap();
    events_until(&mut runtime, state_is(SessionState::Done));
    assert!(!*process.killed.lock().unwrap(), "stdin を閉じて終わった");
    // 実行の記録は出来事とは別に渡す。最初の発言のターンは、中断で終わった記録が残る。
    let spans = runtime.drain_spans();
    let turn = spans
        .iter()
        .rev()
        .find(|span| span.kind == deck_api::SpanKind::Turn)
        .expect("ターンのスパン");
    assert_eq!(turn.session, started.id);
    assert_eq!(turn.status, deck_api::SpanStatus::Interrupted);
    assert!(runtime.drain_spans().is_empty(), "一度渡した記録は残さない");
    assert_eq!(
        runtime.send(&started.id, "閉じた"),
        Err(AgentError::NotOwned(started.id.clone()))
    );
}

#[test]
fn external_session_is_rejected_and_fork_starts_a_new_one() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let external = SessionId("external-id".into());
    assert_eq!(
        runtime.send(&external, "hi"),
        Err(AgentError::NotOwned(external.clone()))
    );
    assert!(runtime.interrupt(&external).is_err());
    assert!(runtime.close(&external).is_err());

    let mut spec = LaunchSpec::work("/work");
    spec.start = StartFrom::Fork(external.clone());
    let started = runtime.start(spec).unwrap();
    assert_ne!(started.id, external);
    let events = runtime.drain_events();
    assert!(matches!(&events[0], DeckEvent::SessionUpdated(s)
        if s.parent == Some(external.clone()) && s.id == started.id));
}

#[test]
fn process_death_is_reported_and_resume_works() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let started = runtime.start(LaunchSpec::work("/work")).unwrap();
    let mut resume = LaunchSpec::work("/work");
    resume.start = StartFrom::Resume(started.id.clone());
    assert!(
        matches!(runtime.start(resume.clone()), Err(AgentError::Spawn(_))),
        "動いているものは二重に起動しない"
    );

    launcher.process(0).die(Some(2));
    events_until(&mut runtime, state_is(SessionState::Failed));
    assert_eq!(
        runtime.send(&started.id, "hi"),
        Err(AgentError::Exited { code: Some(2) })
    );
    let resumed = runtime.start(resume).unwrap();
    assert_eq!(resumed.id, started.id);
    assert!(runtime.send(&resumed.id, "hi").is_ok());
}

#[test]
fn write_noticing_exit_ends_the_session_without_eof() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let started = runtime.start(LaunchSpec::work("/work")).unwrap();
    // プロセスは終わったが、stdout は開いたまま。
    *launcher.process(0).exit.lock().unwrap() = Some(ProcessExit { code: Some(1) });
    assert_eq!(
        runtime.send(&started.id, "hi"),
        Err(AgentError::Exited { code: Some(1) })
    );
    events_until(&mut runtime, state_is(SessionState::Failed));
    launcher.process(0).die(Some(1));
}

#[test]
fn close_kills_a_process_that_does_not_exit_and_drop_kills_the_rest() {
    let launcher = Launcher {
        ignores_eof: true,
        ..Default::default()
    };
    let mut runtime = runtime(&launcher);
    let first = runtime.start(LaunchSpec::work("/work")).unwrap();
    runtime.start(LaunchSpec::chat("/work")).unwrap();
    runtime.close(&first.id).unwrap();
    assert!(*launcher.process(0).killed.lock().unwrap());
    events_until(&mut runtime, state_is(SessionState::Done));
    drop(runtime);
    assert!(*launcher.process(1).killed.lock().unwrap());
}

type Pool = ProcessPool<ClaudeRuntime<Launcher>>;

/// 偽の子プロセスと、手で進める時計を使う [`ProcessPool`]。
fn pool(
    launcher: &Launcher,
    max_live_processes: Option<u32>,
    idle_stop_secs: Option<u32>,
) -> (Pool, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let limits = PoolLimits {
        max_live_processes,
        idle_stop_secs,
    };
    let time = Arc::clone(&clock);
    let pool = ProcessPool::new(runtime(launcher), limits, HostId("host".into()))
        .with_clock(move || Timestamp::from_unix_secs(time.load(Ordering::SeqCst)).unwrap());
    (pool, clock)
}

fn chat(prompt: &str) -> LaunchSpec {
    let mut spec = LaunchSpec::chat("/work");
    spec.prompt = Some(prompt.into());
    spec
}

fn state_of(id: &SessionId, state: SessionState) -> impl Fn(&DeckEvent) -> bool {
    let id = id.clone();
    move |event| matches!(event, DeckEvent::SessionUpdated(s) if s.id == id && s.state == state)
}

/// 今のターンを終わらせ、待機になるまで待つ。
fn finish_turn(pool: &mut Pool, id: &SessionId, process: &Process) {
    pool.drain_events();
    process.print(json!({ "type": "result", "subtype": "success", "is_error": false }));
    process.print(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));
    events_until(pool, state_of(id, SessionState::Idle));
}

/// CLI の stdin に書いた発言。
fn written(process: &Process) -> Vec<String> {
    process
        .written
        .lock()
        .unwrap()
        .iter()
        .filter_map(|line| line["message"]["content"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn pool_without_limits_neither_stops_nor_queues() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, None, None);
    for _ in 0..3 {
        assert_ne!(pool.start(LaunchSpec::chat("/work")).unwrap().pid, 0);
    }
    clock.fetch_add(30 * 86_400, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.live_sessions().len(), 3);
    assert!(pool.parked_sessions().is_empty());
}

#[test]
fn pool_stops_an_idle_process_and_the_next_send_resumes_it() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, None, Some(60));
    let id = pool.start(chat("一つ目")).unwrap().id;
    // 処理中は、時間がたっても止めない。
    clock.fetch_add(120, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.live_sessions(), std::slice::from_ref(&id));

    finish_turn(&mut pool, &id, &launcher.process(0));
    clock.fetch_add(59, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.live_sessions(), std::slice::from_ref(&id));
    clock.fetch_add(1, Ordering::SeqCst);
    let events = pool.drain_events();
    assert!(pool.live_sessions().is_empty());
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
    assert!(
        !events.iter().any(state_is(SessionState::Done)),
        "止めたことは、終了として見せない: {events:?}"
    );

    assert!(!pool.send(&id, "二つ目").unwrap().queued);
    let resumed = launcher.process(1);
    assert_eq!(resumed.spec.start, StartFrom::Resume(id.clone()));
    assert_eq!(resumed.spec.first_seq, 2, "発言の番号は続きから");
    assert_eq!(written(&resumed), ["二つ目"]);
    assert_eq!(pool.live_sessions(), [id]);
    assert!(pool.parked_sessions().is_empty());
}

#[test]
fn pool_resumes_a_session_that_never_got_input_by_starting_it_again() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, None, Some(60));
    let id = pool.start(LaunchSpec::chat("/work")).unwrap().id;
    clock.fetch_add(60, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));

    pool.send(&id, "最初の発言").unwrap();
    let again = launcher.process(1);
    assert_eq!(
        again.spec.start,
        StartFrom::New,
        "会話がないので resume しない"
    );
    assert_eq!(again.spec.session_id, Some(id));
}

#[test]
fn pool_at_the_limit_stops_the_longest_idle_process() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(2), None);
    let first = pool.start(chat("a")).unwrap().id;
    let second = pool.start(chat("b")).unwrap().id;
    finish_turn(&mut pool, &first, &launcher.process(0));
    clock.fetch_add(10, Ordering::SeqCst);
    finish_turn(&mut pool, &second, &launcher.process(1));

    let third = pool.start(chat("c")).unwrap();
    assert_ne!(third.pid, 0);
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&first));

    // 止めたセッションへの送信は、残りの待機しているプロセスを止めて起こす。
    assert!(!pool.send(&first, "続き").unwrap().queued);
    assert_eq!(pool.parked_sessions(), [second]);
    assert_eq!(pool.live_sessions().len(), 2);
}

#[test]
fn pool_keeps_a_permission_wait_and_queues_until_a_slot_opens() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), Some(60));
    // 会話用は確認を自動で断るので、権限の確認待ちになるのは作業用だけ。
    let mut spec = LaunchSpec::work("/work");
    spec.prompt = Some("a".into());
    let first = pool.start(spec).unwrap().id;
    launcher.process(0).print(
        json!({ "type": "control_request", "request_id": "req-1", "request": {
        "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" } } }),
    );
    events_until(&mut pool, state_of(&first, SessionState::WaitingPermission));

    let second = pool.start(chat("待つ")).unwrap();
    assert_eq!(second.pid, 0);
    let second = second.id;
    assert!(
        pool.drain_events()
            .iter()
            .any(state_of(&second, SessionState::Queued))
    );
    let outcome = pool.send(&second, "続き").unwrap();
    assert!(outcome.queued);
    assert_eq!(outcome.turn_id, None);
    clock.fetch_add(600, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(launcher.processes.lock().unwrap().len(), 1);
    assert!(pool.parked_sessions().is_empty(), "権限待ちは止めない");
    assert!(pool.live_sessions().contains(&second));
    assert!(pool.can_run_now(&first));
    assert!(!pool.can_run_now(&second));

    pool.answer_permission(
        &first,
        "req-1",
        PermissionDecision::Allow {
            remember: false,
            updated_input: None,
        },
    )
    .unwrap();
    // first が待機になった回の drain で second も起きるので、second の出来事を直接待つ。
    let process = launcher.process(0);
    process.print(json!({ "type": "result", "subtype": "success", "is_error": false }));
    process.print(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));
    events_until(&mut pool, state_of(&second, SessionState::Working));
    assert_eq!(pool.parked_sessions(), [first]);
    let process = launcher.process(1);
    assert_eq!(process.spec.session_id, Some(second.clone()));
    assert_eq!(written(&process), ["待つ", "続き"]);
    assert_eq!(pool.live_sessions(), [second]);
}

/// 動いている裏の作業の一覧（Claude Code の `background_tasks_changed`）。
fn background(process: &Process, tasks: serde_json::Value) {
    process
        .print(json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks }));
}

/// 裏の作業の一覧が読まれるまで待つ。出来事にはならないので、`background_sessions` を見る。
fn wait_background(pool: &Pool, id: &SessionId, running: bool) {
    for _ in 0..500 {
        if pool.background_sessions().contains(id) == running {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("裏の作業の知らせが届かない");
}

/// ターンが終わっても裏の作業が動いていれば、時間でも件数の上限でも頼まれても止めない（#807）。
#[test]
fn pool_never_stops_a_process_with_background_work() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), Some(60));
    let first = pool.start(chat("a")).unwrap().id;
    background(
        &launcher.process(0),
        json!([{ "task_id": "b1", "task_type": "local_bash", "description": "build" }]),
    );
    finish_turn(&mut pool, &first, &launcher.process(0));
    wait_background(&pool, &first, true);

    clock.fetch_add(1_700, Ordering::SeqCst);
    pool.drain_events();
    assert!(pool.parked_sessions().is_empty(), "時間では止めない");
    assert!(!pool.park(&first), "頼まれても止めない");
    let second = pool.start(chat("b")).unwrap();
    assert_eq!(second.pid, 0, "止めずに、順番待ちにする");
    assert!(!pool.can_run_now(&second.id));

    // 見張り（ambient）だけが残っても、作業は動いていない。
    background(
        &launcher.process(0),
        json!([{ "task_id": "m1", "task_type": "monitor", "description": "watch", "ambient": true }]),
    );
    wait_background(&pool, &first, false);
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), [first]);
    assert_eq!(launcher.process(1).spec.session_id, Some(second.id));
}

#[test]
fn pool_parks_an_idle_process_on_request_and_resumes_it() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, None, None);
    let id = pool.start(chat("a")).unwrap().id;
    assert!(!pool.park(&id), "ターンの途中は止めない");
    finish_turn(&mut pool, &id, &launcher.process(0));
    assert!(!pool.park(&id), "待機になってすぐは止めない");
    clock.fetch_add(30, Ordering::SeqCst);
    assert!(pool.park(&id));
    assert!(!pool.park(&id), "もう止めてある");
    assert!(pool.live_sessions().is_empty());
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
    assert!(!pool.drain_events().iter().any(state_is(SessionState::Done)));

    pool.send(&id, "続き").unwrap();
    assert_eq!(
        launcher.process(1).spec.start,
        StartFrom::Resume(id.clone())
    );
    assert_eq!(pool.live_sessions(), [id]);
}

/// 置き忘れの裏の作業で上限が埋まったら、順番待ちが5分続いたときだけ、30分を過ぎたものを止めて「中断」と
/// 見せる。すぐ空く場所を待つだけなら止めない。
#[test]
fn pool_stops_leftover_background_work_only_after_others_waited() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), Some(900));
    let first = pool.start(chat("a")).unwrap().id;
    background(
        &launcher.process(0),
        json!([{ "task_id": "b1", "task_type": "local_bash", "description": "dev server" }]),
    );
    finish_turn(&mut pool, &first, &launcher.process(0));
    wait_background(&pool, &first, true);
    clock.fetch_add(24 * 60 * 60, Ordering::SeqCst);
    pool.drain_events();
    assert!(!pool.park(&first));
    assert!(
        pool.parked_sessions().is_empty(),
        "待つものがなければ止めない"
    );

    let second = pool.start(chat("b")).unwrap().id;
    clock.fetch_add(299, Ordering::SeqCst);
    pool.drain_events();
    assert!(pool.parked_sessions().is_empty(), "来てすぐは止めない");
    clock.fetch_add(1, Ordering::SeqCst);
    let events = pool.drain_events();
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&first));
    assert!(pool.can_run_now(&second));
    assert!(events.iter().any(|event| matches!(event,
        DeckEvent::SessionUpdated(s) if s.id == first && s.state == SessionState::Interrupted)));
}

/// 長い裏の作業が終わった瞬間（CLI が続きのターンを始める前）には止めない。
#[test]
fn pool_waits_for_the_follow_up_turn_after_background_work() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, None, Some(900));
    let id = pool.start(chat("a")).unwrap().id;
    background(
        &launcher.process(0),
        json!([{ "task_id": "b1", "task_type": "local_bash", "description": "build" }]),
    );
    finish_turn(&mut pool, &id, &launcher.process(0));
    wait_background(&pool, &id, true);
    clock.fetch_add(1_200, Ordering::SeqCst);
    pool.drain_events();
    assert!(pool.parked_sessions().is_empty());
    background(&launcher.process(0), json!([]));
    wait_background(&pool, &id, false);
    pool.drain_events();
    assert!(
        pool.parked_sessions().is_empty(),
        "裏の作業の終わりを会話が受け取る前に止めた"
    );
}

/// `result` と待機の知らせの間に送った発言は、`park` で消えない。
#[test]
fn pool_park_keeps_a_message_sent_between_result_and_idle() {
    let launcher = Launcher::default();
    let (mut pool, _clock) = pool(&launcher, None, None);
    let id = pool.start(chat("a")).unwrap().id;
    pool.drain_events();
    let p = launcher.process(0);
    p.print(json!({ "type": "result", "subtype": "success", "is_error": false }));
    std::thread::sleep(std::time::Duration::from_millis(200));
    pool.send(&id, "続き").unwrap();
    p.print(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));
    std::thread::sleep(std::time::Duration::from_millis(200));
    pool.drain_events();
    assert!(!pool.park(&id), "送ったばかりの発言があるのに止めた");
}

#[test]
fn pool_closes_queued_and_parked_sessions_without_launching() {
    let launcher = Launcher::default();
    let (mut pool, _clock) = pool(&launcher, Some(1), None);
    let first = pool.start(chat("a")).unwrap().id;
    let queued = pool.start(chat("b")).unwrap().id;
    pool.close(&queued).unwrap();
    assert!(
        pool.drain_events()
            .iter()
            .any(state_of(&queued, SessionState::Done))
    );
    finish_turn(&mut pool, &first, &launcher.process(0));
    assert_eq!(launcher.processes.lock().unwrap().len(), 1);

    let second = pool.start(chat("c")).unwrap().id;
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&first));
    pool.close(&first).unwrap();
    assert!(
        pool.drain_events()
            .iter()
            .any(state_of(&first, SessionState::Done))
    );
    assert!(pool.parked_sessions().is_empty());
    assert_eq!(pool.live_sessions(), [second]);
}

#[test]
fn pool_keeps_images_of_a_queued_message() {
    let launcher = Launcher::default();
    let (mut pool, _clock) = pool(&launcher, Some(1), None);
    let first = pool.start(chat("a")).unwrap().id;
    let second = pool.start(chat("待つ")).unwrap().id;
    let images = [ImageInput {
        media_type: "image/png".into(),
        bytes: vec![1, 2, 3],
    }];
    let outcome = pool.send_with_images(&second, "画像つき", &images).unwrap();
    assert!(outcome.queued);

    pool.drain_events();
    let process = launcher.process(0);
    process.print(json!({ "type": "result", "subtype": "success", "is_error": false }));
    process.print(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));
    events_until(&mut pool, state_of(&second, SessionState::Working));
    assert_eq!(pool.parked_sessions(), [first]);

    let lines = launcher.process(1).written.lock().unwrap().clone();
    let content = &lines.last().unwrap()["message"]["content"];
    assert_eq!(content[0]["text"], "画像つき");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["source"]["data"], "AQID");
}

/// 出力の行を自分の形で読む、試験用の実行役（#90）。読んだ行を Claude Code の行に直して渡す。
#[derive(Debug, Default)]
struct Toy {
    sessions: std::sync::atomic::AtomicUsize,
}

impl deck_agent::Executor for Toy {
    fn name(&self) -> &'static str {
        "toy"
    }

    fn default_program(&self) -> &'static str {
        "toy"
    }

    fn args(&self, _spec: &LaunchSpec) -> Result<Vec<String>, AgentError> {
        Ok(Vec::new())
    }

    fn launch_env(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    fn session(
        &self,
        spec: &LaunchSpec,
        id: SessionId,
        host: HostId,
        pid: u32,
    ) -> Box<dyn deck_agent::ExecutorSession> {
        self.sessions.fetch_add(1, Ordering::SeqCst);
        let inner =
            deck_agent::Executor::session(&deck_agent::ClaudeCodeExecutor, spec, id, host, pid);
        Box::new(ToySession(inner))
    }
}

struct ToySession(Box<dyn deck_agent::ExecutorSession>);

impl deck_agent::ExecutorSession for ToySession {
    fn snapshot(&self) -> deck_api::AgentSession {
        self.0.snapshot()
    }
    fn exit_code(&self) -> Option<Option<i32>> {
        self.0.exit_code()
    }
    fn busy(&self) -> bool {
        self.0.busy()
    }
    fn set_closing(&mut self) {
        self.0.set_closing();
    }
    fn started(&mut self, now: Timestamp) -> deck_agent::SessionOutput {
        self.0.started(now)
    }
    fn send(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: deck_api::TurnId,
        now: Timestamp,
    ) -> Result<(bool, deck_agent::SessionOutput), AgentError> {
        self.0.send(text, images, turn, now)
    }
    fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        now: Timestamp,
    ) -> Result<deck_agent::SessionOutput, AgentError> {
        self.0.answer_permission(request_id, decision, now)
    }
    fn interrupt(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<deck_agent::SessionOutput, AgentError> {
        self.0.interrupt(request_id, now)
    }
    fn line(&mut self, line: &str, now: Timestamp) -> deck_agent::SessionOutput {
        let line = match line {
            "toy:running" => {
                json!({ "type": "system", "subtype": "session_state_changed", "state": "running" })
                    .to_string()
            }
            other => other.to_string(),
        };
        self.0.line(&line, now)
    }
    fn exit(&mut self, code: Option<i32>, now: Timestamp) -> deck_agent::SessionOutput {
        self.0.exit(code, now)
    }
}

#[derive(Clone)]
struct ToyLauncher(Launcher, Arc<Toy>);

impl CliLauncher for ToyLauncher {
    type Writer = Writer;
    type Reader = Reader;

    fn launch(&self, spec: &LaunchSpec) -> Result<CliChild<Writer, Reader>, AgentError> {
        self.0.launch(spec)
    }

    fn executor(&self) -> &dyn deck_agent::Executor {
        self.1.as_ref()
    }
}

#[test]
fn the_launchers_executor_reads_the_sessions_output() {
    let launcher = Launcher::default();
    let toy = Arc::new(Toy::default());
    let mut runtime = ClaudeRuntime::new(
        ToyLauncher(launcher.clone(), Arc::clone(&toy)),
        HostId("host".into()),
    )
    .with_close_grace(Duration::from_millis(100));
    // 起動の記録に残す名前は、起動役の実行役のもの（#225）。
    assert_eq!(runtime.executor_name(), "toy");
    let started = runtime.start(LaunchSpec::work("/work")).unwrap();
    assert_eq!(toy.sessions.load(Ordering::SeqCst), 1);
    // 実行役が読める形の行だけが、状態の変化になる。
    launcher.process(0).print("toy:running");
    events_until(&mut runtime, state_is(SessionState::Working));
    runtime.close(&started.id).unwrap();
    events_until(&mut runtime, state_is(SessionState::Done));
}
