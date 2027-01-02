//! Claude と Codex の振り分け（#90 設計 v2.9l 8.1）。頼みを記録するだけの作り物を2つ包む。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ApprovalAnswerErrorKind, ApprovalSender, ExecutorRoute,
    ExecutorSignal, Fence, ImageInput, LaunchGeneration, LaunchSpec, LimitSeen, LimitSignal,
    PauseKind, PauseStop, PauseView, PermissionDecision, RoutedRuntime, StartFrom, StartPermit,
    StartedSession, WaitingMessages,
};
use deck_api::{
    DeckEvent, HostId, MessageDelta, SendOutcome, SessionId, SessionSkill, SpanKind, SpanStatus,
    Timestamp, TraceSpan,
};

type Calls = Arc<Mutex<Vec<(&'static str, &'static str)>>>;

const SLOW: Duration = Duration::from_millis(300);

/// 呼ばれた関数を書き留める。
struct Side {
    name: &'static str,
    calls: Calls,
    /// まとめて閉じるのと、捨てるのにかかる時間。
    slow: Duration,
}

impl Side {
    fn log(&self, call: &'static str) {
        self.calls.lock().unwrap().push((self.name, call));
    }

    fn sent(&self, call: &'static str) -> Result<SendOutcome, AgentError> {
        self.log(call);
        Err(AgentError::InputStuck)
    }

    /// 自分の名前の会話を1つ持っていることにする。
    fn list(&self, call: &'static str) -> Vec<SessionId> {
        self.log(call);
        vec![id(self.name)]
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        std::thread::sleep(self.slow);
    }
}

impl AgentRuntime for Side {
    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        self.log("start");
        let id = match (spec.start, spec.session_id) {
            (StartFrom::Resume(id), _) | (_, Some(id)) => id,
            (_, None) => id("made"),
        };
        if spec.cwd.ends_with("fails") {
            return Err(AgentError::NotReaped);
        }
        Ok(StartedSession {
            id,
            pid: 1,
            cli_version: None,
        })
    }
    fn send(&mut self, _: &SessionId, _: &str) -> Result<SendOutcome, AgentError> {
        self.sent("send")
    }
    fn send_with_images(
        &mut self,
        _: &SessionId,
        _: &str,
        _: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.sent("send_with_images")
    }
    fn send_within(
        &mut self,
        _: &SessionId,
        _: &str,
        _: &[ImageInput],
        _: Duration,
    ) -> Result<SendOutcome, AgentError> {
        self.sent("send_within")
    }
    fn send_now(
        &mut self,
        _: &SessionId,
        _: &str,
        _: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.sent("send_now")
    }
    fn can_send_now(&self, _: &SessionId) -> bool {
        self.log("can_send_now");
        true
    }
    fn start_turn(&mut self, _: &SessionId, _: &str, _: &str) -> Result<(), AgentError> {
        self.log("start_turn");
        Ok(())
    }
    fn can_start_turn(&self, _: &SessionId) -> bool {
        self.log("can_start_turn");
        true
    }
    fn send_by_person(
        &mut self,
        _: &SessionId,
        _: &str,
        _: bool,
    ) -> Result<SendOutcome, AgentError> {
        self.sent("send_by_person")
    }
    fn send_before_person(&mut self, _: &SessionId, _: &str) -> Result<SendOutcome, AgentError> {
        self.sent("send_before_person")
    }
    fn note_person_waits(&mut self, _: &SessionId, _: bool) {
        self.log("note_person_waits");
    }
    fn write_unknown(&self, _: &SessionId) -> bool {
        self.log("write_unknown");
        true
    }
    fn may_hold(&self, _: &SessionId, _: &str) -> bool {
        self.log("may_hold");
        true
    }
    fn mark_bot_work(&mut self, _: &SessionId) -> Result<(), AgentError> {
        self.log("mark_bot_work");
        Ok(())
    }
    fn stop_if_idle(&mut self, _: &SessionId, _: u32) -> Result<bool, AgentError> {
        self.log("stop_if_idle");
        Ok(true)
    }
    fn set_start_permit(&mut self, _: Arc<dyn StartPermit>) {
        self.log("set_start_permit");
    }
    fn answer_permission(
        &mut self,
        _: &SessionId,
        _: &str,
        _: PermissionDecision,
    ) -> Result<(), AgentError> {
        self.log("answer_permission");
        Ok(())
    }
    fn interrupt(&mut self, _: &SessionId) -> Result<(), AgentError> {
        self.log("interrupt");
        Ok(())
    }
    fn codex_room(&mut self, _: &LaunchSpec) -> Result<(), AgentError> {
        self.log("codex_room");
        Ok(())
    }

    fn begin_close(&mut self, _: &SessionId) -> Result<(), AgentError> {
        self.log("begin_close");
        Ok(())
    }
    fn close(&mut self, _: &SessionId) -> Result<(), AgentError> {
        self.log("close");
        Ok(())
    }
    /// 自分の会話だけを、`NotOwned` に名前を入れて返す。
    fn close_all(&mut self, sessions: &[SessionId]) -> Vec<Result<(), AgentError>> {
        self.log("close_all");
        std::thread::sleep(self.slow);
        let named = |id: &SessionId| SessionId(format!("{}:{id}", self.name));
        let closed = sessions
            .iter()
            .map(|id| Err(AgentError::NotOwned(named(id))));
        closed.collect()
    }
    fn set_pausing(&mut self, _: &SessionId, _: bool) -> Result<(), AgentError> {
        self.log("set_pausing");
        Ok(())
    }
    fn skills(&self, _: &SessionId) -> Option<Vec<SessionSkill>> {
        self.log("skills");
        None
    }
    fn pause_view(&self, _: &SessionId) -> Option<PauseView> {
        self.log("pause_view");
        None
    }
    fn take_stops(&mut self) -> Vec<PauseStop> {
        self.log("take_stops");
        vec![PauseStop {
            session: id(self.name),
            at: Timestamp::from_unix_secs(0).unwrap(),
            kind: PauseKind::Turn,
            tools: Vec::new(),
            agents: Vec::new(),
            own_turn: false,
            stopped_by_other: false,
        }]
    }
    fn unstarted_sessions(&self) -> Vec<SessionId> {
        self.list("unstarted_sessions")
    }
    fn take_waiting(&mut self) -> Vec<WaitingMessages> {
        self.log("take_waiting");
        vec![WaitingMessages {
            session: id(self.name),
            messages: Vec::new(),
        }]
    }
    fn finish_closing(&mut self) {
        self.log("finish_closing");
    }
    fn stop_leftover(&mut self) -> bool {
        self.log("stop_leftover");
        true
    }
    fn left_nothing(&self, _: &SessionId) -> bool {
        self.log("left_nothing");
        true
    }
    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.log("drain_events");
        vec![DeckEvent::MessageDelta(MessageDelta {
            session: id(self.name),
            turn_id: None,
            text: String::new(),
        })]
    }
    fn drain_spans(&mut self) -> Vec<TraceSpan> {
        self.log("drain_spans");
        vec![TraceSpan {
            session: id(self.name),
            span_id: String::new(),
            parent_id: None,
            turn_id: None,
            kind: SpanKind::Turn,
            name: String::new(),
            status: SpanStatus::Ok,
            started_at: Timestamp::from_unix_secs(0).unwrap(),
            started_ms: 0,
            duration_ms: None,
            tokens: None,
            waited_ms: None,
            error: None,
            detail: None,
        }]
    }
    fn drain_limits(&mut self) -> Vec<LimitSeen> {
        self.log("drain_limits");
        vec![LimitSeen {
            session: id(self.name),
            host: HostId(String::new()),
            model: None,
            turn: None,
            signal: LimitSignal::Allowed,
        }]
    }
    fn drain_signals(&mut self) -> Vec<ExecutorSignal> {
        self.log("drain_signals");
        vec![ExecutorSignal::Refused {
            session: id(self.name),
            generation: LaunchGeneration(1),
            reason: String::new(),
        }]
    }
    fn live_sessions(&self) -> Vec<SessionId> {
        self.list("live_sessions")
    }
    fn parked_sessions(&self) -> Vec<SessionId> {
        self.list("parked_sessions")
    }
    fn background_sessions(&self) -> Vec<SessionId> {
        self.list("background_sessions")
    }
    fn park(&mut self, _: &SessionId) -> bool {
        self.log("park");
        true
    }
    fn unreaped(&self) -> Vec<SessionId> {
        self.list("unreaped")
    }
    fn executor_name(&self) -> &'static str {
        self.log("executor_name");
        self.name
    }
    fn fence(&self) -> Fence {
        self.log("fence");
        Fence::Paused
    }
    fn can_run_now(&self, _: &SessionId) -> bool {
        self.log("can_run_now");
        true
    }
    fn approval_sender(
        &mut self,
        _: ExecutorRoute,
        _: &SessionId,
        _: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, ApprovalAnswerErrorKind> {
        self.log("approval_sender");
        Err(ApprovalAnswerErrorKind::WrongRoute)
    }
    fn approval_fingerprint(&self, _: &SessionId, _: &str) -> Option<String> {
        self.log("approval_fingerprint");
        None
    }
    fn generation(&self, _: &SessionId) -> Option<LaunchGeneration> {
        self.log("generation");
        None
    }
}

fn id(name: &str) -> SessionId {
    SessionId(name.into())
}

fn spec(name: &str, route: ExecutorRoute) -> LaunchSpec {
    let mut spec = LaunchSpec::work("/work");
    spec.session_id = Some(id(name));
    spec.route = route;
    spec
}

const CLAUDE: ExecutorRoute = ExecutorRoute::ClaudeCode;
const CODEX: ExecutorRoute = ExecutorRoute::CodexAppServer;

fn routed(slow: Duration) -> (RoutedRuntime, Calls) {
    let calls = Calls::default();
    let side = |name| {
        Box::new(Side {
            name,
            calls: Arc::clone(&calls),
            slow,
        })
    };
    let runtime = RoutedRuntime::new(side("claude"), side("codex"));
    (runtime, calls)
}

struct Yes;

impl StartPermit for Yes {
    fn allowed(&self, _: &[deck_api::RepoRef]) -> bool {
        true
    }
    fn acquire(&self, _: &[deck_api::RepoRef]) -> Option<deck_agent::Permit<'_>> {
        None
    }
    fn acquire_open(&self) -> Option<deck_agent::Permit<'_>> {
        None
    }
    fn user_may_run(&self, _: &SessionId) -> bool {
        true
    }
}

/// 会話ごとの頼みは、その会話の側だけに、名前どおりに届く。取り出しと一覧は両方から集める。
#[test]
fn every_call_reaches_the_side_of_its_session() {
    type Call = fn(&mut RoutedRuntime, &SessionId);
    type Whole = fn(&mut RoutedRuntime);
    let own: [(&str, Call); 28] = [
        ("send", |r, s| drop(r.send(s, "x"))),
        ("send_with_images", |r, s| {
            drop(r.send_with_images(s, "x", &[]))
        }),
        ("send_within", |r, s| drop(r.send_within(s, "x", &[], SLOW))),
        ("send_now", |r, s| drop(r.send_now(s, "x", &[]))),
        ("can_send_now", |r, s| assert!(r.can_send_now(s))),
        ("start_turn", |r, s| r.start_turn(s, "x", "a").unwrap()),
        ("can_start_turn", |r, s| assert!(r.can_start_turn(s))),
        ("send_by_person", |r, s| {
            drop(r.send_by_person(s, "x", false))
        }),
        ("send_before_person", |r, s| {
            drop(r.send_before_person(s, "x"))
        }),
        ("note_person_waits", |r, s| r.note_person_waits(s, true)),
        ("write_unknown", |r, s| assert!(r.write_unknown(s))),
        ("mark_bot_work", |r, s| r.mark_bot_work(s).unwrap()),
        ("stop_if_idle", |r, s| {
            assert!(r.stop_if_idle(s, 1).unwrap())
        }),
        ("answer_permission", |r, s| {
            let deny = PermissionDecision::Deny {
                message: String::new(),
            };
            r.answer_permission(s, "r", deny).unwrap();
        }),
        ("may_hold", |r, s| assert!(r.may_hold(s, "r"))),
        ("interrupt", |r, s| r.interrupt(s).unwrap()),
        ("begin_close", |r, s| r.begin_close(s).unwrap()),
        ("close", |r, s| r.close(s).unwrap()),
        ("set_pausing", |r, s| r.set_pausing(s, true).unwrap()),
        ("pause_view", |r, s| drop(r.pause_view(s))),
        ("skills", |r, s| assert_eq!(r.skills(s), None)),
        ("left_nothing", |r, s| assert!(r.left_nothing(s))),
        ("park", |r, s| assert!(r.park(s))),
        ("can_run_now", |r, s| assert!(r.can_run_now(s))),
        // 頼まれた経路が違っても、会話の側へ渡して、そこで断る。
        ("approval_sender", |r, s| {
            for route in [CLAUDE, CODEX] {
                assert!(r.approval_sender(route, s, LaunchGeneration(1)).is_err());
            }
        }),
        ("approval_fingerprint", |r, s| {
            drop(r.approval_fingerprint(s, "r"))
        }),
        ("generation", |r, s| assert_eq!(r.generation(s), None)),
        ("start", |r, s| {
            let mut again = spec("", if s.0 == "x" { CODEX } else { CLAUDE });
            again.start = StartFrom::Resume(s.clone());
            r.start(again).unwrap();
        }),
    ];
    let whole: [(&str, Whole); 13] = [
        ("set_start_permit", |r| r.set_start_permit(Arc::new(Yes))),
        ("take_stops", |r| assert_eq!(r.take_stops().len(), 2)),
        ("take_waiting", |r| assert_eq!(r.take_waiting().len(), 2)),
        ("finish_closing", |r| r.finish_closing()),
        ("drain_events", |r| assert_eq!(r.drain_events().len(), 2)),
        ("drain_spans", |r| assert_eq!(r.drain_spans().len(), 2)),
        ("drain_limits", |r| assert_eq!(r.drain_limits().len(), 2)),
        ("drain_signals", |r| assert_eq!(r.drain_signals().len(), 2)),
        ("unstarted_sessions", |r| {
            assert_eq!(r.unstarted_sessions().len(), 2)
        }),
        ("live_sessions", |r| assert_eq!(r.live_sessions().len(), 2)),
        ("parked_sessions", |r| {
            assert_eq!(r.parked_sessions().len(), 2)
        }),
        ("background_sessions", |r| {
            assert_eq!(r.background_sessions().len(), 2)
        }),
        ("unreaped", |r| {
            assert_eq!(r.unreaped(), [id("claude"), id("codex")])
        }),
    ];
    let claude_only: [(&str, Whole); 3] = [
        ("stop_leftover", |r| assert!(r.stop_leftover())),
        ("executor_name", |r| assert_eq!(r.executor_name(), "claude")),
        ("fence", |r| assert_eq!(r.fence(), Fence::Paused)),
    ];
    let (mut runtime, calls) = routed(Duration::ZERO);
    runtime.start(spec("c", CLAUDE)).unwrap();
    runtime.start(spec("x", CODEX)).unwrap();
    // `close_all` は別の試験で見る。あとの2つは、既定の実装が `approval_sender` を通る。
    let mut seen = vec!["close_all", "answer_approval", "expire_approval"];
    let taken = || std::mem::take(&mut *calls.lock().unwrap());
    taken();
    for (name, call) in own {
        seen.push(name);
        for (session, side) in [("c", "claude"), ("x", "codex"), ("unknown", "claude")] {
            call(&mut runtime, &id(session));
            let calls = taken();
            assert!(
                !calls.is_empty() && calls.iter().all(|c| *c == (side, name)),
                "{calls:?}"
            );
        }
    }
    for (name, call) in whole {
        seen.push(name);
        call(&mut runtime);
        assert_eq!(taken(), [("claude", name), ("codex", name)]);
    }
    for (name, call) in claude_only {
        seen.push(name);
        call(&mut runtime);
        assert_eq!(taken(), [("claude", name)]);
    }
    seen.push("codex_room");
    for (route, side) in [(CLAUDE, "claude"), (CODEX, "codex")] {
        runtime.codex_room(&spec("y", route)).unwrap();
        assert_eq!(taken(), [(side, "codex_room")]);
    }
    // 足した関数を振り分け忘れると、既定の実装（何もしない）になる。
    let source = include_str!("../src/base.rs");
    let (_, body) = source.split_once("pub trait AgentRuntime: Send {").unwrap();
    let (body, _) = body.split_once("\n}\n").unwrap();
    let lines = body.lines().filter_map(|line| line.strip_prefix("    fn "));
    let mut all: Vec<_> = lines.map(|line| line.split('(').next().unwrap()).collect();
    all.sort_unstable();
    seen.sort_unstable();
    assert_eq!(seen, all);
}

/// 経路は、最初に起こした後に変わらない。断った頼みは、その会話の行き先を変えない。
#[test]
fn a_session_keeps_its_first_route() {
    let (mut runtime, calls) = routed(Duration::ZERO);
    for (first, other, side) in [(CLAUDE, CODEX, "claude"), (CODEX, CLAUDE, "codex")] {
        // 起動に失敗しても、プロセスが残ることがあるので覚える。
        for cwd in ["/work", "/fails"] {
            let name = format!("{side}{cwd}");
            let mut ask = spec(&name, first);
            ask.cwd = cwd.into();
            assert_eq!(runtime.start(ask).is_ok(), cwd == "/work");
            calls.lock().unwrap().clear();
            let mut resume = spec("", other);
            resume.start = StartFrom::Resume(id(&name));
            for ask in [spec(&name, other), resume] {
                let refused = runtime.start(ask).unwrap_err();
                assert!(refused.to_string().contains("経路"), "{refused}");
            }
            runtime.close(&id(&name)).unwrap();
            runtime.start(spec(&name, first)).unwrap();
            let calls = calls.lock().unwrap();
            assert_eq!(calls[..], [(side, "close"), (side, "start")]);
        }
    }
    // ID を決めずに起こした Claude も覚える。
    let mut unnamed = spec("", CLAUDE);
    unnamed.session_id = None;
    runtime.start(unnamed).unwrap();
    runtime.start(spec("made", CODEX)).unwrap_err();
}

#[test]
fn codex_is_not_started_without_an_id_or_as_a_fork() {
    let (mut runtime, calls) = routed(Duration::ZERO);
    runtime.start(spec("c", CLAUDE)).unwrap();
    runtime.start(spec("x", CODEX)).unwrap();
    calls.lock().unwrap().clear();
    let mut unnamed = spec("", CODEX);
    unnamed.session_id = None;
    runtime.start(unnamed).unwrap_err();
    for (from, route) in [("c", CODEX), ("x", CLAUDE), ("x", CODEX)] {
        let mut fork = spec("new", route);
        fork.start = StartFrom::Fork(id(from));
        runtime.start(fork).unwrap_err();
    }
    assert!(calls.lock().unwrap().is_empty());
    let mut fork = spec("new", CLAUDE);
    fork.start = StartFrom::Fork(id("c"));
    runtime.start(fork).unwrap();
}

/// まとめて閉じるのも、捨てるのも、待つのは1つ分。結果は、頼んだ順に返る。
#[test]
fn closing_and_dropping_wait_for_both_at_once() {
    let (mut runtime, _) = routed(SLOW);
    for (name, route) in [("a", CLAUDE), ("b", CODEX), ("c", CODEX), ("d", CLAUDE)] {
        runtime.start(spec(name, route)).unwrap();
    }
    let quick = |act: &mut dyn FnMut()| {
        let started = Instant::now();
        act();
        assert!(started.elapsed() < SLOW * 9 / 5, "{:?}", started.elapsed());
    };
    let mut closed = Vec::new();
    quick(&mut || closed = runtime.close_all(&["b", "a", "d", "c"].map(id)));
    let want = ["codex:b", "claude:a", "claude:d", "codex:c"];
    assert_eq!(closed, want.map(|name| Err(AgentError::NotOwned(id(name)))));
    let mut runtime = Some(runtime);
    quick(&mut || drop(runtime.take()));
}
