//! 同時に動かすプロセスの数を抑え、無操作のプロセスを止める [`AgentRuntime`]。
//!
//! [`ProcessPool`] は別の [`AgentRuntime`] を包む。呼ぶ側から見たセッションは、次の3つのどれかになる。
//!
//! - 動いている：中の runtime がプロセスを持つ。
//! - 止めた：無操作か上限で、プロセスだけを終わらせた。状態は止める前のまま見せ、次の送信で
//!   `--resume` する。
//! - 順番待ち：上限に達していて止められるプロセスがない。発言をためておき、空いたら起こして送る。
//!
//! 処理中と、権限の確認を待っているプロセスは止めない。止めたセッションと順番待ちはメモリにだけ持つので、
//! サービスを再起動すると、順番待ちの発言は失われる。

use std::collections::HashMap;

use deck_api::{
    AgentSession, DeckEvent, Freshness, HostId, ObservationSource, OwnedProcess, Ownership,
    SendOutcome, SessionId, SessionObservation, SessionState, Timestamp,
};

use crate::runtime::{new_uuid, now};
use crate::{
    AgentError, AgentRuntime, ApprovalAnswer, ApprovalAnswerError, ApprovalAnswerErrorKind,
    ApprovalAnswerOutcome, ApprovalExpiry, ApprovalExpiryOutcome, ClaudeCodeExecutor, Executor,
    ExecutorRoute, ExpireApprovalError, ExpireApprovalErrorKind, ImageInput, LaunchGeneration,
    LaunchSpec, PermissionDecision, StartFrom, StartedSession,
};

/// まだ起こしていないプロセスの pid。
const NO_PID: u32 = 0;

/// プロセスの制限。既定はどちらもなし。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolLimits {
    /// 同時に動かすプロセスの上限。`None` は上限なし。
    pub max_live_processes: Option<u32>,
    /// 無操作でプロセスを止めるまでの秒数。`None` は止めない。
    pub idle_stop_secs: Option<u32>,
}

struct Tracked {
    /// 起こし直すときの設定。`first_seq` と `prior_usage` は出来事に合わせて進める。
    spec: LaunchSpec,
    /// 最後に出した記録。
    record: AgentSession,
    /// CLI に発言を渡したことがある。ないセッションは CLI に会話が残らず `--resume` できないので、
    /// 起こし直すときは最初と同じ始め方にする。
    has_input: bool,
    last_activity: Timestamp,
    slot: Slot,
}

enum Slot {
    Running { busy: bool },
    Stopped,
    Queued { order: u64, messages: Vec<Pending> },
}

/// 順番を待つあいだためておく発言。
struct Pending {
    text: String,
    images: Vec<ImageInput>,
}

pub struct ProcessPool<R> {
    inner: R,
    limits: PoolLimits,
    host: HostId,
    clock: Box<dyn Fn() -> Timestamp + Send>,
    sessions: HashMap<SessionId, Tracked>,
    /// 次の [`AgentRuntime::drain_events`] で渡す出来事。
    events: Vec<DeckEvent>,
    next_order: u64,
}

impl<R: AgentRuntime> ProcessPool<R> {
    pub fn new(inner: R, limits: PoolLimits, host: HostId) -> Self {
        Self {
            inner,
            limits,
            host,
            clock: Box::new(now),
            sessions: HashMap::new(),
            events: Vec::new(),
            next_order: 0,
        }
    }

    /// 無操作の時間を測る時計を差し替える。
    pub fn with_clock(mut self, clock: impl Fn() -> Timestamp + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// 中の runtime の出来事を取り込み、状態を合わせる。
    fn sync(&mut self) {
        for event in self.inner.drain_events() {
            self.observe(event);
        }
    }

    fn observe(&mut self, mut event: DeckEvent) {
        let now = (self.clock)();
        match &mut event {
            DeckEvent::SessionUpdated(session) => {
                if let Some(tracked) = self.sessions.get_mut(&session.id)
                    && let Slot::Running { busy } = &mut tracked.slot
                {
                    // `--resume` した記録には fork 元がないので、引き継ぐ。
                    if session.parent.is_none() {
                        session.parent = tracked.record.parent.clone();
                    }
                    let working = matches!(
                        session.state,
                        SessionState::Working
                            | SessionState::WaitingPermission
                            | SessionState::WaitingInput
                    );
                    if *busy && !working {
                        tracked.last_activity = now;
                    }
                    *busy = working;
                    if session.usage.is_some() {
                        tracked.spec.prior_usage = session.usage.clone();
                    }
                    tracked.record = session.clone();
                    // 自分で終わったプロセスは、もう持たない。
                    if matches!(session.state, SessionState::Done | SessionState::Failed) {
                        self.sessions.remove(&session.id);
                    }
                }
            }
            DeckEvent::MessageAppended(message) => {
                if let Some(tracked) = self.sessions.get_mut(&message.session) {
                    tracked.spec.first_seq = message.seq.saturating_add(1);
                }
            }
            DeckEvent::TurnFinished(done) => {
                if let Some(tracked) = self.sessions.get_mut(&done.session) {
                    tracked.last_activity = now;
                }
            }
            _ => {}
        }
        self.events.push(event);
    }

    /// 記録の状態を変えて、出来事にする。
    fn announce(&mut self, id: &SessionId, state: SessionState) {
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.record.state = state;
            tracked.record.observed = Some(SessionObservation {
                at: now,
                source: ObservationSource::StreamJson,
            });
            tracked.record.freshness = Freshness::Fresh;
            self.events
                .push(DeckEvent::SessionUpdated(tracked.record.clone()));
        }
    }

    fn running(&self) -> usize {
        self.sessions
            .values()
            .filter(|tracked| matches!(tracked.slot, Slot::Running { .. }))
            .count()
    }

    /// 止めてよいプロセスのうち、無操作がいちばん長いもの。
    fn longest_idle(&self) -> Option<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, tracked)| matches!(tracked.slot, Slot::Running { busy: false }))
            .min_by_key(|(id, tracked)| (tracked.last_activity.unix_secs(), &id.0))
            .map(|(id, _)| id.clone())
    }

    fn next_queued(&self) -> Option<SessionId> {
        self.sessions
            .iter()
            .filter_map(|(id, tracked)| match tracked.slot {
                Slot::Queued { order, .. } => Some((order, id)),
                _ => None,
            })
            .min_by_key(|(order, _)| *order)
            .map(|(_, id)| id.clone())
    }

    /// もう1つ起こせるように、必要なら無操作のプロセスを止める。止められなければ `false`。
    fn make_room(&mut self) -> bool {
        let Some(max) = self.limits.max_live_processes else {
            return true;
        };
        while self.running() >= max as usize {
            let Some(id) = self.longest_idle() else {
                return false;
            };
            self.stop(&id);
        }
        true
    }

    /// プロセスだけを終わらせる。セッションの状態は、止める前のまま見せる。
    fn stop(&mut self, id: &SessionId) {
        let Some(tracked) = self.sessions.get_mut(id) else {
            return;
        };
        tracked.slot = Slot::Stopped;
        let state = tracked.record.state;
        // 失敗しても中の runtime はプロセスを手放すので、止めたものとして扱う。ただし子孫の停止を確認できない
        // ときは別：実行枠を空けず（無操作の掃除の対象からも外す）、確認できるまで再利用しない。
        if let Err(error) = self.inner.close(id) {
            eprintln!("deck-agent: {id} を止められない: {error}");
            if matches!(error, AgentError::DescendantsRunning)
                && let Some(tracked) = self.sessions.get_mut(id)
            {
                tracked.slot = Slot::Running { busy: true };
                return;
            }
        }
        for mut event in self.inner.drain_events() {
            if let DeckEvent::SessionUpdated(session) = &mut event
                && &session.id == id
                && let Some(tracked) = self.sessions.get_mut(id)
            {
                if session.state == SessionState::Done {
                    session.state = state;
                }
                if session.parent.is_none() {
                    session.parent = tracked.record.parent.clone();
                }
                tracked.record = session.clone();
            }
            self.observe(event);
        }
    }

    /// 委譲の前に、保存済みの経路・実行枠・世代を確かめる。どれかが合わなければ委譲も回収もしない。
    /// 経路の不一致は `wrong_route`、経路が一致しても実行枠・生きた委譲先がない、または世代が
    /// 一致しなければ `stale_generation`（v2.9 §3.1）。
    fn approval_gate(
        &self,
        route: ExecutorRoute,
        session: &SessionId,
        generation: LaunchGeneration,
    ) -> Result<(), ApprovalAnswerErrorKind> {
        let mine = match self.inner.executor_name() {
            crate::CodexAppServerExecutor::NAME => ExecutorRoute::CodexAppServer,
            _ => ExecutorRoute::ClaudeCode,
        };
        if route != mine {
            return Err(ApprovalAnswerErrorKind::WrongRoute);
        }
        let running = matches!(
            self.sessions.get(session).map(|t| &t.slot),
            Some(Slot::Running { .. })
        );
        if !running || self.inner.generation(session) != Some(generation) {
            return Err(ApprovalAnswerErrorKind::StaleGeneration);
        }
        Ok(())
    }

    fn stop_idle(&mut self) {
        let Some(limit) = self.limits.idle_stop_secs else {
            return;
        };
        let now = (self.clock)();
        let idle: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, tracked)| {
                matches!(tracked.slot, Slot::Running { busy: false })
                    && tracked.last_activity.secs_until(now) >= i64::from(limit)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in idle {
            self.stop(&id);
        }
    }

    /// 起こした（か順番待ちにした）セッションを持つ。
    fn track(&mut self, id: SessionId, pid: u32, spec: LaunchSpec, slot: Slot) {
        // 包む runtime の実行役は分からないので、今は Claude Code の記録の形で作る（実行役は Claude Code
        // だけ、#90）。
        let mut record = ClaudeCodeExecutor
            .session(&spec, id.clone(), spec.host_or(&self.host), pid)
            .snapshot();
        let previous = self.sessions.get(&id);
        if record.parent.is_none() {
            record.parent = previous.and_then(|tracked| tracked.record.parent.clone());
        }
        let has_input = spec.prompt.is_some() || matches!(spec.start, StartFrom::Resume(_));
        let tracked = Tracked {
            spec,
            record,
            has_input,
            last_activity: (self.clock)(),
            slot,
        };
        self.sessions.insert(id, tracked);
    }

    fn enqueue(&mut self, mut spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        let id = match &spec.start {
            StartFrom::Resume(id) => id.clone(),
            StartFrom::New | StartFrom::Fork(_) => {
                // 起こす前に記録と紐づけを作るので、ID を先に決める。
                let id = SessionId(new_uuid()?);
                spec.session_id = Some(id.clone());
                id
            }
        };
        let messages = spec
            .prompt
            .take()
            .map(|text| Pending {
                text,
                images: Vec::new(),
            })
            .into_iter()
            .collect();
        let order = self.order();
        self.track(id.clone(), NO_PID, spec, Slot::Queued { order, messages });
        self.announce(&id, SessionState::Queued);
        Ok(StartedSession {
            id,
            pid: NO_PID,
            cli_version: None,
        })
    }

    fn order(&mut self) -> u64 {
        self.next_order += 1;
        self.next_order
    }

    /// 止めたセッションか順番待ちのセッションのプロセスを起こす。
    fn launch(&mut self, id: &SessionId) -> Result<(), AgentError> {
        let Some(tracked) = self.sessions.get(id) else {
            return Err(AgentError::NotOwned(id.clone()));
        };
        let mut spec = tracked.spec.clone();
        spec.prompt = None;
        if tracked.has_input {
            spec.start = StartFrom::Resume(id.clone());
        } else if !matches!(spec.start, StartFrom::Resume(_)) {
            spec.session_id = Some(id.clone());
        }
        let started = self.inner.start(spec)?;
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.slot = Slot::Running { busy: false };
            tracked.last_activity = now;
            tracked.record.state = SessionState::Idle;
            tracked.record.ownership = Ownership::Owned(OwnedProcess { pid: started.pid });
        }
        self.sync();
        Ok(())
    }

    /// 動いているプロセスに発言を渡す。
    fn deliver(
        &mut self,
        id: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        let outcome = self.inner.send_with_images(id, text, images)?;
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.has_input = true;
            tracked.last_activity = now;
            tracked.slot = Slot::Running { busy: true };
        }
        self.sync();
        Ok(outcome)
    }

    /// 順番待ちを、起こせるだけ起こす。
    fn run_queued(&mut self) {
        while let Some(id) = self.next_queued() {
            if !self.make_room() {
                break;
            }
            let messages = match self.sessions.get_mut(&id).map(|tracked| &mut tracked.slot) {
                Some(Slot::Queued { messages, .. }) => std::mem::take(messages),
                _ => Vec::new(),
            };
            if let Err(error) = self.launch(&id) {
                eprintln!("deck-agent: 順番を待っていた {id} を起こせない: {error}");
                self.announce(&id, SessionState::Failed);
                self.sessions.remove(&id);
                continue;
            }
            // 起こしただけで発言がないときも、順番待ちでなくなったことを知らせる。
            if messages.is_empty() {
                self.announce(&id, SessionState::Idle);
            }
            for message in messages {
                if let Err(error) = self.deliver(&id, &message.text, &message.images) {
                    eprintln!("deck-agent: 順番を待っていた {id} に送れない: {error}");
                    break;
                }
            }
        }
    }
}

fn waiting() -> SendOutcome {
    SendOutcome {
        turn_id: None,
        queued: true,
        duplicate: false,
    }
}

impl<R: AgentRuntime> AgentRuntime for ProcessPool<R> {
    /// 順番待ちにしたときの `pid` は 0。
    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        self.sync();
        // 先に待っているものがあれば、追い越さない。
        if self.next_queued().is_some() || !self.make_room() {
            return self.enqueue(spec);
        }
        let started = self.inner.start(spec.clone())?;
        self.track(
            started.id.clone(),
            started.pid,
            spec.clone(),
            Slot::Running {
                busy: spec.prompt.is_some(),
            },
        );
        self.sync();
        Ok(started)
    }

    fn send(&mut self, session: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        self.send_with_images(session, text, &[])
    }

    /// 順番待ちにしたときは、`turn_id` がなく `queued` になる。画像は発言と一緒にためる。
    fn send_with_images(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.sync();
        let pending = || Pending {
            text: text.to_string(),
            images: images.to_vec(),
        };
        let others_waiting = self.next_queued().is_some();
        match self
            .sessions
            .get_mut(session)
            .map(|tracked| &mut tracked.slot)
        {
            Some(Slot::Queued { messages, .. }) => {
                messages.push(pending());
                return Ok(waiting());
            }
            Some(Slot::Stopped) => {
                if others_waiting || !self.make_room() {
                    let order = self.order();
                    if let Some(tracked) = self.sessions.get_mut(session) {
                        tracked.slot = Slot::Queued {
                            order,
                            messages: vec![pending()],
                        };
                    }
                    self.announce(session, SessionState::Queued);
                    return Ok(waiting());
                }
                self.launch(session)?;
            }
            Some(Slot::Running { .. }) | None => {}
        }
        self.deliver(session, text, images)
    }

    fn answer_permission(
        &mut self,
        session: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        self.inner
            .answer_permission(session, request_id, decision)?;
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(session) {
            tracked.last_activity = now;
        }
        Ok(())
    }

    fn answer_approval(
        &mut self,
        answer: ApprovalAnswer,
    ) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError> {
        self.approval_gate(answer.route, &answer.session, answer.generation)
            .map_err(ApprovalAnswerError::not_needed)?;
        let session = answer.session.clone();
        // 委譲後は、結果の型も意味も変えずに伝える。
        let result = self.inner.answer_approval(answer);
        if let Some(tracked) = self.sessions.get_mut(&session) {
            tracked.last_activity = (self.clock)();
        }
        result
    }

    fn expire_approval(
        &mut self,
        expiry: ApprovalExpiry,
    ) -> Result<ApprovalExpiryOutcome, ExpireApprovalError> {
        self.approval_gate(expiry.route, &expiry.session, expiry.generation)
            .map_err(|kind| {
                ExpireApprovalError::not_needed(match kind {
                    ApprovalAnswerErrorKind::WrongRoute => ExpireApprovalErrorKind::WrongRoute,
                    _ => ExpireApprovalErrorKind::StaleGeneration,
                })
            })?;
        let session = expiry.session.clone();
        let result = self.inner.expire_approval(expiry);
        if let Some(tracked) = self.sessions.get_mut(&session) {
            tracked.last_activity = (self.clock)();
        }
        result
    }

    fn generation(&self, session: &SessionId) -> Option<LaunchGeneration> {
        self.inner.generation(session)
    }

    fn approval_fingerprint(&self, session: &SessionId, request_id: &str) -> Option<String> {
        self.inner.approval_fingerprint(session, request_id)
    }

    /// 順番待ちでは、ためた発言を取り消す。止めたセッションには、止めるターンがない。
    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError> {
        match self
            .sessions
            .get_mut(session)
            .map(|tracked| &mut tracked.slot)
        {
            Some(Slot::Queued { messages, .. }) => {
                messages.clear();
                Ok(())
            }
            Some(Slot::Stopped) => Ok(()),
            Some(Slot::Running { .. }) | None => self.inner.interrupt(session),
        }
    }

    fn close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.sync();
        match self.sessions.get(session).map(|tracked| &tracked.slot) {
            Some(Slot::Stopped | Slot::Queued { .. }) => {
                self.announce(session, SessionState::Done);
                self.sessions.remove(session);
                Ok(())
            }
            Some(Slot::Running { .. }) | None => {
                self.inner.close(session)?;
                self.sync();
                self.sessions.remove(session);
                Ok(())
            }
        }
    }

    /// 無操作のプロセスを止め、順番待ちを起こすのも、ここで行う。
    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.sync();
        self.stop_idle();
        self.run_queued();
        std::mem::take(&mut self.events)
    }

    fn drain_spans(&mut self) -> Vec<deck_api::TraceSpan> {
        self.inner.drain_spans()
    }

    /// 動いているセッションと、順番を待っているセッション。
    fn live_sessions(&self) -> Vec<SessionId> {
        let mut live = self.inner.live_sessions();
        live.extend(
            self.sessions
                .iter()
                .filter(|(_, tracked)| matches!(tracked.slot, Slot::Queued { .. }))
                .map(|(id, _)| id.clone()),
        );
        live
    }

    fn executor_name(&self) -> &'static str {
        self.inner.executor_name()
    }

    fn parked_sessions(&self) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, tracked)| matches!(tracked.slot, Slot::Stopped))
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn can_run_now(&self, session: &SessionId) -> bool {
        match self.sessions.get(session).map(|tracked| &tracked.slot) {
            Some(Slot::Running { .. }) => true,
            Some(Slot::Queued { .. }) => false,
            Some(Slot::Stopped) | None => {
                self.next_queued().is_none()
                    && self.limits.max_live_processes.is_none_or(|max| {
                        self.running() < max as usize || self.longest_idle().is_some()
                    })
            }
        }
    }
}
