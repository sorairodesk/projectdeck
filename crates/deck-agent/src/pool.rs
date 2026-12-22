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
    AgentError, AgentRuntime, ClaudeCodeExecutor, Executor, ImageInput, LaunchSpec,
    PermissionDecision, StartFrom, StartedSession,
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

    /// 止めてよいプロセスのうち、無操作がいちばん長いもの。届いたか分からない書き込みが残る実行は止めない
    /// （#773）。
    fn longest_idle(&self) -> Option<SessionId> {
        self.sessions
            .iter()
            .filter(|(id, tracked)| {
                matches!(tracked.slot, Slot::Running { busy: false })
                    && !self.inner.write_unknown(id)
            })
            .min_by_key(|(id, tracked)| (tracked.last_activity.unix_secs(), &id.0))
            .map(|(id, _)| id.clone())
    }

    /// 順番を待っているセッションを、順番どおりに並べる。
    fn queued(&self) -> Vec<SessionId> {
        let mut waiting: Vec<(u64, &SessionId)> = self
            .sessions
            .iter()
            .filter_map(|(id, tracked)| match tracked.slot {
                Slot::Queued { order, .. } => Some((order, id)),
                _ => None,
            })
            .collect();
        waiting.sort_by_key(|(order, _)| *order);
        waiting.into_iter().map(|(_, id)| id.clone()).collect()
    }

    fn any_queued(&self) -> bool {
        self.sessions
            .values()
            .any(|tracked| matches!(tracked.slot, Slot::Queued { .. }))
    }

    /// もう1つ起こせるように、必要なら無操作のプロセスを止める。止められなければ `false`。起こせない実行の
    /// ために待機中のプロセスを止めないよう、フェンスが開いていると確かめてから呼ぶ（#773）。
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
            .sessions
            .iter()
            .filter(|(id, tracked)| {
                matches!(tracked.slot, Slot::Running { busy: false })
                    && !self.inner.write_unknown(id)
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
                // 起こす前に記録と紐づけを作るので、ID を先に決める。呼び出し側が先に決めていれば（起動元を
                // 起動前に保存するため、#773）それを使う。
                let id = match spec.session_id.take() {
                    Some(id) => id,
                    None => SessionId(new_uuid()?),
                };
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
        let sent = self.inner.send_with_images(id, text, images);
        // 届いたか分からないときも、届いていれば会話は残り、ターンが動いている。
        let outcome = match sent {
            Ok(outcome) => Ok(outcome),
            Err(AgentError::DeliveryUnknown) => Err(AgentError::DeliveryUnknown),
            Err(error) => return Err(error),
        };
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.has_input = true;
            tracked.last_activity = now;
            tracked.slot = Slot::Running { busy: true };
        }
        self.sync();
        outcome
    }

    /// 順番待ちを、起こせるだけ起こす。同じ候補は1回の処理で1度だけ試す。bot の一時停止中（#773）は何も
    /// 起こさず、発言も順番もそのまま残して、再開したあとの回に任せる。
    fn run_queued(&mut self) {
        for id in self.queued() {
            if self.inner.is_fenced() || !self.make_room() {
                break;
            }
            let messages = match self.sessions.get_mut(&id).map(|tracked| &mut tracked.slot) {
                Some(Slot::Queued { messages, .. }) => std::mem::take(messages),
                _ => continue,
            };
            match self.launch(&id) {
                Ok(()) => {}
                // 確かめたあとにフェンスが閉じた。起こしていないので、発言を元の並びで戻して待たせておく
                // （枠は順番待ちのままなので、順番の値は変わっていない）。
                Err(AgentError::Fenced) => {
                    if let Some(Tracked {
                        slot: Slot::Queued { messages: held, .. },
                        ..
                    }) = self.sessions.get_mut(&id)
                    {
                        *held = messages;
                    }
                    break;
                }
                Err(error) => {
                    eprintln!("deck-agent: 順番を待っていた {id} を起こせない: {error}");
                    self.announce(&id, SessionState::Failed);
                    self.sessions.remove(&id);
                    continue;
                }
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
        if self.inner.is_fenced() {
            return Err(AgentError::Fenced);
        }
        // 先に待っているものがあれば、追い越さない。
        if self.any_queued() || !self.make_room() {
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
        let others_waiting = self.any_queued();
        let fenced = self.inner.is_fenced();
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
                if fenced {
                    return Err(AgentError::Fenced);
                }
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

    fn write_unknown(&self, session: &SessionId) -> bool {
        self.inner.write_unknown(session)
    }

    fn is_fenced(&self) -> bool {
        self.inner.is_fenced()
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
            Some(Slot::Running { .. }) => !self.inner.write_unknown(session),
            Some(Slot::Queued { .. }) => false,
            Some(Slot::Stopped) | None => {
                !self.any_queued()
                    && self.limits.max_live_processes.is_none_or(|max| {
                        self.running() < max as usize || self.longest_idle().is_some()
                    })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::fake::{FakeCliLauncher, FakeCliWriter};
    use crate::{
        BotStopRequest, ClaudeRuntime, CliChild, CliLauncher, CliReader, StopOp, StopPort,
    };

    /// 起こした子が、手放すまで終わらず何も出さない起動役。
    #[derive(Clone, Default)]
    struct Quiet(Arc<(FakeCliLauncher, Mutex<Vec<Sender<()>>>)>);

    struct Silent(Receiver<()>);

    impl CliReader for Silent {
        fn read_line(&mut self) -> Result<Option<String>, AgentError> {
            let _ = self.0.recv();
            Ok(None)
        }
    }

    impl CliLauncher for Quiet {
        type Writer = FakeCliWriter;
        type Reader = Silent;

        fn executor(&self) -> &dyn Executor {
            &ClaudeCodeExecutor
        }

        fn launch(&self, spec: &LaunchSpec) -> Result<CliChild<FakeCliWriter, Silent>, AgentError> {
            let (launcher, open) = &*self.0;
            launcher.scripts.lock().unwrap().push_back(Vec::new());
            let child = launcher.launch(spec)?;
            let (sender, receiver) = channel();
            open.lock().unwrap().push(sender);
            Ok(CliChild {
                pid: child.pid,
                stdin: child.stdin,
                stdout: Silent(receiver),
            })
        }
    }

    impl Quiet {
        /// 起こした子ごとの、受け取った発言。
        fn said(&self) -> Vec<Vec<String>> {
            let written = self.0.0.written.lock().unwrap();
            let lines = |w: &Arc<Mutex<Vec<String>>>| {
                w.lock()
                    .unwrap()
                    .iter()
                    .filter_map(|line| {
                        let line: serde_json::Value = serde_json::from_str(line).unwrap();
                        line["message"]["content"].as_str().map(str::to_owned)
                    })
                    .collect()
            };
            written.iter().map(lines).collect()
        }
    }

    fn chat(prompt: &str) -> LaunchSpec {
        let mut spec = LaunchSpec::chat("/work");
        spec.prompt = Some(prompt.into());
        spec
    }

    fn states(pool: &ProcessPool<ClaudeRuntime<Quiet>>, id: &SessionId) -> SessionState {
        pool.sessions[id].record.state
    }

    /// 監督者を登録してから子を起こすまでの間に停止が届いても（フェンスが閉じる、停止の要求が先に取り消す、の
    /// どちらでも）、待たせていた発言は失われず、元の順番のまま待つ。再開したあとに、元の順で1回だけ届く。
    #[test]
    fn a_stop_between_the_registration_and_the_child_keeps_the_queued_messages_in_order() {
        type Stop = fn(&StopPort);
        let fence: Stop = |port| port.set_fence(true);
        let cancel: Stop = |port| {
            let (registered, _, digest) = port
                .registered()
                .into_iter()
                .max_by_key(|(r, _, _)| r.execution_id == "b")
                .unwrap();
            assert_eq!(registered.execution_id, "b");
            port.request(
                BotStopRequest {
                    request_id: "r1".into(),
                    stop_generation: 1,
                    execution_id: registered.execution_id,
                    execution_generation: registered.execution_generation,
                    service_boot: registered.service_boot,
                    scope_digest: digest,
                    op: StopOp::Terminate,
                },
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
        };
        for stop in [fence, cancel] {
            let launcher = Quiet::default();
            let port = StopPort::new(1);
            let runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
                .with_stop_port(port.clone())
                .with_close_grace(Duration::from_millis(10));
            let limits = PoolLimits {
                max_live_processes: Some(1),
                idle_stop_secs: None,
            };
            let mut pool = ProcessPool::new(runtime, limits, HostId("host".into()));
            let first = pool.start(chat("a1")).unwrap().id;
            let mut second = chat("b1");
            second.session_id = Some(SessionId("b".into()));
            let second = pool.start(second).unwrap().id;
            let third = pool.start(chat("c1")).unwrap().id;
            pool.send(&second, "b2").unwrap();
            assert_eq!(launcher.said(), [["a1"]]);

            // 枠が空いて、順番の先頭を起こす途中で停止が届く。
            let hit = Arc::new(Mutex::new(0));
            pool.inner.before_gate = Some({
                let (port, hit) = (port.clone(), Arc::clone(&hit));
                Arc::new(move || {
                    *hit.lock().unwrap() += 1;
                    stop(&port);
                })
            });
            pool.close(&first).unwrap();
            let events = pool.drain_events();
            assert_eq!(*hit.lock().unwrap(), 1, "同じ回で何度も試した");
            assert_eq!(launcher.said().len(), 1, "子を起こした");
            for id in [&second, &third] {
                assert_eq!(states(&pool, id), SessionState::Queued);
            }
            assert_eq!(pool.queued(), [second.clone(), third.clone()]);
            assert!(
                !events.iter().any(|event| matches!(
                    event,
                    DeckEvent::SessionUpdated(s) if s.state == SessionState::Failed
                )),
                "{events:?}"
            );

            // 再開したあとの回で、元の順に1回だけ届く。
            pool.inner.before_gate = None;
            port.set_fence(false);
            pool.drain_events();
            pool.drain_events();
            assert_eq!(launcher.said(), [vec!["a1"], vec!["b1", "b2"]]);
            pool.close(&second).unwrap();
            pool.drain_events();
            assert_eq!(launcher.said(), [vec!["a1"], vec!["b1", "b2"], vec!["c1"]]);
        }
    }
}
