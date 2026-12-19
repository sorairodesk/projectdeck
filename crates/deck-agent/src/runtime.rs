//! [`AgentRuntime`] の実装。

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deck_api::{DeckEvent, HostId, SendOutcome, SessionId, Timestamp, TraceSpan, TurnId};

use crate::{
    AgentError, AgentRuntime, AnswerCause, AnswerDelivery, ApprovalAnswer, ApprovalAnswerError,
    ApprovalAnswerErrorKind, ApprovalAnswerOutcome, ApprovalAnswerPlan, ApprovalAnswerSessionError,
    ApprovalExpiry, ApprovalExpiryOutcome, ApprovalRecovery, CliChild, CliLauncher, CliReader,
    CliWriter, ExecutorSession, ExpireApprovalError, ExpireApprovalErrorKind, ExpiryDeliveryCause,
    ExpiryPlan, ExpiryPlanKind, FrameWrite, ImageInput, LaunchGeneration, LaunchKind, LaunchSpec,
    PermissionDecision, ProcessCliLauncher, ProcessExit, Readiness, ReadinessStage, RecoveryTarget,
    ResumeBinding, SessionOutput, StartFrom, StartedSession,
};

/// 終わらせるときに、stdin を閉じてから kill するまで待つ時間。
const DEFAULT_CLOSE_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);
/// 子の起動と initialize 全体の期限（v2.9 §6.1）。
const DEFAULT_INIT_TIMEOUT: Duration = Duration::from_secs(10);
/// 認証・thread start/resume の各期限。
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// 中断を送ってから、終端の通知を待つ最長（超えたら元の世代を回収する）。
const DEFAULT_INTERRUPT_TIMEOUT: Duration = Duration::from_secs(5);

/// 1つの起動世代の子プロセスについて、承認の送達と回収に要るものをまとめた束。スレッドへ複製して渡す。
struct Supervised<W> {
    stdin: Arc<Mutex<W>>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    events: Sinks,
    /// この世代。writer 直前に読み直す（別の世代に承認を送らないため）。
    generation: Arc<AtomicU64>,
    /// 通信路が健全か。壊れたら、追加の RPC は送らず元の世代を直接回収する。
    comm_ok: Arc<AtomicBool>,
    /// 回収を始めた。
    reaping: Arc<AtomicBool>,
    /// 呼出し入力とは独立した監督記録：この世代で開いたまま（未解決）の承認要求の ID。
    open: Arc<Mutex<HashSet<String>>>,
    close_grace: Duration,
    interrupt_timeout: Duration,
}

impl<W> Clone for Supervised<W> {
    fn clone(&self) -> Self {
        Self {
            stdin: Arc::clone(&self.stdin),
            machine: Arc::clone(&self.machine),
            events: self.events.clone(),
            generation: Arc::clone(&self.generation),
            comm_ok: Arc::clone(&self.comm_ok),
            reaping: Arc::clone(&self.reaping),
            open: Arc::clone(&self.open),
            close_grace: self.close_grace,
            interrupt_timeout: self.interrupt_timeout,
        }
    }
}

struct Handle<W> {
    pid: u32,
    stdin: Arc<Mutex<W>>,
    machine: Arc<Mutex<Box<dyn ExecutorSession>>>,
    reader: JoinHandle<()>,
    sup: Supervised<W>,
}

/// writer 直前の検査の前に呼ぶ試験用の仕掛け（検査後に世代や範囲が変わるケースの注入）。
type PreWriterHook = Box<dyn Fn(&AtomicU64, &mut dyn ExecutorSession) + Send + Sync>;

/// 実行役の CLI（既定は `claude`）の子プロセスを持つ [`AgentRuntime`]。drop すると、持っているプロセスを
/// 止める。起動は `launcher` の [`CliLauncher::launch`] で行い、セッションの状態（出力の読み方）は
/// 同じ `launcher` の [`CliLauncher::executor`] で作る（#90）。
///
/// 子プロセス・stdin writer・stdout reader スレッド・世代ごとの終了と回収は、実行役によらずここが持つ
/// （v2.9 §2.2）。Claude の stream-json の起動・EOF・中断・drop は変えない。
pub struct CliRuntime<L: CliLauncher = ProcessCliLauncher> {
    launcher: L,
    host: HostId,
    close_grace: Duration,
    sessions: HashMap<SessionId, Handle<L::Writer>>,
    events: Sinks,
    received: Receiver<DeckEvent>,
    spans_received: Receiver<TraceSpan>,
    next_generation: u64,
    clock: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    init_timeout: Duration,
    rpc_timeout: Duration,
    interrupt_timeout: Duration,
    resume_binding: Option<ResumeBinding>,
    pre_writer_hook: Option<PreWriterHook>,
}

/// 既存の名前と構築口。Claude 既定の互換入口として残す。
pub type ClaudeRuntime<L = ProcessCliLauncher> = CliRuntime<L>;

/// 子プロセスを読むスレッドから、出来事と実行の記録を渡す先。
#[derive(Clone)]
struct Sinks {
    events: Sender<DeckEvent>,
    spans: Sender<TraceSpan>,
}

impl<L: CliLauncher> CliRuntime<L>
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
            next_generation: 0,
            clock: Arc::new(now),
            init_timeout: DEFAULT_INIT_TIMEOUT,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            interrupt_timeout: DEFAULT_INTERRUPT_TIMEOUT,
            resume_binding: None,
            pre_writer_hook: None,
        }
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

    /// 再開のときの保存済みの束縛（Codex）。なければ Codex の再開は断る。
    pub fn with_resume_binding(mut self, binding: ResumeBinding) -> Self {
        self.resume_binding = Some(binding);
        self
    }

    /// writer 直前の検査の前に呼ぶ。試験専用。
    #[doc(hidden)]
    pub fn with_pre_writer_hook(
        mut self,
        hook: impl Fn(&AtomicU64, &mut dyn ExecutorSession) + Send + Sync + 'static,
    ) -> Self {
        self.pre_writer_hook = Some(Box::new(hook));
        self
    }

    pub fn with_close_grace(mut self, grace: Duration) -> Self {
        self.close_grace = grace;
        self
    }

    /// Ready になるまで待つ。Claude は起動した時点で Ready。拒否・期限切れなら子を回収する側（呼び出し元）が
    /// `close` するので、ここは理由を返すだけ（未送信のまま初回の発言を送らない）。
    fn wait_ready(&self, session: &SessionId, started_at: Instant) -> Result<(), AgentError> {
        let handle = self.handle(session)?;
        let mut stage_since = (ReadinessStage::Initialize, started_at, self.init_timeout);
        loop {
            let readiness = lock(&handle.machine).readiness();
            let exited = lock(&handle.machine).exit_code().is_some();
            match readiness {
                Readiness::Ready => return Ok(()),
                Readiness::Rejected => {
                    return Err(AgentError::Spawn(
                        "起動を断った: 契約・版・認証・権限の確認に合わなかった".into(),
                    ));
                }
                Readiness::Initializing(stage) => {
                    if exited {
                        return Err(AgentError::Spawn("準備の前にプロセスが終わった".into()));
                    }
                    if stage != stage_since.0 {
                        stage_since = (stage, Instant::now(), self.rpc_timeout);
                    }
                    if stage_since.1.elapsed() >= stage_since.2 {
                        // 結果不明の要求は再送しない。初期化の期限切れは起動の失敗。
                        return Err(AgentError::Spawn(format!(
                            "初期化の期限切れ（{stage:?}）。起動を止めた"
                        )));
                    }
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// 人の承認の回答（Codex。v2.9 §3.1）。
    fn answer_approval_impl(
        &mut self,
        answer: ApprovalAnswer,
    ) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError> {
        use ApprovalAnswerErrorKind as K;
        let wrong = |kind| ApprovalAnswerError::not_needed(kind);
        let Some(handle) = self.sessions.get(&answer.session) else {
            return Err(wrong(K::StaleGeneration));
        };
        let now_ts = (self.clock)();
        let sup = handle.sup.clone();
        // 状態と計画の確定（消費を含む）までを、セッションの排他の中で行う。
        let planned = {
            let mut machine = lock(&sup.machine);
            match machine.answer_approval(&answer, now_ts) {
                Ok(plan) => {
                    let output = match &plan {
                        ApprovalAnswerPlan::Reply { output, .. }
                        | ApprovalAnswerPlan::Interrupt { output, .. } => output,
                    };
                    track_events(&sup.open, &output.events);
                    Ok(plan)
                }
                Err(error) => Err(error),
            }
        };
        let plan = match planned {
            Ok(plan) => plan,
            Err(error) => {
                let kind = match error {
                    ApprovalAnswerSessionError::WrongRoute => return Err(wrong(K::WrongRoute)),
                    ApprovalAnswerSessionError::StaleGeneration => {
                        return Err(wrong(K::StaleGeneration));
                    }
                    ApprovalAnswerSessionError::FingerprintMismatch => {
                        return Err(wrong(K::FingerprintMismatch));
                    }
                    ApprovalAnswerSessionError::AlreadyConsumed => {
                        return Err(wrong(K::AlreadyConsumed));
                    }
                    ApprovalAnswerSessionError::DeadlineElapsed { target } => {
                        // A2：返信は作らず、人の確定を判断待ちの終端として残し、元の世代を中断／回収する。
                        let out = lock(&sup.machine).close_after_deadline(&answer, now_ts);
                        track_events(&sup.open, &out.events);
                        emit(&self.events, out.events, out.spans);
                        let recovery = start_recovery(&sup, &target, true);
                        return Ok(outcome(
                            AnswerDelivery::NotSent,
                            AnswerCause::DeadlineAtAssembly,
                            recovery,
                        ));
                    }
                    ApprovalAnswerSessionError::RpcBindingMissing => K::RpcBindingMissing,
                    ApprovalAnswerSessionError::AdapterFailure => K::AdapterFailure,
                };
                // 元の未解決要求を独立した監督記録で確認できる場合だけ、一度だけ回収する。
                let recovery = recover_if_unresolved(&sup, &answer.request_id, answer.generation);
                return Err(ApprovalAnswerError { kind, recovery });
            }
        };
        match plan {
            ApprovalAnswerPlan::Interrupt { output, target, .. } => {
                emit(&self.events, output.events, output.spans);
                // A5：承認フレームを作らず、元のターンを中断する。
                let recovery = start_recovery(&sup, &target, true);
                Ok(outcome(
                    AnswerDelivery::NotSent,
                    AnswerCause::CancelUnrepresentable,
                    recovery,
                ))
            }
            ApprovalAnswerPlan::Reply { output, target } => {
                emit(&self.events, output.events, output.spans);
                let allow = answer.choice == crate::ApprovalChoice::AllowOnce;
                // writer 直前の期限検査は人回答の返信にだけ適用する。
                let written = self.write_approval(
                    &sup,
                    &answer.request_id,
                    allow,
                    Some(answer.deadline),
                    &output.replies,
                );
                // 回収先は承認の束縛が指す元のターン。書込み後に今のターンから取り直さない。
                let recover = |interrupt_ok: bool| start_recovery(&sup, &target, interrupt_ok);
                Ok(match written {
                    Written::Complete => outcome(
                        AnswerDelivery::Written,
                        AnswerCause::None,
                        ApprovalRecovery::NotNeeded,
                    ),
                    Written::DeadlineAtWriter => outcome(
                        AnswerDelivery::NotSent,
                        AnswerCause::DeadlineAtWriter,
                        recover(true),
                    ),
                    Written::Rejected => outcome(
                        AnswerDelivery::NotSent,
                        AnswerCause::WriterRejected,
                        recover(true),
                    ),
                    // 0バイト確定の書込み障害：通信が壊れているので追加の RPC は送らない。
                    Written::ZeroBytes => outcome(
                        AnswerDelivery::NotSent,
                        AnswerCause::WriterRejected,
                        recover(false),
                    ),
                    // 部分書込み・不明：破損し得る stdio に中断 RPC を足さず、即、回収する。
                    Written::Uncertain => outcome(
                        AnswerDelivery::Unknown,
                        AnswerCause::DeliveryUncertain,
                        recover(false),
                    ),
                })
            }
        }
    }

    /// 承認の期限処理（Codex。v2.9 §3.3）。
    fn expire_approval_impl(
        &mut self,
        expiry: ApprovalExpiry,
    ) -> Result<ApprovalExpiryOutcome, ExpireApprovalError> {
        use ExpireApprovalErrorKind as K;
        let wrong = |kind| ExpireApprovalError::not_needed(kind);
        let Some(handle) = self.sessions.get(&expiry.session) else {
            return Err(wrong(K::StaleGeneration));
        };
        let now_ts = (self.clock)();
        let sup = handle.sup.clone();
        let planned = {
            let mut machine = lock(&sup.machine);
            let result = machine.expire_approval(&expiry, now_ts);
            if let Ok(plan) = &result {
                let output = match plan {
                    ExpiryPlan::Decline { output, .. } | ExpiryPlan::Interrupt { output, .. } => {
                        output
                    }
                };
                track_events(&sup.open, &output.events);
            }
            result
        };
        let plan = match planned {
            Ok(plan) => plan,
            Err(kind) => {
                let recovery = match kind {
                    K::RpcBindingMissing | K::AdapterFailure => {
                        recover_if_unresolved(&sup, &expiry.request_id, expiry.generation)
                    }
                    // 経路・世代・指紋・既消費は、他の世代にも元の世代にも触れない。
                    _ => ApprovalRecovery::NotNeeded,
                };
                return Err(ExpireApprovalError { kind, recovery });
            }
        };
        match plan {
            ExpiryPlan::Interrupt { output, target, .. } => {
                emit(&self.events, output.events, output.spans);
                let recovery = start_recovery(&sup, &target, true);
                Ok(expiry_outcome(
                    ExpiryPlanKind::InterruptUnrepresentable,
                    AnswerDelivery::NotSent,
                    ExpiryDeliveryCause::DeclineUnrepresentable,
                    recovery,
                ))
            }
            ExpiryPlan::Decline { output, target } => {
                emit(&self.events, output.events, output.spans);
                // 期限側の拒否には、世代・束縛・範囲の検査だけ（期限の検査は適用しない）。
                let written =
                    self.write_approval(&sup, &expiry.request_id, false, None, &output.replies);
                // 回収先は承認の束縛が指す元のターン。書込み後に今のターンから取り直さない。
                let recover = |interrupt_ok: bool| start_recovery(&sup, &target, interrupt_ok);
                use ExpiryDeliveryCause as C;
                Ok(match written {
                    Written::Complete => expiry_outcome(
                        ExpiryPlanKind::Decline,
                        AnswerDelivery::Written,
                        C::None,
                        ApprovalRecovery::NotNeeded,
                    ),
                    Written::Rejected | Written::DeadlineAtWriter => expiry_outcome(
                        ExpiryPlanKind::Decline,
                        AnswerDelivery::NotSent,
                        C::WriterRejected,
                        recover(true),
                    ),
                    Written::ZeroBytes => expiry_outcome(
                        ExpiryPlanKind::Decline,
                        AnswerDelivery::NotSent,
                        C::ZeroByteWriteFailure,
                        recover(false),
                    ),
                    Written::Uncertain => expiry_outcome(
                        ExpiryPlanKind::Decline,
                        AnswerDelivery::Unknown,
                        C::DeliveryUncertain,
                        recover(false),
                    ),
                })
            }
        }
    }

    /// 単一 writer（stdin のロック）で承認の返信を書く。優先順は世代・束縛・許可範囲、期限、書込み。
    /// `deadline` は人回答の返信にだけ渡す。writer 直前の期限検査は人回答の返信にだけ適用し、期限側の拒否には世代・束縛・範囲の検査のみ（#90 設計 v2.9 §3.1・§3.3 手順4）。
    fn write_approval(
        &self,
        sup: &Supervised<L::Writer>,
        request_id: &str,
        allow: bool,
        deadline: Option<Timestamp>,
        frames: &[String],
    ) -> Written {
        let mut writer = lock(&sup.stdin);
        if let Some(hook) = &self.pre_writer_hook {
            let mut machine = lock(&sup.machine);
            hook(&sup.generation, &mut **machine);
        }
        let original = {
            let machine = lock(&sup.machine);
            machine.recovery_target().map(|target| target.generation)
        };
        let generation_ok = original.is_some_and(|g| g.0 == sup.generation.load(Ordering::SeqCst));
        let scope_ok = lock(&sup.machine).writer_scope_ok(request_id, allow);
        if !generation_ok || !scope_ok || !sup.comm_ok.load(Ordering::SeqCst) {
            return Written::Rejected;
        }
        // writer直前の期限検査は人回答の返信にだけ適用する（期限側の拒否は `deadline: None` で
        // 世代・束縛・範囲の検査のみ。#90 設計 v2.9 §3.1・§3.3 手順4、Opus 軽微1）。
        if let Some(deadline) = deadline
            && (self.clock)() >= deadline
        {
            return Written::DeadlineAtWriter;
        }
        for frame in frames {
            match writer.write_frame(frame) {
                FrameWrite::Complete => {}
                FrameWrite::ZeroBytes => {
                    sup.comm_ok.store(false, Ordering::SeqCst);
                    return Written::ZeroBytes;
                }
                FrameWrite::Partial | FrameWrite::Unknown => {
                    sup.comm_ok.store(false, Ordering::SeqCst);
                    return Written::Uncertain;
                }
            }
        }
        Written::Complete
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
            track_events(&handle.sup.open, &out.events);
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

    fn shutdown(&self, handle: &Handle<L::Writer>) -> Result<(), AgentError> {
        let busy = {
            let mut machine = lock(&handle.machine);
            machine.set_closing();
            machine.busy() && machine.exit_code().is_none()
        };
        if busy {
            // stdin を閉じるだけだと今のターンの終わりを待つので、先に止める。
            let out = lock(&handle.machine).interrupt(&new_uuid()?, now());
            if let Ok(out) = out {
                emit(&self.events, out.events, out.spans);
                // 書けなくても、このあと閉じるか止める。
                let _ = write_lines(&handle.stdin, &out.replies);
            }
        }
        let closed = lock(&handle.stdin).close_stdin();
        let exit = reap(&handle.stdin, self.close_grace);
        // 残りの出力を読み終えるのを少し待つ。子プロセスの子が stdout を開いたままのことがあるので、
        // 無期限には待たない。
        let deadline = Instant::now() + self.close_grace;
        while !handle.reader.is_finished() && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        if matches!(exit, Err(AgentError::DescendantsRunning)) {
            // 子孫の停止を確認できない：終了の出来事を出さず、セッションも手放さない（呼び出し側が再試行できる）。
            return Err(AgentError::DescendantsRunning);
        }
        let code = exit.as_ref().ok().and_then(|exit| exit.code);
        let out = lock(&handle.machine).exit(code, now());
        emit(&self.events, out.events, out.spans);
        closed.and(exit.map(|_| ()))
    }
}

impl<L: CliLauncher> AgentRuntime for CliRuntime<L>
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
        // 起動する CLI の版（#225 の③）。読めなくても起動は止めない。
        let mut version = self.launcher.cli_version(&spec);
        if version.is_none() && self.launcher.executor().requires_verified_version() {
            // 版の読み取りは裏で進む。版が確定している必要がある実行役は、起動の期限の枠内で待つ。
            let deadline = Instant::now() + self.init_timeout;
            while version.is_none() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
                version = self.launcher.cli_version(&spec);
            }
        }
        // 起動の前の検査（v2.9 §2.1）。Claude の既定は失敗しない。失敗したらプロセスを起動せず、
        // 他の実行役へ自動で代わらない。
        let kind = if matches!(spec.start, StartFrom::Resume(_)) {
            LaunchKind::Resume
        } else {
            LaunchKind::Start
        };
        self.launcher
            .executor()
            .prepare_launch(&crate::LaunchPreparationRequest {
                spec: &spec,
                kind,
                cli_version: version.clone(),
                resume: self.resume_binding.clone(),
            })
            .map_err(|error| AgentError::Spawn(format!("起動を断った: {}", error.as_str())))?;
        let started_at = Instant::now();
        let CliChild { pid, stdin, stdout } = self.launcher.launch(&spec)?;
        let stdin = Arc::new(Mutex::new(stdin));
        let mut machine =
            self.launcher
                .executor()
                .session(&spec, id.clone(), spec.host_or(&self.host), pid);
        self.next_generation += 1;
        let generation = LaunchGeneration(self.next_generation);
        machine.set_generation(generation);
        if let Some(version) = &version {
            machine.note_cli_version(version.clone());
        }
        let started = machine.started(now());
        let machine = Arc::new(Mutex::new(machine));
        let sup = Supervised {
            stdin: Arc::clone(&stdin),
            machine: Arc::clone(&machine),
            events: self.events.clone(),
            generation: Arc::new(AtomicU64::new(generation.0)),
            comm_ok: Arc::new(AtomicBool::new(true)),
            reaping: Arc::new(AtomicBool::new(false)),
            open: Arc::new(Mutex::new(HashSet::new())),
            close_grace: self.close_grace,
            interrupt_timeout: self.interrupt_timeout,
        };
        track_events(&sup.open, &started.events);
        emit(&self.events, started.events, started.spans);
        // 最初に書く行（Codex の initialize）。Claude は空。
        let write_failed = write_lines(&stdin, &started.replies).err();
        let reader = {
            let sup = sup.clone();
            thread::spawn(move || read_loop(stdout, &sup))
        };
        self.sessions.insert(
            id.clone(),
            Handle {
                pid,
                stdin,
                machine,
                reader,
                sup,
            },
        );
        if let Some(error) = write_failed {
            let _ = self.close(&id);
            return Err(error);
        }
        // 準備ができるまで（Codex：initialize → 認証 → thread）、初回の発言も送らない。
        if let Err(error) = self.wait_ready(&id, started_at) {
            let _ = self.close(&id);
            return Err(error);
        }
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
        // 元の世代の回収を始めたあとは、新規入力を受けない（stdin は閉じ、子は止まる途中）。
        if self.handle(session)?.sup.reaping.load(Ordering::SeqCst) {
            return Err(AgentError::Protocol("世代の回収中は入力を受けない".into()));
        }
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
            .get(session)
            .ok_or_else(|| AgentError::NotOwned(session.clone()))?;
        let result = self.shutdown(handle);
        // 子孫の停止を確認できなければ手放さない（もう一度 close で回収を試せる）。
        if !matches!(result, Err(AgentError::DescendantsRunning)) {
            self.sessions.remove(session);
        }
        result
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

    fn approval_fingerprint(&self, session: &SessionId, request_id: &str) -> Option<String> {
        lock(&self.sessions.get(session)?.machine).approval_fingerprint(request_id)
    }

    fn generation(&self, session: &SessionId) -> Option<LaunchGeneration> {
        let handle = self.sessions.get(session)?;
        if lock(&handle.machine).exit_code().is_some() {
            return None;
        }
        Some(LaunchGeneration(
            handle.sup.generation.load(Ordering::SeqCst),
        ))
    }

    fn answer_approval(
        &mut self,
        answer: ApprovalAnswer,
    ) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError> {
        CliRuntime::answer_approval_impl(self, answer)
    }

    fn expire_approval(
        &mut self,
        expiry: ApprovalExpiry,
    ) -> Result<ApprovalExpiryOutcome, ExpireApprovalError> {
        CliRuntime::expire_approval_impl(self, expiry)
    }
}

impl<L: CliLauncher> Drop for CliRuntime<L> {
    fn drop(&mut self) {
        for (_, handle) in self.sessions.drain() {
            let mut stdin = lock(&handle.stdin);
            // drop では失敗を返せない。止めて回収するところまで行う。
            let _ = stdin.kill();
            let _ = stdin.wait();
        }
    }
}

/// 書込みの結果（承認の返信）。
enum Written {
    Complete,
    DeadlineAtWriter,
    /// 世代・束縛・許可範囲の検査が書込み前に拒否した（0バイト）。
    Rejected,
    /// 書込み経路の障害で、0バイトと確定している。
    ZeroBytes,
    /// 部分書込み、または 0バイトも完全書込みも証明できない。
    Uncertain,
}

fn outcome(
    delivery: AnswerDelivery,
    cause: AnswerCause,
    recovery: ApprovalRecovery,
) -> ApprovalAnswerOutcome {
    // 表にない組合せは作らない。ここへ来る組合せは全て §3.1 の A1〜A6 のどれか。
    ApprovalAnswerOutcome::new(delivery, cause, recovery)
        .expect("承認の結果は §3.1 の表にある組合せだけ")
}

fn expiry_outcome(
    plan: ExpiryPlanKind,
    delivery: AnswerDelivery,
    cause: ExpiryDeliveryCause,
    recovery: ApprovalRecovery,
) -> ApprovalExpiryOutcome {
    ApprovalExpiryOutcome::new(plan, delivery, cause, recovery)
        .expect("期限の結果は §3.3 の5行だけ")
}

/// 元の世代を回収する。`interrupt_ok` かつ通信路が健全で、確認できたターンがあれば一度だけ中断を送り
/// `InterruptRequested`（中断期限を過ぎたら世代回収へ切り替える）。それ以外は、stdin を閉じて回収する。
/// 子が既に消えていれば `AlreadyGone`。別の世代には触れない。
fn start_recovery<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    target: &RecoveryTarget,
    interrupt_ok: bool,
) -> ApprovalRecovery {
    if sup.generation.load(Ordering::SeqCst) != target.generation.0 {
        // 世代の不一致だけで already_gone にはしない。元のハンドルで回収を開始する。
    }
    if child_gone(sup) {
        return ApprovalRecovery::AlreadyGone;
    }
    if sup.reaping.load(Ordering::SeqCst) {
        return ApprovalRecovery::Reaping;
    }
    if interrupt_ok && sup.comm_ok.load(Ordering::SeqCst) && target.turn_id.is_some() {
        let interrupted = new_uuid().ok().and_then(|request_id| {
            lock(&sup.machine)
                .interrupt_target(&request_id, target, now())
                .ok()
                .map(|out| {
                    emit(&sup.events, out.events, out.spans);
                    out.replies
                })
        });
        if let Some(frames) = interrupted
            && !frames.is_empty()
            && write_lines(&sup.stdin, &frames).is_ok()
        {
            let sup = sup.clone();
            let target = target.clone();
            thread::spawn(move || {
                let deadline = Instant::now() + sup.interrupt_timeout;
                while Instant::now() < deadline {
                    // 終端の確認は、元の世代・ターンについて行う（別のターンの busy は見ない）。
                    let (gone, settled) = {
                        let machine = lock(&sup.machine);
                        (
                            machine.exit_code().is_some(),
                            machine.target_settled(&target),
                        )
                    };
                    if gone || settled {
                        return; // 終端を確認した。
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                // 不達・終端未確認：元の世代を回収する。
                begin_reap(&sup);
            });
            return ApprovalRecovery::InterruptRequested;
        }
        // 中断を送れなかった（不達）：待たずに世代回収へ切り替える。
    }
    // 回収を始めた（子が終わったのは、こちらが始めた回収の結果かもしれない）。始める前に終わっていた場合だけが
    // `AlreadyGone`（上で返した）なので、ここは常に `Reaping`。
    begin_reap(sup);
    ApprovalRecovery::Reaping
}

/// 監督単位（直接の子と、同じプロセスグループの子孫）の全体が終わっている。親だけの終了では `true` にしない。
fn child_gone<W: CliWriter>(sup: &Supervised<W>) -> bool {
    let parent_gone = lock(&sup.machine).exit_code().is_some()
        || matches!(lock(&sup.stdin).try_wait(), Ok(Some(_)));
    parent_gone && lock(&sup.stdin).descendants_gone()
}

/// stdin を閉じ、猶予を過ぎたら kill して回収する（待つ間はロックを持たない）。一度だけ始める。
fn begin_reap<W: CliWriter + 'static>(sup: &Supervised<W>) {
    if sup.reaping.swap(true, Ordering::SeqCst) {
        return;
    }
    sup.comm_ok.store(false, Ordering::SeqCst);
    let sup = sup.clone();
    thread::spawn(move || {
        let _ = lock(&sup.stdin).close_stdin();
        let _ = reap(&sup.stdin, sup.close_grace);
    });
}

/// `rpc_binding_missing`／`adapter_failure` のとき、呼出し入力とは独立した監督記録で元の世代・要求が
/// 未解決と確認できた場合だけ、一度だけ元の世代を回収する。確認できなければ `NotNeeded`
/// （回収を開始していないという意味で、健全性の証明ではない）。
fn recover_if_unresolved<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    request_id: &str,
    generation: LaunchGeneration,
) -> ApprovalRecovery {
    let confirmed = generation.0 == sup.generation.load(Ordering::SeqCst)
        && lock(&sup.open).contains(request_id);
    if !confirmed {
        return ApprovalRecovery::NotNeeded;
    }
    if child_gone(sup) {
        return ApprovalRecovery::AlreadyGone;
    }
    begin_reap(sup);
    ApprovalRecovery::Reaping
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

/// 終わりを待って回収する。`grace` を過ぎたら kill する。待つ間はロックを持たない。
fn reap<W: CliWriter>(stdin: &Mutex<W>, grace: Duration) -> Result<ProcessExit, AgentError> {
    let deadline = Instant::now() + grace;
    let exit = loop {
        if let Some(exit) = lock(stdin).try_wait()? {
            break exit;
        }
        if Instant::now() >= deadline {
            let mut stdin = lock(stdin);
            stdin.kill()?;
            break stdin.wait()?;
        }
        thread::sleep(POLL);
    };
    // 直接の子が終わっても、子孫が残っていれば作業フォルダと実行枠を渡せない。グループごと止めて、
    // 停止を確認できなければ `DescendantsRunning`（呼び出し側は枠を保持する）。
    confirm_descendants_gone(stdin, grace)?;
    Ok(exit)
}

/// 子孫の停止を確認する。残っていれば止めて、猶予のあいだ確認し直す。
fn confirm_descendants_gone<W: CliWriter>(
    stdin: &Mutex<W>,
    grace: Duration,
) -> Result<(), AgentError> {
    let deadline = Instant::now() + grace;
    loop {
        {
            let mut writer = lock(stdin);
            if writer.descendants_gone() {
                return Ok(());
            }
            let _ = writer.kill_descendants();
        }
        if Instant::now() >= deadline {
            return Err(AgentError::DescendantsRunning);
        }
        thread::sleep(POLL);
    }
}

fn read_loop<R: CliReader, W: CliWriter>(mut stdout: R, sup: &Supervised<W>) {
    let (stdin, machine, events) = (&sup.stdin, &sup.machine, &sup.events);
    loop {
        match stdout.read_line() {
            Ok(Some(line)) => {
                let (replies, fatal) = {
                    let mut machine = lock(machine);
                    let out = machine.line(&line, now());
                    track_events(&sup.open, &out.events);
                    emit(events, out.events, out.spans);
                    (out.replies, machine.fatal())
                };
                // 回収中は何も送らない（キュー済みターンの起動も含む）。元のターンの終了確認までは入力を止める。
                let replies = if sup.reaping.load(Ordering::SeqCst) {
                    Vec::new()
                } else {
                    replies
                };
                // 書けないのはプロセスが終わったときで、このあと stdout も閉じる。
                if let Err(error) = write_lines(stdin, &replies) {
                    sup.comm_ok.store(false, Ordering::SeqCst);
                    eprintln!("deck-agent: CLI への応答を書けない: {error}");
                }
                if fatal {
                    // 必須フレームの破損・契約不一致：追加の RPC は送らず、子を止めて回収する。
                    sup.comm_ok.store(false, Ordering::SeqCst);
                    let _ = lock(stdin).kill();
                }
            }
            Ok(None) => break,
            Err(error) => {
                eprintln!("deck-agent: stdout を読めない: {error}");
                break;
            }
        }
    }
    let mut exit = reap(stdin, DEFAULT_CLOSE_GRACE);
    // 子孫の停止を確認できるまで、終了（作業フォルダ・実行枠の解放の合図）を出さない。
    while matches!(exit, Err(AgentError::DescendantsRunning)) {
        thread::sleep(Duration::from_secs(1));
        exit = reap(stdin, DEFAULT_CLOSE_GRACE);
    }
    let code = exit.ok().and_then(|exit| exit.code);
    let out = lock(machine).exit(code, now());
    track_events(&sup.open, &out.events);
    emit(events, out.events, out.spans);
}

/// 独立した監督記録：開いた承認要求の ID を、出来事から数える（呼出し入力は使わない）。
fn track_events(open: &Mutex<HashSet<String>>, events: &[DeckEvent]) {
    let mut open = lock(open);
    for event in events {
        match event {
            DeckEvent::AttentionOpened(item) => {
                if let Some(permission) = &item.permission {
                    open.insert(permission.request_id.clone());
                }
            }
            DeckEvent::AttentionResolved(resolved) => {
                if let Some(request_id) = resolved.id.0.rsplit(':').next() {
                    open.remove(request_id);
                }
            }
            _ => {}
        }
    }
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
