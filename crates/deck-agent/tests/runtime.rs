//! [`ClaudeRuntime`] を、台本を後から足せる偽の子プロセスで動かす。本物の `claude` は呼ばない。

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ClaudeRuntime, CliChild, CliInput, CliLauncher, CliReader, CliWriter,
    Fence, FencedWhy, ImageInput, LaunchSpec, LimitSignal, PauseKind, PermissionDecision,
    PoolLimits, ProcessExit, ProcessPool, RateLimitKind, StartFrom,
};
use deck_api::{DeckEvent, HostId, MessageRole, SessionId, SessionRole, SessionState, Timestamp};
use serde_json::{Value, json};

/// 偽の子プロセスを外から操作する口。
#[derive(Clone)]
struct Process {
    spec: LaunchSpec,
    stdout: Arc<Mutex<Option<Sender<String>>>>,
    written: Arc<Mutex<Vec<Value>>>,
    /// 技能の一覧を聞いた行（`initialize`）。
    asked: Arc<Mutex<Vec<Value>>>,
    /// `initialize` の行を書けないことにする。
    ask_fails: bool,
    exit: Arc<Mutex<Option<ProcessExit>>>,
    killed: Arc<Mutex<bool>>,
    /// 開始が許可された（`release` が呼ばれた）。
    released: Arc<Mutex<bool>>,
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
    /// 子孫が残っていて、止めても停止を確認できない（直接の子は終わる）。
    stuck_descendants: Arc<std::sync::atomic::AtomicBool>,
    /// 子を起こす瞬間に呼ぶ（起こす前の登録の状態を見る・その間にフェンスを閉じる試験用）。
    during_launch: Option<Arc<dyn Fn() + Send + Sync>>,
    /// CLI の版を問い合わせる瞬間に呼ぶ。
    during_version: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 子を起こしたあとの失敗として返す（#773）。
    launch_error: Option<AgentError>,
    /// 開始の許可（`release`）の最中に呼ぶ（フェンスの更新が割り込む試験用）。
    during_release: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 開始の許可（SIGCONT）に失敗する。
    release_fails: bool,
    /// `initialize` の行を書けないことにする（#2431）。
    ask_fails: bool,
    /// 停止状態で起こせない起動先（別の端末など）として振る舞う。
    cannot_hold: bool,
}

struct Writer {
    process: Process,
    ignores_eof: bool,
    stuck_descendants: Arc<std::sync::atomic::AtomicBool>,
    during_release: Option<Arc<dyn Fn() + Send + Sync>>,
    release_fails: bool,
}

struct Reader(Receiver<String>);

/// 標準入力。閉じると、`ignores_eof` でなければ終わる。
struct Input {
    process: Process,
    ignores_eof: bool,
}

impl CliInput for Input {
    fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
        if let Some(exit) = *self.process.exit.lock().unwrap() {
            return Err(AgentError::Exited { code: exit.code });
        }
        let value: Value = serde_json::from_str(line).unwrap();
        // 起動のあとに聞く技能の一覧（#2431）は、発言や応答と分けて残す。
        if value["request"]["subtype"] == "initialize" {
            if self.process.ask_fails {
                return Err(AgentError::Io("書けない".into()));
            }
            self.process.asked.lock().unwrap().push(value);
            return Ok(());
        }
        self.process.written.lock().unwrap().push(value);
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if !self.ignores_eof {
            self.process.die(Some(0));
        }
    }
}

impl CliWriter for Writer {
    fn take_input(&mut self) -> Option<Box<dyn CliInput>> {
        Some(Box::new(Input {
            process: self.process.clone(),
            ignores_eof: self.ignores_eof,
        }))
    }

    fn release(&mut self) -> Result<(), AgentError> {
        if let Some(hook) = &self.during_release {
            hook();
        }
        if self.release_fails {
            return Err(AgentError::Io("止めた子を動かせない".into()));
        }
        *self.process.released.lock().unwrap() = true;
        Ok(())
    }

    fn kill(&mut self) -> Result<(), AgentError> {
        *self.process.killed.lock().unwrap() = true;
        self.process.die(None);
        Ok(())
    }

    fn descendants_gone(&mut self) -> bool {
        !self.stuck_descendants.load(Ordering::SeqCst)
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

    fn can_hold(&self, _spec: &LaunchSpec) -> bool {
        !self.cannot_hold
    }

    fn cli_version(&self, _spec: &LaunchSpec) -> Option<String> {
        if let Some(hook) = &self.during_version {
            hook();
        }
        None
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<CliChild<Writer, Reader>, AgentError> {
        if let Some(hook) = &self.during_launch {
            hook();
        }
        if let Some(error) = &self.launch_error {
            return Err(error.clone());
        }
        let (sender, receiver) = mpsc::channel();
        let process = Process {
            spec: spec.clone(),
            stdout: Arc::new(Mutex::new(Some(sender))),
            written: Arc::default(),
            asked: Arc::default(),
            ask_fails: self.ask_fails,
            exit: Arc::default(),
            killed: Arc::default(),
            released: Arc::default(),
        };
        self.processes.lock().unwrap().push(process.clone());
        Ok(CliChild {
            pid: 100,
            stdin: Writer {
                process,
                ignores_eof: self.ignores_eof,
                stuck_descendants: self.stuck_descendants.clone(),
                during_release: self.during_release.clone(),
                release_fails: self.release_fails,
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

/// 「今すぐ伝える」（#487）は、動いているターンへ中断と発言を続けて書く。割り込めない間は、中断を書かない。本番と
/// 同じくプールを通す。
#[test]
fn telling_now_writes_the_interrupt_then_the_message() {
    let launcher = Launcher::default();
    let mut runtime = ProcessPool::new(
        runtime(&launcher),
        PoolLimits::default(),
        HostId("host".into()),
    );
    let mut spec = LaunchSpec::work("/work");
    spec.prompt = Some("最初の発言".into());
    let id = runtime.start(spec).unwrap().id;
    let process = launcher.process(0);
    // CLI がまだ扱い始めていない。
    assert!(!runtime.can_send_now(&id));
    assert!(runtime.send_now(&id, "早すぎた", &[]).unwrap().queued);

    process.print(json!({ "type": "assistant", "message": { "content": [
        { "type": "tool_use", "id": "a", "name": "Bash", "input": {} }] } }));
    events_until(
        &mut runtime,
        |e| matches!(e, DeckEvent::MessageAppended(m) if m.role == MessageRole::Assistant),
    );
    assert!(runtime.can_send_now(&id));
    let sent = runtime.send_now(&id, "今すぐ", &[]).unwrap();
    assert!(!sent.queued);
    let lines = process.written.lock().unwrap().clone();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[2]["request"]["subtype"], "interrupt");
    assert_eq!(lines[3]["message"]["content"], "今すぐ");
    assert_eq!(lines[3]["uuid"], sent.turn_id.unwrap().0);
    assert!(!runtime.can_send_now(&id), "前の中断の結果を待つ");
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

/// 利用枠の知らせは、同じターンの終わりを取り出したときにはそろっていて、プロセスを終わらせても、取り出すまで残る。
#[test]
fn limits_are_kept_until_they_are_taken() {
    let launcher = Launcher::default();
    let mut pool = ProcessPool::new(
        runtime(&launcher),
        PoolLimits::default(),
        HostId("host".into()),
    );
    let mut spec = LaunchSpec::work("/work");
    spec.prompt = Some("お願い".into());
    let started = pool.start(spec).unwrap();
    let process = launcher.process(0);
    let failed = json!({ "type": "result", "subtype": "success", "is_error": true,
                         "result": "You've hit your weekly limit" });
    process.print(json!({ "type": "rate_limit_event",
                          "rate_limit_info": { "status": "rejected", "rateLimitType": "seven_day" } }));
    process.print(failed.clone());
    let finished = |e: &DeckEvent| matches!(e, DeckEvent::TurnFinished(_));
    events_until(&mut pool, finished);
    let limits = pool.drain_limits();
    assert_eq!(limits.len(), 2);
    assert!(limits.iter().all(|seen| seen.session == started.id
        && matches!(seen.signal, LimitSignal::Hit(limit) if limit.kind == RateLimitKind::Weekly)));
    assert!(pool.drain_limits().is_empty());

    pool.send(&started.id, "続けて").unwrap();
    process.print(failed);
    events_until(&mut pool, finished);
    pool.close(&started.id).unwrap();
    assert_eq!(pool.drain_limits().len(), 1);
}

/// 知らせは、会話をまたいでも届いた順に渡す（枠切れのあとに、それより前の「通った」で記録を消さないため）。
#[test]
fn limits_from_several_sessions_keep_their_order() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let mut started = Vec::new();
    for _ in 0..8 {
        let mut spec = LaunchSpec::work("/work");
        spec.prompt = Some("お願い".into());
        started.push(runtime.start(spec).unwrap().id);
    }
    // 1つずつ、読まれた（ターンが終わった）のを待ってから次を出す。知らせは最後にまとめて取り出す。
    for index in 0..started.len() {
        launcher.process(index).print(
            json!({ "type": "result", "is_error": true, "result": "You've hit your limit" }),
        );
        events_until(&mut runtime, |e| matches!(e, DeckEvent::TurnFinished(_)));
    }
    let order: Vec<_> = runtime
        .drain_limits()
        .into_iter()
        .map(|seen| seen.session)
        .collect();
    assert_eq!(order, started);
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

/// 子孫の停止を確認できない間は、終了の出来事を出さず、実行枠も空けない。確認できたら解放できる。
#[test]
fn unconfirmed_descendants_keep_the_session_and_the_execution_slot_until_confirmed() {
    use std::sync::atomic::Ordering::SeqCst;
    let launcher = Launcher::default();
    launcher.stuck_descendants.store(true, SeqCst);
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let toy = Toy {
        descendants: true,
        ..Default::default()
    };
    let runtime = ClaudeRuntime::new(
        ToyLauncher(launcher.clone(), Arc::new(toy)),
        HostId("host".into()),
    )
    .with_close_grace(Duration::from_millis(100));
    let limits = PoolLimits {
        max_live_processes: Some(1),
        idle_stop_secs: Some(10),
    };
    let mut pool = ProcessPool::new(runtime, limits, HostId("host".into())).with_clock({
        let clock = Arc::clone(&clock);
        move || Timestamp::from_unix_secs(clock.load(SeqCst)).unwrap()
    });
    let first = pool.start(chat("a")).unwrap();
    finish_turn(&mut pool, &first.id, &launcher.process(0));
    assert!(matches!(
        pool.close(&first.id),
        Err(AgentError::DescendantsRunning)
    ));
    // 終わりの出来事も、確認できるまで出ない。
    let ended = |events: &[DeckEvent]| {
        events.iter().any(|event| {
            state_of(&first.id, SessionState::Done)(event)
                || state_of(&first.id, SessionState::Failed)(event)
        })
    };
    assert!(!ended(&pool.drain_events()));
    // 実行枠（上限1）は空かない：次の起動は走らず待ちになる。
    clock.fetch_add(100, SeqCst);
    let second = pool.start(chat("b")).unwrap();
    assert_eq!(
        launcher.processes.lock().unwrap().len(),
        1,
        "2本目は起動しない"
    );
    let _ = second;
    // 確認できたら、同じ close で手放せる。
    launcher.stuck_descendants.store(false, SeqCst);
    pool.close(&first.id).unwrap();
    assert!(ended(&pool.drain_events()));
}

/// C4：子孫を監督しない実行役（Claude）では、子孫が残っていても `close` は成功し、枠が空く。
#[test]
fn unsupervised_descendants_never_hold_the_execution_slot() {
    let launcher = Launcher::default();
    launcher.stuck_descendants.store(true, Ordering::SeqCst);
    let (mut pool, _clock) = pool(&launcher, Some(1), Some(10));
    let first = pool.start(chat("a")).unwrap();
    finish_turn(&mut pool, &first.id, &launcher.process(0));
    pool.close(&first.id).unwrap();
    pool.start(chat("b")).unwrap();
    assert_eq!(launcher.processes.lock().unwrap().len(), 2);
}

/// C5：Claude は、最初の発言まで stdin に発言を書かない（技能の一覧を聞く行だけを書く）。
#[test]
fn claude_writes_nothing_before_the_first_message() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let started = runtime.start(LaunchSpec::work("/work")).unwrap();
    let process = launcher.process(0);
    assert!(process.written.lock().unwrap().is_empty());
    assert_eq!(process.asked.lock().unwrap().len(), 1);
    runtime.send(&started.id, "x").unwrap();
    assert_eq!(process.written.lock().unwrap()[0]["type"], "user");
}

/// `initialize` への答えの行。
fn asked_answer(process: &Process, subtype: &str) -> Value {
    let id = process.asked.lock().unwrap()[0]["request_id"].clone();
    json!({ "type": "control_response", "response": {
        "subtype": subtype, "request_id": id,
        "response": { "commands": [
            { "name": "compact", "description": "まとめる", "builtin": true },
            { "name": "check", "description": "確かめる" },
        ] },
    } })
}

/// 技能の一覧（#2431）は、作業の会話の CLI にだけ聞き、答えが来てから組み込みを除いて出す。終わったら出さない。
#[test]
fn work_sessions_list_the_skills_the_cli_answers() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let started = runtime.start(LaunchSpec::work("/work")).unwrap();
    let process = launcher.process(0);
    assert_eq!(runtime.skills(&started.id), None);
    process.print(asked_answer(&process, "success"));
    wait_until("答えが読まれない", || {
        runtime.skills(&started.id).is_some()
    });
    let names: Vec<String> = runtime
        .skills(&started.id)
        .unwrap()
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    assert_eq!(names, ["check"]);
    runtime.close(&started.id).unwrap();
    assert_eq!(runtime.skills(&started.id), None);
}

#[test]
fn chat_sessions_are_not_asked_for_skills() {
    let launcher = Launcher::default();
    let mut runtime = runtime(&launcher);
    let mut spec = LaunchSpec::work("/work");
    spec.role = SessionRole::Chat;
    runtime.start(spec).unwrap();
    assert!(launcher.process(0).asked.lock().unwrap().is_empty());
}

/// 一覧を聞けなくても、断られても、会話は始まって発言も渡る。
#[test]
fn a_failed_skill_request_does_not_stop_the_session() {
    for ask_fails in [true, false] {
        let launcher = Launcher {
            ask_fails,
            ..Launcher::default()
        };
        let mut runtime = runtime(&launcher);
        let mut spec = LaunchSpec::work("/work");
        spec.prompt = Some("始め".into());
        let started = runtime.start(spec).unwrap();
        let process = launcher.process(0);
        if !ask_fails {
            process.print(asked_answer(&process, "error"));
        }
        assert!(runtime.send(&started.id, "続き").unwrap().queued);
        // 答えの行のあとの行まで読ませてから、一覧がないことを見る。
        process.print(
            json!({ "type": "control_request", "request_id": "after", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" } } }),
        );
        events_until(&mut runtime, |e| matches!(e, DeckEvent::AttentionOpened(_)));
        assert_eq!(runtime.skills(&started.id), None);
        assert_eq!(written(&process), ["始め", "続き"]);
    }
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
fn finish_turn(pool: &mut impl AgentRuntime, id: &SessionId, process: &Process) {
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

/// 停止中に当てる「待機なら終える」：ターン中と、待機が短いものは終えない。終えたあとは、次の発言で続きから起きる。
#[test]
fn stop_if_idle_ends_only_a_process_that_has_been_idle_long_enough() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, None, None);
    let id = pool.start(chat("一つ目")).unwrap().id;
    clock.fetch_add(600, Ordering::SeqCst);
    assert_eq!(pool.stop_if_idle(&id, 60), Ok(false), "ターン中");
    finish_turn(&mut pool, &id, &launcher.process(0));
    clock.fetch_add(59, Ordering::SeqCst);
    assert_eq!(pool.stop_if_idle(&id, 60), Ok(false), "60秒未満");
    assert_eq!(pool.live_sessions(), std::slice::from_ref(&id));
    clock.fetch_add(1, Ordering::SeqCst);
    assert_eq!(pool.stop_if_idle(&id, 60), Ok(true));
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
    // もう止まっている・知らないセッションには何もしない。
    assert_eq!(pool.stop_if_idle(&id, 0), Ok(false));
    assert_eq!(pool.stop_if_idle(&SessionId("other".into()), 0), Ok(false));
    pool.send(&id, "二つ目").unwrap();
    assert_eq!(
        launcher.process(1).spec.start,
        StartFrom::Resume(id.clone())
    );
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
    clock.fetch_add(5, Ordering::SeqCst);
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
    assert_eq!(pool.stop_if_idle(&first, 0), Ok(false), "権限の確認待ち");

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
    let process = launcher.process(0);
    process.print(json!({ "type": "result", "subtype": "success", "is_error": false }));
    process.print(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));
    events_until(&mut pool, state_of(&first, SessionState::Idle));
    clock.fetch_add(5, Ordering::SeqCst);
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
        std::thread::sleep(Duration::from_millis(10));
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
    clock.fetch_add(5, Ordering::SeqCst);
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

/// 裏の作業を残したまま、最初のターンを終えた会話。
fn leftover(pool: &mut Pool, launcher: &Launcher, index: usize) -> SessionId {
    let id = pool.start(chat("開発サーバー")).unwrap().id;
    let process = launcher.process(index);
    background(
        &process,
        json!([{ "task_id": "b1", "task_type": "local_bash", "description": "dev server" }]),
    );
    finish_turn(pool, &id, &process);
    wait_background(pool, &id, true);
    id
}

/// 手が空いて5秒たたない会話は、枠を空けるためには止めない。待つ発言は、5秒たった回で届く（#877）。
#[test]
fn a_chat_that_just_went_idle_is_not_stopped_for_room() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), None);
    let parked = pool.start(chat("a")).unwrap().id;
    finish_turn(&mut pool, &parked, &launcher.process(0));
    clock.fetch_add(60, Ordering::SeqCst);
    assert!(pool.park(&parked));
    let idle = pool.start(chat("b")).unwrap().id;
    finish_turn(&mut pool, &idle, &launcher.process(1));

    clock.fetch_add(1, Ordering::SeqCst);
    assert!(!pool.can_run_now(&parked), "少し待てば空く");
    assert!(pool.send(&parked, "続き").unwrap().queued);
    clock.fetch_add(3, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(launcher.processes.lock().unwrap().len(), 2);
    assert!(pool.parked_sessions().is_empty());

    clock.fetch_add(1, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), [idle]);
    assert_eq!(written(&launcher.process(2)), ["続き"]);
    clock.fetch_add(5, Ordering::SeqCst);
    assert!(
        !pool.can_run_now(&SessionId("other".into())),
        "ターンの途中"
    );
    finish_turn(&mut pool, &parked, &launcher.process(2));
    clock.fetch_add(5, Ordering::SeqCst);
    assert!(pool.can_run_now(&SessionId("other".into())));
}

/// 少し待てば枠が空くなら、順番待ちが5分を超えていても、別の会話に残った裏の作業は止めない（#877）。
#[test]
fn leftover_work_is_not_lost_when_a_slot_opens_in_seconds() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(2), None);
    let server = leftover(&mut pool, &launcher, 0);
    clock.fetch_add(3600, Ordering::SeqCst);
    let busy = pool.start(chat("b")).unwrap().id;
    pool.start(chat("待つ")).unwrap();
    clock.fetch_add(299, Ordering::SeqCst);
    finish_turn(&mut pool, &busy, &launcher.process(1));
    clock.fetch_add(1, Ordering::SeqCst);
    pool.drain_events();
    assert!(pool.parked_sessions().is_empty());
    clock.fetch_add(4, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), [busy]);
    assert!(pool.live_sessions().contains(&server));
    assert_eq!(written(&launcher.process(2)), ["待つ"]);
}

/// 送るもののない順番待ちは、別の会話の裏の作業を止めない。後ろで待つ発言は妨げない（#877）。
#[test]
fn a_silent_wait_neither_stops_leftover_work_nor_blocks_the_next() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(2), None);
    let older = leftover(&mut pool, &launcher, 0);
    clock.fetch_add(10, Ordering::SeqCst);
    let newer = leftover(&mut pool, &launcher, 1);
    clock.fetch_add(3600, Ordering::SeqCst);
    // 待っていた発言を取り消した会話。
    let silent = pool.start(chat("取り消す")).unwrap().id;
    pool.interrupt(&silent).unwrap();
    let next = pool.start(chat("待つ")).unwrap().id;
    clock.fetch_add(300, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&older));
    let process = launcher.process(2);
    assert_eq!(process.spec.session_id, Some(next.clone()));
    assert_eq!(written(&process), ["待つ"]);
    let mut live = pool.live_sessions();
    let mut expected = vec![newer, silent, next];
    live.sort_by(|a, b| a.0.cmp(&b.0));
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(live, expected);
}

/// 送るもののない順番待ちだけなら、いつまで待っても何も止めない。続きの頼みが枠を空けるのは妨げない（#877）。
#[test]
fn only_silent_waits_stop_nothing_and_do_not_hold_back_a_continuation() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), None);
    let server = leftover(&mut pool, &launcher, 0);
    clock.fetch_add(3600, Ordering::SeqCst);
    let mut empty = chat("");
    empty.prompt = None;
    let silent = pool.start(empty).unwrap().id;
    clock.fetch_add(3600, Ordering::SeqCst);
    pool.drain_events();
    pool.drain_events();
    assert!(pool.parked_sessions().is_empty());
    assert_eq!(launcher.processes.lock().unwrap().len(), 1);

    let waiting = pool.start(chat("待つ")).unwrap().id;
    assert!(!pool.stop_leftover(), "空いた枠は、待っている発言が取る");
    pool.close(&waiting).unwrap();
    assert!(pool.stop_leftover());
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), [server]);
    // 先に並んだ会話が起きるが、送るものがないので、すぐに枠を譲れる。
    assert_eq!(launcher.process(1).spec.session_id, Some(silent));
    clock.fetch_add(5, Ordering::SeqCst);
    assert!(pool.can_run_now(&SessionId("other".into())));
}

/// 先に並んだ会話があれば、手が空いた会話へ次を渡さずに枠を譲る。渡し続けると、譲る時が来ない（#877）。
#[test]
fn an_idle_chat_gives_way_to_the_one_already_waiting() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), None);
    let first = pool.start(chat("a")).unwrap().id;
    finish_turn(&mut pool, &first, &launcher.process(0));
    assert!(pool.can_run_now(&first), "待つものがなければ、続けて渡す");
    let second = pool.start(chat("b")).unwrap().id;
    assert!(!pool.can_run_now(&first));
    clock.fetch_add(5, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.parked_sessions(), [first]);
    assert!(pool.can_run_now(&second));
}

/// bot の停止は、ターンが終わって1分たてば、裏の作業が残っていても終える。待つと停止済みに進めないため（#773）。
#[test]
fn stop_if_idle_does_not_wait_for_background_work() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, None, Some(900));
    let id = pool.start(chat("a")).unwrap().id;
    background(
        &launcher.process(0),
        json!([{ "task_id": "b1", "task_type": "local_bash", "description": "dev server" }]),
    );
    finish_turn(&mut pool, &id, &launcher.process(0));
    wait_background(&pool, &id, true);
    clock.fetch_add(60, Ordering::SeqCst);
    pool.drain_events();
    assert_eq!(pool.stop_if_idle(&id, 60), Ok(true));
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
    std::thread::sleep(Duration::from_millis(200));
    pool.send(&id, "続き").unwrap();
    p.print(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));
    std::thread::sleep(Duration::from_millis(200));
    pool.drain_events();
    assert!(!pool.park(&id), "送ったばかりの発言があるのに止めた");
}

#[test]
fn pool_closes_queued_and_parked_sessions_without_launching() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), None);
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

    clock.fetch_add(5, Ordering::SeqCst);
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
    let (mut pool, clock) = pool(&launcher, Some(1), None);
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
    events_until(&mut pool, state_of(&first, SessionState::Idle));
    clock.fetch_add(5, Ordering::SeqCst);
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
    /// 子孫が消えるまで、終わりと枠の解放を待つ実行役として振る舞う。
    descendants: bool,
    /// 起動の前の検査で断る。
    refuses: bool,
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

    fn supervise_descendants(&self) -> bool {
        self.descendants
    }

    fn prepare_launch(
        &self,
        request: &deck_agent::LaunchPreparationRequest<'_>,
    ) -> Result<deck_agent::PreparedLaunch, deck_agent::LaunchPreparationError> {
        if self.refuses {
            return Err(deck_agent::LaunchPreparationError::BinaryUnverified);
        }
        deck_agent::Executor::prepare_launch(&deck_agent::ClaudeCodeExecutor, request)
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

// ---- #773：停止ポートへの登録は、子を起こす前に席を取り、開始の出来事より前に済む ----

mod stop_registration_first {
    use super::*;
    use deck_agent::{StartedBy, StopPort};

    fn spec() -> LaunchSpec {
        let mut spec = LaunchSpec::work(std::env::temp_dir());
        spec.session_id = Some(SessionId("exec-reg".into()));
        spec
    }

    /// X6：起動の前の検査で断ったら、子も、停止ポートの席も登録も残らない。
    #[test]
    fn a_refused_preparation_leaves_no_child_and_no_registration() {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let toy = Toy {
            refuses: true,
            ..Default::default()
        };
        let mut runtime = ClaudeRuntime::new(
            ToyLauncher(launcher.clone(), Arc::new(toy)),
            HostId("host".into()),
        )
        .with_stop_port(port.clone());
        assert!(runtime.start(spec()).is_err());
        assert!(launcher.processes.lock().unwrap().is_empty());
        assert!(port.pending().is_empty());
        assert!(port.registered().is_empty());
    }

    #[test]
    fn a_closed_fence_or_port_starts_no_child_at_all() {
        // 再開すればやり直せる「停止中」だけを、ほかの失敗と分けて返す。
        for (close, fenced) in [
            (
                (|port: &StopPort| port.set_fence(Fence::Paused)) as fn(&StopPort),
                true,
            ),
            (|port: &StopPort| port.close(), false),
        ] {
            let launcher = Launcher::default();
            let port = StopPort::new(1);
            close(&port);
            let mut runtime = runtime(&launcher).with_stop_port(port.clone());
            let error = runtime.start(spec()).unwrap_err();
            assert_eq!(
                error == AgentError::Fenced(FencedWhy::Paused),
                fenced,
                "{error:?}"
            );
            assert_eq!(
                format!("{error:?}").contains("bot_pause_stop_registration_failed"),
                !fenced,
                "{error:?}"
            );
            // 実行ゼロ：子を起こしていない。席も残っていない。
            assert!(launcher.processes.lock().unwrap().is_empty());
            assert!(port.pending().is_empty());
            assert!(port.registered().is_empty());
        }
    }

    #[test]
    fn the_supervisor_is_registered_before_the_child_runs_and_no_version_probe_runs() {
        let port = StopPort::new(1);
        type Seen = Arc<Mutex<Vec<(&'static str, usize, usize)>>>;
        let seen: Seen = Arc::default();
        let note = |what: &'static str| {
            let port = port.clone();
            let seen = Arc::clone(&seen);
            Some(Arc::new(move || {
                seen.lock()
                    .unwrap()
                    .push((what, port.pending().len(), port.registered().len()));
            }) as Arc<dyn Fn() + Send + Sync>)
        };
        let launcher = Launcher {
            during_launch: note("launch"),
            during_version: note("version"),
            ..Default::default()
        };
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        runtime.start(spec()).unwrap();
        // 子の起動は登録（席は解決済み、監督者は1件）のあとに走る。別プロセスで版を問い合わせる処理は、
        // 停止の監督下では動かさない（版は CLI の init が知らせる）。
        assert_eq!(*seen.lock().unwrap(), vec![("launch", 0, 1)]);
        // 子は、フェンスの再確認のあとに開始を許可された。
        assert!(*launcher.process(0).released.lock().unwrap());
        assert!(port.pending().is_empty());
        assert_eq!(port.registered().len(), 1);
    }

    #[test]
    fn the_fence_cannot_change_between_the_final_check_and_the_release() {
        let port = StopPort::new(1);
        type Update = Option<(std::thread::JoinHandle<()>, Arc<Mutex<bool>>)>;
        let update: Arc<Mutex<Update>> = Arc::default();
        let launcher = Launcher {
            during_release: Some({
                let port = port.clone();
                let update = Arc::clone(&update);
                Arc::new(move || {
                    // 開始の許可の最中に、フェンスを閉じる更新（停止）を割り込ませる。
                    let done = Arc::new(Mutex::new(false));
                    let handle = std::thread::spawn({
                        let port = port.clone();
                        let done = Arc::clone(&done);
                        move || {
                            port.set_fence(Fence::Paused);
                            *done.lock().unwrap() = true;
                        }
                    });
                    std::thread::sleep(Duration::from_millis(150));
                    // 確認と解放が排他区間にあるので、解放が終わるまで更新は進めない。
                    assert!(!*done.lock().unwrap(), "解放の最中にフェンスが更新された");
                    *update.lock().unwrap() = Some((handle, done));
                })
            }),
            ..Default::default()
        };
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        runtime.start(spec()).unwrap();
        let (handle, done) = update.lock().unwrap().take().unwrap();
        handle.join().unwrap();
        // 解放は閉じる更新より前に完了し、更新はそのあとに反映される。
        assert!(*launcher.process(0).released.lock().unwrap());
        assert!(*done.lock().unwrap());
        assert_eq!(port.fence(), Fence::Paused);
        // 解放後に閉じたので、実行は登録に残り、停止が止めて回収する。
        assert_eq!(port.registered().len(), 1);
    }

    /// 止めておけない起動先は、フェンスが開いていると確かめる区間の中で起こす。起こしている間に届いたフェンスの更新は
    /// 起こし終えるまで待つので、起こしたものは必ず登録に残り、停止の証拠は出せない。
    #[test]
    fn a_launcher_that_cannot_hold_the_child_starts_it_inside_the_open_fence() {
        let port = StopPort::new(1);
        let update: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
        let early: Arc<Mutex<bool>> = Arc::default();
        let launcher = Launcher {
            cannot_hold: true,
            during_launch: Some({
                let (port, update, early) = (port.clone(), update.clone(), early.clone());
                Arc::new(move || {
                    let (port, closed) = (port.clone(), Arc::new(Mutex::new(false)));
                    let done = Arc::clone(&closed);
                    *update.lock().unwrap() = Some(std::thread::spawn(move || {
                        port.set_fence(Fence::Paused);
                        *done.lock().unwrap() = true;
                    }));
                    std::thread::sleep(Duration::from_millis(100));
                    *early.lock().unwrap() = *closed.lock().unwrap();
                })
            }),
            ..Default::default()
        };
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        runtime.start(spec()).unwrap();
        update.lock().unwrap().take().unwrap().join().unwrap();
        assert!(!*early.lock().unwrap(), "起こしている間にフェンスが閉じた");
        assert_eq!(port.fence(), Fence::Paused);
        assert_eq!(port.unproven().len(), 1);
        // 閉じたあとは、何も起こさずに断る。
        let mut next = spec();
        next.session_id = Some(SessionId("next".into()));
        assert_eq!(
            runtime.start(next),
            Err(AgentError::Fenced(FencedWhy::Paused))
        );
        assert_eq!(launcher.processes.lock().unwrap().len(), 1);
        assert!(port.pending().is_empty());
        // 停止ポートのない利用も、これまでどおり起動できる。
        let plain = Launcher {
            cannot_hold: true,
            ..Default::default()
        };
        assert!(super::runtime(&plain).start(spec()).is_ok());
    }

    #[test]
    fn a_stop_arriving_while_the_child_is_being_launched_waits_and_then_reaps_it() {
        use deck_agent::{BotStopRequest, StopOp};
        let port = StopPort::new(1);
        let outcome: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
        let launcher = Launcher {
            during_launch: Some({
                let port = port.clone();
                let outcome = Arc::clone(&outcome);
                Arc::new(move || {
                    let port = port.clone();
                    let registered = port.registered();
                    let (reg, _, digest) = registered[0].clone();
                    // 起動の最中に停止の要求を出す。ゲートのロックは起動が持っているので、起動が済むまで待つ。
                    let handle = std::thread::spawn(move || {
                        let _ = port.request(
                            BotStopRequest {
                                request_id: "r1".into(),
                                stop_generation: 1,
                                execution_id: reg.execution_id,
                                execution_generation: reg.execution_generation,
                                service_boot: reg.service_boot,
                                scope_digest: digest,
                                op: StopOp::Terminate,
                            },
                            Instant::now() + Duration::from_secs(10),
                        );
                    });
                    *outcome.lock().unwrap() = Some(handle);
                })
            }),
            ..Default::default()
        };
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        runtime.start(spec()).unwrap();
        outcome.lock().unwrap().take().unwrap().join().unwrap();
        // 起動が済んでから停止が届き、子は回収された（起動しなかったことにはならない）。
        assert!(*launcher.process(0).killed.lock().unwrap());
    }

    /// 止めた子を動かすのに失敗し、同時に停止の要求が来ても、止まらずに終わる。子は実行役を動かさないまま止められ、
    /// 子孫の消滅まで確かめられない配備では、終わったとは答えずに未確認として残る。
    #[test]
    fn a_failed_release_racing_with_a_stop_ends_and_stays_unproven() {
        use deck_agent::{BotStopRequest, StopOp};
        let port = StopPort::new(1);
        let stop: Arc<Mutex<Option<std::thread::JoinHandle<_>>>> = Arc::default();
        let launcher = Launcher {
            release_fails: true,
            during_release: Some({
                let port = port.clone();
                let stop = Arc::clone(&stop);
                Arc::new(move || {
                    let port = port.clone();
                    // 開始の許可はフェンスと同じ排他の中なので、登録の照会も停止の要求も、許可の失敗の直後に進む。
                    *stop.lock().unwrap() = Some(std::thread::spawn(move || {
                        let (reg, _, scope_digest) = port.known()[0].clone();
                        port.request(
                            BotStopRequest {
                                request_id: "r1".into(),
                                stop_generation: 1,
                                execution_id: reg.execution_id,
                                execution_generation: reg.execution_generation,
                                service_boot: reg.service_boot,
                                scope_digest,
                                op: StopOp::Terminate,
                            },
                            Instant::now() + Duration::from_secs(5),
                        )
                    }));
                })
            }),
            ..Default::default()
        };
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        let started = Instant::now();
        assert!(runtime.start(spec()).is_err());
        let answer = stop.lock().unwrap().take().unwrap().join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(8));
        assert!(
            answer
                .as_ref()
                .map_or(true, |evidence| !evidence.proves_no_write()),
            "{answer:?}"
        );
        assert_eq!(port.unproven().len(), 1);
        let process = launcher.process(0);
        assert!(*process.killed.lock().unwrap());
        assert!(!*process.released.lock().unwrap());
    }

    #[test]
    fn a_fence_closed_after_registration_starts_no_child() {
        let port = StopPort::new(1);
        // 登録の直後にフェンスを閉じる：版の問い合わせより前＝起動の前に確かめて断る。
        // （起動の前にはフックがないので、起動の前のフェンスは set_fence を先に呼んだ場合と同じ道を通る。）
        port.set_fence(Fence::Paused);
        let launcher = Launcher::default();
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        assert!(runtime.start(spec()).is_err());
        assert!(launcher.processes.lock().unwrap().is_empty());
        assert!(port.pending().is_empty());
        assert!(port.registered().is_empty());
    }

    #[test]
    fn a_fence_closed_after_the_child_is_held_never_releases_it() {
        let port = StopPort::new(1);
        let launcher = Launcher {
            // 停止状態で起こした直後（ハンドルを持ったあと）にフェンスが閉じる。
            during_launch: Some({
                let port = port.clone();
                Arc::new(move || port.set_fence(Fence::Paused))
            }),
            ..Default::default()
        };
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        let error = runtime.start(spec()).unwrap_err();
        assert!(
            format!("{error:?}").contains("bot_pause_stop_registration_failed"),
            "{error:?}"
        );
        let process = launcher.process(0);
        // 実行役のプログラムは一度も動かされず、止めて回収したうえで登録を外した。
        assert!(!*process.released.lock().unwrap());
        assert!(*process.killed.lock().unwrap());
        // 偽の子はプロセスグループを持たず、子孫の消滅を確かめられない。確かめられないので登録は残す
        // （実プロセスで確かめられる場合に外れることは stop_real_process の試験にある）。
        assert_eq!(port.registered().len(), 1);
        assert!(port.pending().is_empty());
    }

    fn launched_then_failed(reaped: bool) -> AgentError {
        AgentError::LaunchedThenFailed {
            reason: "stdin と stdout を開けない".into(),
            group: Some(4242),
            reaped,
        }
    }

    #[test]
    fn a_failure_after_the_child_exists_is_removed_only_once_the_reap_is_confirmed() {
        // 回収まで確かめられた：登録を外す。
        let port = StopPort::new(1);
        let launcher = Launcher {
            launch_error: Some(launched_then_failed(true)),
            ..Default::default()
        };
        let mut rt = runtime(&launcher).with_stop_port(port.clone());
        assert!(rt.start(spec()).is_err());
        assert!(port.registered().is_empty());

        // 確かめられない：登録を残す（「起動しなかった」にはしない）。
        let port = StopPort::new(1);
        let launcher = Launcher {
            launch_error: Some(launched_then_failed(false)),
            ..Default::default()
        };
        let mut rt = runtime(&launcher).with_stop_port(port.clone());
        assert!(rt.start(spec()).is_err());
        assert_eq!(port.registered().len(), 1, "回収の確認まで残す");
        assert!(port.pending().is_empty());
    }

    #[test]
    fn only_a_launch_that_never_made_a_child_counts_as_never_launched() {
        let port = StopPort::new(1);
        let launcher = Launcher {
            launch_error: Some(AgentError::Spawn("見つからない".into())),
            ..Default::default()
        };
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        assert!(runtime.start(spec()).is_err());
        assert!(port.registered().is_empty());
    }

    fn resume_spec() -> LaunchSpec {
        let mut spec = spec();
        spec.start = StartFrom::Resume(SessionId("exec-reg".into()));
        spec
    }

    fn generations(port: &StopPort) -> Vec<u64> {
        port.known()
            .iter()
            .map(|(r, _, _)| r.execution_generation)
            .collect()
    }

    /// 自然に終わったセッション（retire されない）を同じIDで再開する普通の流れは、今までどおり成功する。
    /// 旧世代の登録は消さず、置き場に残る。
    #[test]
    fn an_ordinary_resume_after_a_natural_exit_succeeds_and_keeps_the_prior_generation() {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        runtime.start(spec()).unwrap();
        launcher.process(0).die(Some(0));
        events_until(&mut runtime, state_is(SessionState::Done));
        // 直接の子は回収済みだが、停止ポートの登録は外れていない。
        assert_eq!(port.registered().len(), 1);
        runtime.start(resume_spec()).unwrap();
        assert_eq!(launcher.processes.lock().unwrap().len(), 2);
        assert_eq!(port.registered().len(), 1);
        assert_eq!(generations(&port), vec![1, 2]);
        assert!(port.live_generation("exec-reg", 1).is_some());
    }

    /// 自然終了のあとの再開で、新世代が起動前に失敗（NeverStarted で登録解除）しても、旧世代が照会対象に残る。
    #[test]
    fn a_resume_that_fails_before_launch_keeps_the_naturally_ended_generation() {
        use deck_agent::{BotStopRequest, StopOp};
        let port = StopPort::new(1);
        let first = Launcher::default();
        let mut one = runtime(&first).with_stop_port(port.clone());
        one.start(spec()).unwrap();
        first.process(0).die(Some(0));
        events_until(&mut one, state_is(SessionState::Done));
        // 同じ停止ポートで、子を一度も起こせない起動先から再開する。
        let second = Launcher {
            launch_error: Some(AgentError::Spawn("見つからない".into())),
            ..Default::default()
        };
        let mut two = runtime(&second).with_stop_port(port.clone());
        assert!(two.start(resume_spec()).is_err());
        assert!(port.registered().is_empty());
        assert_eq!(generations(&port), vec![1, 2]);
        assert_eq!(port.unverified_executions(), vec!["exec-reg".to_string()]);
        let (old, role, digest) = port.live_generation("exec-reg", 1).unwrap();
        assert_eq!(role, "work");
        let evidence = port
            .request(
                BotStopRequest {
                    request_id: "r1".into(),
                    stop_generation: 1,
                    execution_id: old.execution_id,
                    execution_generation: old.execution_generation,
                    service_boot: old.service_boot,
                    scope_digest: digest,
                    op: StopOp::CapabilityCheck,
                },
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap();
        assert!(!evidence.proves_no_write(), "{evidence:?}");
    }

    /// 子を起こしたあとの失敗で回収を確かめられなかった登録は、同じIDの再試行でも旧世代として残る。
    #[test]
    fn a_retry_after_an_unreaped_launch_failure_keeps_the_earlier_generation() {
        let port = StopPort::new(1);
        let launcher = Launcher {
            launch_error: Some(launched_then_failed(false)),
            ..Default::default()
        };
        let mut rt = runtime(&launcher).with_stop_port(port.clone());
        assert!(rt.start(spec()).is_err());
        assert!(rt.start(spec()).is_err());
        // 世代1は旧世代の置き場、世代2は現行の登録。どちらも未確認のまま残る。
        assert_eq!(generations(&port), vec![1, 2]);
        assert_eq!(port.registered().len(), 1);
        assert!(port.live_generation("exec-reg", 1).is_some());
        assert!(port.live_generation("exec-reg", 2).is_some());
    }

    /// close で回収の証明が取れなかった（登録が残った）あとの再開でも、旧世代が残る。
    #[test]
    fn a_resume_after_a_close_without_reap_proof_keeps_the_prior_generation() {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let mut runtime = runtime(&launcher).with_stop_port(port.clone());
        let started = runtime.start(spec()).unwrap();
        runtime.close(&started.id).unwrap();
        // 偽の子はプロセスグループを持たず、子孫の消滅を確かめられない。登録は残る。
        assert_eq!(port.registered().len(), 1);
        runtime.start(resume_spec()).unwrap();
        assert_eq!(generations(&port), vec![1, 2]);
        assert!(port.live_generation("exec-reg", 1).is_some());
    }

    fn fenced_pool(
        launcher: &Launcher,
        port: &StopPort,
        max_live_processes: Option<u32>,
        idle_stop_secs: Option<u32>,
    ) -> (Pool, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let time = Arc::clone(&clock);
        let limits = PoolLimits {
            max_live_processes,
            idle_stop_secs,
        };
        let runtime = runtime(launcher).with_stop_port(port.clone());
        let pool = ProcessPool::new(runtime, limits, HostId("host".into()))
            .with_clock(move || Timestamp::from_unix_secs(time.load(Ordering::SeqCst)).unwrap());
        (pool, clock)
    }

    /// 停止中は、待機中のプロセスで枠が埋まっていて待ちが複数あっても、1つも止めず、1つも起こさない。新しい
    /// 起動も断る。再開したあとに、待っていた順に起きる。
    #[test]
    fn a_closed_fence_neither_makes_room_nor_runs_the_queue() {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let (mut pool, clock) = fenced_pool(&launcher, &port, Some(1), None);
        let idle = pool.start(chat("手動")).unwrap().id;
        let second = pool.start(chat("二つ目")).unwrap().id;
        let third = pool.start(chat("三つ目")).unwrap().id;
        port.set_fence(Fence::Paused);
        finish_turn(&mut pool, &idle, &launcher.process(0));
        clock.fetch_add(5, Ordering::SeqCst);
        let events = pool.drain_events();
        assert!(
            !events.iter().any(state_is(SessionState::Failed)),
            "{events:?}"
        );
        assert_eq!(
            pool.start(chat("四つ目")),
            Err(AgentError::Fenced(FencedWhy::Paused))
        );
        assert_eq!(launcher.processes.lock().unwrap().len(), 1);
        assert!(!*launcher.process(0).killed.lock().unwrap());
        assert!(launcher.process(0).exit.lock().unwrap().is_none());
        assert!(pool.parked_sessions().is_empty());
        let mut live = pool.live_sessions();
        live.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected = vec![idle.clone(), second.clone(), third];
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(live, expected);

        // 再開したあとの回で、先に待っていたものから起きる。
        port.set_fence(Fence::Open);
        pool.drain_events();
        assert_eq!(pool.parked_sessions(), [idle]);
        assert_eq!(launcher.processes.lock().unwrap().len(), 2);
        assert_eq!(written(&launcher.process(1)), ["二つ目"]);
    }

    /// 停止中は枠を譲る時が来ないので、並んでいる会話があっても、動いている会話へは渡せる。
    #[test]
    fn an_idle_chat_does_not_wait_to_give_way_while_fenced() {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let (mut pool, _clock) = fenced_pool(&launcher, &port, Some(1), None);
        let first = pool.start(chat("一つ目")).unwrap().id;
        pool.start(chat("二つ目")).unwrap();
        finish_turn(&mut pool, &first, &launcher.process(0));
        assert!(!pool.can_run_now(&first));
        port.set_fence(Fence::Paused);
        assert!(pool.can_run_now(&first));
    }

    /// 止めてあるセッションへの発言も、停止中は起こさずに断る。順番待ちにも入れない。
    #[test]
    fn sending_to_a_stopped_session_while_fenced_is_refused_without_stopping_others() {
        let launcher = Launcher::default();
        let port = StopPort::new(1);
        let (mut pool, clock) = fenced_pool(&launcher, &port, Some(1), Some(60));
        let id = pool.start(chat("一つ目")).unwrap().id;
        finish_turn(&mut pool, &id, &launcher.process(0));
        clock.fetch_add(60, Ordering::SeqCst);
        pool.drain_events();
        assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
        let other = pool.start(chat("別の会話")).unwrap().id;
        port.set_fence(Fence::Paused);
        finish_turn(&mut pool, &other, &launcher.process(1));
        clock.fetch_add(5, Ordering::SeqCst);
        assert_eq!(
            pool.send(&id, "続き"),
            Err(AgentError::Fenced(FencedWhy::Paused))
        );
        assert_eq!(pool.parked_sessions(), std::slice::from_ref(&id));
        assert_eq!(pool.live_sessions(), std::slice::from_ref(&other));
        port.set_fence(Fence::Open);
        pool.send(&id, "続き").unwrap();
        assert_eq!(written(&launcher.process(2)), ["続き"]);
    }

    /// bot の会話を決める、偽の許可。
    #[derive(Default)]
    struct Bots {
        bots: Mutex<Vec<SessionId>>,
        /// あれば、次に聞かれた直後（起こす直前）に、このポートのフェンスを閉じる。
        then_pause: Mutex<Option<StopPort>>,
    }

    impl deck_agent::StartPermit for Bots {
        fn allowed(&self, _: &[deck_api::RepoRef]) -> bool {
            false
        }
        fn acquire<'a>(&'a self, _: &[deck_api::RepoRef]) -> Option<deck_agent::Permit<'a>> {
            None
        }
        fn acquire_open(&self) -> Option<deck_agent::Permit<'_>> {
            None
        }
        fn user_may_run(&self, id: &SessionId) -> bool {
            if let Some(port) = self.then_pause.lock().unwrap().take() {
                port.set_fence(Fence::Paused);
            }
            !self.bots.lock().unwrap().contains(id)
        }
    }

    /// 利用者が始める会話。`person` は、Deck の画面を開いている人の要求か。
    fn users(prompt: &str, person: bool) -> LaunchSpec {
        LaunchSpec {
            started_by: StartedBy::Manual,
            by_person: person,
            ..chat(prompt)
        }
    }

    fn paused_pool(
        launcher: &Launcher,
        max: Option<u32>,
        idle: Option<u32>,
    ) -> (Pool, Arc<AtomicI64>, StopPort, Arc<Bots>) {
        let port = StopPort::new(1);
        let (mut pool, clock) = fenced_pool(launcher, &port, max, idle);
        let permit = Arc::new(Bots::default());
        pool.set_start_permit(permit.clone());
        (pool, clock, port, permit)
    }

    fn refused(why: FencedWhy) -> AgentError {
        AgentError::Fenced(why)
    }

    fn processes(launcher: &Launcher) -> usize {
        launcher.processes.lock().unwrap().len()
    }

    /// 停止中は、画面の人が始める利用者の作業だけを起こす。状態を復元する前は、それも起こさない（#1455）。
    #[test]
    fn only_a_person_at_the_screen_starts_work_while_paused() {
        let launcher = Launcher::default();
        let (mut pool, _, port, _) = paused_pool(&launcher, None, None);
        port.set_fence(Fence::Unknown);
        assert_eq!(
            pool.start(users("a", true)),
            Err(refused(FencedWhy::Restoring))
        );
        port.set_fence(Fence::Paused);
        let dot = LaunchSpec {
            role: deck_api::SessionRole::Coordinator,
            ..users("a", true)
        };
        let worked = LaunchSpec {
            bot_work: true,
            ..users("a", true)
        };
        let bot = LaunchSpec {
            by_person: true,
            ..chat("a")
        };
        for (spec, why) in [
            (users("a", false), FencedWhy::NotScreen),
            (chat("a"), FencedWhy::Paused),
            (dot, FencedWhy::BotSession),
            (worked, FencedWhy::BotSession),
            (bot, FencedWhy::BotSession),
        ] {
            assert_eq!(pool.start(spec), Err(refused(why)));
        }
        assert_eq!(processes(&launcher), 0);
        pool.start(users("b", true)).unwrap();
        assert_eq!(written(&launcher.process(0)), ["b"]);
        assert_eq!(port.registered().len(), 1);
    }

    /// 起こしたあとの会話は、画面の人の発言だけで、また起きる。印は残らない（#1455）。
    #[test]
    fn a_persons_mark_is_spent_by_one_start() {
        let launcher = Launcher::default();
        let (mut pool, clock, port, permit) = paused_pool(&launcher, None, Some(60));
        port.set_fence(Fence::Paused);
        let id = pool.start(users("a", true)).unwrap().id;
        finish_turn(&mut pool, &id, &launcher.process(0));
        // 停止中は、利用者の会話を無操作で止めない。
        clock.fetch_add(60, Ordering::SeqCst);
        pool.drain_events();
        assert!(pool.stop_if_idle(&id, 60).unwrap());
        assert_eq!(pool.send(&id, "b"), Err(refused(FencedWhy::NotScreen)));
        assert_eq!(
            pool.send_now(&id, "b", &[]),
            Err(refused(FencedWhy::NotScreen))
        );
        permit.bots.lock().unwrap().push(id.clone());
        for now in [false, true] {
            assert_eq!(
                pool.send_by_person(&id, "b", now),
                Err(refused(FencedWhy::BotSession))
            );
        }
        permit.bots.lock().unwrap().clear();
        assert_eq!(processes(&launcher), 1);
        pool.send_by_person(&id, "c", false).unwrap();
        assert_eq!(written(&launcher.process(1)), ["c"]);
        // 動いている会話には、だれの発言も渡る。
        finish_turn(&mut pool, &id, &launcher.process(1));
        pool.send_by_person(&id, "d", false).unwrap();
        finish_turn(&mut pool, &id, &launcher.process(1));
        assert!(pool.stop_if_idle(&id, 0).unwrap());
        assert_eq!(pool.send(&id, "e"), Err(refused(FencedWhy::NotScreen)));
        assert_eq!(processes(&launcher), 2);
    }

    /// 動いている間に受けた画面の人の発言でも、起こす直前に停止が入ったら、bot の会話は起こさない。利用者の会話は
    /// 起こす。すぐに起こす道と、順番待ちから起こす道の両方で見る（#1455）。
    #[test]
    fn a_stop_right_before_a_start_lets_only_the_users_session_through() {
        for (bots, queued) in [(true, false), (true, true), (false, false), (false, true)] {
            let launcher = Launcher::default();
            let (mut pool, clock, port, permit) = paused_pool(&launcher, Some(1), Some(60));
            let id = pool.start(users("一", false)).unwrap().id;
            finish_turn(&mut pool, &id, &launcher.process(0));
            clock.fetch_add(60, Ordering::SeqCst);
            pool.drain_events();
            if bots {
                permit.bots.lock().unwrap().push(id.clone());
            }
            let pause = || *permit.then_pause.lock().unwrap() = Some(port.clone());
            let sent = if queued {
                let busy = pool.start(users("二", false)).unwrap().id;
                assert!(pool.send_by_person(&id, "続き", false).unwrap().queued);
                finish_turn(&mut pool, &busy, &launcher.process(1));
                clock.fetch_add(5, Ordering::SeqCst);
                pause();
                pool.drain_events();
                None
            } else {
                pause();
                Some(pool.send_by_person(&id, "続き", false))
            };
            assert_eq!(port.fence(), Fence::Paused, "起こす直前に聞いていない");
            let before = 1 + usize::from(queued);
            if bots {
                assert_eq!(processes(&launcher), before, "bot の会話を起こした");
                assert!(port.pending().is_empty());
                let why = sent.map(|sent| sent.unwrap_err());
                assert_eq!(why, (!queued).then(|| refused(FencedWhy::BotSession)));
                assert_eq!(pool.unstarted_sessions().contains(&id), queued);
            } else {
                assert_eq!(processes(&launcher), before + 1);
                assert_eq!(written(&launcher.process(before)), ["続き"]);
            }
        }
    }

    /// 開始の許可まで止めておけない起動先（別の端末など）でも、停止中は画面の人の要求だけを通す（#1455）。
    #[test]
    fn a_launcher_that_cannot_hold_lets_only_the_person_through() {
        let launcher = Launcher {
            cannot_hold: true,
            ..Default::default()
        };
        let (mut pool, clock, port, _) = paused_pool(&launcher, None, Some(60));
        let id = pool.start(users("一", false)).unwrap().id;
        finish_turn(&mut pool, &id, &launcher.process(0));
        clock.fetch_add(60, Ordering::SeqCst);
        pool.drain_events();
        port.set_fence(Fence::Paused);
        assert_eq!(pool.send(&id, "二"), Err(refused(FencedWhy::NotScreen)));
        pool.send_by_person(&id, "二", false).unwrap();
        assert_eq!(processes(&launcher), 2);
    }

    /// bot の件が先に並んでいても、後ろの画面の人の件は、枠が空いたら始まる。先に並んだ件は、順番を保って残る。
    #[test]
    fn a_persons_queued_work_passes_the_bots_while_paused() {
        let launcher = Launcher::default();
        let (mut pool, clock, port, permit) = paused_pool(&launcher, Some(1), None);
        let idle = pool.start(users("一", false)).unwrap().id;
        let bot = pool.start(chat("bot")).unwrap().id;
        let token = pool.start(users("画面の外", false)).unwrap().id;
        let turned = pool.start(users("bot になる", true)).unwrap().id;
        let mine = pool.start(users("画面", true)).unwrap().id;
        permit.bots.lock().unwrap().push(turned.clone());
        port.set_fence(Fence::Paused);
        assert_eq!(processes(&launcher), 1);
        finish_turn(&mut pool, &idle, &launcher.process(0));
        clock.fetch_add(5, Ordering::SeqCst);
        pool.drain_events();
        assert_eq!(processes(&launcher), 2);
        assert_eq!(written(&launcher.process(1)), ["画面"]);
        let mut waiting = pool.unstarted_sessions();
        waiting.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected = vec![bot, token.clone(), turned];
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(waiting, expected);

        // 印なしで並んでいる会話も、画面の人が話しかければ起きる。
        pool.note_person_waits(&token, true);
        finish_turn(&mut pool, &mine, &launcher.process(1));
        clock.fetch_add(5, Ordering::SeqCst);
        pool.drain_events();
        assert_eq!(processes(&launcher), 3);
        assert_eq!(written(&launcher.process(2)), ["画面の外"]);
    }

    /// 待っている間の印は、中断と、待っていた発言の取り消しで消える（#1455）。
    #[test]
    fn a_waiting_mark_goes_with_what_the_person_waits_for() {
        let launcher = Launcher::default();
        let (mut pool, clock, port, _) = paused_pool(&launcher, Some(1), Some(60));
        let slept = pool.start(users("眠る", false)).unwrap().id;
        finish_turn(&mut pool, &slept, &launcher.process(0));
        clock.fetch_add(60, Ordering::SeqCst);
        pool.drain_events();
        assert_eq!(pool.parked_sessions(), std::slice::from_ref(&slept));
        let busy = pool.start(users("一", false)).unwrap().id;
        port.set_fence(Fence::Paused);
        // 発言は呼ぶ側が持つ形（起こす順番だけを待つ）。
        let resume = |person| LaunchSpec {
            start: StartFrom::Resume(slept.clone()),
            prompt: None,
            ..users("", person)
        };
        pool.start(resume(true)).unwrap();
        pool.note_person_waits(&slept, false);
        // 発言をプールが持っていれば、消さない。
        let mine = pool.start(users("二", true)).unwrap().id;
        pool.note_person_waits(&mine, false);
        let cut = pool.start(users("三", true)).unwrap().id;
        pool.interrupt(&cut).unwrap();
        finish_turn(&mut pool, &busy, &launcher.process(1));
        clock.fetch_add(5, Ordering::SeqCst);
        pool.drain_events();
        assert_eq!(processes(&launcher), 3);
        assert_eq!(written(&launcher.process(2)), ["二"]);
        finish_turn(&mut pool, &mine, &launcher.process(2));
        clock.fetch_add(5, Ordering::SeqCst);
        pool.drain_events();
        assert_eq!(processes(&launcher), 3, "印の消えた会話を起こした");
        assert!(pool.send_by_person(&slept, "続き", false).unwrap().queued);
        pool.drain_events();
        assert_eq!(processes(&launcher), 4);
        assert_eq!(written(&launcher.process(3)), ["続き"]);
    }

    /// 起きる順番を待つ会話に、画面の人の発言のあとから画面の外の発言が加わっても、停止中に起きる（#1809）。
    #[test]
    fn a_later_message_from_elsewhere_does_not_weaken_the_mark() {
        // `held` は、画面の人の発言を呼ぶ側が持っていて、その前の発言をプールに渡した形。
        for held in [false, true] {
            let launcher = Launcher::default();
            let (mut pool, clock, port, _) = paused_pool(&launcher, Some(1), Some(60));
            let slept = pool.start(users("眠る", false)).unwrap().id;
            finish_turn(&mut pool, &slept, &launcher.process(0));
            clock.fetch_add(60, Ordering::SeqCst);
            pool.drain_events();
            let busy = pool.start(users("一", false)).unwrap().id;
            port.set_fence(Fence::Paused);
            let first = match held {
                true => pool.send_before_person(&slept, "先"),
                false => pool.send_by_person(&slept, "先", false),
            };
            assert!(first.unwrap().queued);
            assert!(pool.send(&slept, "画面の外").unwrap().queued);
            finish_turn(&mut pool, &busy, &launcher.process(1));
            clock.fetch_add(5, Ordering::SeqCst);
            pool.drain_events();
            assert_eq!(processes(&launcher), 3, "held: {held}");
            assert_eq!(written(&launcher.process(2)), ["先", "画面の外"]);
        }
    }

    /// 呼ぶ側が持つ画面の人の発言が取り消されたら、プールに画面の外からの発言が残っていても起こさない。画面の人の発言を
    /// プールも持っていれば、起こす（#1455）。
    #[test]
    fn a_cancelled_message_of_the_person_leaves_no_mark_for_the_others() {
        // 画面の外の発言は、停止の前からプールにあるか、画面の人の発言の前にたまっていて、停止中に渡される。
        for (person_too, before) in [(false, false), (true, false), (false, true)] {
            let launcher = Launcher::default();
            let (mut pool, clock, port, _) = paused_pool(&launcher, Some(1), Some(60));
            let slept = pool.start(users("眠る", false)).unwrap().id;
            finish_turn(&mut pool, &slept, &launcher.process(0));
            clock.fetch_add(60, Ordering::SeqCst);
            pool.drain_events();
            let busy = pool.start(users("一", false)).unwrap().id;
            if before {
                port.set_fence(Fence::Paused);
                let sent = pool.send_before_person(&slept, "画面の外");
                assert!(sent.unwrap().queued);
            } else {
                assert!(pool.send(&slept, "画面の外").unwrap().queued);
                port.set_fence(Fence::Paused);
                pool.note_person_waits(&slept, true);
            }
            if person_too {
                pool.send_by_person(&slept, "画面", false).unwrap();
            }
            pool.note_person_waits(&slept, false);
            finish_turn(&mut pool, &busy, &launcher.process(1));
            clock.fetch_add(5, Ordering::SeqCst);
            pool.drain_events();
            assert_eq!(processes(&launcher), 2 + usize::from(person_too));
            if !person_too {
                // もう一度話しかければ、起きる。
                pool.note_person_waits(&slept, true);
                pool.drain_events();
                assert_eq!(processes(&launcher), 3);
            }
        }
    }
}

/// 操作を1つ始めて、一時停止を頼み、その操作が終わるところまで進める（#1237）。
fn to_the_boundary(runtime: &mut dyn AgentRuntime, id: &SessionId, process: &Process) {
    process
        .print(json!({ "type": "system", "subtype": "session_state_changed", "state": "running" }));
    process.print(
        json!({ "type": "assistant", "uuid": "u", "message": { "content": [
        { "type": "tool_use", "id": "a", "name": "Bash", "input": {} }] } }),
    );
    wait_until("操作が始まらない", || {
        runtime
            .pause_view(id)
            .is_some_and(|view| view.tools.len() == 1)
    });
    runtime.set_pausing(id, true).unwrap();
    process.print(
        json!({ "type": "user", "message": { "role": "user", "content": [
        { "type": "tool_result", "tool_use_id": "a", "content": "ok" }] } }),
    );
    wait_until("中断を出さない", || {
        let written = process.written.lock().unwrap();
        written
            .iter()
            .any(|line| line["request"]["subtype"] == "interrupt")
    });
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{what}");
}

fn aborted() -> Value {
    json!({ "type": "result", "subtype": "error_during_execution", "is_error": true })
}

/// 枠を待つ会話があると、一時停止した会話は、手が空いて5秒で、出来事を取り出す中で閉じられる。それでも知らせは残る。
#[test]
fn a_pause_is_told_even_if_the_process_makes_room_at_once() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), None);
    let first = pool.start(chat("a")).unwrap().id;
    let second = pool.start(chat("b")).unwrap().id;
    let process = launcher.process(0);
    to_the_boundary(&mut pool, &first, &process);
    process.print(aborted());
    wait_until("枠を譲らない", || {
        clock.fetch_add(5, Ordering::SeqCst);
        pool.drain_events();
        launcher.processes.lock().unwrap().len() == 2
    });
    assert_eq!(pool.parked_sessions(), std::slice::from_ref(&first));
    assert!(pool.pause_view(&first).is_none(), "プロセスはもうない");
    assert_eq!(pool.set_pausing(&first, true), Ok(()));
    let stops = pool.take_stops();
    assert_eq!(stops.len(), 1);
    assert_eq!(
        (&stops[0].session, stops[0].kind),
        (&first, PauseKind::Turn)
    );
    assert!(pool.take_stops().is_empty());
    assert!(pool.pause_view(&second).unwrap().in_turn);
}

/// 終わらせている間に止まったものも、知らせに残る。
#[test]
fn a_pause_that_lands_while_closing_is_told() {
    let launcher = Launcher {
        ignores_eof: true,
        ..Launcher::default()
    };
    let mut runtime = runtime(&launcher).with_close_grace(Duration::from_millis(500));
    let id = runtime.start(chat("a")).unwrap().id;
    let process = launcher.process(0);
    to_the_boundary(&mut runtime, &id, &process);
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        process.print(aborted());
    });
    runtime.close(&id).unwrap();
    late.join().unwrap();
    assert_eq!(runtime.take_stops().len(), 1);
}

/// 自分で終わらないプロセスがいくつあっても、待つのは1つ分。
#[test]
fn closing_together_shares_the_grace() {
    let launcher = Launcher {
        ignores_eof: true,
        ..Launcher::default()
    };
    let grace = Duration::from_millis(400);
    let mut runtime = runtime(&launcher).with_close_grace(grace);
    let mut ids: Vec<_> = (0..4)
        .map(|_| runtime.start(chat("a")).unwrap().id)
        .collect();
    ids.push(SessionId("ない".into()));
    let started = Instant::now();
    let closed = runtime.close_all(&ids);
    assert!(started.elapsed() < grace * 3, "{:?}", started.elapsed());
    assert!(closed[..4].iter().all(Result::is_ok));
    assert_eq!(closed[4], Err(AgentError::NotOwned(ids[4].clone())));
    assert!(runtime.live_sessions().is_empty());
}

#[test]
fn pool_closes_running_parked_and_queued_sessions_together() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), None);
    let parked = pool.start(chat("a")).unwrap().id;
    finish_turn(&mut pool, &parked, &launcher.process(0));
    clock.fetch_add(60, Ordering::SeqCst);
    let running = pool.start(chat("b")).unwrap().id;
    let queued = pool.start(chat("c")).unwrap().id;
    let closed = pool.close_all(&[parked, running, queued]);
    assert_eq!(closed, [Ok(()), Ok(()), Ok(())]);
    assert!(pool.live_sessions().is_empty() && pool.parked_sessions().is_empty());
}

/// サービスを止める前に、止めた会話への発言だけを取り出す。新しい会話の最初の指示は、起こさないと続かない。
#[test]
fn pool_hands_back_the_messages_waiting_for_a_parked_session() {
    let launcher = Launcher::default();
    let (mut pool, clock) = pool(&launcher, Some(1), None);
    let first = pool.start(chat("a")).unwrap().id;
    finish_turn(&mut pool, &first, &launcher.process(0));
    clock.fetch_add(60, Ordering::SeqCst);
    let second = pool.start(chat("b")).unwrap().id;
    let third = pool.start(chat("c")).unwrap().id;
    assert!(pool.send(&first, "続き").unwrap().queued);
    let mut unstarted = pool.unstarted_sessions();
    unstarted.sort();
    let mut expected = vec![first.clone(), third.clone()];
    expected.sort();
    assert_eq!(unstarted, expected);

    let taken = pool.take_waiting();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].session, first);
    assert_eq!(taken[0].messages, [("続き".to_string(), vec![])]);
    assert_eq!(pool.parked_sessions(), [first]);
    assert_eq!(pool.unstarted_sessions(), [third]);
    assert!(pool.live_sessions().contains(&second));
}
