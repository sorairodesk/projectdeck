//! 承認の返信の送達と、元の世代の回収（#90 設計 v2.9 §3）。
//!
//! 承認を自分で解決する実行役（Codex）だけが通る。Claude の権限の確認は [`super::CliRuntime`] の
//! `answer_permission` のまま。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use deck_api::{DeckEvent, Timestamp};

use super::reclaim::why;
use super::{PreWriterHook, Supervised, lock, new_uuid, now};
use crate::{
    AgentError, AnswerCause, AnswerDelivery, ApprovalAnswer, ApprovalAnswerError,
    ApprovalAnswerErrorKind, ApprovalAnswerOutcome, ApprovalAnswerPlan, ApprovalAnswerSessionError,
    ApprovalChoice, ApprovalExpiry, ApprovalExpiryOutcome, ApprovalRecovery, ApprovalSender,
    ApprovalStamp, ApprovalValidationError, BeginSend, CliWriter, ExecutorSession,
    ExpireApprovalError, ExpireApprovalErrorKind, ExpiryDeliveryCause, ExpiryPlan, ExpiryPlanKind,
    FrameWrite, LaunchGeneration, RecoveryTarget, SessionOutput,
};

/// 1つの世代の送り口。取った時の世代だけを持ち、今の runtime を引き直さないので、後で起きた世代には送らない。
pub(super) struct Sender<W> {
    pub(super) sup: Supervised<W>,
    pub(super) clock: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    pub(super) write_limit: Duration,
    pub(super) pre_writer_hook: Option<PreWriterHook>,
    pub(super) pre_recovery_hook: Option<PreWriterHook>,
}

/// 保存の前の検査が、セッションの状態のロックを待つ上限。
const PEEK_LIMIT: Duration = Duration::from_millis(100);

impl<W: CliWriter + 'static> ApprovalSender for Sender<W> {
    fn validate(&self, answer: &ApprovalAnswer) -> Result<ApprovalStamp, ApprovalValidationError> {
        self.peek(|machine| {
            machine.validate_approval(answer, (self.clock)())?;
            Ok(ApprovalStamp(machine.stop_count()))
        })?
    }

    fn choices(&self, request_id: &str) -> Result<Vec<ApprovalChoice>, ApprovalValidationError> {
        self.peek(|machine| machine.approval_choices(request_id))
    }

    /// 人の承認の回答（Codex。v2.9 §3.1）。
    fn answer(&self, answer: ApprovalAnswer) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError> {
        use ApprovalAnswerErrorKind as K;
        let wrong = |kind| ApprovalAnswerError::not_needed(kind);
        let now_ts = (self.clock)();
        let sup = &self.sup;
        // 取消は、元のターンを止めるために選ばれる。取り下げだけでは、済んだことにしない。
        let cancel = answer.choice == ApprovalChoice::Cancel;
        let recover = |target: &RecoveryTarget, stopping, interrupt_ok| {
            self.recover(&answer.request_id, target, stopping, interrupt_ok)
        };
        // 状態と計画の確定（消費を含む）までを、セッションの排他の中で行う。
        let planned = sup.change(|machine| {
            machine
                .answer_approval(&answer, now_ts)
                .map(|plan| match plan {
                    ApprovalAnswerPlan::Interrupt { output, target, .. } => {
                        (Next::Interrupt(target), output)
                    }
                    ApprovalAnswerPlan::AbortBeforeReply { output, target } => {
                        (Next::Abort(target), output)
                    }
                    ApprovalAnswerPlan::Reply {
                        output,
                        frame,
                        target,
                    } => {
                        // writer 直前の期限検査は人回答の返信にだけ適用する。
                        let deadline = Some(answer.deadline);
                        let sent = self.queue_approval(&answer.request_id, deadline, frame);
                        (Next::Reply(target, sent), output)
                    }
                })
        });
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
                        // A2：返信は作らず、要求を閉じて、元の世代を中断／回収する。
                        sup.record(|machine| machine.close_request(&answer.request_id, now_ts));
                        let recovery = recover(&target, cancel, true);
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
                let recovery = recover_if_unresolved(sup, &answer.request_id, answer.generation);
                return Err(ApprovalAnswerError { kind, recovery });
            }
        };
        match plan {
            Next::Interrupt(target) => {
                // A5：承認フレームを作らず、元のターンを中断する。
                Ok(outcome(
                    AnswerDelivery::NotSent,
                    AnswerCause::CancelUnrepresentable,
                    recover(&target, true, true),
                ))
            }
            Next::Abort(target) => Ok(outcome(
                AnswerDelivery::NotSent,
                AnswerCause::ScopeRevokedAtAssembly,
                recover(&target, cancel, true),
            )),
            Next::Reply(target, sent) => {
                let written = self.await_approval(&answer.request_id, sent);
                // 回収先は承認の束縛が指す元のターン。書込み後に今のターンから取り直さない。
                let recover = |interrupt_ok: bool| recover(&target, cancel, interrupt_ok);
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
    fn expire(&self, expiry: ApprovalExpiry) -> Result<ApprovalExpiryOutcome, ExpireApprovalError> {
        use ExpireApprovalErrorKind as K;
        let now_ts = (self.clock)();
        let sup = &self.sup;
        let recover = |target: &RecoveryTarget, interrupt_ok| {
            self.recover(&expiry.request_id, target, false, interrupt_ok)
        };
        let planned = sup.change(|machine| {
            machine
                .expire_approval(&expiry, now_ts)
                .map(|plan| match plan {
                    ExpiryPlan::Interrupt { output, target, .. } => {
                        (Next::Interrupt(target), output)
                    }
                    ExpiryPlan::Decline {
                        output,
                        frame,
                        target,
                    } => {
                        // 期限側の拒否には、世代・束縛・範囲の検査だけ（期限の検査は適用しない）。
                        let sent = self.queue_approval(&expiry.request_id, None, frame);
                        (Next::Reply(target, sent), output)
                    }
                })
        });
        let plan = match planned {
            Ok(plan) => plan,
            Err(kind) => {
                let recovery = match kind {
                    K::RpcBindingMissing | K::AdapterFailure => {
                        recover_if_unresolved(sup, &expiry.request_id, expiry.generation)
                    }
                    // 経路・世代・指紋・既消費は、他の世代にも元の世代にも触れない。
                    _ => ApprovalRecovery::NotNeeded,
                };
                return Err(ExpireApprovalError { kind, recovery });
            }
        };
        match plan {
            Next::Interrupt(target) | Next::Abort(target) => {
                let recovery = recover(&target, true);
                Ok(expiry_outcome(
                    ExpiryPlanKind::InterruptUnrepresentable,
                    AnswerDelivery::NotSent,
                    ExpiryDeliveryCause::DeclineUnrepresentable,
                    recovery,
                ))
            }
            Next::Reply(target, sent) => {
                let written = self.await_approval(&expiry.request_id, sent);
                // 回収先は承認の束縛が指す元のターン。書込み後に今のターンから取り直さない。
                let recover = |interrupt_ok: bool| recover(&target, interrupt_ok);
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
}

impl<W: CliWriter + 'static> Sender<W> {
    /// 状態を読む。長く待たない（呼ぶ側は `runtime` のロックを持っている）。
    fn peek<T>(
        &self,
        read: impl FnOnce(&dyn ExecutorSession) -> T,
    ) -> Result<T, ApprovalValidationError> {
        let until = Instant::now() + PEEK_LIMIT;
        loop {
            match self.sup.machine.try_lock() {
                Ok(machine) => return Ok(read(&**machine)),
                Err(TryLockError::Poisoned(machine)) => return Ok(read(&**machine.into_inner())),
                Err(TryLockError::WouldBlock) if Instant::now() >= until => {
                    return Err(ApprovalValidationError::Unavailable);
                }
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// 承認の返信を、書き込みのスレッドに積む。消費と同じロックの中で呼ぶ（後から積んだ行に追い越されない）。
    /// 検査は、そのスレッドが書く直前に、状態のロックの中で行い、通ったら同じロックの中で「送信中」にする。優先順は
    /// 世代・束縛・許可範囲、期限（`deadline` を渡したとき）、書込み（#90 設計 v2.9l 2.3）。
    fn queue_approval(&self, request_id: &str, deadline: Option<Timestamp>, frame: String) -> Sent {
        let sup = &self.sup;
        let (done, result) = mpsc::sync_channel(1);
        let began = Arc::new(AtomicBool::new(false));
        let sent = Sent {
            result,
            began: Arc::clone(&began),
        };
        if !sup.can_write() {
            // 通信路が壊れたか回収を始めたあとは、書き込みのスレッドにも頼まない。
            let _ = done.send(Written::Rejected);
            return sent;
        }
        let (hook, clock) = (self.pre_writer_hook.clone(), Arc::clone(&self.clock));
        let (at_writer, request_id) = (sup.clone(), request_id.to_string());
        sup.input.enqueue_reporting(move |input| {
            let sup = at_writer;
            if let Some(hook) = &hook {
                let mut machine = lock(&sup.machine);
                hook(&sup.generation, &mut **machine);
            }
            let begin = {
                let mut machine = lock(&sup.machine);
                let original = machine.recovery_target().map(|target| target.generation);
                if original.is_none() || original != *lock(&sup.generation) || !sup.can_write() {
                    machine.revoke_send(&request_id);
                    BeginSend::Revoked
                } else {
                    let begin = machine.begin_send(&request_id, deadline, clock());
                    began.store(begin == BeginSend::Go, Ordering::SeqCst);
                    begin
                }
            };
            let written = match begin {
                BeginSend::Revoked => Written::Rejected,
                BeginSend::Deadline => Written::DeadlineAtWriter,
                BeginSend::Go => match input.write_frame(&frame) {
                    FrameWrite::Complete => Written::Complete,
                    FrameWrite::ZeroBytes => Written::ZeroBytes,
                    FrameWrite::Partial | FrameWrite::Unknown => Written::Uncertain,
                },
            };
            if begin == BeginSend::Go {
                lock(&sup.machine).finish_send(&request_id);
            }
            let healthy = !matches!(written, Written::ZeroBytes | Written::Uncertain);
            if !healthy {
                sup.comm_ok.store(false, Ordering::SeqCst);
            }
            // 頼んだ側が時間切れで去っていても、それでよい。
            let _ = done.send(written);
            healthy
        });
        sent
    }

    /// [`Self::queue_approval`] の結果を待つ。上限を過ぎるか、書かずに捨てられたら、書き始めていたかで分ける。
    fn await_approval(&self, request_id: &str, sent: Sent) -> Written {
        let sup = &self.sup;
        if let Ok(written) = sent.result.recv_timeout(self.write_limit) {
            return written;
        }
        let mut machine = lock(&sup.machine);
        let written = if !sent.began.load(Ordering::SeqCst) {
            // 前の書き込みが止まったまま。まだ書いていないので、これから書かれないようにする。
            machine.revoke_send(request_id);
            // 書き始める前の検査で断られた結果が、いま届いていれば、それを使う。
            sent.result.try_recv().unwrap_or(Written::ZeroBytes)
        } else {
            sent.result.try_recv().unwrap_or(Written::Uncertain)
        };
        if matches!(written, Written::ZeroBytes | Written::Uncertain) {
            sup.comm_ok.store(false, Ordering::SeqCst);
        }
        written
    }

    /// 出さなかった要求の後始末（[`start_recovery`]）。
    fn recover(
        &self,
        request_id: &str,
        target: &RecoveryTarget,
        stopping: bool,
        interrupt_ok: bool,
    ) -> ApprovalRecovery {
        let sup = &self.sup;
        if let Some(hook) = &self.pre_recovery_hook {
            let mut machine = lock(&sup.machine);
            hook(&sup.generation, &mut **machine);
        }
        start_recovery(sup, request_id, target, stopping, interrupt_ok)
    }
}

/// 積んだ承認の返信。
struct Sent {
    result: Receiver<Written>,
    /// 書き始めた。状態のロックの中で立てる。
    began: Arc<AtomicBool>,
}

/// 計画が確定したあとに行うこと。どちらも、承認の束縛が指す元のターンを持つ。
enum Next {
    /// 返信を作れないので、元のターンを中断する。
    Interrupt(RecoveryTarget),
    /// 許可の範囲の外になっていた。返信は作らない。
    Abort(RecoveryTarget),
    /// 組み立てた返信を積んだ。
    Reply(RecoveryTarget, Sent),
}

impl<W: CliWriter + 'static> Supervised<W> {
    /// セッションの状態を変え、出来事と CLI に書く行を、排他を放す前に渡す。読むスレッドの出来事（子の終わりなど）と
    /// 入れ替わらないようにするため、承認で状態を変える所は、全部ここか [`Self::record`] を通す。
    fn change<T, E>(
        &self,
        change: impl FnOnce(&mut dyn ExecutorSession) -> Result<(T, SessionOutput), E>,
    ) -> Result<T, E> {
        let mut machine = lock(&self.machine);
        let (value, out) = change(&mut **machine)?;
        self.emit(out);
        Ok(value)
    }

    /// [`Self::change`] のうち、失敗せず、CLI に何も書かないもの。
    fn record(&self, change: impl FnOnce(&mut dyn ExecutorSession) -> SessionOutput) {
        let mut machine = lock(&self.machine);
        let out = change(&mut **machine);
        self.emit(out);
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
    // 表にない組合せは作らない。ここへ来る組合せは全て §3.1 の A1〜A7 のどれか。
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
/// 子が既に消えていれば `AlreadyGone`。別の世代には触れない。通信路が健全で、対象のターンが終わっているか要求が
/// 取り下げられていれば、止めるものがないので何もしない（`NotNeeded`。回収すると会話が失われる）。
fn start_recovery<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    request_id: &str,
    target: &RecoveryTarget,
    stopping: bool,
    interrupt_ok: bool,
) -> ApprovalRecovery {
    if *lock(&sup.generation) != Some(target.generation) {
        // 世代の不一致だけで already_gone にはしない。元のハンドルで回収を開始する。
    }
    if child_gone(sup) {
        return ApprovalRecovery::AlreadyGone;
    }
    if sup.reaping.load(Ordering::SeqCst) {
        return ApprovalRecovery::Reaping;
    }
    // 積むだけの口では、終わった子に積んでも分からないので、先に確かめる（子孫だけが残っているときに届く）。
    let running = matches!(lock(&sup.child).try_wait(), Ok(None));
    if interrupt_ok && running && sup.can_write() && sup.input.refusal().is_none() {
        // 後始末が要るかと、中断を積むのを、同じロックの中で決める（間にターンが終わると、回収へ落ちる）。
        let needed = new_uuid().ok().and_then(|id| {
            sup.change(|machine| {
                // もう止めている途中なら、二重には送らない。要求が取り下げられていても、終わりは待つ。
                if sup.can_write() && machine.stopping(target) {
                    return Ok((Some(true), SessionOutput::default()));
                }
                if sup.can_write() && machine.nothing_to_recover(request_id, target, stopping) {
                    return Ok((None, SessionOutput::default()));
                }
                let out = machine.interrupt_target(&id, target, now())?;
                Ok::<_, AgentError>((Some(machine.stopping(target)), out))
            })
            .ok()
        });
        if needed == Some(None) {
            return ApprovalRecovery::NotNeeded;
        }
        if needed == Some(Some(true)) && sup.input.refusal().is_none() {
            // 終わりを待つ見張りは、止め始めたときに起きている（[`watch_stop`]）。
            return ApprovalRecovery::InterruptRequested;
        }
        // 中断を送れなかった（不達）：待たずに世代回収へ切り替える。
    }
    // 回収を始めた（子が終わったのは、こちらが始めた回収の結果かもしれない）。始める前に終わっていた場合だけが
    // `AlreadyGone`（上で返した）なので、ここは常に `Reaping`。
    begin_reap(sup, Some(why::UNRECOVERED));
    ApprovalRecovery::Reaping
}

/// 監督単位の全体が終わっている。親だけの終了では `true` にしない。
fn child_gone<W: CliWriter>(sup: &Supervised<W>) -> bool {
    let mut child = lock(&sup.child);
    matches!(child.try_wait(), Ok(Some(_))) && child.descendants_gone()
}

/// 「止める」の終わりを確かめ直す間隔。
const RECHECK: Duration = Duration::from_millis(100);

/// 「止める」の見張り。最初に頼んだときから `interrupt_timeout` のうちに、対象のターンの終わりを確かめられなければ、
/// 世代を回収する。
pub(super) fn watch_stop<W: CliWriter + 'static>(sup: Supervised<W>, serial: u64) {
    let deadline = Instant::now() + sup.interrupt_timeout;
    thread::spawn(move || {
        let mut recheck = Instant::now() + RECHECK;
        loop {
            let late = Instant::now() >= deadline;
            // 見直しと回収の開始は、同じロックの中で行う（期限ちょうどに終わったターンを回収しない）。
            let mut machine = lock(&sup.machine);
            if machine.exit_code().is_some() || !machine.stop_open(serial) {
                return;
            }
            if late {
                begin_reap(&sup, Some(why::SLOW_STOP));
                return;
            }
            if Instant::now() >= recheck {
                recheck = Instant::now() + RECHECK;
                let out = machine.recheck_stop(serial);
                sup.emit(out);
            }
            drop(machine);
            thread::sleep(Duration::from_millis(5));
        }
    });
}

/// `turn/start` の応答の見張り。期限までに来なければ、届いたか分からないので、世代を回収する。
pub(super) fn watch_turn<W: CliWriter + 'static>(sup: Supervised<W>, serial: u64) {
    let deadline = Instant::now() + sup.turn_timeout;
    thread::spawn(move || {
        loop {
            let late = Instant::now() >= deadline;
            let machine = lock(&sup.machine);
            if machine.exit_code().is_some() || !machine.turn_unanswered(serial) {
                return;
            }
            if late {
                begin_reap(&sup, Some(why::NO_REPLY));
                return;
            }
            drop(machine);
            thread::sleep(Duration::from_millis(20));
        }
    });
}

/// stdin を閉じて回収を頼む。待たない。状態のロックの中からも呼べる。`why` は [`super::reclaim::begin`]。
pub(super) fn begin_reap<W>(sup: &Supervised<W>, why: Option<&'static str>) {
    sup.comm_ok.store(false, Ordering::SeqCst);
    // 積んだ行は捨てる。壊れた通信路や、もう信用しない世代に、続きを書かない。
    sup.input.abandon();
    super::reclaim::begin(sup, false, why);
}

/// `rpc_binding_missing`／`adapter_failure` のとき、呼出し入力とは独立した監督記録で元の世代・要求が
/// 未解決と確認できた場合だけ、一度だけ元の世代を回収する。確認できなければ `NotNeeded`
/// （回収を開始していないという意味で、健全性の証明ではない）。
fn recover_if_unresolved<W: CliWriter + 'static>(
    sup: &Supervised<W>,
    request_id: &str,
    generation: LaunchGeneration,
) -> ApprovalRecovery {
    let confirmed =
        *lock(&sup.generation) == Some(generation) && lock(&sup.open).contains(request_id);
    if !confirmed {
        return ApprovalRecovery::NotNeeded;
    }
    if child_gone(sup) {
        return ApprovalRecovery::AlreadyGone;
    }
    begin_reap(sup, Some(why::UNRECOVERED));
    ApprovalRecovery::Reaping
}

/// 独立した監督記録：開いた承認要求の ID を、セッションの出力から数える（呼出し入力は使わない）。
pub(super) fn track_events(open: &Mutex<HashSet<String>>, out: &SessionOutput) {
    let mut open = lock(open);
    for event in &out.events {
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
    for request_id in &out.closed_requests {
        open.remove(request_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 答えた要求は、出来事がなくても記録から外れる。
    #[test]
    fn an_answered_request_leaves_the_record_without_an_event() {
        let open = Mutex::new(HashSet::from(["a".to_string(), "b".to_string()]));
        let out = SessionOutput {
            closed_requests: vec!["a".into()],
            ..SessionOutput::default()
        };
        track_events(&open, &out);
        assert_eq!(*lock(&open), HashSet::from(["b".to_string()]));
    }
}
