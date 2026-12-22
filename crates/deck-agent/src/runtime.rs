//! [`AgentRuntime`] の実装。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deck_api::{DeckEvent, HostId, SendOutcome, SessionId, Timestamp, TraceSpan, TurnId};

use crate::{
    AgentError, AgentRuntime, CliChild, CliInput, CliLauncher, CliReader, CliWriter,
    ExecutorSession, ExitProof, ImageInput, LaunchSpec, Observation, PermissionDecision,
    ProcessCliLauncher, ProcessExit, Registration, SessionOutput, StartFrom, StartedSession,
    StopError, StopPort, Supervisor, WRITE_LIMIT, input::InputThread, scope_digest,
    stop_port::NEVER_LAUNCHED,
};

/// 終わらせるときに、stdin を閉じてから kill するまで待つ時間。
const DEFAULT_CLOSE_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);
/// 残った子孫に終了を送れないときに、空になるのを待つ長さ。
const SETTLE_WAIT: Duration = Duration::from_secs(1);

struct Handle<W> {
    pid: u32,
    child: Arc<Mutex<W>>,
    /// 標準入力。書き込みが止まっても監督が進むように、`child` と別に持つ（#773）。
    input: Arc<InputThread>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    reader: JoinHandle<()>,
    /// 停止ポートに登録したときの実行世代。`close` の `retire` が、この世代だけを外すために持つ。
    generation: Option<u64>,
}

/// 実行役の CLI（既定は `claude`）の子プロセスを持つ [`AgentRuntime`]。drop すると、持っているプロセスを
/// 止める。起動は `launcher` の [`CliLauncher::launch`] で行い、セッションの状態（出力の読み方）は
/// 同じ `launcher` の [`CliLauncher::executor`] で作る（#90）。
pub struct ClaudeRuntime<L: CliLauncher = ProcessCliLauncher> {
    launcher: L,
    host: HostId,
    close_grace: Duration,
    sessions: HashMap<SessionId, Handle<L::Writer>>,
    events: Sinks,
    received: Receiver<DeckEvent>,
    spans_received: Receiver<TraceSpan>,
    /// #773：すべての実行の開始時に監督者を登録する停止ポート。付けたときは、登録できない実行を起動しない。
    stop_port: Option<StopPort>,
    /// 試験用：監督者を登録したあと、子を起こす前に呼ぶ（その間に停止が届く場合を作る）。
    #[cfg(test)]
    pub(crate) before_gate: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// 子プロセスを読むスレッドから、出来事と実行の記録を渡す先。
#[derive(Clone)]
struct Sinks {
    events: Sender<DeckEvent>,
    spans: Sender<TraceSpan>,
}

impl<L: CliLauncher> ClaudeRuntime<L>
where
    L::Writer: 'static,
    L::Reader: 'static,
{
    pub fn new(launcher: L, host: HostId) -> Self {
        let (events, received) = mpsc::channel();
        let (spans, spans_received) = mpsc::channel();
        let events = Sinks { events, spans };
        Self {
            launcher,
            host,
            close_grace: DEFAULT_CLOSE_GRACE,
            sessions: HashMap::new(),
            events,
            received,
            spans_received,
            stop_port: None,
            #[cfg(test)]
            before_gate: None,
        }
    }

    /// 停止ポート（#773）に接続する。以後の実行は、開始許可（最初の発言）の前に監督者を登録し、登録できない
    /// ときは子を回収して起動を断る（`bot_pause_stop_registration_failed`）。
    pub fn with_stop_port(mut self, port: StopPort) -> Self {
        self.stop_port = Some(port);
        self
    }

    pub fn with_close_grace(mut self, grace: Duration) -> Self {
        self.close_grace = grace;
        self
    }

    fn handle(&self, session: &SessionId) -> Result<&Handle<L::Writer>, AgentError> {
        self.sessions
            .get(session)
            .ok_or_else(|| AgentError::NotOwned(session.clone()))
    }

    /// 状態を変え、出来事を積んでから、CLI に行を書く。
    fn apply<T>(
        &self,
        session: &SessionId,
        change: impl FnOnce(&mut dyn ExecutorSession) -> Result<(T, SessionOutput), AgentError>,
    ) -> Result<T, AgentError> {
        self.apply_within(session, WRITE_LIMIT, change)
    }

    /// [`Self::apply`] を、書き込みを待つ上限を決めて行う。前の書き込みが届いたか分からない実行では、状態も
    /// 変えずに断る。
    fn apply_within<T>(
        &self,
        session: &SessionId,
        limit: Duration,
        change: impl FnOnce(&mut dyn ExecutorSession) -> Result<(T, SessionOutput), AgentError>,
    ) -> Result<T, AgentError> {
        let handle = self.handle(session)?;
        if handle.input.unknown() {
            return Err(AgentError::InputStuck);
        }
        let (value, replies) = {
            let mut machine = lock(&handle.machine);
            let (value, out) = change(&mut **machine)?;
            emit(&self.events, out.events, out.spans);
            (value, out.replies)
        };
        if let Err(error) = write_lines(&handle.child, &handle.input, replies, limit) {
            // 子プロセスの子が stdout を開いたままだと EOF が来ないので、ここでも終了にする。
            if let AgentError::Exited { code } = error {
                let out = lock(&handle.machine).exit(code, now());
                emit(&self.events, out.events, out.spans);
            }
            return Err(error);
        }
        Ok(value)
    }

    /// 子を終わらせて回収する。直接の子の回収に加え、プロセスグループの全員が消えたことまで確かめた
    /// 結果（実終了の証明）も返す。確かめられなかったときは `None`。
    fn shutdown(&self, handle: Handle<L::Writer>) -> (Result<(), AgentError>, Option<ExitProof>) {
        let busy = {
            let mut machine = lock(&handle.machine);
            machine.set_closing();
            machine.busy() && machine.exit_code().is_none()
        };
        if busy && !handle.input.unknown() {
            // stdin を閉じるだけだと今のターンの終わりを待つので、先に止める。
            let out = new_uuid().map(|id| lock(&handle.machine).interrupt(&id, now()));
            if let Ok(Ok(out)) = out {
                emit(&self.events, out.events, out.spans);
                // 書けなくても、このあと閉じるか止める。
                let _ = write_lines(&handle.child, &handle.input, out.replies, WRITE_LIMIT);
            }
        }
        // ここから先は、だれが直接の子を回収しても、その前に残りの子孫が止まる。
        lock(&handle.child).begin_stop();
        // 閉じるのは頼むだけで、書き込みのスレッドは待たない。猶予を過ぎたら強制終了する。
        handle.input.close();
        let exit = reap(&handle.child, self.close_grace);
        // 子が残した子孫も止めて、グループが空になるまで確かめる。
        let proof = if exit.is_ok() {
            settle_group(&handle.child, self.close_grace)
        } else {
            None
        };
        // 残りの出力を読み終えるのを少し待つ。子プロセスの子が stdout を開いたままのことがあるので、
        // 無期限には待たない。
        let deadline = Instant::now() + self.close_grace;
        while !handle.reader.is_finished() && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        let code = exit.as_ref().ok().and_then(|exit| exit.code);
        let out = lock(&handle.machine).exit(code, now());
        emit(&self.events, out.events, out.spans);
        (exit.map(|_| ()), proof)
    }
}

impl<L: CliLauncher> AgentRuntime for ClaudeRuntime<L>
where
    L::Writer: 'static,
    L::Reader: 'static,
{
    fn start(&mut self, mut spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        let id = match &spec.start {
            StartFrom::Resume(id) => id.clone(),
            StartFrom::New | StartFrom::Fork(_) => match spec.session_id.take() {
                Some(id) => id,
                None => SessionId(new_uuid()?),
            },
        };
        if let Some(handle) = self.sessions.get(&id) {
            if lock(&handle.machine).exit_code().is_none() {
                return Err(AgentError::Spawn(format!("{id} はもう動いている")));
            }
            self.sessions.remove(&id);
        }
        spec.session_id = Some(id.clone());
        // 開始前ゲート（#773）：実行役（CLI の版の問い合わせ・起動）を動かす前に、停止ポートで席を取り、
        // 子のいない監督者を登録する。フェンスが閉じている・ポートが閉じているときは、何も動かさずに断る。
        // 子の起動は、登録の中のゲート（`GatedSupervisor`）のロックの下で、フェンスを確かめてから行う。
        // 登録後に停止の要求が来ても、子の起動前なら「起動しない」で確定し、起動後なら通常の回収になる。
        let (gate, generation) = match &self.stop_port {
            Some(port) => {
                let digest = scope_digest(&[&spec.cwd.to_string_lossy(), &id.0]);
                let reservation = port
                    .reserve_for(&id.0, &digest, spec.started_by, spec.bot_work)
                    .map_err(Refusal::from)?;
                let gate = Arc::new(GatedSupervisor {
                    slot: Mutex::new(Slot::Waiting),
                    events: self.events.clone(),
                    grace: self.close_grace,
                });
                let registration = Registration {
                    execution_id: id.0.clone(),
                    role: format!("{:?}", spec.role).to_ascii_lowercase(),
                    started_by: spec.started_by,
                    bot_work: spec.bot_work,
                    scope_digest: digest,
                    supervision: self.launcher.supervision(),
                    supervisor: Arc::clone(&gate) as Arc<dyn Supervisor>,
                };
                // 子はまだいない。登録できなければ何も起動せずに断る。
                let registered = reservation.activate(registration).map_err(Refusal::from)?;
                (Some(gate), Some(registered.execution_generation))
            }
            None => (None, None),
        };
        #[cfg(test)]
        if let Some(hook) = &self.before_gate {
            hook();
        }
        let (pid, child, input, stdout, machine) = {
            // ゲートのロックを持ったまま、フェンスの確認と起動を行う（停止の要求はこのロックを待つ）。
            let mut slot = gate.as_ref().map(|gate| lock(&gate.slot));
            if let (Some(slot), Some(port)) = (slot.as_mut(), &self.stop_port) {
                let refuse = if !matches!(**slot, Slot::Waiting) {
                    // 停止の要求が、子を起こす前に先に取り消した。
                    Some(Refusal::Fenced)
                } else if !self.launcher.can_hold(&spec) {
                    // 停止状態で起こせない（別の端末・unix でない環境）。最初から動く子を起こすと、
                    // 実行ごとの停止の証拠が取れないまま書込み可能な実行になるので、開始前に断る。
                    Some(Refusal::CannotHold)
                } else if port.is_fenced() {
                    Some(Refusal::Fenced)
                } else {
                    None
                };
                if let Some(refusal) = refuse {
                    // 子は起こしていない。起動しなかったことで確定して外す。
                    **slot = Slot::Cancelled;
                    if let Some(generation) = generation {
                        port.retire(&id.0, generation, NEVER_LAUNCHED);
                    }
                    return Err(refusal.into());
                }
            }
            // 子は停止状態で起こす（実行役のプログラムはまだ動かない）。OS のハンドルとプロセスグループを
            // 持った状態で、監督者を結び付け、フェンスをもう一度確かめてから動かす。
            match self.launcher.launch_held(&spec) {
                Ok(CliChild {
                    pid,
                    stdin: mut writer,
                    stdout,
                }) => {
                    // 取り出せなくても、書くときに「閉じている」になるだけで、監督は続ける。
                    let input = Arc::new(InputThread::new(
                        writer.take_input().unwrap_or_else(|| Box::new(NoInput)),
                    ));
                    let child = Arc::new(Mutex::new(writer));
                    let machine: Arc<Mutex<Box<dyn ExecutorSession>>> =
                        Arc::new(Mutex::new(self.launcher.executor().session(
                            &spec,
                            id.clone(),
                            spec.host_or(&self.host),
                            pid,
                        )));
                    if let (Some(slot), Some(gate), Some(port)) =
                        (slot.as_mut(), gate.as_ref(), &self.stop_port)
                    {
                        let supervisor = Arc::new(ChildSupervisor {
                            child: Arc::clone(&child),
                            input: Arc::clone(&input),
                            machine: Arc::clone(&machine),
                            events: gate.events.clone(),
                            grace: gate.grace,
                        });
                        **slot = Slot::Attached(Arc::clone(&supervisor));
                        // 開始の許可は、ハンドルを持ってフェンスを確かめた同じ排他区間で出す。確認と解放は
                        // フェンスの更新と直列なので、確認のあとに停止が割り込んで解放されることはない。
                        let refused = match port.with_open_fence(|| lock(&child).release()) {
                            Err(error) => Some(Refusal::from(error).into()),
                            Ok(Err(error)) => Some(registration_failed(error)),
                            Ok(Ok(())) => None,
                        };
                        if let Some(refused) = refused {
                            // 子は存在する。止めて回収まで確かめ、確かめられたときだけ登録を外す。
                            let _ = supervisor.terminate_and_reap();
                            let Observation::ExitedAndReaped(proof) = supervisor.observe() else {
                                // 確かめられなければ登録を残し、やり直せる「停止中」ではなく失敗にする。
                                return Err(registration_failed(format!(
                                    "開始を許可しなかった子の回収を確かめられない（{refused}）"
                                )));
                            };
                            if let Some(generation) = generation {
                                port.retire(&id.0, generation, proof);
                            }
                            return Err(refused);
                        }
                    } else {
                        let released = lock(&child).release();
                        if let Err(error) = released {
                            let mut child = lock(&child);
                            let _ = child.kill_group();
                            let _ = child.wait();
                            return Err(error);
                        }
                    }
                    (pid, child, input, stdout, machine)
                }
                Err(error) => {
                    if let (Some(slot), Some(port)) = (slot.as_mut(), &self.stop_port) {
                        match &error {
                            // 子を起こしたあとの失敗は「起動しなかった」ではない。回収が確かめられたときだけ
                            // 登録を外し、確かめられなければ残す（確認が取れるまで Pausing を保つ）。
                            AgentError::LaunchedThenFailed {
                                group,
                                reaped: true,
                                ..
                            } => {
                                let proof = ExitProof {
                                    process_group: group.unwrap_or(0),
                                    descendants_gone: true,
                                    never_launched: false,
                                };
                                **slot = Slot::Settled(proof);
                                if let Some(generation) = generation {
                                    port.retire(&id.0, generation, proof);
                                }
                            }
                            AgentError::LaunchedThenFailed { .. } => {
                                **slot = Slot::Unsettled;
                            }
                            // 子を一度も起こしていない。起動しなかったことで確定して外す。
                            _ => {
                                **slot = Slot::Cancelled;
                                if let Some(generation) = generation {
                                    port.retire(&id.0, generation, NEVER_LAUNCHED);
                                }
                            }
                        }
                    }
                    return Err(error);
                }
            }
        };
        // 起動する CLI の版（#225 の③）。登録後に問い合わせる。読めなくても起動は止めない。
        // 別プロセスで `--version` を動かす問い合わせは、OS の監督（停止の登録）の外で実行役の実行ファイルを
        // 動かすことになるので、停止の監督下では行わない。版は CLI の最初の `init` が知らせる。
        let version = if gate.is_some() {
            None
        } else {
            self.launcher.cli_version(&spec)
        };
        if let Some(version) = &version {
            lock(&machine).note_cli_version(version.clone());
        }
        let started = lock(&machine).started(now());
        emit(&self.events, started.events, started.spans);
        let reader = {
            let child = Arc::clone(&child);
            let input = Arc::clone(&input);
            let machine = Arc::clone(&machine);
            let events = self.events.clone();
            thread::spawn(move || read_loop(stdout, &child, &input, &machine, &events))
        };
        self.sessions.insert(
            id.clone(),
            Handle {
                pid,
                child,
                input,
                machine,
                reader,
                generation,
            },
        );
        if let Some(prompt) = &spec.prompt
            && let Err(error) = self.send(&id, prompt)
        {
            // 最初の発言も読まない子は、穏やかに終わるのを待たずに止める（呼ぶ側が起動の許可を持っている）。
            if error == AgentError::DeliveryUnknown
                && let Ok(handle) = self.handle(&id)
            {
                let _ = lock(&handle.child).kill_group();
            }
            let _ = self.close(&id);
            return Err(error);
        }
        let pid = self.handle(&id)?.pid;
        Ok(StartedSession {
            id,
            pid,
            cli_version: version,
        })
    }

    fn send(&mut self, session: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        self.send_with_images(session, text, &[])
    }

    fn send_with_images(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.send_within(session, text, images, WRITE_LIMIT)
    }

    fn send_within(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
        limit: Duration,
    ) -> Result<SendOutcome, AgentError> {
        let turn = TurnId(new_uuid()?);
        let queued = self.apply_within(session, limit, |machine| {
            machine.send(text, images, turn.clone(), now())
        })?;
        Ok(SendOutcome {
            turn_id: Some(turn),
            queued,
            duplicate: false,
        })
    }

    fn answer_permission(
        &mut self,
        session: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        self.apply(session, |machine| {
            machine
                .answer_permission(request_id, decision, now())
                .map(|out| ((), out))
        })
    }

    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError> {
        let request_id = new_uuid()?;
        self.apply(session, |machine| {
            machine.interrupt(&request_id, now()).map(|out| ((), out))
        })
    }

    fn close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        let handle = self
            .sessions
            .remove(session)
            .ok_or_else(|| AgentError::NotOwned(session.clone()))?;
        let generation = handle.generation;
        let (closed, proof) = self.shutdown(handle);
        // 回収し、プロセスグループの全員が消えたことまで確かめたセッションだけ登録から外す。直接の子が
        // 回収済みなだけでは外さない（未確認のまま残し、停止の確認が子孫まで見る）。
        if closed.is_ok()
            && let (Some(port), Some(proof), Some(generation)) =
                (&self.stop_port, proof, generation)
        {
            port.retire(&session.0, generation, proof);
        }
        closed
    }

    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.received.try_iter().collect()
    }

    fn drain_spans(&mut self) -> Vec<TraceSpan> {
        self.spans_received.try_iter().collect()
    }

    fn live_sessions(&self) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, handle)| lock(&handle.machine).exit_code().is_none())
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn executor_name(&self) -> &'static str {
        self.launcher.executor().name()
    }

    fn mark_bot_work(&mut self, session: &SessionId) -> Result<(), AgentError> {
        let handle = self.handle(session)?;
        if let (Some(port), Some(generation)) = (&self.stop_port, handle.generation)
            && !port.mark_bot_work(&session.0, generation)
        {
            // 登録がないのは、終わりを確かめて外したあと。
            return Err(AgentError::NotOwned(session.clone()));
        }
        Ok(())
    }

    fn write_unknown(&self, session: &SessionId) -> bool {
        self.sessions
            .get(session)
            .is_some_and(|handle| handle.input.unknown())
    }

    fn is_fenced(&self) -> bool {
        self.stop_port.as_ref().is_some_and(StopPort::is_fenced)
    }
}

/// 停止の監督下で、実行の開始を断った理由。再開すればやり直せる `Fenced` だけを、ほかの失敗と分けて返す。
enum Refusal {
    /// 停止のフェンスが閉じている（停止の要求が、起動の前に取り消した場合を含む）。
    Fenced,
    /// 起動先が、開始の許可まで子を止めておけない。
    CannotHold,
    /// 停止ポートが閉じている。
    Closed,
    /// 予約・登録ができない。
    NotRegistered(String),
}

impl From<StopError> for Refusal {
    fn from(error: StopError) -> Self {
        match error {
            StopError::Fenced => Refusal::Fenced,
            StopError::Closed => Refusal::Closed,
            StopError::NotRegistered(reason) | StopError::Mismatch(reason) => {
                Refusal::NotRegistered(reason)
            }
            StopError::Timeout => Refusal::NotRegistered("期限を過ぎた".into()),
        }
    }
}

impl From<Refusal> for AgentError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Fenced => AgentError::Fenced,
            Refusal::CannotHold => registration_failed("この起動先は開始の許可まで止めておけない"),
            Refusal::Closed => registration_failed("停止ポートが閉じている"),
            Refusal::NotRegistered(reason) => registration_failed(reason),
        }
    }
}

fn registration_failed(reason: impl std::fmt::Display) -> AgentError {
    AgentError::Spawn(format!("bot_pause_stop_registration_failed: {reason}"))
}

enum Slot<W> {
    /// 登録済みで、子はまだ起こしていない。
    Waiting,
    /// 起動前に取り消した（停止の要求、フェンス、子を起こす前の失敗）。以後も子は起こさない。
    Cancelled,
    /// 子を起こしたあとに失敗し、止めて子孫まで回収を確かめた。
    Settled(ExitProof),
    /// 子を起こしたあとに失敗し、回収を確かめられていない。確認が取れるまで終了とは言わない。
    Unsettled,
    /// 子を起こして、監督者を結び付けた。
    Attached(Arc<ChildSupervisor<W>>),
}

/// 子を起こす前に登録する監督者（開始前ゲート）。起動前に停止の要求が来たら「起動しない」で確定し、
/// 起動後なら子の監督者へ委ねる。
struct GatedSupervisor<W> {
    slot: Mutex<Slot<W>>,
    events: Sinks,
    grace: Duration,
}

impl<W> GatedSupervisor<W> {
    fn attached(&self) -> Option<Arc<ChildSupervisor<W>>> {
        match &*lock(&self.slot) {
            Slot::Attached(child) => Some(Arc::clone(child)),
            _ => None,
        }
    }
}

impl<W: CliWriter + 'static> Supervisor for GatedSupervisor<W> {
    fn interrupt(&self) -> Result<(), String> {
        match self.attached() {
            Some(child) => child.interrupt(),
            None => Err("子がまだ起動していない".into()),
        }
    }

    fn terminate_and_reap(&self) -> Result<(), String> {
        {
            let mut slot = lock(&self.slot);
            if matches!(*slot, Slot::Waiting) {
                *slot = Slot::Cancelled;
            }
        }
        match self.attached() {
            Some(child) => child.terminate_and_reap(),
            None => Ok(()),
        }
    }

    fn observe(&self) -> Observation {
        match &*lock(&self.slot) {
            Slot::Attached(child) => {
                let child = Arc::clone(child);
                child.observe()
            }
            Slot::Cancelled => Observation::ExitedAndReaped(NEVER_LAUNCHED),
            Slot::Settled(proof) => Observation::ExitedAndReaped(*proof),
            Slot::Waiting | Slot::Unsettled => Observation::Alive,
        }
    }
}

/// 子プロセスの OS ハンドル（`kill`／`wait`）を持つ監督者。runtime の Mutex も書き込みのスレッドも通らず、
/// セッションごとの Arc だけで動く。
struct ChildSupervisor<W> {
    child: Arc<Mutex<W>>,
    input: Arc<InputThread>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    events: Sinks,
    grace: Duration,
}

impl<W: CliWriter + 'static> Supervisor for ChildSupervisor<W> {
    fn interrupt(&self) -> Result<(), String> {
        if self.input.unknown() {
            return Err(AgentError::InputStuck.to_string());
        }
        let request_id = new_uuid().map_err(|e| e.to_string())?;
        let out = {
            let mut machine = lock(&self.machine);
            machine
                .interrupt(&request_id, now())
                .map_err(|e| e.to_string())?
        };
        emit(&self.events, out.events, out.spans);
        write_lines(&self.child, &self.input, out.replies, WRITE_LIMIT).map_err(|e| e.to_string())
    }

    fn terminate_and_reap(&self) -> Result<(), String> {
        {
            let mut child = lock(&self.child);
            // 直接の子を回収する前に、実行の全員を止める（回収したあとは、グループの番号を使えない）。
            // 失敗しても、終わったかは下の回収と空の確認で決める。
            let _ = child.kill_group();
        }
        self.input.close();
        reap(&self.child, self.grace).map_err(|e| e.to_string())?;
        // 直接の子の回収だけでは終わりにしない。子孫を含むグループが空になるまで確かめる。
        settle_group(&self.child, self.grace)
            .map(|_| ())
            .ok_or_else(|| "子孫まで止められたかを確かめられない".to_string())
    }

    fn observe(&self) -> Observation {
        let mut child = lock(&self.child);
        if !matches!(child.try_wait(), Ok(Some(_))) {
            return Observation::Alive;
        }
        // 直接の子が回収済みでも、グループの ID と、子孫を含む消滅の確認がそろうまで「終了」にしない。
        match (child.process_group(), child.group_empty()) {
            (Some(process_group), Some(true)) => Observation::ExitedAndReaped(ExitProof {
                process_group,
                descendants_gone: true,
                never_launched: false,
            }),
            _ => Observation::Alive,
        }
    }
}

impl<L: CliLauncher> Drop for ClaudeRuntime<L> {
    fn drop(&mut self) {
        for (_, handle) in self.sessions.drain() {
            let mut child = lock(&handle.child);
            // drop では失敗を返せない。止めて回収するところまで行う。
            let _ = child.kill_group();
            let _ = child.wait();
        }
    }
}

/// スレッドが panic しても、ほかのセッションの操作と後始末は続ける。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn emit(sinks: &Sinks, new: Vec<DeckEvent>, spans: Vec<TraceSpan>) {
    // 受け手は ClaudeRuntime が持つ。drop したあとの出来事と記録は捨ててよい。
    for event in new {
        let _ = sinks.events.send(event);
    }
    for span in spans {
        let _ = sinks.spans.send(span);
    }
}

/// 行を書き込みのスレッドに頼む。終わっている子には書かず、その終わり方を返す。
fn write_lines<W: CliWriter>(
    child: &Mutex<W>,
    input: &InputThread,
    lines: Vec<String>,
    limit: Duration,
) -> Result<(), AgentError> {
    if lines.is_empty() {
        return Ok(());
    }
    if let Some(exit) = lock(child).try_wait()? {
        return Err(AgentError::Exited { code: exit.code });
    }
    input.write(lines, limit)
}

/// 標準入力を取り出せなかった子。
struct NoInput;

impl CliInput for NoInput {
    fn write_line(&mut self, _: &str) -> Result<(), AgentError> {
        Err(AgentError::Io("stdin は閉じている".into()))
    }
}

/// プロセスグループの全員（子孫を含む）を止め、空になるまで `grace` 待つ。空と確かめられたときだけ証明を返す
/// （グループを持たない子や、確かめられない子は `None`）。直接の子の回収のあとに呼ぶ。待つ間はロックを持たない。
fn settle_group<W: CliWriter>(child: &Mutex<W>, grace: Duration) -> Option<ExitProof> {
    let process_group = lock(child).process_group()?;
    let started = Instant::now();
    let deadline = started + grace;
    loop {
        match lock(child).group_empty() {
            Some(true) => {
                return Some(ExitProof {
                    process_group,
                    descendants_gone: true,
                    never_launched: false,
                });
            }
            None => return None,
            Some(false) => {}
        }
        if Instant::now() >= deadline {
            return None;
        }
        // 残りに送る手段がなければ、先に送った終了が効くのを少し待つだけにする。
        if lock(child).kill_group().is_err() && started.elapsed() >= SETTLE_WAIT {
            return None;
        }
        thread::sleep(POLL);
    }
}

/// 終わりを待って回収する。`grace` を過ぎたら kill する。待つ間はロックを持たない。
fn reap<W: CliWriter>(child: &Mutex<W>, grace: Duration) -> Result<ProcessExit, AgentError> {
    let deadline = Instant::now() + grace;
    loop {
        if let Some(exit) = lock(child).try_wait()? {
            return Ok(exit);
        }
        if Instant::now() >= deadline {
            let mut child = lock(child);
            child.kill_group()?;
            return child.wait();
        }
        thread::sleep(POLL);
    }
}

fn read_loop<R: CliReader, W: CliWriter>(
    mut stdout: R,
    child: &Mutex<W>,
    input: &InputThread,
    machine: &Mutex<Box<dyn ExecutorSession>>,
    events: &Sinks,
) {
    loop {
        match stdout.read_line() {
            Ok(Some(line)) => {
                let replies = {
                    let mut machine = lock(machine);
                    let out = machine.line(&line, now());
                    emit(events, out.events, out.spans);
                    out.replies
                };
                // 書けないのはプロセスが終わったときで、このあと stdout も閉じる。
                if let Err(error) = write_lines(child, input, replies, WRITE_LIMIT) {
                    eprintln!("deck-agent: CLI への応答を書けない: {error}");
                }
            }
            Ok(None) => break,
            Err(error) => {
                eprintln!("deck-agent: stdout を読めない: {error}");
                break;
            }
        }
    }
    let exit = reap(child, DEFAULT_CLOSE_GRACE);
    let code = exit.ok().and_then(|exit| exit.code);
    let out = lock(machine).exit(code, now());
    emit(events, out.events, out.spans);
}

/// スパンの時刻に使う UNIX 時刻のミリ秒。
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn now() -> Timestamp {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    Timestamp::from_unix_secs(secs).expect("OS の時計は RFC 3339 の範囲内")
}

/// 新しいセッションの ID。起動の前に ID を決めて保存したい呼び出し側（起動元の記録、#773）が使う。
pub fn new_session_id() -> Result<SessionId, AgentError> {
    new_uuid().map(SessionId)
}

/// 乱数の UUID（v4）。`claude --session-id` は UUID だけを受ける。
pub(crate) fn new_uuid() -> Result<String, AgentError> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| AgentError::Io(format!("/dev/urandom: {error}")))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    struct NoChild;
    impl CliWriter for NoChild {
        fn take_input(&mut self) -> Option<Box<dyn CliInput>> {
            None
        }
        fn kill(&mut self) -> Result<(), crate::AgentError> {
            Ok(())
        }
        fn try_wait(&mut self) -> Result<Option<ProcessExit>, crate::AgentError> {
            Ok(None)
        }
        fn wait(&mut self) -> Result<ProcessExit, crate::AgentError> {
            Ok(ProcessExit { code: None })
        }
    }

    fn gate() -> GatedSupervisor<NoChild> {
        let (events, _spans) = mpsc::channel();
        let (spans, _rx) = mpsc::channel();
        GatedSupervisor {
            slot: Mutex::new(Slot::Waiting),
            events: Sinks { events, spans },
            grace: Duration::from_millis(10),
        }
    }

    #[test]
    fn a_stop_before_the_launch_cancels_it_and_proves_nothing_was_started() {
        let gate = gate();
        // 子がいない間は、実終了の証拠にしない（これから起動するかもしれない）。
        assert_eq!(gate.observe(), Observation::Alive);
        gate.terminate_and_reap().unwrap();
        // 取り消したあとは「起動しなかった」で確定する。起動の側は Waiting でなければ起こさない。
        assert!(matches!(*lock(&gate.slot), Slot::Cancelled));
        assert_eq!(gate.observe(), Observation::ExitedAndReaped(NEVER_LAUNCHED));
    }

    /// 偽の cgroup で動く、本物の子プロセスの runtime と停止ポート。
    #[cfg(target_os = "linux")]
    struct Cells {
        _dir: crate::testing::TempDir,
        fake: Arc<crate::testing::FakeCgroup>,
        runtime: ClaudeRuntime,
        port: StopPort,
        spec: LaunchSpec,
    }

    #[cfg(target_os = "linux")]
    fn cells() -> Cells {
        let dir = crate::testing::TempDir::new();
        let fake = crate::testing::FakeCgroup::new();
        // 入力が閉じるまで待つ子。
        let launcher = ProcessCliLauncher::default()
            .with_program("/bin/cat")
            .with_exec_cgroup(&fake.ready());
        let port = StopPort::new(1);
        let mut spec = LaunchSpec::work(dir.path());
        spec.session_id = Some(SessionId("s1".into()));
        Cells {
            runtime: ClaudeRuntime::new(launcher, HostId("h".into()))
                .with_stop_port(port.clone())
                .with_close_grace(Duration::from_millis(300)),
            _dir: dir,
            fake,
            port,
            spec,
        }
    }

    #[cfg(target_os = "linux")]
    fn ask(port: &StopPort, op: crate::StopOp) -> crate::BotStopEvidence {
        let (registered, _, digest) = port.known().pop().unwrap();
        port.request(
            crate::BotStopRequest {
                request_id: "r".into(),
                stop_generation: 1,
                execution_id: registered.execution_id,
                execution_generation: registered.execution_generation,
                service_boot: registered.service_boot,
                scope_digest: digest,
                op,
            },
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap()
    }

    /// 本物の runtime・ゲート・停止ポートを通して、実行単位の監督の方式が証拠まで届く。中に1つでも残っていれば、
    /// 直接の子が終わっていても証拠にならない。
    #[cfg(target_os = "linux")]
    #[test]
    fn execution_unit_evidence_reaches_the_port_only_when_the_cgroup_is_empty() {
        let mut c = cells();
        c.runtime.start(c.spec.clone()).unwrap();
        let root = std::fs::read_dir(c.fake.at(crate::testing::FAKE_UNIT))
            .unwrap()
            .flatten()
            .find(|e| e.path().is_dir())
            .unwrap()
            .path();
        let events = root.join("e-1/cgroup.events");
        assert!(!ask(&c.port, crate::StopOp::CapabilityCheck).proves_no_write());
        // 直接の子は終わったが、子孫が残っている。
        let left = ask(&c.port, crate::StopOp::Terminate);
        assert_eq!(left.result, crate::StopResult::Unknown, "{left:?}");
        // 読めない間も証拠にしない。
        std::fs::write(&events, "?").unwrap();
        assert!(!ask(&c.port, crate::StopOp::CapabilityCheck).proves_no_write());
        std::fs::write(&events, "populated 0\n").unwrap();
        let done = ask(&c.port, crate::StopOp::CapabilityCheck);
        assert_eq!(done.supervision, crate::Supervision::ExecutionUnit);
        assert!(done.proves_no_write(), "{done:?}");
    }

    /// cgroup への移動や再開に失敗し、同時に停止の要求が来ても、止まらずに終わる。起動は断られ、確かめられた
    /// 分だけが証拠になる。
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_move_racing_with_a_stop_ends_and_leaves_no_run() {
        use std::sync::atomic::Ordering;
        for _ in 0..5 {
            let mut c = cells();
            c.fake.stray.store(true, Ordering::SeqCst);
            let port = c.port.clone();
            let (sender, begun) = mpsc::channel();
            c.runtime.before_gate = Some(Arc::new(move || {
                let _ = sender.send(());
            }));
            let started = Instant::now();
            let stop = thread::spawn(move || {
                begun.recv().unwrap();
                port.set_fence(true);
                ask(&port, crate::StopOp::Terminate)
            });
            assert!(c.runtime.start(c.spec.clone()).is_err());
            let evidence = stop.join().unwrap();
            assert!(started.elapsed() < Duration::from_secs(8));
            // 入れられなかった子は、止めて回収したことを確かめてから外す。
            assert!(evidence.proves_no_write(), "{evidence:?}");
            assert!(c.port.unproven().is_empty());
        }
    }
}
