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
    AgentError, AgentRuntime, CliChild, CliLauncher, CliReader, CliWriter, ExecutorSession,
    ExitProof, ImageInput, LaunchSpec, Observation, PermissionDecision, ProcessCliLauncher,
    ProcessExit, Registration, SessionOutput, StartFrom, StartedSession, StopPort, Supervisor,
    scope_digest,
};

/// 終わらせるときに、stdin を閉じてから kill するまで待つ時間。
const DEFAULT_CLOSE_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);

struct Handle<W> {
    pid: u32,
    stdin: Arc<Mutex<W>>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    reader: JoinHandle<()>,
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
        let handle = self.handle(session)?;
        let (value, replies) = {
            let mut machine = lock(&handle.machine);
            let (value, out) = change(&mut **machine)?;
            emit(&self.events, out.events, out.spans);
            (value, out.replies)
        };
        if let Err(error) = write_lines(&handle.stdin, &replies) {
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
        if busy {
            // stdin を閉じるだけだと今のターンの終わりを待つので、先に止める。
            let out = new_uuid().map(|id| lock(&handle.machine).interrupt(&id, now()));
            if let Ok(Ok(out)) = out {
                emit(&self.events, out.events, out.spans);
                // 書けなくても、このあと閉じるか止める。
                let _ = write_lines(&handle.stdin, &out.replies);
            }
        }
        let closed = lock(&handle.stdin).close_stdin();
        let exit = reap(&handle.stdin, self.close_grace);
        // 子が残した子孫も止めて、グループが空になるまで確かめる。
        let proof = if exit.is_ok() {
            settle_group(&handle.stdin, self.close_grace)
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
        (closed.and(exit.map(|_| ())), proof)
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
        // 子を起こす前に、停止ポートで席を取る（#773）。フェンスが閉じている・ポートが閉じているときは、
        // 子を起こさずに断る（CLI の版の問い合わせも走らせない）。監督者の登録は、子を起こしたあと、開始の
        // 出来事と最初の発言の前に行う。
        let reservation = match &self.stop_port {
            Some(port) => Some(
                port.reserve(
                    &id.0,
                    &scope_digest(&[&spec.cwd.to_string_lossy(), &id.0]),
                )
                .map_err(|error| {
                    AgentError::Spawn(format!("bot_pause_stop_registration_failed: {error:?}"))
                })?,
            ),
            None => None,
        };
        // 起動する CLI の版（#225 の③）。読めなくても起動は止めない。
        let version = self.launcher.cli_version(&spec);
        let CliChild { pid, stdin, stdout } = self.launcher.launch(&spec)?;
        let stdin = Arc::new(Mutex::new(stdin));
        let mut machine =
            self.launcher
                .executor()
                .session(&spec, id.clone(), spec.host_or(&self.host), pid);
        if let Some(version) = &version {
            machine.note_cli_version(version.clone());
        }
        let started = machine.started(now());
        let machine = Arc::new(Mutex::new(machine));
        if let Some(reservation) = reservation {
            let supervisor = Arc::new(ChildSupervisor {
                stdin: Arc::clone(&stdin),
                machine: Arc::clone(&machine),
                events: self.events.clone(),
                grace: self.close_grace,
            });
            let registration = Registration {
                execution_id: id.0.clone(),
                role: format!("{:?}", spec.role).to_ascii_lowercase(),
                scope_digest: scope_digest(&[&spec.cwd.to_string_lossy(), &id.0]),
                supervisor,
            };
            if let Err(error) = reservation.activate(registration) {
                // 開始の出来事と最初の発言を出す前なので、準備した子（グループごと）を回収して起動を断る。
                let mut child = lock(&stdin);
                let _ = child.kill_group();
                let _ = child.wait();
                return Err(AgentError::Spawn(format!(
                    "bot_pause_stop_registration_failed: {error:?}"
                )));
            }
        }
        emit(&self.events, started.events, started.spans);
        let reader = {
            let stdin = Arc::clone(&stdin);
            let machine = Arc::clone(&machine);
            let events = self.events.clone();
            thread::spawn(move || read_loop(stdout, &stdin, &machine, &events))
        };
        self.sessions.insert(
            id.clone(),
            Handle {
                pid,
                stdin,
                machine,
                reader,
            },
        );
        if let Some(prompt) = &spec.prompt
            && let Err(error) = self.send(&id, prompt)
        {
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
        let turn = TurnId(new_uuid()?);
        let queued = self.apply(session, |machine| {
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
        let (closed, proof) = self.shutdown(handle);
        // 回収し、プロセスグループの全員が消えたことまで確かめたセッションだけ登録から外す。直接の子が
        // 回収済みなだけでは外さない（未確認のまま残し、停止の確認が子孫まで見る）。
        if closed.is_ok()
            && let (Some(port), Some(proof)) = (&self.stop_port, proof)
        {
            port.retire(&session.0, proof);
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
}

/// 子プロセスの OS ハンドル（stdin 側が持つ `kill`／`wait`）を持つ監督者。runtime の Mutex を通らず、
/// セッションごとの Arc だけで動く。
struct ChildSupervisor<W> {
    stdin: Arc<Mutex<W>>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    events: Sinks,
    grace: Duration,
}

impl<W: CliWriter + 'static> Supervisor for ChildSupervisor<W> {
    fn interrupt(&self) -> Result<(), String> {
        let request_id = new_uuid().map_err(|e| e.to_string())?;
        let out = {
            let mut machine = lock(&self.machine);
            machine
                .interrupt(&request_id, now())
                .map_err(|e| e.to_string())?
        };
        emit(&self.events, out.events, out.spans);
        write_lines(&self.stdin, &out.replies).map_err(|e| e.to_string())
    }

    fn terminate_and_reap(&self) -> Result<(), String> {
        {
            let mut child = lock(&self.stdin);
            // 終わっていれば kill は要らない。失敗しても、回収できたかを下の wait で決める。
            let _ = child.kill();
        }
        reap(&self.stdin, self.grace).map_err(|e| e.to_string())?;
        // 直接の子の回収だけでは終わりにしない。子孫を含むグループが空になるまで確かめる。
        settle_group(&self.stdin, self.grace)
            .map(|_| ())
            .ok_or_else(|| "プロセスグループの全員の終了を確かめられない".to_string())
    }

    fn observe(&self) -> Observation {
        let mut child = lock(&self.stdin);
        if !matches!(child.try_wait(), Ok(Some(_))) {
            return Observation::Alive;
        }
        // 直接の子が回収済みでも、グループの ID と、子孫を含む消滅の確認がそろうまで「終了」にしない。
        match (child.process_group(), child.group_empty()) {
            (Some(process_group), Some(true)) => Observation::ExitedAndReaped(ExitProof {
                process_group,
                descendants_gone: true,
            }),
            _ => Observation::Alive,
        }
    }
}

impl<L: CliLauncher> Drop for ClaudeRuntime<L> {
    fn drop(&mut self) {
        for (_, handle) in self.sessions.drain() {
            let mut stdin = lock(&handle.stdin);
            // drop では失敗を返せない。止めて回収するところまで行う。
            let _ = stdin.kill();
            let _ = stdin.wait();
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

fn write_lines<W: CliWriter>(stdin: &Mutex<W>, lines: &[String]) -> Result<(), AgentError> {
    let mut stdin = lock(stdin);
    lines.iter().try_for_each(|line| stdin.write_line(line))
}

/// プロセスグループの全員（子孫を含む）を止め、空になるまで `grace` 待つ。空と確かめられたときだけ証明を返す
/// （グループを持たない子や、確かめられない子は `None`）。待つ間はロックを持たない。
fn settle_group<W: CliWriter>(stdin: &Mutex<W>, grace: Duration) -> Option<ExitProof> {
    let process_group = lock(stdin).process_group()?;
    let deadline = Instant::now() + grace;
    loop {
        match lock(stdin).group_empty() {
            Some(true) => {
                return Some(ExitProof {
                    process_group,
                    descendants_gone: true,
                });
            }
            None => return None,
            Some(false) => {}
        }
        if Instant::now() >= deadline {
            return None;
        }
        let _ = lock(stdin).kill_group();
        thread::sleep(POLL);
    }
}

/// 終わりを待って回収する。`grace` を過ぎたら kill する。待つ間はロックを持たない。
fn reap<W: CliWriter>(stdin: &Mutex<W>, grace: Duration) -> Result<ProcessExit, AgentError> {
    let deadline = Instant::now() + grace;
    loop {
        if let Some(exit) = lock(stdin).try_wait()? {
            return Ok(exit);
        }
        if Instant::now() >= deadline {
            let mut stdin = lock(stdin);
            stdin.kill()?;
            return stdin.wait();
        }
        thread::sleep(POLL);
    }
}

fn read_loop<R: CliReader, W: CliWriter>(
    mut stdout: R,
    stdin: &Mutex<W>,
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
                if let Err(error) = write_lines(stdin, &replies) {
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
    let exit = reap(stdin, DEFAULT_CLOSE_GRACE);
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
