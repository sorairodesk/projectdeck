//! Claude と Codex の runtime を1つに見せる [`AgentRuntime`]（#90 設計 v2.9l 8.1）。サービスは、まだ使わない。
//!
//! 起動は [`LaunchSpec::route`] で分け、その後は、最初に起こした経路へいつも渡す（経路は変わらない）。知らないセッションは
//! Claude へ渡す。

use std::collections::HashMap;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use deck_api::{DeckEvent, SendOutcome, SessionId, SessionSkill, TraceSpan};

use crate::{
    AgentError, AgentRuntime, ApprovalAnswerErrorKind, ApprovalSender, ExecutorRoute,
    ExecutorSignal, Fence, ImageInput, LaunchGeneration, LaunchSpec, LimitSeen, PauseStop,
    PauseView, PermissionDecision, StartFrom, StartPermit, StartedSession, WaitingMessages,
};

const CLAUDE: usize = 0;
const CODEX: usize = 1;

pub struct RoutedRuntime {
    /// [`CLAUDE`]、[`CODEX`] の順。
    sides: Vec<Box<dyn AgentRuntime>>,
    /// 起こそうとしたセッションの経路。消さない。
    routes: HashMap<SessionId, ExecutorRoute>,
}

impl RoutedRuntime {
    /// 2つは、同じ停止ポートにつないであること（[`AgentRuntime::fence`] は Claude のものを返す）。
    pub fn new(claude: Box<dyn AgentRuntime>, codex: Box<dyn AgentRuntime>) -> Self {
        Self {
            sides: vec![claude, codex],
            routes: HashMap::new(),
        }
    }

    fn side(&self, session: &SessionId) -> usize {
        self.routes.get(session).copied().map_or(CLAUDE, side_of)
    }

    fn of(&self, session: &SessionId) -> &dyn AgentRuntime {
        self.sides[self.side(session)].as_ref()
    }

    fn of_mut(&mut self, session: &SessionId) -> &mut dyn AgentRuntime {
        let side = self.side(session);
        self.sides[side].as_mut()
    }

    fn both<T>(&self, list: impl Fn(&dyn AgentRuntime) -> Vec<T>) -> Vec<T> {
        self.sides
            .iter()
            .flat_map(|side| list(side.as_ref()))
            .collect()
    }

    fn drain<T>(&mut self, take: impl Fn(&mut dyn AgentRuntime) -> Vec<T>) -> Vec<T> {
        self.sides
            .iter_mut()
            .flat_map(|side| take(side.as_mut()))
            .collect()
    }
}

fn side_of(route: ExecutorRoute) -> usize {
    match route {
        ExecutorRoute::ClaudeCode => CLAUDE,
        ExecutorRoute::CodexAppServer => CODEX,
    }
}

/// 終わりを待つ時間が2つ分にならないように、同時に捨てる。
impl Drop for RoutedRuntime {
    fn drop(&mut self) {
        thread::scope(|scope| {
            for side in self.sides.drain(..) {
                scope.spawn(move || drop(side));
            }
        });
    }
}

impl AgentRuntime for RoutedRuntime {
    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        let refused = |why: &str| Err(AgentError::Spawn(why.into()));
        let route = spec.route;
        let side = side_of(route);
        let id = match (&spec.start, &spec.session_id) {
            (StartFrom::Fork(from), _) if side == CODEX || self.side(from) == CODEX => {
                return refused("Codex の会話は fork できない");
            }
            (StartFrom::Resume(id), _) | (_, Some(id)) => Some(id.clone()),
            (_, None) if side == CODEX => return refused("Codex のセッションの ID がない"),
            (_, None) => None,
        };
        if let Some(id) = &id {
            if self.routes.get(id).is_some_and(|first| *first != route) {
                return refused("セッションの経路は、最初に起こした後に変えられない");
            }
            // 失敗しても、プロセスが残ることがある。
            self.routes.insert(id.clone(), route);
        }
        let started = self.sides[side].start(spec)?;
        self.routes.insert(started.id.clone(), route);
        Ok(started)
    }

    fn send(&mut self, session: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        self.of_mut(session).send(session, text)
    }

    fn send_with_images(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.of_mut(session).send_with_images(session, text, images)
    }

    fn send_within(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
        limit: Duration,
    ) -> Result<SendOutcome, AgentError> {
        self.of_mut(session)
            .send_within(session, text, images, limit)
    }

    fn send_now(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.of_mut(session).send_now(session, text, images)
    }

    fn start_turn(
        &mut self,
        session: &SessionId,
        text: &str,
        attempt: &str,
    ) -> Result<(), AgentError> {
        self.of_mut(session).start_turn(session, text, attempt)
    }

    fn can_start_turn(&self, session: &SessionId) -> bool {
        self.of(session).can_start_turn(session)
    }

    fn can_send_now(&self, session: &SessionId) -> bool {
        self.of(session).can_send_now(session)
    }

    fn send_by_person(
        &mut self,
        session: &SessionId,
        text: &str,
        now: bool,
    ) -> Result<SendOutcome, AgentError> {
        self.of_mut(session).send_by_person(session, text, now)
    }

    fn send_before_person(
        &mut self,
        session: &SessionId,
        text: &str,
    ) -> Result<SendOutcome, AgentError> {
        self.of_mut(session).send_before_person(session, text)
    }

    fn note_person_waits(&mut self, session: &SessionId, waits: bool) {
        self.of_mut(session).note_person_waits(session, waits);
    }

    fn write_unknown(&self, session: &SessionId) -> bool {
        self.of(session).write_unknown(session)
    }

    fn mark_bot_work(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.of_mut(session).mark_bot_work(session)
    }

    fn stop_if_idle(
        &mut self,
        session: &SessionId,
        min_idle_secs: u32,
    ) -> Result<bool, AgentError> {
        self.of_mut(session).stop_if_idle(session, min_idle_secs)
    }

    fn set_start_permit(&mut self, permit: Arc<dyn StartPermit>) {
        for side in &mut self.sides {
            side.set_start_permit(Arc::clone(&permit));
        }
    }

    fn answer_permission(
        &mut self,
        session: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        self.of_mut(session)
            .answer_permission(session, request_id, decision)
    }

    fn may_hold(&self, session: &SessionId, request_id: &str) -> bool {
        self.of(session).may_hold(session, request_id)
    }

    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.of_mut(session).interrupt(session)
    }

    fn codex_room(&mut self, spec: &LaunchSpec) -> Result<(), AgentError> {
        self.sides[side_of(spec.route)].codex_room(spec)
    }

    fn begin_close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.of_mut(session).begin_close(session)
    }

    fn close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.of_mut(session).close(session)
    }

    /// 両方へ同時に頼む。続けて頼むと、待つ上限が2つ分になる。
    fn close_all(&mut self, sessions: &[SessionId]) -> Vec<Result<(), AgentError>> {
        let mine = |side: usize| -> Vec<SessionId> {
            let mine = sessions.iter().filter(|id| self.side(id) == side);
            mine.cloned().collect()
        };
        let asked = [mine(CLAUDE), mine(CODEX)];
        let closed: Vec<_> = thread::scope(|scope| {
            let running: Vec<_> = self
                .sides
                .iter_mut()
                .zip(&asked)
                .map(|(side, ids)| scope.spawn(|| side.close_all(ids)))
                .collect();
            let done = running.into_iter().map(|side| match side.join() {
                Ok(closed) => closed,
                Err(panic) => std::panic::resume_unwind(panic),
            });
            done.collect()
        });
        let mut closed: Vec<_> = closed.into_iter().map(Vec::into_iter).collect();
        sessions
            .iter()
            .map(|id| closed[self.side(id)].next().expect("頼んだ数だけ返る"))
            .collect()
    }

    fn set_pausing(&mut self, session: &SessionId, pausing: bool) -> Result<(), AgentError> {
        self.of_mut(session).set_pausing(session, pausing)
    }

    fn skills(&self, session: &SessionId) -> Option<Vec<SessionSkill>> {
        self.of(session).skills(session)
    }

    fn pause_view(&self, session: &SessionId) -> Option<PauseView> {
        self.of(session).pause_view(session)
    }

    fn take_stops(&mut self) -> Vec<PauseStop> {
        self.drain(|side| side.take_stops())
    }

    fn unstarted_sessions(&self) -> Vec<SessionId> {
        self.both(|side| side.unstarted_sessions())
    }

    fn take_waiting(&mut self) -> Vec<WaitingMessages> {
        self.drain(|side| side.take_waiting())
    }

    fn finish_closing(&mut self) {
        for side in &mut self.sides {
            side.finish_closing();
        }
    }

    /// 止めるのは1つだけなので、Claude だけに頼む。Codex は、裏の作業があっても勝手に止めない。
    fn stop_leftover(&mut self) -> bool {
        self.sides[CLAUDE].stop_leftover()
    }

    fn left_nothing(&self, session: &SessionId) -> bool {
        self.of(session).left_nothing(session)
    }

    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.drain(|side| side.drain_events())
    }

    fn drain_spans(&mut self) -> Vec<TraceSpan> {
        self.drain(|side| side.drain_spans())
    }

    fn drain_limits(&mut self) -> Vec<LimitSeen> {
        self.drain(|side| side.drain_limits())
    }

    fn drain_signals(&mut self) -> Vec<ExecutorSignal> {
        self.drain(|side| side.drain_signals())
    }

    fn live_sessions(&self) -> Vec<SessionId> {
        self.both(|side| side.live_sessions())
    }

    fn parked_sessions(&self) -> Vec<SessionId> {
        self.both(|side| side.parked_sessions())
    }

    fn background_sessions(&self) -> Vec<SessionId> {
        self.both(|side| side.background_sessions())
    }

    fn park(&mut self, session: &SessionId) -> bool {
        self.of_mut(session).park(session)
    }

    fn unreaped(&self) -> Vec<SessionId> {
        self.both(|side| side.unreaped())
    }

    /// Claude の名前。起動の記録に残す名前をセッションごとにするのは、サービスにつなぐとき。
    fn executor_name(&self) -> &'static str {
        self.sides[CLAUDE].executor_name()
    }

    fn fence(&self) -> Fence {
        self.sides[CLAUDE].fence()
    }

    fn can_run_now(&self, session: &SessionId) -> bool {
        self.of(session).can_run_now(session)
    }

    /// 頼まれた経路ではなく、セッションの経路へ渡す。違えば、渡した先が断る。
    fn approval_sender(
        &mut self,
        route: ExecutorRoute,
        session: &SessionId,
        generation: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, ApprovalAnswerErrorKind> {
        self.of_mut(session)
            .approval_sender(route, session, generation)
    }

    fn approval_fingerprint(&self, session: &SessionId, request_id: &str) -> Option<String> {
        self.of(session).approval_fingerprint(session, request_id)
    }

    fn generation(&self, session: &SessionId) -> Option<LaunchGeneration> {
        self.of(session).generation(session)
    }
}
