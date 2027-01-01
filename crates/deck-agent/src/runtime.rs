//! [`AgentRuntime`] の実装。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deck_api::{
    DeckEvent, HostId, SendOutcome, SessionId, SessionSkill, Timestamp, TraceSpan, TurnId,
};

use approvals::track_events;
use prepare::Preparation;
use reclaim::{Reclaim, why};

use crate::{
    AgentError, AgentRuntime, ApprovalAnswerErrorKind, ApprovalSender, CliChild, CliInput,
    CliLauncher, CliReader, CliWriter, ExecutorRoute, ExecutorSession, ExecutorSignal, ExitProof,
    Fence, FencedWhy, ImageInput, LaunchFailure, LaunchGeneration, LaunchKind,
    LaunchPreparationError, LaunchPreparationRequest, LaunchSpec, LimitSeen, Observation,
    OutsideNote, PauseStop, PauseView, PermissionDecision, ProcessCliLauncher, ProcessExit,
    Readiness, ReadinessStage, Registered, Registration, ResumeBinding, SessionOutput, StartFrom,
    StartedBy, StartedSession, StopError, StopPort, Supervision, Supervisor, WRITE_LIMIT,
    input::InputThread, scope_digest, stop_port::NEVER_LAUNCHED,
};

mod approvals;
mod prepare;
mod reclaim;

/// 終わらせるときに、stdin を閉じてから kill するまで待つ時間。
const DEFAULT_CLOSE_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);
/// 止める信号を送ってから、子の終わりを待つ上限。過ぎたら「回収待ち」として持ち続ける。
const DEFAULT_REAP_LIMIT: Duration = Duration::from_secs(5);
/// 「回収待ち」の子の、停止ポートの1回の確認を待つ上限。
const PROOF_WAIT: Duration = Duration::from_millis(200);
/// 「回収待ち」の子を確かめ直す間隔。
const RECHECK: Duration = Duration::from_secs(1);
/// まとめて終わらせるときに、全部合わせて待つ上限。サービスは 60 秒で落とされるので、記録と後片付けの分を残す（#90）。
const CLOSE_ALL_LIMIT: Duration = Duration::from_secs(20);
/// 残った子孫に終了を送れないときに、空になるのを待つ長さ。
const SETTLE_WAIT: Duration = Duration::from_secs(1);
/// 子の起動と initialize 全体の期限（#90 設計 v2.9 §6.1）。
const DEFAULT_INIT_TIMEOUT: Duration = Duration::from_secs(10);
/// 認証・thread start/resume の各期限。
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// 中断を送ってから、終端の通知を待つ最長（超えたら元の世代を回収する）。
const DEFAULT_INTERRUPT_TIMEOUT: Duration = Duration::from_secs(5);

/// 1つの起動世代の子プロセスについて、承認の送達と回収に要るものをまとめた束。スレッドへ複製して渡す。
struct Supervised<W> {
    child: Arc<Mutex<W>>,
    input: Arc<InputThread>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    events: Sinks,
    /// この世代。writer 直前に読み直す（別の世代に承認を送らないため）。停止ポートの実行世代
    /// （[`Handle::generation`]）とは別。
    generation: Arc<Mutex<Option<LaunchGeneration>>>,
    /// 通信路が健全か。壊れたら、追加の RPC は送らず元の世代を直接回収する。
    comm_ok: Arc<AtomicBool>,
    /// 回収を始めた。
    reaping: Arc<AtomicBool>,
    /// 呼出し入力とは独立した監督記録：この世代で開いたまま（未解決）の承認要求の ID。
    open: Arc<Mutex<HashSet<String>>>,
    close_grace: Duration,
    reap_limit: Duration,
    interrupt_timeout: Duration,
    /// `turn/start` の応答を待つ長さ。
    turn_timeout: Duration,
    /// 子孫が消えるまで、終了も実行枠の解放も待つ（[`crate::Executor::supervise_descendants`]）。
    descendants: bool,
    /// Codex の回収の進み。Claude は `None`。
    reclaim: Option<Arc<Reclaim>>,
}

impl<W> Clone for Supervised<W> {
    fn clone(&self) -> Self {
        Self {
            child: Arc::clone(&self.child),
            input: Arc::clone(&self.input),
            machine: Arc::clone(&self.machine),
            events: self.events.clone(),
            generation: Arc::clone(&self.generation),
            comm_ok: Arc::clone(&self.comm_ok),
            reaping: Arc::clone(&self.reaping),
            open: Arc::clone(&self.open),
            close_grace: self.close_grace,
            reap_limit: self.reap_limit,
            interrupt_timeout: self.interrupt_timeout,
            turn_timeout: self.turn_timeout,
            descendants: self.descendants,
            reclaim: self.reclaim.clone(),
        }
    }
}

impl<W: CliWriter + 'static> Supervised<W> {
    /// 出来事を渡し、開いた承認要求の記録も進める。CLI に書く行を返す。待たずに積む口（[`InputThread::queued`]）では、
    /// ここで積んで、空を返す。状態を変えた順に積むため、`machine` のロックの中で呼ぶ。
    fn emit(&self, out: SessionOutput) -> Vec<String> {
        track_events(&self.open, &out);
        if let Some(serial) = out.stop_started {
            approvals::watch_stop(self.clone(), serial);
        }
        if let Some(serial) = out.turn_asked {
            approvals::watch_turn(self.clone(), serial);
        }
        let replies = emit(&self.events, out);
        if self.input.is_queued() && !self.can_write() {
            return Vec::new();
        }
        self.input.enqueue(replies)
    }

    /// 回収を始めておらず、通信路も壊れていない。
    fn can_write(&self) -> bool {
        self.comm_ok.load(Ordering::SeqCst) && !self.reaping.load(Ordering::SeqCst)
    }
}

struct Handle<W> {
    pid: u32,
    child: Arc<Mutex<W>>,
    /// 標準入力。書き込みが止まっても監督が進むように、`child` と別に持つ（#773）。
    input: Arc<InputThread>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    reader: JoinHandle<()>,
    sup: Supervised<W>,
    /// 停止ポートに登録したときの実行世代。`close` の `retire` が、この世代だけを外すために持つ。
    generation: Option<u64>,
    /// 別の端末で動かしている。
    outside: bool,
    /// 子孫の終わりを、実行ごとの cgroup で確かめられる。
    contained: bool,
    /// Codex：Deck が終わらせた（起動の失敗も）。終わりを渡したら、持つのをやめる。
    closed: bool,
    /// Codex：消えたと証明され、終わりの出来事も渡した。
    reclaimed: bool,
}

impl<W: CliWriter + 'static> Handle<W> {
    /// 同じ会話を、もう起こしてよい。Codex では、証明された終わりを渡すまで `false`。
    fn gone(&self) -> bool {
        match self.sup.reclaim {
            Some(_) => self.reclaimed,
            None => lock(&self.machine).exit_code().is_some(),
        }
    }

    /// 書こうとしたら、直接の子が終わっていた。子プロセスの子が stdout を開いたままだと EOF が来ないので、ここでも
    /// 終了にする。子孫が消えるまで待つ実行役では、子孫が残っている間は終了にせず、「回収待ち」を返す（#1550）。
    fn note_exited(&self, code: Option<i32>) -> Option<Unreaped<W>> {
        if self.sup.descendants && !lock(&self.child).descendants_gone() {
            let child = Arc::clone(&self.child);
            return Some(Unreaped::new(child, true, self.generation));
        }
        let mut machine = lock(&self.machine);
        let out = machine.exit(code, now());
        self.sup.emit(out);
        None
    }
}

/// 回収待ち：止めたか起動に失敗したが、終わりを確かめられていない子。[`Handle`] を作る前に失敗した子も入る。
struct Unreaped<W> {
    child: Arc<Mutex<W>>,
    descendants: bool,
    /// 停止ポートに登録したときの実行世代。
    generation: Option<u64>,
    /// Codex：消えたと停止ポートで証明できるまで残す。登録と、区画の digest。
    execution: Option<(Registered, String)>,
    /// 次に確かめる時刻。`None` は確かめ終えたもので、終わりの出来事を渡すまで残す。
    next: Option<Instant>,
}

impl<W> Unreaped<W> {
    fn new(child: Arc<Mutex<W>>, descendants: bool, generation: Option<u64>) -> Self {
        Self {
            child,
            descendants,
            generation,
            execution: None,
            next: Some(Instant::now() + RECHECK),
        }
    }
}

/// writer 直前の検査の前に呼ぶ試験用の仕掛け（検査後に世代や範囲が変わるケースの注入）。
type PreWriterHook =
    Arc<dyn Fn(&Mutex<Option<LaunchGeneration>>, &mut dyn ExecutorSession) + Send + Sync>;

/// 実行役の CLI（既定は `claude`）の子プロセスを持つ [`AgentRuntime`]。drop すると、持っているプロセスを
/// 止める。起動は `launcher` の [`CliLauncher::launch`] で行い、セッションの状態（出力の読み方）は
/// 同じ `launcher` の [`CliLauncher::executor`] で作る（#90）。
///
/// 子プロセス・書き込みと読み取りのスレッド・世代ごとの終了と回収は、実行役によらずここが持つ。子孫が消えるまで
/// 待つかだけを、実行役に聞く（[`crate::Executor::supervise_descendants`]）。
pub struct CliRuntime<L: CliLauncher = ProcessCliLauncher> {
    launcher: L,
    host: HostId,
    close_grace: Duration,
    reap_limit: Duration,
    close_all_limit: Duration,
    sessions: HashMap<SessionId, Handle<L::Writer>>,
    /// 終わりを確かめるまで持ち続ける子（[`AgentRuntime::unreaped`]）。
    unreaped: HashMap<SessionId, Unreaped<L::Writer>>,
    events: Sinks,
    received: Receiver<Sent>,
    spans_received: Receiver<TraceSpan>,
    limits_received: Receiver<LimitSeen>,
    /// 出来事と一緒に取り出した合図。
    signals: Vec<ExecutorSignal>,
    /// 手放したプロセスの、まだ取り出されていない止まった知らせ（#1237）。
    stops: Vec<PauseStop>,
    /// 終わらせたあと、子孫が残っていないと cgroup で確かめたセッション（#1237）。
    emptied: HashSet<SessionId>,
    /// #773：すべての実行の開始時に監督者を登録する停止ポート。付けたときは、登録できない実行を起動しない。
    stop_port: Option<StopPort>,
    /// もう起動に使った世代（承認の束縛に使う。停止ポートの実行世代とは別）。
    used_generations: HashSet<LaunchGeneration>,
    /// 承認の期限の検査に使う時計。
    clock: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    init_timeout: Duration,
    rpc_timeout: Duration,
    interrupt_timeout: Duration,
    write_limit: Duration,
    resume_binding: Option<ResumeBinding>,
    pre_writer_hook: Option<PreWriterHook>,
    pre_recovery_hook: Option<PreWriterHook>,
    after_collect_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 試験用：監督者を登録したあと、子を起こす前に呼ぶ（その間に停止が届く場合を作る）。
    #[cfg(test)]
    pub(crate) before_gate: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// 既定の実行役（Claude Code）の入口としての名前。
pub type ClaudeRuntime<L = ProcessCliLauncher> = CliRuntime<L>;

/// 子プロセスを読むスレッドから、出来事・実行の記録・利用枠の知らせを渡す先。
#[derive(Clone)]
struct Sinks {
    events: Sender<Sent>,
    spans: Sender<TraceSpan>,
    limits: Sender<LimitSeen>,
}

/// 出来事と合図。1本の列にして、出した順に取り出す。
enum Sent {
    Event(Box<DeckEvent>),
    Signal(ExecutorSignal),
}

impl Sinks {
    fn signal(&self, signal: ExecutorSignal) {
        let _ = self.events.send(Sent::Signal(signal));
    }
}

impl<L: CliLauncher> CliRuntime<L>
where
    L::Writer: 'static,
    L::Reader: 'static,
{
    pub fn new(launcher: L, host: HostId) -> Self {
        let (events, received) = mpsc::channel();
        let (spans, spans_received) = mpsc::channel();
        let (limits, limits_received) = mpsc::channel();
        let events = Sinks {
            events,
            spans,
            limits,
        };
        Self {
            launcher,
            host,
            close_grace: DEFAULT_CLOSE_GRACE,
            reap_limit: DEFAULT_REAP_LIMIT,
            close_all_limit: CLOSE_ALL_LIMIT,
            sessions: HashMap::new(),
            unreaped: HashMap::new(),
            events,
            received,
            spans_received,
            limits_received,
            signals: Vec::new(),
            stops: Vec::new(),
            emptied: HashSet::new(),
            stop_port: None,
            used_generations: HashSet::new(),
            clock: Arc::new(now),
            init_timeout: DEFAULT_INIT_TIMEOUT,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            interrupt_timeout: DEFAULT_INTERRUPT_TIMEOUT,
            write_limit: WRITE_LIMIT,
            resume_binding: None,
            pre_writer_hook: None,
            pre_recovery_hook: None,
            after_collect_hook: None,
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

    /// 承認の期限の検査（組立て時・writer 直前）に使う時計。サービスと同じ時刻系を注入する。
    pub fn with_clock(mut self, clock: impl Fn() -> Timestamp + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// 初期化の期限（子の起動＋initialize 全体、認証・thread の各 RPC）。
    pub fn with_init_timeouts(mut self, init: Duration, rpc: Duration) -> Self {
        self.init_timeout = init;
        self.rpc_timeout = rpc;
        self
    }

    /// 中断を送ってから終端を待つ最長。
    pub fn with_interrupt_timeout(mut self, timeout: Duration) -> Self {
        self.interrupt_timeout = timeout;
        self
    }

    /// 待たずに積む口で、1行の書き込みを待つ上限。試験専用。
    #[doc(hidden)]
    pub fn with_write_limit(mut self, limit: Duration) -> Self {
        self.write_limit = limit;
        self
    }

    /// 再開のときの保存済みの束縛（Codex）。なければ Codex の再開は断る。
    pub fn with_resume_binding(mut self, binding: ResumeBinding) -> Self {
        self.resume_binding = Some(binding);
        self
    }

    /// writer 直前の検査の前に呼ぶ。試験専用。
    #[doc(hidden)]
    pub fn with_pre_writer_hook(
        mut self,
        hook: impl Fn(&Mutex<Option<LaunchGeneration>>, &mut dyn ExecutorSession)
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.pre_writer_hook = Some(Arc::new(hook));
        self
    }

    /// 呼ぶと、その世代の回収を始める。試験専用（[`Self::with_pre_writer_hook`] の中から呼べる）。
    #[doc(hidden)]
    pub fn reap_trigger(&self, session: &SessionId) -> Option<impl Fn() + Send + Sync + use<L>> {
        let sup = self.sessions.get(session)?.sup.clone();
        Some(move || approvals::begin_reap(&sup, None))
    }

    /// 出来事を集めた直後に呼ぶ（その間に終わりが証明される場合を作る）。試験専用。
    #[doc(hidden)]
    pub fn with_after_collect_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.after_collect_hook = Some(Arc::new(hook));
        self
    }

    /// 答えを消費したあと、出さなかった要求の後始末を決める前に呼ぶ。試験専用。
    #[doc(hidden)]
    pub fn with_pre_recovery_hook(
        mut self,
        hook: impl Fn(&Mutex<Option<LaunchGeneration>>, &mut dyn ExecutorSession)
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.pre_recovery_hook = Some(Arc::new(hook));
        self
    }

    /// まとめて終わらせるときの、全部の上限。試験専用。
    #[doc(hidden)]
    pub fn with_close_all_limit(mut self, limit: Duration) -> Self {
        self.close_all_limit = limit;
        self
    }

    pub fn with_close_grace(mut self, grace: Duration) -> Self {
        self.close_grace = grace;
        self
    }

    /// 止める信号を送ってから、終わりを待つ上限。
    pub fn with_reap_limit(mut self, limit: Duration) -> Self {
        self.reap_limit = limit;
        self
    }

    fn handle(&self, session: &SessionId) -> Result<&Handle<L::Writer>, AgentError> {
        self.sessions
            .get(session)
            .ok_or_else(|| AgentError::NotOwned(session.clone()))
    }

    /// 状態を変え、出来事を積んでから、CLI に行を書く。
    fn apply<T>(
        &mut self,
        session: &SessionId,
        change: impl FnOnce(&mut dyn ExecutorSession) -> Result<(T, SessionOutput), AgentError>,
    ) -> Result<T, AgentError> {
        self.apply_within(session, WRITE_LIMIT, change)
    }

    /// [`Self::apply`] を、書き込みを待つ上限を決めて行う。前の書き込みが届いたか分からない実行では、状態も
    /// 変えずに断る。
    fn apply_within<T>(
        &mut self,
        session: &SessionId,
        limit: Duration,
        change: impl FnOnce(&mut dyn ExecutorSession) -> Result<(T, SessionOutput), AgentError>,
    ) -> Result<T, AgentError> {
        let handle = self.handle(session)?;
        // 積むだけの口では、書けなかったことがここへ返らないので、状態を変える前に終わりを確かめる。
        if handle.input.is_queued() {
            let gone = lock(&handle.child).try_wait()?;
            if let Some(exit) = gone {
                reclaim::begin(&handle.sup, false, Some(why::EXITED));
                return Err(AgentError::Exited { code: exit.code });
            }
        }
        if let Some(refused) = handle.input.refusal() {
            return Err(refused);
        }
        // 終わったと分かっていて子孫を待っているだけなら、状態を変えずに断る。
        if self.unreaped.contains_key(session)
            && let Some(exit) = lock(&handle.child).try_wait()?
        {
            return Err(AgentError::Exited { code: exit.code });
        }
        let (value, replies) = {
            let mut machine = lock(&handle.machine);
            let (value, out) = change(&mut **machine)?;
            (value, handle.sup.emit(out))
        };
        if let Err(error) = write_lines(&handle.child, &handle.input, replies, limit) {
            if let AgentError::Exited { code } = error
                && let Some(kept) = handle.note_exited(code)
            {
                self.unreaped.entry(session.clone()).or_insert(kept);
            }
            return Err(error);
        }
        Ok(value)
    }

    /// 別の端末の実行を起こさなかったと確定したので、起こす前に残した記録を外す。外せなければ、起動し直したあとに
    /// 未確認と数えるだけなので、起動の失敗の理由は変えない。
    fn never_launched(&self, spec: &LaunchSpec, id: &SessionId, generation: Option<u64>) {
        let (Some(port), Some(generation)) = (&self.stop_port, generation) else {
            return;
        };
        if spec.remote.is_some()
            && let Err(error) = port.record_outside(&id.0, generation, OutsideNote::NeverLaunched)
        {
            eprintln!("deck-agent: {id} を起こさなかったことを記録できない: {error:?}");
        }
    }

    /// Codex に終わりを頼む。待たない。もう終わらせているか、自分で終わっていれば、終わり方は変えない。
    fn ask_to_end(&mut self, session: &SessionId) {
        let Some(handle) = self.sessions.get(session) else {
            return;
        };
        let exited = matches!(lock(&handle.child).try_wait(), Ok(Some(_)));
        if !exited && !handle.sup.reaping.load(Ordering::SeqCst) {
            self.begin_shutdown(handle, false);
        }
        reclaim::begin(&handle.sup, !exited, exited.then_some(why::EXITED));
        self.sessions
            .entry(session.clone())
            .and_modify(|h| h.closed = true);
    }

    /// Codex の終わりが証明されるのを待つ。待つ長さは、回収を頼んだ時から数える（2回目の `close` は待たない）。過ぎたら
    /// 「回収待ち」のまま持ち続ける。
    fn wait_reclaimed(
        &mut self,
        session: &SessionId,
        end: Option<Instant>,
    ) -> Result<(), AgentError> {
        if self.unreaped.contains_key(session) {
            return self.recheck(session);
        }
        let handle = self.handle(session)?;
        let Some(reclaim) = &handle.sup.reclaim else {
            return Ok(());
        };
        let begun = reclaim.begun().unwrap_or_else(Instant::now);
        let until = begun + self.close_grace + self.reap_limit;
        if !reclaim.wait_done(end.map_or(until, |end| end.min(until))) {
            let exited = matches!(lock(&handle.child).try_wait(), Ok(Some(_)));
            let left = AgentError::DescendantsRunning;
            return Err(if exited { left } else { AgentError::NotReaped });
        }
        self.settle_reclaimed(session);
        Ok(())
    }

    /// 証明された Codex の終わりを取り込む。Deck が終わらせたものは、ここで手放す。
    fn settle_reclaimed(&mut self, session: &SessionId) {
        let Some(handle) = self.sessions.get_mut(session) else {
            return;
        };
        handle.reclaimed = true;
        if handle.contained {
            self.emptied.insert(session.clone());
        }
        if handle.closed {
            self.sessions.remove(session);
        }
    }

    /// 元の世代の回収を始めたあとは、新しい入力を受けない（stdin は閉じ、子は止まる途中）。
    fn refuse_while_reaping(&self, session: &SessionId) -> Result<(), AgentError> {
        let handle = self.handle(session)?;
        if !handle.sup.reaping.load(Ordering::SeqCst) {
            return Ok(());
        }
        Err(match lock(&handle.child).try_wait() {
            Ok(Some(exit)) => AgentError::Exited { code: exit.code },
            _ => AgentError::Protocol("世代の回収中は入力を受けない".into()),
        })
    }

    /// 子に終わりを頼む。終わりは待たない。`wait` なら、中断の行を書き終えるのは待つ。Codex は、作業中でなくても、
    /// 書き込みが壊れていても、判断待ちを閉じて「終わらせている途中」にする（壊れていれば、行は捨てられる）。
    fn begin_shutdown(&self, handle: &Handle<L::Writer>, wait: bool) {
        let busy = {
            let mut machine = lock(&handle.machine);
            machine.set_closing();
            machine.busy() && machine.exit_code().is_none()
        };
        if handle.sup.reclaim.is_some() || (busy && !handle.input.unknown()) {
            // stdin を閉じるだけだと今のターンの終わりを待つので、先に止める。
            let replies = new_uuid().and_then(|id| {
                let mut machine = lock(&handle.machine);
                let out = machine.interrupt_to_close(&id, now())?;
                Ok(handle.sup.emit(out))
            });
            // 書けなくても、このあと閉じるか止める。
            match replies {
                Ok(replies) if wait => {
                    let _ = write_lines(&handle.child, &handle.input, replies, WRITE_LIMIT);
                }
                Ok(replies) => handle.input.write_last(replies),
                Err(_) => {}
            }
        }
        // ここから先は、だれが直接の子を回収しても、その前に残りの子孫が止まる。
        lock(&handle.child).begin_stop();
        // 閉じるのは頼むだけで、書き込みのスレッドは待たない。猶予を過ぎたら強制終了する。
        handle.input.close();
    }

    /// 頼んであるセッションの終わりを、順に見て回って待つ（消えない子の数だけ延びない）。猶予を過ぎたら、残り全部を止める。
    /// 確かめられなければ終わりの出来事を出さず、「回収待ち」として持ち続ける。`end` を過ぎたら、それ以上は待たない。
    fn finish_close(
        &mut self,
        handles: Vec<(SessionId, Handle<L::Writer>)>,
        end: Option<Instant>,
    ) -> Vec<Result<(), AgentError>> {
        let kill_at = Instant::now() + self.close_grace;
        let waits = Waits {
            grace: self.close_grace,
            kill_at,
            give_up: kill_at + self.reap_limit,
            end,
        };
        let mut left = handles.len();
        let mut closing: Vec<_> = handles
            .into_iter()
            .map(|(session, handle)| (session, handle, Closing::Exit, None))
            .collect();
        loop {
            for (_, handle, step, ended) in &mut closing {
                if ended.is_none() {
                    *ended = step.poll(handle, &waits);
                    left -= usize::from(ended.is_some());
                }
            }
            if left == 0 {
                break;
            }
            thread::sleep(POLL);
        }
        closing
            .into_iter()
            .map(
                |(session, handle, _, ended)| match ended.expect("全部が済んだ") {
                    Ok((exit, proof)) => {
                        self.ended(&session, &handle, exit, proof);
                        Ok(())
                    }
                    Err(error) => {
                        let child = Arc::clone(&handle.child);
                        let kept = Unreaped::new(child, handle.sup.descendants, handle.generation);
                        self.unreaped.insert(session.clone(), kept);
                        self.sessions.insert(session, handle);
                        Err(error)
                    }
                },
            )
            .collect()
    }

    /// 回収を確かめたセッションの終わりを出す。`proof` は、プロセスグループの全員が消えたことまで確かめられたとき
    /// だけある。
    fn ended(
        &mut self,
        session: &SessionId,
        handle: &Handle<L::Writer>,
        exit: ProcessExit,
        proof: Option<ExitProof>,
    ) {
        let mut machine = lock(&handle.machine);
        let out = machine.exit(exit.code, now());
        // 終わらせている間に止まったものも、ここまでで知らせになっている。
        self.stops.extend(machine.take_stops());
        drop(machine);
        handle.sup.emit(out);
        if handle.contained && proof.is_some_and(|proof| proof.descendants_gone) {
            self.emptied.insert(session.clone());
        }
        self.retire(session, handle.generation, proof);
    }

    /// 回収し、プロセスグループの全員が消えたことまで確かめたセッションだけ、停止ポートの登録から外す。直接の子が
    /// 回収済みなだけでは外さない（未確認のまま残し、停止の確認が子孫まで見る）。
    fn retire(&self, session: &SessionId, generation: Option<u64>, proof: Option<ExitProof>) {
        if let (Some(port), Some(generation), Some(proof)) = (&self.stop_port, generation, proof) {
            port.retire(&session.0, generation, proof);
        }
    }

    /// 「回収待ち」を1回だけ確かめ直す。待たない。確かめられたら終わりを出す（[`Handle`] のないものは出さない）。
    fn recheck(&mut self, session: &SessionId) -> Result<(), AgentError> {
        let Some(kept) = self.unreaped.get_mut(session) else {
            return Ok(());
        };
        if kept.next.is_none() {
            return Ok(());
        }
        let reaped = try_reap(&kept.child, kept.descendants).and_then(|reaped| {
            let (Some(port), Some((execution, scope))) = (&self.stop_port, &kept.execution) else {
                return Ok(reaped);
            };
            let proof = port.reclaimed(execution, scope, PROOF_WAIT);
            let proof = proof.ok_or(AgentError::DescendantsRunning)?;
            port.retire_reclaimed(&proof);
            Ok(reaped)
        });
        match reaped {
            Ok((exit, proof)) => {
                kept.next = None;
                let generation = kept.generation;
                match self.sessions.remove(session) {
                    Some(handle) => self.ended(session, &handle, exit, proof),
                    None => self.retire(session, generation, proof),
                }
                Ok(())
            }
            Err(error) => {
                kept.next = Some(Instant::now() + RECHECK);
                Err(error)
            }
        }
    }
}

impl<L: CliLauncher> AgentRuntime for CliRuntime<L>
where
    L::Writer: 'static,
    L::Reader: 'static,
{
    fn start(&mut self, mut spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        if spec.route != self.launcher.executor().route() {
            return Err(AgentError::Spawn("この実行役の経路ではない".into()));
        }
        let id = match &spec.start {
            StartFrom::Resume(id) => id.clone(),
            StartFrom::New | StartFrom::Fork(_) => match spec.session_id.take() {
                Some(id) => id,
                None => SessionId(new_uuid()?),
            },
        };
        // 前の子が残っている間は、同じ会話を2つのプロセスで動かさない。
        self.recheck(&id)?;
        self.unreaped.remove(&id);
        if let Some(handle) = self.sessions.get(&id) {
            if !handle.gone() {
                let reaping = handle.sup.reaping.load(Ordering::SeqCst);
                let running = AgentError::Spawn(format!("{id} はもう動いている"));
                return Err(if reaping {
                    AgentError::NotReaped
                } else {
                    running
                });
            }
            self.stops.extend(lock(&handle.machine).take_stops());
            self.sessions.remove(&id);
        }
        // 終わりを証明できない Codex は起こさない。
        let codex = self.launcher.executor().route() == ExecutorRoute::CodexAppServer;
        if codex && self.stop_port.is_none() {
            return Err(registration_failed("停止ポートがない"));
        }
        spec.session_id = Some(id.clone());
        // 起動の前の検査（#90 設計 v2.9 §2.1）。Claude の既定は失敗しない。停止ポートの席を取る前に行い、断ったら
        // 何も起動せず、登録も残さず、他の実行役へ自動で代わらない。
        let kind = if matches!(spec.start, StartFrom::Resume(_)) {
            LaunchKind::Resume
        } else {
            LaunchKind::Start
        };
        let prepared = self
            .launcher
            .executor()
            .prepare_launch(&LaunchPreparationRequest {
                spec: &spec,
                kind,
                supervision: self.launcher.supervision(&spec),
                inputs: self.launcher.executor().inspect_launch(&spec),
                resume: self.resume_binding.clone(),
            })
            .map_err(refused)?;
        // 同じ世代で2回起こすと、前の起動の要求 ID と重なる。
        // 検査した内容から起こす実行役だけ。Claude は、同じ設定のまま何度でも起こし直す。
        let launch_generation = spec.generation.as_deref();
        let launch_generation = launch_generation.filter(|_| prepared.program.is_some());
        let launch_generation = launch_generation.and_then(LaunchGeneration::parse);
        if launch_generation.is_some_and(|new| self.used_generations.contains(&new)) {
            return Err(refused(LaunchPreparationError::InvalidLaunchSpec));
        }
        self.emptied.remove(&id);
        // 開始前ゲート（#773）：実行役（CLI の版の問い合わせ・起動）を動かす前に、停止ポートで席を取り、
        // 子のいない監督者を登録する。フェンスが閉じている・ポートが閉じているときは、何も動かさずに断る。
        // 子の起動は、登録の中のゲート（`GatedSupervisor`）のロックの下で、フェンスを確かめてから行う。
        // 登録後に停止の要求が来ても、子の起動前なら「起動しない」で確定し、起動後なら通常の回収になる。
        let pass = spec.passes_pause();
        let mut execution = None;
        let (gate, generation) = match &self.stop_port {
            Some(port) => {
                let digest = scope_digest(&[&spec.cwd.to_string_lossy(), &id.0]);
                let reservation = port
                    .reserve_for(&id.0, &digest, spec.started_by, spec.bot_work, pass)
                    .map_err(Refusal::from)?;
                let generation = reservation.execution_generation();
                if spec.remote.is_some() {
                    // 接続先で終わったかは、サービスを起動し直しても分からない。起こす前に残す。
                    let bot = spec.started_by == StartedBy::Bot || spec.bot_work;
                    port.record_outside(&id.0, generation, OutsideNote::Runs { bot })
                        .map_err(Refusal::from)?;
                }
                let gate = Arc::new(GatedSupervisor {
                    slot: Mutex::new(Slot::Waiting),
                    events: self.events.clone(),
                    grace: self.close_grace,
                    outside: spec.remote.is_some(),
                });
                let registration = Registration {
                    execution_id: id.0.clone(),
                    role: format!("{:?}", spec.role).to_ascii_lowercase(),
                    started_by: spec.started_by,
                    bot_work: spec.bot_work,
                    scope_digest: digest.clone(),
                    supervision: self.launcher.supervision(&spec),
                    supervisor: Arc::clone(&gate) as Arc<dyn Supervisor>,
                };
                // 子はまだいない。登録できなければ何も起動せずに断る。
                match reservation.activate(registration) {
                    Ok(registered) => execution = codex.then_some((registered, digest)),
                    Err(error) => {
                        self.never_launched(&spec, &id, Some(generation));
                        return Err(Refusal::from(error).into());
                    }
                }
                (Some(gate), Some(generation))
            }
            None => (None, None),
        };
        #[cfg(test)]
        if let Some(hook) = &self.before_gate {
            hook();
        }
        let descendants = self.launcher.executor().supervise_descendants();
        // 開始の許可まで止めておけない起動先（別の端末の ssh）は、フェンスを確かめる区間の中で起こす。
        let holds = self.launcher.can_hold(&spec);
        let exited = Arc::new(OnceLock::new());
        let started_at = Instant::now();
        let open = Arc::new(Mutex::new(HashSet::new()));
        let (pid, child, input, stdout, machine) = {
            // ゲートのロックを持ったまま、フェンスの確認と起動を行う（停止の要求はこのロックを待つ）。
            let mut slot = gate.as_ref().map(|gate| lock(&gate.slot));
            if let (Some(held), Some(port)) = (slot.as_mut(), &self.stop_port) {
                let refuse = if !matches!(**held, Slot::Waiting) {
                    // 停止の要求が、子を起こす前に先に取り消した。
                    Some(Refusal::Fenced)
                } else if port.fence().refuses(pass) {
                    Some(Refusal::Fenced)
                } else {
                    None
                };
                if let Some(refusal) = refuse {
                    // 子は起こしていない。起動しなかったことで確定して外す。
                    **held = Slot::Cancelled;
                    if let Some(generation) = generation {
                        port.retire(&id.0, generation, NEVER_LAUNCHED);
                    }
                    drop(slot);
                    self.never_launched(&spec, &id, generation);
                    return Err(refusal.into());
                }
            }
            self.used_generations.extend(launch_generation);
            // 子は停止状態で起こす（実行役のプログラムはまだ動かない）。OS のハンドルとプロセスグループを
            // 持った状態で、監督者を結び付け、フェンスをもう一度確かめてから動かす。
            let launch = || match &prepared.program {
                None => self.launcher.launch_held(&spec),
                Some(_) => {
                    let executor = self.launcher.executor();
                    if let Some(recheck) = executor.launch_recheck(&spec, &prepared) {
                        recheck().map_err(refused)?;
                    }
                    self.launcher.launch_prepared(&spec, &prepared)
                }
            };
            let launched = match &self.stop_port {
                // 起こした時点で動き出すので、フェンスの更新と直列にする。起こしたものは登録に残り、停止の証拠は
                // 出せない（登録の監督の方式が `ProcessWide`）。
                Some(port) if !holds => port
                    .with_open_fence(pass, launch)
                    .unwrap_or_else(|error| Err(AgentError::from(Refusal::from(error)).into())),
                _ => launch(),
            };
            match launched {
                Ok(CliChild {
                    pid,
                    stdin: mut writer,
                    stdout,
                }) => {
                    if descendants {
                        // 直接の子が自分で終わっても、回収する前に残りの子孫を止める。回収したあとは、グループの番号が
                        // 使い回され得るので送れない。停止ポートから見える（回収できる）ようになる前に決める。
                        writer.begin_stop();
                    }
                    // 取り出せなくても、書くときに「閉じている」になるだけで、監督は続ける。
                    let stdin = writer.take_input().unwrap_or_else(|| Box::new(NoInput));
                    let input = Arc::new(match self.launcher.executor().route() {
                        ExecutorRoute::ClaudeCode => InputThread::new(stdin),
                        ExecutorRoute::CodexAppServer => {
                            InputThread::queued(stdin, self.write_limit)
                        }
                    });
                    let child = Arc::new(Mutex::new(writer));
                    let mut machine = self.launcher.executor().session(
                        &spec,
                        id.clone(),
                        spec.host_or(&self.host),
                        pid,
                    );
                    if let Some(generation) = launch_generation {
                        machine.set_generation(generation);
                    }
                    let machine = Arc::new(Mutex::new(machine));
                    if let (Some(slot), Some(gate), Some(port)) =
                        (slot.as_mut(), gate.as_ref(), &self.stop_port)
                    {
                        let supervisor = Arc::new(ChildSupervisor {
                            child: Arc::clone(&child),
                            input: Arc::clone(&input),
                            machine: Arc::clone(&machine),
                            open: Arc::clone(&open),
                            events: gate.events.clone(),
                            grace: gate.grace,
                            reap_limit: self.reap_limit,
                            whole_unit: self.launcher.supervision(&spec)
                                == Supervision::ExecutionUnit,
                            exited: Arc::clone(&exited),
                            sup: OnceLock::new(),
                        });
                        **slot = Slot::Attached(Arc::clone(&supervisor));
                        // 開始の許可は、ハンドルを持ってフェンスを確かめた同じ排他区間で出す。確認と解放は
                        // フェンスの更新と直列なので、確認のあとに停止が割り込んで解放されることはない。
                        let released = if holds {
                            port.with_open_fence(pass, || lock(&child).release())
                        } else {
                            Ok(Ok(()))
                        };
                        let refused = match released {
                            Err(error) => Some(Refusal::from(error).into()),
                            Ok(Err(error)) => Some(registration_failed(error)),
                            Ok(Ok(())) => None,
                        };
                        if let Some(refused) = refused {
                            // 子は存在する。止めて回収まで確かめ、確かめられたときだけ登録を外す。
                            let _ = supervisor.terminate_and_reap();
                            let Observation::ExitedAndReaped(proof) = supervisor.observe() else {
                                let mut left = Unreaped::new(child, descendants, generation);
                                left.execution = execution;
                                keep_unreaped(&mut self.unreaped, id, left);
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
                            let _ = reap(&child, Duration::ZERO, self.reap_limit);
                            let left = Unreaped::new(child, descendants, generation);
                            keep_unreaped(&mut self.unreaped, id, left);
                            return Err(error);
                        }
                    }
                    (pid, child, input, stdout, machine)
                }
                Err(LaunchFailure { error, child: left }) => {
                    let left = left.map(|child| Arc::new(Mutex::new(*child)));
                    let mut launched = true;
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
                                **slot = Slot::Unsettled(left.clone());
                            }
                            // 子を一度も起こしていない。起動しなかったことで確定して外す。
                            _ => {
                                launched = false;
                                **slot = Slot::Cancelled;
                                if let Some(generation) = generation {
                                    port.retire(&id.0, generation, NEVER_LAUNCHED);
                                }
                            }
                        }
                    }
                    drop(slot);
                    if !launched {
                        self.never_launched(&spec, &id, generation);
                    }
                    if let Some(child) = left {
                        let mut left = Unreaped::new(child, descendants, generation);
                        left.execution = execution;
                        keep_unreaped(&mut self.unreaped, id, left);
                    }
                    return Err(error);
                }
            }
        };
        // 起動する CLI の版（#225 の③）。登録後に問い合わせる。読めなくても起動は止めない。
        // 別プロセスで `--version` を動かす問い合わせは、OS の監督（停止の登録）の外で実行役の実行ファイルを
        // 動かすことになるので、停止の監督下では行わない。版は CLI の最初の `init` が知らせる。
        let version = if prepared.program.is_some() {
            prepared.version.clone()
        } else if gate.is_some() {
            None
        } else {
            self.launcher.cli_version(&spec)
        };
        if let Some(version) = &version {
            lock(&machine).note_cli_version(version.clone());
        }
        let started = lock(&machine).started(now());
        let sup = Supervised {
            child: Arc::clone(&child),
            input: Arc::clone(&input),
            machine: Arc::clone(&machine),
            events: self.events.clone(),
            generation: Arc::new(Mutex::new(launch_generation)),
            comm_ok: Arc::new(AtomicBool::new(true)),
            reaping: Arc::new(AtomicBool::new(false)),
            open,
            close_grace: self.close_grace,
            reap_limit: self.reap_limit,
            interrupt_timeout: self.interrupt_timeout,
            turn_timeout: self.rpc_timeout,
            descendants,
            reclaim: execution
                .as_ref()
                .map(|(registered, _)| Arc::new(Reclaim::new(registered.clone()))),
        };
        if let (Some(port), Some((_, scope))) = (self.stop_port.clone(), execution) {
            let (sup, exited) = (sup.clone(), Arc::clone(&exited));
            thread::spawn(move || reclaim::run(sup, port, scope, exited));
        }
        if let Some(gate) = &gate
            && let Slot::Attached(supervisor) = &*lock(&gate.slot)
        {
            let _ = supervisor.sup.set(sup.clone());
        }
        input.on_broken({
            let sup = sup.clone();
            move || approvals::begin_reap(&sup, Some(why::UNWRITABLE))
        });
        // 最初に書く行（Codex の initialize）。Claude は空。読むスレッドはまだいないので、ほかの行と競わない。
        let first_lines = sup.emit(started);
        let write_failed = write_lines(&child, &input, first_lines, WRITE_LIMIT).err();
        let reader = {
            let sup = sup.clone();
            thread::spawn(move || read_loop(stdout, &sup, &exited))
        };
        self.sessions.insert(
            id.clone(),
            Handle {
                pid,
                child,
                input,
                machine,
                reader,
                sup,
                generation,
                outside: spec.remote.is_some(),
                contained: self.launcher.supervision(&spec) == Supervision::ExecutionUnit,
                closed: false,
                reclaimed: false,
            },
        );
        if let Some(error) = write_failed {
            let _ = self.close(&id);
            return Err(error);
        }
        // 準備ができるのを待たない実行役（Codex）では、最初の発言も、準備ができてから見張りが渡す。
        if let Some(recheck) = self.launcher.executor().launch_recheck(&spec, &prepared) {
            let todo = Preparation {
                recheck,
                prompt: spec.prompt.take(),
                started_at,
                init_timeout: self.init_timeout,
                rpc_timeout: self.rpc_timeout,
            };
            let (sup, session) = (self.handle(&id)?.sup.clone(), id.clone());
            thread::spawn(move || prepare::watch(&sup, session, todo));
        }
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
        // 技能の一覧を聞く（#2431）。最初の発言のあとに書くので、書けなくても起動と最初の発言は変わらない。
        // 答えは待たず、読むスレッドが受け取る。
        let handle = self.handle(&id)?;
        let ask = lock(&handle.machine).ask_skills();
        if let Some(ask) = ask
            && let Err(error) = handle.input.write(vec![ask], WRITE_LIMIT)
        {
            eprintln!("deck-agent: 技能の一覧を聞けない: {error}");
        }
        let pid = handle.pid;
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
        self.refuse_while_reaping(session)?;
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

    fn start_turn(
        &mut self,
        session: &SessionId,
        text: &str,
        attempt: &str,
    ) -> Result<(), AgentError> {
        self.refuse_while_reaping(session)?;
        let turn = TurnId(new_uuid()?);
        self.apply_within(session, WRITE_LIMIT, |machine| {
            Ok(((), machine.start_turn(text, attempt, turn, now())?))
        })
    }

    fn can_start_turn(&self, session: &SessionId) -> bool {
        self.sessions.get(session).is_some_and(|handle| {
            handle.sup.can_write()
                && handle.input.refusal().is_none()
                && lock(&handle.machine).can_start_turn()
        })
    }

    fn can_send_now(&self, session: &SessionId) -> bool {
        self.sessions.get(session).is_some_and(|handle| {
            !handle.sup.reaping.load(Ordering::SeqCst)
                && !handle.input.unknown()
                && lock(&handle.machine).can_send_now()
        })
    }

    fn send_now(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.refuse_while_reaping(session)?;
        let turn = TurnId(new_uuid()?);
        let request_id = new_uuid()?;
        let queued = self.apply(session, |machine| {
            machine.send_now(text, images, turn.clone(), &request_id, now())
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

    fn may_hold(&self, session: &SessionId, request_id: &str) -> bool {
        self.handle(session)
            .is_ok_and(|handle| lock(&handle.machine).may_hold(request_id))
    }

    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError> {
        let request_id = new_uuid()?;
        self.apply(session, |machine| {
            machine.interrupt(&request_id, now()).map(|out| ((), out))
        })
    }

    /// 「回収待ち」のセッションは、待たずに1回だけ確かめ直す。
    fn close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        if self.unreaped.contains_key(session) {
            return self.recheck(session);
        }
        if self.handle(session)?.sup.reclaim.is_some() {
            self.ask_to_end(session);
            return self.wait_reclaimed(session, None);
        }
        let handle = self
            .sessions
            .remove(session)
            .ok_or_else(|| AgentError::NotOwned(session.clone()))?;
        self.begin_shutdown(&handle, true);
        let mut closed = self.finish_close(vec![(session.clone(), handle)], None);
        closed.remove(0)
    }

    fn begin_close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        if self.launcher.executor().route() != ExecutorRoute::CodexAppServer {
            return self.close(session);
        }
        // 会話になる前に失敗した子は、もう止めている。
        if self.unreaped.contains_key(session) {
            return Err(AgentError::NotReaped);
        }
        let told = self.handle(session)?.reclaimed;
        self.ask_to_end(session);
        if told {
            // 終わりはもう渡してある。
            self.settle_reclaimed(session);
        }
        Ok(())
    }

    /// 全部に先に終わりを頼み、待つ時間を分け合う。
    fn close_all(&mut self, sessions: &[SessionId]) -> Vec<Result<(), AgentError>> {
        let end = Instant::now() + self.close_all_limit;
        if self.launcher.executor().route() == ExecutorRoute::CodexAppServer {
            sessions.iter().for_each(|session| self.ask_to_end(session));
            let wait = |session| self.wait_reclaimed(session, Some(end));
            return sessions.iter().map(wait).collect();
        }
        let mut handles = Vec::new();
        for session in sessions {
            if !self.unreaped.contains_key(session)
                && let Some(handle) = self.sessions.remove(session)
            {
                self.begin_shutdown(&handle, false);
                handles.push((session.clone(), handle));
            }
        }
        let asked: Vec<_> = handles.iter().map(|(session, _)| session.clone()).collect();
        let closed = self.finish_close(handles, Some(end));
        let mut closed: HashMap<_, _> = asked.into_iter().zip(closed).collect();
        sessions
            .iter()
            .map(|session| {
                closed
                    .remove(session)
                    .unwrap_or_else(|| self.close(session))
            })
            .collect()
    }

    fn set_pausing(&mut self, session: &SessionId, pausing: bool) -> Result<(), AgentError> {
        self.apply(session, |machine| {
            Ok(((), machine.set_pausing(pausing, now())))
        })
    }

    fn skills(&self, session: &SessionId) -> Option<Vec<SessionSkill>> {
        let handle = self.sessions.get(session).filter(|handle| !handle.closed)?;
        let machine = lock(&handle.machine);
        machine.exit_code().is_none().then(|| machine.skills())?
    }

    fn pause_view(&self, session: &SessionId) -> Option<PauseView> {
        let machine = lock(&self.sessions.get(session)?.machine);
        machine.exit_code().is_none().then(|| machine.pause_view())
    }

    fn take_stops(&mut self) -> Vec<PauseStop> {
        let mut stops = std::mem::take(&mut self.stops);
        for handle in self.sessions.values() {
            stops.extend(lock(&handle.machine).take_stops());
        }
        stops
    }

    fn left_nothing(&self, session: &SessionId) -> bool {
        self.emptied.contains(session)
    }

    fn drain_events(&mut self) -> Vec<DeckEvent> {
        for handle in self.sessions.values() {
            // 読むスレッドの出来事と入れ替わらないよう、放す前に渡す。
            let mut machine = lock(&handle.machine);
            let out = machine.tick(now());
            handle.sup.emit(out);
        }
        // 直接の子の終わりは、標準出力が閉じるのを待たずに確かめる（孫が開いたままにすることがある）。
        let now = Instant::now();
        let due = |kept: &Unreaped<_>| kept.next.is_some_and(|next| next <= now);
        let due = self.unreaped.iter().filter(|(_, kept)| due(kept));
        let due: Vec<SessionId> = due.map(|(id, _)| id.clone()).collect();
        for id in due {
            // 確かめられなければ、次の回に見る。
            let _ = self.recheck(&id);
        }
        // 先に終わりを見てから集める。逆だと、終わりの出来事を渡す前に「回収待ち」から外れる。
        let ended = self.sessions.iter().filter(|(_, handle)| {
            let done = handle.sup.reclaim.as_ref().is_some_and(|r| r.done());
            done && !handle.reclaimed
        });
        let ended: Vec<SessionId> = ended.map(|(id, _)| id.clone()).collect();
        let mut events = Vec::new();
        for sent in self.received.try_iter() {
            match sent {
                Sent::Event(event) => events.push(*event),
                Sent::Signal(signal) => self.signals.push(signal),
            }
        }
        if let Some(hook) = &self.after_collect_hook {
            hook();
        }
        self.unreaped.retain(|_, kept| kept.next.is_some());
        for id in ended {
            self.settle_reclaimed(&id);
        }
        events
    }

    fn unreaped(&self) -> Vec<SessionId> {
        let reclaiming = self.sessions.iter().filter(|(_, handle)| {
            let begun = handle.sup.reclaim.as_ref().and_then(|r| r.begun());
            begun.is_some() && !handle.reclaimed
        });
        let reclaiming = reclaiming.map(|(id, _)| id);
        self.unreaped.keys().chain(reclaiming).cloned().collect()
    }

    fn drain_spans(&mut self) -> Vec<TraceSpan> {
        self.spans_received.try_iter().collect()
    }

    fn drain_limits(&mut self) -> Vec<LimitSeen> {
        self.limits_received.try_iter().collect()
    }

    fn drain_signals(&mut self) -> Vec<ExecutorSignal> {
        std::mem::take(&mut self.signals)
    }

    fn live_sessions(&self) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, handle)| !handle.gone())
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn background_sessions(&self) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, handle)| {
                let machine = lock(&handle.machine);
                machine.exit_code().is_none() && machine.background_tasks() > 0
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn executor_name(&self) -> &'static str {
        self.launcher.executor().name()
    }

    fn mark_bot_work(&mut self, session: &SessionId) -> Result<(), AgentError> {
        let handle = self.handle(session)?;
        if let (Some(port), Some(generation)) = (&self.stop_port, handle.generation) {
            if !port.mark_bot_work(&session.0, generation) {
                // 登録がないのは、終わりを確かめて外したあと。
                return Err(AgentError::NotOwned(session.clone()));
            }
            if handle.outside {
                port.record_outside(&session.0, generation, OutsideNote::Runs { bot: true })
                    .map_err(Refusal::from)?;
            }
        }
        Ok(())
    }

    fn write_unknown(&self, session: &SessionId) -> bool {
        self.sessions
            .get(session)
            .is_some_and(|handle| handle.input.unknown())
    }

    fn fence(&self) -> Fence {
        self.stop_port.as_ref().map_or(Fence::Open, StopPort::fence)
    }

    fn approval_fingerprint(&self, session: &SessionId, request_id: &str) -> Option<String> {
        lock(&self.sessions.get(session)?.machine).approval_fingerprint(request_id)
    }

    fn generation(&self, session: &SessionId) -> Option<LaunchGeneration> {
        let handle = self.sessions.get(session)?;
        let ready = lock(&handle.machine).readiness() == Readiness::Ready;
        (ready && !handle.gone())
            .then(|| *lock(&handle.sup.generation))
            .flatten()
    }

    fn approval_sender(
        &mut self,
        _route: ExecutorRoute,
        session: &SessionId,
        _generation: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, ApprovalAnswerErrorKind> {
        let handle = self.sessions.get(session);
        let handle = handle.ok_or(ApprovalAnswerErrorKind::StaleGeneration)?;
        if self.launcher.executor().route() != ExecutorRoute::CodexAppServer {
            return Err(ApprovalAnswerErrorKind::WrongRoute);
        }
        // 頼まれた経路と世代は、答えを受けるセッションが見る。
        Ok(Box::new(approvals::Sender {
            sup: handle.sup.clone(),
            clock: Arc::clone(&self.clock),
            write_limit: self.write_limit,
            pre_writer_hook: self.pre_writer_hook.clone(),
            pre_recovery_hook: self.pre_recovery_hook.clone(),
        }))
    }
}

/// 停止の監督下で、実行の開始を断った理由。再開すればやり直せる `Fenced` だけを、ほかの失敗と分けて返す。
enum Refusal {
    /// 停止のフェンスが閉じている（停止の要求が、起動の前に取り消した場合を含む）。
    Fenced,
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
            Refusal::Fenced => AgentError::Fenced(FencedWhy::Paused),
            Refusal::Closed => registration_failed("停止ポートが閉じている"),
            Refusal::NotRegistered(reason) => registration_failed(reason),
        }
    }
}

fn refused(error: LaunchPreparationError) -> AgentError {
    AgentError::Spawn(format!("起動を断った: {}", error.as_str()))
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
    /// 子を起こしたあとに失敗し、回収を確かめられていない。確認が取れるまで終了とは言わない。子は、起動役が返せた
    /// ときだけある。
    Unsettled(Option<Arc<Mutex<W>>>),
    /// 子を起こして、監督者を結び付けた。
    Attached(Arc<ChildSupervisor<W>>),
}

/// 子を起こす前に登録する監督者（開始前ゲート）。起動前に停止の要求が来たら「起動しない」で確定し、
/// 起動後なら子の監督者へ委ねる。
struct GatedSupervisor<W> {
    slot: Mutex<Slot<W>>,
    events: Sinks,
    grace: Duration,
    /// 別の端末（ssh）で動かす。
    outside: bool,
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
            Slot::Unsettled(Some(child)) => observe(child),
            Slot::Waiting | Slot::Unsettled(None) => Observation::Alive,
        }
    }

    fn end_leftovers(&self, after: Duration) -> bool {
        self.attached()
            .is_some_and(|child| child.end_leftovers(after))
    }

    fn outside(&self) -> Option<bool> {
        let reaped = |child: &Mutex<W>| matches!(lock(child).try_wait(), Ok(Some(_)));
        let ended = || match &*lock(&self.slot) {
            Slot::Attached(child) => reaped(&child.child),
            Slot::Unsettled(Some(child)) => reaped(child),
            Slot::Cancelled | Slot::Settled(_) => true,
            Slot::Waiting | Slot::Unsettled(None) => false,
        };
        self.outside.then(ended)
    }
}

/// 子プロセスの OS ハンドル（`kill`／`wait`）を持つ監督者。runtime の Mutex も書き込みのスレッドも通らず、
/// セッションごとの Arc だけで動く。
struct ChildSupervisor<W> {
    child: Arc<Mutex<W>>,
    input: Arc<InputThread>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    /// 開いたままの承認要求（[`Supervised::open`]）。
    open: Arc<Mutex<HashSet<String>>>,
    events: Sinks,
    grace: Duration,
    reap_limit: Duration,
    /// 実行の全員を1つのまとまり（cgroup）として止められる。直接の子を回収したあとも、ほかの実行に届かない。
    whole_unit: bool,
    /// 直接の子の終わりを見た時刻。
    exited: Arc<OnceLock<Instant>>,
    /// 起動の途中で、後から入れる。
    sup: OnceLock<Supervised<W>>,
}

impl<W: CliWriter + 'static> ChildSupervisor<W> {
    /// 積むだけの口での中断。書けなかったことがここへ返らないので、届かないと分かっていれば先に断る。
    fn interrupt_queued(&self) -> Result<(), AgentError> {
        if let Some(exit) = lock(&self.child).try_wait()? {
            return Err(AgentError::Exited { code: exit.code });
        }
        if let Some(refused) = self.input.refusal() {
            return Err(refused);
        }
        // 起動の途中と、回収を始めたあとは、届かせられない。
        let sup = self.sup.get().ok_or(AgentError::InputStuck)?;
        let request_id = new_uuid()?;
        let mut machine = lock(&sup.machine);
        if !sup.can_write() {
            return Err(AgentError::InputStuck);
        }
        let out = machine.interrupt(&request_id, now())?;
        sup.emit(out);
        Ok(())
    }
}

impl<W: CliWriter + 'static> Supervisor for ChildSupervisor<W> {
    fn interrupt(&self) -> Result<(), String> {
        if self.input.unknown() {
            return Err(AgentError::InputStuck.to_string());
        }
        if self.input.is_queued() {
            return self.interrupt_queued().map_err(|e| e.to_string());
        }
        let request_id = new_uuid().map_err(|e| e.to_string())?;
        let replies = {
            let mut machine = lock(&self.machine);
            let out = machine
                .interrupt(&request_id, now())
                .map_err(|e| e.to_string())?;
            track_events(&self.open, &out);
            emit(&self.events, out)
        };
        write_lines(&self.child, &self.input, replies, WRITE_LIMIT).map_err(|e| e.to_string())
    }

    fn terminate_and_reap(&self) -> Result<(), String> {
        {
            let mut child = lock(&self.child);
            // 直接の子を回収する前に、実行の全員を止める（回収したあとは、グループの番号を使えない）。
            // 失敗しても、終わったかは下の回収と空の確認で決める。
            let _ = child.kill_group();
        }
        self.input.abandon();
        reap(&self.child, self.grace, self.reap_limit).map_err(|e| e.to_string())?;
        // 直接の子の回収だけでは終わりにしない。子孫を含むグループが空になるまで確かめる。
        settle_group(&self.child, self.grace)
            .map(|_| ())
            .ok_or_else(|| "子孫まで止められたかを確かめられない".to_string())
    }

    fn observe(&self) -> Observation {
        observe(&self.child)
    }

    fn end_leftovers(&self, after: Duration) -> bool {
        if !self.whole_unit {
            return false;
        }
        let mut child = lock(&self.child);
        if !matches!(child.try_wait(), Ok(Some(_)))
            || self.exited.get_or_init(Instant::now).elapsed() < after
            || child.group_empty() != Some(false)
        {
            return false;
        }
        child.kill_group().is_ok()
    }
}

impl<L: CliLauncher> Drop for CliRuntime<L> {
    fn drop(&mut self) {
        let children = self.sessions.values().map(|handle| &handle.child);
        let children: Vec<_> = children
            .chain(self.unreaped.values().map(|kept| &kept.child))
            .collect();
        for child in &children {
            let _ = lock(child).kill_group();
        }
        // drop では失敗を返せない。止めて回収するところまでを、全部で1つの期限の中で行う。
        let until = Instant::now() + self.reap_limit;
        for child in children {
            let left = until.saturating_duration_since(Instant::now());
            let _ = reap(child, Duration::ZERO, left);
        }
    }
}

/// スレッドが panic しても、ほかのセッションの操作と後始末は続ける。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 出来事・記録・知らせを渡し、CLI に書く行を返す。
fn emit(sinks: &Sinks, out: SessionOutput) -> Vec<String> {
    // 受け手は ClaudeRuntime が持つ。drop したあとのものは捨ててよい。
    // 枠の知らせは、同じ行の出来事（ターンの終わり）を取り出したときにそろっているように、先に渡す。
    for limit in out.limits {
        let _ = sinks.limits.send(limit);
    }
    for event in out.events {
        let _ = sinks.events.send(Sent::Event(Box::new(event)));
    }
    for signal in out.signals {
        sinks.signal(signal);
    }
    for span in out.spans {
        let _ = sinks.spans.send(span);
    }
    out.replies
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
    let since = Instant::now();
    loop {
        let over = since.elapsed() >= grace;
        if let Some(settled) = poll_group(&mut *lock(child), since, over) {
            return settled;
        }
        thread::sleep(POLL);
    }
}

/// [`settle_group`] の1回分。まだ待つなら `None`。`over` なら、空でなければ諦める。
fn poll_group<W: CliWriter>(
    child: &mut W,
    since: Instant,
    over: bool,
) -> Option<Option<ExitProof>> {
    let Some(process_group) = child.process_group() else {
        return Some(None);
    };
    match child.group_empty() {
        Some(true) => {
            return Some(Some(ExitProof {
                process_group,
                descendants_gone: true,
                never_launched: false,
            }));
        }
        None => return Some(None),
        Some(false) => {}
    }
    // 残りに送る手段がなければ、先に送った終了が効くのを少し待つだけにする。諦めるときも、一度は送る。
    let cannot = child.kill_group().is_err() && since.elapsed() >= SETTLE_WAIT;
    (over || cannot).then_some(None)
}

/// 終わらせている途中の段。
#[derive(Clone, Copy)]
enum Closing {
    /// 直接の子の終わりを待つ。
    Exit,
    /// 子孫の終わりを待つ（[`crate::Executor::supervise_descendants`]）。
    Descendants(ProcessExit, Instant),
    /// 子が残した子孫も止めて、グループが空になるのを待つ。
    Group(ProcessExit, Instant),
    /// 残りの出力を読み終えるのを待つ。子プロセスの子が stdout を開いたままのことがあるので、無期限には待たない。
    Output(ProcessExit, Option<ExitProof>, Instant),
}

/// 終わらせるときに待つ時間。
struct Waits {
    /// 直接の子が終わったあとの、段ごとの上限。
    grace: Duration,
    kill_at: Instant,
    give_up: Instant,
    end: Option<Instant>,
}

impl Closing {
    /// 待たずに、進めるだけ進める。まだ終わらなければ `None`。
    fn poll<W: CliWriter>(
        &mut self,
        handle: &Handle<W>,
        waits: &Waits,
    ) -> Option<Result<(ProcessExit, Option<ExitProof>), AgentError>> {
        loop {
            let now = Instant::now();
            let end = waits.end.is_some_and(|end| now >= end);
            let over = |since: Instant| end || now >= since + waits.grace;
            let mut child = lock(&handle.child);
            *self = match *self {
                Closing::Exit => match child.try_wait() {
                    Ok(Some(exit)) if handle.sup.descendants => Closing::Descendants(exit, now),
                    Ok(Some(exit)) => Closing::Group(exit, now),
                    // 確かめるのに失敗したのは「まだ分からない」なので、期限まで見直す。
                    Ok(None) | Err(_) => {
                        if end || now >= waits.kill_at {
                            let _ = child.kill_group();
                        }
                        let give_up = end || now >= waits.give_up;
                        return give_up.then_some(Err(AgentError::NotReaped));
                    }
                },
                Closing::Descendants(exit, since) => {
                    if !child.descendants_gone() {
                        // 直接の子を回収する前に、もう送ってある（`begin_stop`）。cgroup があれば、ここでも送れる。
                        let _ = child.kill_group();
                        return over(since).then_some(Err(AgentError::DescendantsRunning));
                    }
                    Closing::Group(exit, now)
                }
                Closing::Group(exit, since) => {
                    Closing::Output(exit, poll_group(&mut *child, since, over(since))?, now)
                }
                Closing::Output(exit, proof, since) => {
                    let read = handle.reader.is_finished() || over(since);
                    return read.then_some(Ok((exit, proof)));
                }
            };
        }
    }
}

/// 終わりを待って回収する。`grace` を過ぎたら止める信号を送り、さらに `limit` を過ぎたら諦める
/// （[`AgentError::NotReaped`]）。待つ間はロックを持たない。
fn reap<W: CliWriter>(
    child: &Mutex<W>,
    grace: Duration,
    limit: Duration,
) -> Result<ProcessExit, AgentError> {
    let kill_at = Instant::now() + grace;
    loop {
        let now = Instant::now();
        {
            let mut child = lock(child);
            // 確かめるのに失敗したのは「まだ分からない」なので、期限まで見直す。
            if let Ok(Some(exit)) = child.try_wait() {
                return Ok(exit);
            }
            if now >= kill_at {
                let _ = child.kill_group();
            }
        }
        if now >= kill_at + limit {
            return Err(AgentError::NotReaped);
        }
        thread::sleep(POLL);
    }
}

/// 終わったかを1回だけ見る。まだなら、止める信号を送り直す。待たない。子孫が消えるまで待つ実行役では、子孫まで見る。
fn try_reap<W: CliWriter>(
    child: &Mutex<W>,
    descendants: bool,
) -> Result<(ProcessExit, Option<ExitProof>), AgentError> {
    let mut locked = lock(child);
    // 先に見る。ほかで回収された子の番号は、別のプロセスのものになり得る。
    let Ok(Some(exit)) = locked.try_wait() else {
        let _ = locked.kill_group();
        return Err(AgentError::NotReaped);
    };
    if descendants && !locked.descendants_gone() {
        let _ = locked.kill_group();
        return Err(AgentError::DescendantsRunning);
    }
    drop(locked);
    let proof = match observe(child) {
        Observation::ExitedAndReaped(proof) => Some(proof),
        _ => None,
    };
    Ok((exit, proof))
}

/// 起動の途中で失敗した子が、止めても残っていれば持ち続ける。Codex は、消えたと証明できるまで残す。
fn keep_unreaped<W: CliWriter>(
    unreaped: &mut HashMap<SessionId, Unreaped<W>>,
    session: SessionId,
    left: Unreaped<W>,
) {
    if left.execution.is_some() || try_reap(&left.child, left.descendants).is_err() {
        unreaped.insert(session, left);
    }
}

/// 直接の子の回収と、子孫を含む消滅の確認。グループの ID と両方がそろうまで「終了」にしない。
fn observe<W: CliWriter>(child: &Mutex<W>) -> Observation {
    let mut child = lock(child);
    if !matches!(child.try_wait(), Ok(Some(_))) {
        return Observation::Alive;
    }
    match (child.process_group(), child.group_empty()) {
        (Some(process_group), Some(true)) => Observation::ExitedAndReaped(ExitProof {
            process_group,
            descendants_gone: true,
            never_launched: false,
        }),
        _ => Observation::Alive,
    }
}

/// 監督単位の終わりを待って回収する。子孫が消えるまで待つ実行役では、直接の子を回収したあと、子孫の停止まで
/// 確かめる。ほかの実行役では、直接の子の回収だけ（[`reap`]）。
fn reap_whole<W: CliWriter>(
    sup: &Supervised<W>,
    grace: Duration,
) -> Result<ProcessExit, AgentError> {
    let exit = reap(&sup.child, grace, sup.reap_limit)?;
    if sup.descendants {
        confirm_descendants_gone(&sup.child, sup.close_grace)?;
    }
    Ok(exit)
}

/// 子孫の停止を確認する。残っていれば止めて、猶予のあいだ確認し直す。確認できなければ
/// [`AgentError::DescendantsRunning`]（呼び出し側は枠を保持する）。
fn confirm_descendants_gone<W: CliWriter>(
    child: &Mutex<W>,
    grace: Duration,
) -> Result<(), AgentError> {
    let deadline = Instant::now() + grace;
    loop {
        {
            let mut child = lock(child);
            if child.descendants_gone() {
                return Ok(());
            }
            // 直接の子を回収する前に、もう送ってある（`begin_stop`）。cgroup があれば、ここでも送れる。
            let _ = child.kill_group();
        }
        if Instant::now() >= deadline {
            return Err(AgentError::DescendantsRunning);
        }
        thread::sleep(POLL);
    }
}

fn read_loop<R: CliReader, W: CliWriter + 'static>(
    mut stdout: R,
    sup: &Supervised<W>,
    exited: &OnceLock<Instant>,
) {
    loop {
        match stdout.read_line() {
            Ok(Some(line)) => {
                let (replies, fatal) = {
                    let mut machine = lock(&sup.machine);
                    let out = machine.line(&line, now());
                    let why = machine.fatal_why().unwrap_or(why::UNREADABLE);
                    (sup.emit(out), machine.fatal().then_some(why))
                };
                // 書けないのはプロセスが終わったときで、このあと stdout も閉じる。
                if let Err(error) = write_lines(&sup.child, &sup.input, replies, WRITE_LIMIT) {
                    sup.comm_ok.store(false, Ordering::SeqCst);
                    eprintln!("deck-agent: CLI への応答を書けない: {error}");
                }
                if let Some(why) = fatal {
                    // 必須フレームの破損・契約不一致：追加の RPC は送らず、実行の全員を止めて回収する。
                    sup.comm_ok.store(false, Ordering::SeqCst);
                    if sup.reclaim.is_some() {
                        approvals::begin_reap(sup, Some(why));
                    }
                    let _ = lock(&sup.child).kill_group();
                }
            }
            Ok(None) => break,
            Err(error) => {
                eprintln!("deck-agent: stdout を読めない: {error}");
                break;
            }
        }
    }
    if let Some(reclaim) = &sup.reclaim {
        // 終わりは、回収のスレッドが出す。書き込みのスレッドと見張りも、ここで終わる。
        reclaim.read_all();
        approvals::begin_reap(sup, Some(why::EXITED));
        return;
    }
    // 直接の子の終わり（と、待つ実行役では子孫の停止）を確認できるまで、終了（作業フォルダ・実行枠の解放の合図）を
    // 出さない。
    let exit = loop {
        match reap_whole(sup, sup.close_grace) {
            Ok(exit) => break exit,
            Err(_) => thread::sleep(RECHECK),
        }
    };
    exited.get_or_init(Instant::now);
    // 終わったことが先に見えて出来事が遅れることのないよう、排他を放す前に渡す。
    let mut machine = lock(&sup.machine);
    let out = machine.exit(exit.code, now());
    sup.emit(out);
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
            events: Sinks {
                events,
                spans,
                limits: mpsc::channel().0,
            },
            grace: Duration::from_millis(10),
            outside: false,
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
                port.set_fence(Fence::Paused);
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

    /// 引数を読み飛ばし、入力が閉じるまで待つプログラム。動いたら `<名前>-ran` に書く。
    #[cfg(target_os = "linux")]
    fn waiting(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\necho x >> '{}-ran'\nexec cat",
                path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        // 書いた直後の ETXTBSY を避けるため、動かせるまで待つ。
        while std::process::Command::new(&path)
            .arg("--probe")
            .status()
            .is_err()
        {
            thread::sleep(Duration::from_millis(10));
        }
        path
    }

    /// 別の端末（ssh）で動かす実行。本物の起動役と偽の ssh を、cgroup の有無の両方で通す。
    #[cfg(target_os = "linux")]
    fn remote(cells: bool) -> (Cells, std::path::PathBuf) {
        let mut c = self::cells();
        let ssh = waiting(c._dir.path(), "ssh");
        let ran = c._dir.path().join("ssh-ran");
        let mut launcher = ProcessCliLauncher::default();
        if cells {
            launcher = launcher.with_exec_cgroup(&c.fake.ready());
        }
        launcher.ssh_program = ssh;
        c.runtime = ClaudeRuntime::new(launcher, HostId("h".into()))
            .with_stop_port(c.port.clone())
            .with_close_grace(Duration::from_millis(300));
        c.spec.remote = Some(crate::RemoteHost {
            host: HostId("mac".into()),
            ssh: "user@mac".into(),
            keys: crate::SshKeys::default(),
            program: "/opt/claude".into(),
        });
        (c, ran)
    }

    #[cfg(target_os = "linux")]
    fn wait_until(mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < until, "待ちきれない");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// 開始の許可まで止めておけない起動先でも動かせる。手元の ssh が終わっても、接続先で終わった証拠にはしない。
    #[cfg(target_os = "linux")]
    #[test]
    fn a_remote_run_starts_and_the_end_of_ssh_is_never_evidence() {
        for cells in [false, true] {
            let (mut c, ran) = remote(cells);
            c.runtime
                .start(c.spec.clone())
                .unwrap_or_else(|e| panic!("cell={cells}: {e}"));
            wait_until(|| ran.exists());
            let before = ask(&c.port, crate::StopOp::CapabilityCheck);
            assert_eq!(before.supervision, crate::Supervision::ProcessWide);
            assert!(!before.proves_no_write());
            assert!(!ask(&c.port, crate::StopOp::Terminate).proves_no_write());
            let ssh_ended = |c: &Cells| c.port.outside_generations("s1")[0].ssh_ended;
            assert!(ssh_ended(&c), "終了を頼んで回収した");
            let _ = c.runtime.close(&SessionId("s1".into()));
            // 手元の ssh は終わって回収した。それでも未確認のまま残る。
            let after = ask(&c.port, crate::StopOp::CapabilityCheck);
            assert!(!after.proves_no_write(), "cell={cells}: {after:?}");
            assert_eq!(c.port.unproven().len(), 1, "cell={cells}");
            // 所有者が確かめたことも証拠にしない。あとから起こした世代には及ばない。
            c.port.confirm_outside("s1", &[1, 2]);
            assert!(!ask(&c.port, crate::StopOp::CapabilityCheck).proves_no_write());
            c.runtime.start(c.spec.clone()).unwrap();
            c.port.confirm_outside("s1", &[1, 2]);
            let mut now = c.port.outside_generations("s1");
            now.sort_by_key(|g| g.execution_generation);
            let seen: Vec<_> = now
                .iter()
                .map(|g| (g.execution_generation, g.ssh_ended, g.owner_confirmed))
                .collect();
            assert_eq!(seen, [(1, true, true), (2, false, false)], "cell={cells}");
            // サービスの PC の実行には印が付かない。
            let mut local = self::cells();
            local.runtime.start(local.spec.clone()).unwrap();
            assert!(local.port.outside_generations("s1").is_empty());
        }
    }

    /// 停止中は、別の端末の実行も起こさない（登録の前・登録のあとの両方）。
    #[cfg(target_os = "linux")]
    #[test]
    fn a_remote_run_is_not_started_while_the_fence_is_closed() {
        for cells in [false, true] {
            for late in [false, true] {
                let (mut c, ran) = remote(cells);
                if late {
                    let port = c.port.clone();
                    c.runtime.before_gate = Some(Arc::new(move || port.set_fence(Fence::Paused)));
                } else {
                    c.port.set_fence(Fence::Paused);
                }
                assert_eq!(
                    c.runtime.start(c.spec.clone()),
                    Err(AgentError::Fenced(FencedWhy::Paused))
                );
                thread::sleep(Duration::from_millis(100));
                assert!(!ran.exists(), "cell={cells} late={late}: 停止中に起きた");
                assert!(c.port.unproven().is_empty());
            }
        }
    }

    /// 直接の子が終わったあとに cgroup に残ったものは、猶予のあとに終える。直接の子が動いている間と、まとまりを
    /// 止められない実行（cgroup なし・別の端末）では、何も送らない。
    #[cfg(target_os = "linux")]
    #[test]
    fn leftovers_are_ended_only_after_the_direct_child_is_gone_and_the_grace_has_passed() {
        let mut c = cells();
        c.runtime.launcher = ProcessCliLauncher::default()
            .with_program(waiting(c._dir.path(), "claude"))
            .with_exec_cgroup(&c.fake.ready());
        c.runtime.start(c.spec.clone()).unwrap();
        let kill = c
            .fake
            .at(c.runtime.launcher.cells_root().expect("cgroup を使う"));
        let kill = kill.join("e-1/cgroup.kill");
        let sent = || std::fs::read_to_string(&kill).is_ok_and(|text| text == "1");
        assert!(!c.port.end_leftovers("s1", Duration::ZERO) && !sent());
        // 標準入力を閉じて、自分で終わらせる。
        c.runtime.sessions[&SessionId("s1".into())].input.close();
        wait_until(|| c.runtime.live_sessions().is_empty());
        assert!(!c.port.end_leftovers("s1", Duration::from_secs(3600)) && !sent());
        assert!(!c.port.end_leftovers("other", Duration::ZERO) && !sent());
        assert!(c.port.end_leftovers("s1", Duration::ZERO) && sent());
        // 送ったことは証拠にしない。
        assert!(!ask(&c.port, crate::StopOp::CapabilityCheck).proves_no_write());

        let (mut c, _) = remote(true);
        c.runtime.start(c.spec.clone()).unwrap();
        c.runtime.sessions[&SessionId("s1".into())].input.close();
        wait_until(|| c.runtime.live_sessions().is_empty());
        assert!(!c.port.end_leftovers("s1", Duration::ZERO));

        // cgroup を使わない実行は、子孫が残っていても送らない（回収したあとのグループの番号は使い回される）。
        let mut c = self::cells();
        let program = waiting(c._dir.path(), "claude");
        let left = c._dir.path().join("left");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nsleep 300 </dev/null >/dev/null 2>&1 &\necho $! > '{}'\nexec cat",
                left.display()
            ),
        )
        .unwrap();
        c.runtime.launcher = ProcessCliLauncher::default().with_program(program);
        c.runtime.start(c.spec.clone()).unwrap();
        let pid = || {
            let text = std::fs::read_to_string(&left).unwrap_or_default();
            text.trim().parse::<u32>().ok()
        };
        wait_until(|| pid().is_some());
        c.runtime.sessions[&SessionId("s1".into())].input.close();
        wait_until(|| c.runtime.live_sessions().is_empty());
        let ended = c.port.end_leftovers("s1", Duration::ZERO);
        let killed = std::process::Command::new("kill")
            .arg(pid().unwrap().to_string())
            .status()
            .unwrap();
        assert!(!ended && killed.success());
    }

    /// 接続先の実行は、起こす前と、あとから bot の仕事を受けたときに残す。残せなければ起こさない。
    #[cfg(target_os = "linux")]
    #[test]
    fn a_remote_run_is_recorded_before_it_starts() {
        let (mut c, ran) = remote(true);
        c.spec.started_by = StartedBy::Manual;
        let seen: Arc<Mutex<Vec<(String, u64, OutsideNote)>>> = Arc::default();
        c.port.set_outside_record(|_, _, _| Err("書けない".into()));
        assert!(c.runtime.start(c.spec.clone()).is_err());
        assert!(!ran.exists() && c.port.unproven().is_empty());
        let notes = Arc::clone(&seen);
        c.port.set_outside_record(move |id, generation, note| {
            lock(&notes).push((id.into(), generation, note));
            Ok(())
        });
        c.runtime.start(c.spec.clone()).unwrap();
        c.runtime.mark_bot_work(&SessionId("s1".into())).unwrap();
        let runs = |bot| ("s1".to_string(), 2, OutsideNote::Runs { bot });
        assert_eq!(*lock(&seen), [runs(false), runs(true)]);
        // 起こさなかったと確定したら、その世代だけを外す（停止が先に来た・起こす直前に閉じた・ssh がない）。
        for how in 0..3 {
            let (mut c, _) = remote(true);
            let port = c.port.clone();
            match how {
                0 => {
                    c.runtime.before_gate = Some(Arc::new(move || {
                        ask(&port, crate::StopOp::Terminate);
                    }))
                }
                1 => c.runtime.before_gate = Some(Arc::new(move || port.set_fence(Fence::Paused))),
                _ => c.runtime.launcher.ssh_program = "/no/such/ssh".into(),
            }
            let seen: Arc<Mutex<Vec<(u64, OutsideNote)>>> = Arc::default();
            let notes = Arc::clone(&seen);
            c.port.set_outside_record(move |_, generation, note| {
                lock(&notes).push((generation, note));
                Ok(())
            });
            assert!(c.runtime.start(c.spec.clone()).is_err());
            let expected = [
                (1, OutsideNote::Runs { bot: true }),
                (1, OutsideNote::NeverLaunched),
            ];
            assert_eq!(*lock(&seen), expected, "{how}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 合図は、同じ回の出来事より後に取り出される。
    #[test]
    fn signals_follow_the_events_of_the_same_output() {
        let (events, received) = mpsc::channel();
        let sinks = Sinks {
            events,
            spans: mpsc::channel().0,
            limits: mpsc::channel().0,
        };
        let event = DeckEvent::MessageDelta(deck_api::MessageDelta {
            session: SessionId("s".into()),
            turn_id: None,
            text: "a".into(),
        });
        let accepted = ExecutorSignal::TurnAccepted {
            session: SessionId("s".into()),
            generation: LaunchGeneration(1),
            attempt: "a".into(),
        };
        emit(
            &sinks,
            SessionOutput {
                events: vec![event],
                signals: vec![accepted],
                ..SessionOutput::default()
            },
        );
        let order: Vec<Sent> = received.try_iter().collect();
        assert!(matches!(order[..], [Sent::Event(_), Sent::Signal(_)]));
    }
}
