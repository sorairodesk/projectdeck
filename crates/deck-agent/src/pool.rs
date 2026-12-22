//! 同時に動かすプロセスの数を抑え、無操作のプロセスを止める [`AgentRuntime`]。
//!
//! [`ProcessPool`] は別の [`AgentRuntime`] を包む。呼ぶ側から見たセッションは、次の3つのどれかになる。
//!
//! - 動いている：中の runtime がプロセスを持つ。
//! - 止めた：無操作か上限で、プロセスだけを終わらせた。状態は止める前のまま見せ、次の送信で
//!   `--resume` する。
//! - 順番待ち：上限に達していて止められるプロセスがない。発言をためておき、空いたら起こして送る。
//!
//! 処理中と、権限の確認を待っているプロセスは止めない。ターンが終わっていても、裏の作業（コマンド、
//! サブエージェント）が動いているプロセスは止めない（#807。止めると裏の作業が失われる。上限に届いて
//! 順番待ちが5分続いたときだけ、最後のターンから30分を過ぎたものを止める）。無操作の時間は、
//! 裏の作業が終わってから数える。止めたセッションと順番待ちはメモリにだけ持つので、サービスを再起動すると、
//! 順番待ちの発言は失われる。

use std::collections::HashMap;

use deck_api::{
    AgentSession, DeckEvent, Freshness, HostId, ObservationSource, OwnedProcess, Ownership,
    SendOutcome, SessionId, SessionObservation, SessionState, Timestamp,
};

use crate::runtime::{new_uuid, now};
use crate::{
    AgentError, AgentRuntime, ClaudeCodeExecutor, Executor, ImageInput, LaunchSpec,
    PermissionDecision, StartFrom, StartedSession,
};

/// まだ起こしていないプロセスの pid。
const NO_PID: u32 = 0;

/// 1回に止める、無操作のプロセスの数。終わりを待つ間は呼ぶ側も待つので、残りは次の回に止める。
const STOP_AT_ONCE: usize = 1;

/// [`AgentRuntime::park`] が、待機になってから止めるまで待つ秒数。CLI は `result` のあとに待機を知らせる
/// ので、その間に渡した発言や、裏の作業の終わりで始まる続きのターンを、止めて失わないようにする。
const PARK_GRACE_SECS: i64 = 30;

/// 裏の作業を置き忘れと見るまでの、最後のターンからの秒数（30分）。[`PoolLimits::max_live_processes`] に
/// 届いて、順番待ちが [`LEFTOVER_WAIT_SECS`] 秒続いたときだけ使う。
const LEFTOVER_SECS: i64 = 30 * 60;

/// 置き忘れの裏の作業を止めるまでに、順番待ちが続いた秒数（5分）。ほかのターンがすぐ終わって場所が空く
/// ときに、長いビルドを止めないようにするため。
const LEFTOVER_WAIT_SECS: i64 = 5 * 60;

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
    /// 無操作の時間を数え始める時刻。裏の作業が動いている間は進める。
    last_activity: Timestamp,
    /// 最後のターンが終わった時刻。裏の作業では進めない。
    turn_ended: Timestamp,
    slot: Slot,
}

enum Slot {
    Running {
        busy: bool,
    },
    Stopped,
    Queued {
        order: u64,
        /// 待ち始めた時刻。
        since: Timestamp,
        messages: Vec<Pending>,
    },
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
        // 裏の作業が動いている間は、無操作の時間を進めない。終わった知らせで続きのターンが始まる前に、
        // 止めないようにするため。
        let now = (self.clock)();
        for id in self.inner.background_sessions() {
            if let Some(tracked) = self.sessions.get_mut(&id) {
                tracked.last_activity = now;
            }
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
                        tracked.turn_ended = now;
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

    /// 止めてよいプロセス。ターンの途中でなく、裏の作業も動いていないもの。
    fn stoppable(&self) -> impl Iterator<Item = (&SessionId, &Tracked)> {
        let background = self.inner.background_sessions();
        self.sessions.iter().filter(move |(id, tracked)| {
            matches!(tracked.slot, Slot::Running { busy: false }) && !background.contains(id)
        })
    }

    /// 止めてよいプロセスのうち、無操作がいちばん長いもの。
    fn longest_idle(&self) -> Option<SessionId> {
        self.stoppable()
            .min_by_key(|(id, tracked)| (tracked.last_activity.unix_secs(), &id.0))
            .map(|(id, _)| id.clone())
    }

    /// `waiting` が [`LEFTOVER_WAIT_SECS`] 秒待っても場所が空かないとき、置き忘れの裏の作業を持つプロセスを
    /// 1つ止める。最後のターンから [`LEFTOVER_SECS`] 秒を過ぎたものだけを、古い順に選ぶ。裏の作業が失われた
    /// ことが分かるよう、その会話は「中断」にして見せる。止めたら `true`。
    fn stop_leftover(&mut self, waiting: &SessionId) -> bool {
        let now = (self.clock)();
        let waited = self.sessions.get(waiting).is_some_and(|tracked| {
            matches!(tracked.slot, Slot::Queued { since, .. }
                if since.secs_until(now) >= LEFTOVER_WAIT_SECS)
        });
        let oldest = self
            .sessions
            .iter()
            .filter(|(_, tracked)| {
                matches!(tracked.slot, Slot::Running { busy: false })
                    && tracked.turn_ended.secs_until(now) >= LEFTOVER_SECS
            })
            .min_by_key(|(id, tracked)| (tracked.turn_ended.unix_secs(), &id.0))
            .map(|(id, _)| id.clone());
        let Some(id) = oldest.filter(|_| waited) else {
            return false;
        };
        eprintln!(
            "deck-agent: 上限に届いて {waiting} が待っているので、裏の作業が残ったままの {id} を止める"
        );
        self.stop(&id);
        self.announce(&id, SessionState::Interrupted);
        true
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
        // 失敗しても中の runtime はプロセスを手放すので、止めたものとして扱う。
        if let Err(error) = self.inner.close(id) {
            eprintln!("deck-agent: {id} を止められない: {error}");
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

    fn stop_idle(&mut self) {
        let Some(limit) = self.limits.idle_stop_secs else {
            return;
        };
        let now = (self.clock)();
        let idle: Vec<SessionId> = self
            .stoppable()
            .filter(|(_, tracked)| tracked.last_activity.secs_until(now) >= i64::from(limit))
            .map(|(id, _)| id.clone())
            .take(STOP_AT_ONCE)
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
            turn_ended: (self.clock)(),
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
        let slot = Slot::Queued {
            order: self.order(),
            since: (self.clock)(),
            messages,
        };
        self.track(id.clone(), NO_PID, spec, slot);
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
                if self.stop_leftover(&id) {
                    continue;
                }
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
                    let since = (self.clock)();
                    if let Some(tracked) = self.sessions.get_mut(session) {
                        tracked.slot = Slot::Queued {
                            order,
                            since,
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

    fn background_sessions(&self) -> Vec<SessionId> {
        self.inner.background_sessions()
    }

    /// 待機しているプロセスを、[`PoolLimits::idle_stop_secs`] を待たずに止める。待機になって
    /// [`PARK_GRACE_SECS`] 秒の間は止めない。
    fn park(&mut self, session: &SessionId) -> bool {
        self.sync();
        let now = (self.clock)();
        let stoppable = self.stoppable().any(|(id, tracked)| {
            id == session && tracked.last_activity.secs_until(now) >= PARK_GRACE_SECS
        });
        if stoppable {
            self.stop(session);
        }
        stoppable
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
