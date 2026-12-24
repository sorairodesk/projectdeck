//! 承認の返信の送達と、元の世代の回収（#90 設計 v2.9 §3）。
//!
//! 承認を自分で解決する実行役（Codex）だけが通る。Claude の権限の確認は [`super::CliRuntime`] の
//! `answer_permission` のまま。

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use deck_api::{DeckEvent, Timestamp};

use super::{CliRuntime, Supervised, lock, new_uuid, now, reap_whole, write_lines};
use crate::{
    AgentError, AnswerCause, AnswerDelivery, ApprovalAnswer, ApprovalAnswerError,
    ApprovalAnswerErrorKind, ApprovalAnswerOutcome, ApprovalAnswerPlan, ApprovalAnswerSessionError,
    ApprovalExpiry, ApprovalExpiryOutcome, ApprovalRecovery, CliLauncher, CliWriter,
    ExecutorSession, ExpireApprovalError, ExpireApprovalErrorKind, ExpiryDeliveryCause, ExpiryPlan,
    ExpiryPlanKind, FrameWrite, LaunchGeneration, RecoveryTarget, SessionOutput, WRITE_LIMIT,
};

impl<L: CliLauncher> CliRuntime<L>
where
    L::Writer: 'static,
    L::Reader: 'static,
{
    /// 人の承認の回答（Codex。v2.9 §3.1）。
    pub(super) fn answer_approval_impl(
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
        let planned = sup.change(|machine| {
            machine
                .answer_approval(&answer, now_ts)
                .map(|plan| match plan {
                    ApprovalAnswerPlan::Interrupt { output, target, .. } => {
                        (Next::Interrupt(target), output)
                    }
                    ApprovalAnswerPlan::Reply { output, target } => (Next::Reply(target), output),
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
                        // A2：返信は作らず、人の確定を判断待ちの終端として残し、元の世代を中断／回収する。
                        sup.record(|machine| machine.close_after_deadline(&answer, now_ts));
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
            (Next::Interrupt(target), _) => {
                // A5：承認フレームを作らず、元のターンを中断する。
                let recovery = start_recovery(&sup, &target, true);
                Ok(outcome(
                    AnswerDelivery::NotSent,
                    AnswerCause::CancelUnrepresentable,
                    recovery,
                ))
            }
            (Next::Reply(target), frames) => {
                let allow = answer.choice == crate::ApprovalChoice::AllowOnce;
                // writer 直前の期限検査は人回答の返信にだけ適用する。
                let written = self.write_approval(
                    &sup,
                    &answer.request_id,
                    allow,
                    Some(answer.deadline),
                    frames,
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
    pub(super) fn expire_approval_impl(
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
        let planned = sup.change(|machine| {
            machine
                .expire_approval(&expiry, now_ts)
                .map(|plan| match plan {
                    ExpiryPlan::Interrupt { output, target, .. } => {
                        (Next::Interrupt(target), output)
                    }
                    ExpiryPlan::Decline { output, target } => (Next::Reply(target), output),
                })
        });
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
            (Next::Interrupt(target), _) => {
                let recovery = start_recovery(&sup, &target, true);
                Ok(expiry_outcome(
                    ExpiryPlanKind::InterruptUnrepresentable,
                    AnswerDelivery::NotSent,
                    ExpiryDeliveryCause::DeclineUnrepresentable,
                    recovery,
                ))
            }
            (Next::Reply(target), frames) => {
                // 期限側の拒否には、世代・束縛・範囲の検査だけ（期限の検査は適用しない）。
                let written = self.write_approval(&sup, &expiry.request_id, false, None, frames);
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

    /// 承認の返信を、書き込みのスレッドで書く。検査は、そのスレッドで書く直前に行う（検査と書込みの間に、ほかの
    /// 行は入らない）。優先順は世代・束縛・許可範囲、期限、書込み。`deadline` は人回答の返信にだけ渡す。期限側の
    /// 拒否には、世代・束縛・範囲の検査だけを行う（#90 設計 v2.9 §3.1・§3.3 手順4）。
    fn write_approval(
        &self,
        sup: &Supervised<L::Writer>,
        request_id: &str,
        allow: bool,
        deadline: Option<Timestamp>,
        frames: Vec<String>,
    ) -> Written {
        // 通信路が壊れたか回収を始めたあとは、書き込みのスレッドにも頼まない。
        if !sup.comm_ok.load(Ordering::SeqCst) {
            return Written::Rejected;
        }
        let (hook, clock) = (self.pre_writer_hook.clone(), Arc::clone(&self.clock));
        let (at_writer, request_id) = (sup.clone(), request_id.to_string());
        let written = sup.input.submit(WRITE_LIMIT, move |input| {
            let sup = at_writer;
            if let Some(hook) = &hook {
                let mut machine = lock(&sup.machine);
                hook(&sup.generation, &mut **machine);
            }
            let (original, scope_ok) = {
                let machine = lock(&sup.machine);
                (
                    machine.recovery_target().map(|target| target.generation),
                    machine.writer_scope_ok(&request_id, allow),
                )
            };
            let generation_ok =
                original.is_some_and(|g| g.0 == sup.generation.load(Ordering::SeqCst));
            if !generation_ok || !scope_ok || !sup.comm_ok.load(Ordering::SeqCst) {
                return Written::Rejected;
            }
            if deadline.is_some_and(|deadline| clock() >= deadline) {
                return Written::DeadlineAtWriter;
            }
            for frame in &frames {
                match input.write_frame(frame) {
                    FrameWrite::Complete => {}
                    FrameWrite::ZeroBytes => return Written::ZeroBytes,
                    FrameWrite::Partial | FrameWrite::Unknown => return Written::Uncertain,
                }
            }
            Written::Complete
        });
        let written = written.unwrap_or_else(|error| match error {
            // 書き始めたが、上限までに終わらなかった。
            AgentError::DeliveryUnknown => Written::Uncertain,
            // 前の書き込みが止まったままか、もう閉じている。この返信は渡していない。
            _ => Written::ZeroBytes,
        });
        if matches!(written, Written::ZeroBytes | Written::Uncertain) {
            sup.comm_ok.store(false, Ordering::SeqCst);
        }
        written
    }
}

/// 計画が確定したあとに行うこと。どちらも、承認の束縛が指す元のターンを持つ。
enum Next {
    /// 返信を作れないので、元のターンを中断する。
    Interrupt(RecoveryTarget),
    /// 組み立てた返信を書く。
    Reply(RecoveryTarget),
}

impl<W> Supervised<W> {
    /// セッションの状態を変え、出来事を、排他を放す前に渡す。読むスレッドの出来事（子の終わりなど）と入れ替わら
    /// ないようにするため、承認で状態を変える所は、全部ここか [`Self::record`] を通す。CLI に書く行も返す。
    fn change<T, E>(
        &self,
        change: impl FnOnce(&mut dyn ExecutorSession) -> Result<(T, SessionOutput), E>,
    ) -> Result<(T, Vec<String>), E> {
        let mut machine = lock(&self.machine);
        let (value, out) = change(&mut **machine)?;
        Ok((value, self.emit(out)))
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
            sup.change(|machine| {
                let out = machine.interrupt_target(&request_id, target, now())?;
                Ok::<_, AgentError>(((), out))
            })
            .ok()
            .map(|((), frames)| frames)
        });
        if let Some(frames) = interrupted
            && !frames.is_empty()
            && write_lines(&sup.child, &sup.input, frames, WRITE_LIMIT).is_ok()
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

/// 監督単位の全体が終わっている。子孫が消えるまで待つ実行役では、親だけの終了では `true` にしない。
fn child_gone<W: CliWriter>(sup: &Supervised<W>) -> bool {
    // 2つのロックを重ねて持たない（子のロックは、回収を待つ間、長く持たれることがある）。
    let exited = lock(&sup.machine).exit_code().is_some();
    let parent_gone = exited || matches!(lock(&sup.child).try_wait(), Ok(Some(_)));
    parent_gone && (!sup.descendants || lock(&sup.child).descendants_gone())
}

/// stdin を閉じ、猶予を過ぎたら kill して回収する（待つ間はロックを持たない）。一度だけ始める。
fn begin_reap<W: CliWriter + 'static>(sup: &Supervised<W>) {
    if sup.reaping.swap(true, Ordering::SeqCst) {
        return;
    }
    sup.comm_ok.store(false, Ordering::SeqCst);
    let sup = sup.clone();
    thread::spawn(move || {
        sup.input.close();
        let _ = reap_whole(&sup, sup.close_grace);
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

/// 独立した監督記録：開いた承認要求の ID を、出来事から数える（呼出し入力は使わない）。
pub(super) fn track_events(open: &Mutex<HashSet<String>>, events: &[DeckEvent]) {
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
