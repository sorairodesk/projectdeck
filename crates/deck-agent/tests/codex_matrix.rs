//! #90 設計 v2.9 §8.1：結果表の全行（A1〜A6・期限側の5行）、内部エラーの写像、期限と人回答の交差重複、
//! Pool の委譲前拒否。偽プロセスの受信フレーム・回収の呼出し・保存相当の出来事を別々に照合する。

mod codex_support;

use codex_support::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswer,
    ApprovalAnswerError, ApprovalAnswerErrorKind as K, ApprovalAnswerOutcome, ApprovalAnswerPlan,
    ApprovalAnswerSessionError as SE, ApprovalChoice, ApprovalExpiry, ApprovalExpiryOutcome,
    ApprovalRecovery as R, ApprovalSender, CliRuntime, CodexAppServerExecutor, CodexFaults,
    ExecutorRoute, ExecutorSession, ExecutorSignal as Signal, ExpireApprovalError,
    ExpireApprovalErrorKind as XK, ExpiryDeliveryCause as XC, ExpiryPlan, ExpiryPlanKind as XP,
    ImageInput, LaunchGeneration, LaunchSpec, PermissionDecision, PoolLimits, ProcessPool,
    RoutedRuntime, StartedSession, fake::FakeCliLauncher,
};
use deck_api::{DeckEvent, HostId, SendOutcome, SessionId, SessionState};
use serde_json::{Value, json};

fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(Instant::now() < deadline, "待ちきれなかった: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn answer_outcome(d: D, c: C, r: R) -> ApprovalAnswerOutcome {
    ApprovalAnswerOutcome::new(d, c, r).expect("表にある組合せ")
}

fn expiry_outcome(p: XP, d: D, c: XC, r: R) -> ApprovalExpiryOutcome {
    ApprovalExpiryOutcome::new(p, d, c, r).expect("表にある組合せ")
}

/// 要求を1件開く（availableDecisions を指定できる）。
fn card_with(opts: Opts, decisions: Option<Value>) -> (Harness, String, String) {
    let mut h = Harness::try_new(opts).expect("起動できる");
    h.command_request(json!(7), "ls", work(), decisions);
    let (id, fp) = h.card(0);
    (h, id, fp)
}

fn interrupts(h: &Harness) -> usize {
    h.world().count_method("turn/interrupt")
}

/// 中断がちょうど1件出る（積むだけなので、書き終わるのを待つ）。
fn one_interrupt(h: &Harness) {
    h.world().settle("turn/interrupt");
    assert_eq!(interrupts(h), 1);
}

/// 中断を出さずに回収した。標準入力が閉じたあとは、もう何も書かれない。
fn no_interrupt(h: &Harness) {
    let world = h.world();
    wait("回収", || world.closes.load(Ordering::SeqCst) == 1);
    assert_eq!(interrupts(h), 0, "破損し得る stdio に中断 RPC を足さない");
}

// ---- 結果表 A1〜A6（人回答側）--------------------------------------------------------------

#[test]
fn a1_written() {
    let (mut h, id, fp) = card_with(Opts::default(), None);
    let outcome = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(outcome, answer_outcome(D::Written, C::None, R::NotNeeded));
    let world = h.world();
    assert_eq!(world.decisions(), vec![(json!(7), "accept".to_string())]);
    assert_eq!(interrupts(&h), 0, "中断・回収は0");
    assert_eq!(
        (
            world.kills.load(Ordering::SeqCst),
            world.closes.load(Ordering::SeqCst)
        ),
        (0, 0)
    );
}

#[test]
fn a2_deadline_at_assembly_interrupts_the_original_turn_once() {
    let (mut h, id, fp) = card_with(Opts::default(), None);
    h.clock.store(DEADLINE, Ordering::SeqCst); // 期限ちょうど
    let outcome = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(
        outcome,
        answer_outcome(D::NotSent, C::DeadlineAtAssembly, R::InterruptRequested)
    );
    let world = h.world();
    assert!(world.decisions().is_empty(), "accept も decline も0件");
    one_interrupt(&h);
    h.assert_closed(&id);
    // 元の ID は消費済み。再送しない。
    let again = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce));
    assert_eq!(
        again.unwrap_err(),
        ApprovalAnswerError {
            kind: K::AlreadyConsumed,
            recovery: R::NotNeeded
        }
    );
    assert!(world.decisions().is_empty());
}

#[test]
fn recovery_variants_for_not_sent_rows() {
    // 確認済みの turn＋健全な stdio：中断1回。終端通知が返れば回収しない。
    let mut ack = Opts::default();
    ack.script.ack_interrupt = true;
    let (mut h, id, fp) = card_with(ack, None);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(out.recovery, R::InterruptRequested);
    std::thread::sleep(Duration::from_millis(400));
    let w = h.world();
    assert_eq!(
        (
            interrupts(&h),
            w.kills.load(Ordering::SeqCst),
            w.closes.load(Ordering::SeqCst)
        ),
        (1, 0, 0)
    );

    // 中断のあとに終端通知が返らない：中断期限（試験では150ms）で、元の世代だけ回収へ進む。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(out.recovery, R::InterruptRequested);
    let w = h.world();
    wait("世代回収", || w.closes.load(Ordering::SeqCst) == 1);
    assert_eq!(interrupts(&h), 1, "中断は一度だけ");

    // 確認できた turn がない：即、stdin を閉じて回収。中断は送らない。
    let no_turn = Opts {
        prompt: None,
        ..Opts::default()
    };
    let (mut h, id, fp) = card_with(no_turn, None);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(out.recovery, R::Reaping);
    no_interrupt(&h);
    let w = h.world();
    wait("回収", || w.closes.load(Ordering::SeqCst) == 1);

    // 元の世代の子が既に消えている：監督操作は0回。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    h.world().gone.store(true, Ordering::SeqCst);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(out.recovery, R::AlreadyGone);
    let w = h.world();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        (
            interrupts(&h),
            w.kills.load(Ordering::SeqCst),
            w.closes.load(Ordering::SeqCst)
        ),
        (0, 0, 0)
    );
}

#[test]
fn a3_deadline_at_writer() {
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.hook.lock().unwrap() = Hook::AdvanceClockTo(DEADLINE);
    let outcome = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(
        outcome,
        answer_outcome(D::NotSent, C::DeadlineAtWriter, R::InterruptRequested)
    );
    assert!(h.world().decisions().is_empty(), "フレーム0");
    one_interrupt(&h);
}

#[test]
fn a4_writer_rejected_for_generation_scope_and_zero_byte_failure() {
    // (a) 検査のあとに世代が変わる。新世代にフレームも中断も0（ここでは元の世代だけ中断する）。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.hook.lock().unwrap() = Hook::BumpGeneration;
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(
        out,
        answer_outcome(D::NotSent, C::WriterRejected, R::InterruptRequested)
    );
    assert!(h.world().decisions().is_empty());

    // (b) 許可範囲が変わる。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.hook.lock().unwrap() = Hook::RevokeScope(id.clone());
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(
        out,
        answer_outcome(D::NotSent, C::WriterRejected, R::InterruptRequested)
    );
    assert!(h.world().decisions().is_empty());

    // (c) 書込み経路の障害で 0バイトが確定：追加の RPC は送らず、元の世代を直接回収する。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.world().fault.lock().unwrap() = Some(Fault::ZeroBytes);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(
        out,
        answer_outcome(D::NotSent, C::WriterRejected, R::Reaping)
    );
    no_interrupt(&h);
    let w = h.world();
    wait("回収", || w.closes.load(Ordering::SeqCst) == 1);
}

#[test]
fn a5_cancel_unrepresentable_interrupts_without_an_approval_frame() {
    for choice in [ApprovalChoice::Deny, ApprovalChoice::Cancel] {
        let (mut h, id, fp) = card_with(Opts::default(), Some(json!(["accept"])));
        let out = h
            .runtime
            .answer_approval(h.answer(&id, &fp, choice))
            .unwrap();
        assert_eq!(
            out,
            answer_outcome(D::NotSent, C::CancelUnrepresentable, R::InterruptRequested),
            "{choice:?}"
        );
        assert!(h.world().decisions().is_empty(), "返信の組立て・書込み0");
        one_interrupt(&h);
        h.assert_closed(&id);
    }
}

#[test]
fn cancel_falls_back_to_decline_when_only_decline_is_confirmed() {
    let (mut h, id, fp) = card_with(Opts::default(), Some(json!(["accept", "decline"])));
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::Cancel))
        .unwrap();
    assert_eq!(out.delivery, D::Written);
    assert_eq!(
        h.world().decisions(),
        vec![(json!(7), "decline".to_string())]
    );
}

/// `Stuck` は、書き込みが本当に戻らないとき。上限の5秒で待つのをやめ、届いたか分からないとする。
#[test]
fn a6_delivery_uncertain_never_sends_an_interrupt_rpc() {
    for fault in [Fault::Partial, Fault::Unknown, Fault::Stuck] {
        let (mut h, id, fp) = card_with(Opts::default(), None);
        *h.world().fault.lock().unwrap() = Some(fault);
        let out = h
            .runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
            .unwrap();
        assert_eq!(
            out,
            answer_outcome(D::Unknown, C::DeliveryUncertain, R::Reaping),
            "{fault:?}"
        );
        no_interrupt(&h);
        let w = h.world();
        wait("回収", || w.closes.load(Ordering::SeqCst) == 1);
        h.assert_closed(&id);
    }
    // 元世代が既に消えている場合は already_gone。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.world().fault.lock().unwrap() = Some(Fault::Partial);
    h.world().gone.store(true, Ordering::SeqCst);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(
        out,
        answer_outcome(D::Unknown, C::DeliveryUncertain, R::AlreadyGone)
    );
}

// ---- 期限側の結果表（5行）と入口エラー -------------------------------------------------------

#[test]
fn expiry_written_ignores_the_writer_deadline_check() {
    let (mut h, id, fp) = card_with(Opts::default(), None);
    // 実装前の明記1：writer 直前の期限検査は人回答の返信にだけ。期限側の拒否は期限を越えていても書く。
    h.clock.store(DEADLINE + 30, Ordering::SeqCst);
    let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    assert_eq!(
        out,
        expiry_outcome(XP::Decline, D::Written, XC::None, R::NotNeeded)
    );
    assert_eq!(
        h.world().decisions(),
        vec![(json!(7), "decline".to_string())],
        "適格な decline が1件、accept は0件"
    );
    h.assert_closed(&id);
    assert_eq!(
        h.last_state(),
        Some(deck_api::SessionState::Working),
        "WaitingPermission から外れる"
    );
}

#[test]
fn expiry_rows_writer_rejected_zero_byte_uncertain_and_unrepresentable() {
    // writer_rejected（0バイト、検査が拒否）
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.hook.lock().unwrap() = Hook::BumpGeneration;
    let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    assert_eq!(
        out,
        expiry_outcome(
            XP::Decline,
            D::NotSent,
            XC::WriterRejected,
            R::InterruptRequested
        )
    );
    assert!(h.world().decisions().is_empty());

    // zero_byte_write_failure：回収だけ（中断 RPC なし）
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.world().fault.lock().unwrap() = Some(Fault::ZeroBytes);
    let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    assert_eq!(
        out,
        expiry_outcome(
            XP::Decline,
            D::NotSent,
            XC::ZeroByteWriteFailure,
            R::Reaping
        )
    );
    no_interrupt(&h);

    // delivery_uncertain
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.world().fault.lock().unwrap() = Some(Fault::Partial);
    let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    assert_eq!(
        out,
        expiry_outcome(XP::Decline, D::Unknown, XC::DeliveryUncertain, R::Reaping)
    );
    no_interrupt(&h);

    // decline_unrepresentable は Ok の中断計画（Err ではない）。
    let (mut h, id, fp) = card_with(Opts::default(), Some(json!(["accept"])));
    let out = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    assert_eq!(
        out,
        expiry_outcome(
            XP::InterruptUnrepresentable,
            D::NotSent,
            XC::DeclineUnrepresentable,
            R::InterruptRequested
        )
    );
    assert!(h.world().decisions().is_empty());
    h.assert_closed(&id);
}

#[test]
fn expiry_entry_errors_consume_nothing_and_send_nothing() {
    let (mut h, id, fp) = card_with(Opts::default(), None);
    let world = h.world();
    let base = world.total_frames();
    let mut stale = h.expiry(&id, &fp);
    stale.generation = LaunchGeneration(h.generation.0 + 1);
    let mut claude = h.expiry(&id, &fp);
    claude.route = ExecutorRoute::ClaudeCode;
    let cases = [
        (stale, XK::StaleGeneration),
        (h.expiry(&id, "other-fingerprint"), XK::FingerprintMismatch),
        (claude, XK::WrongRoute),
        (h.expiry("never-opened", &fp), XK::RpcBindingMissing),
    ];
    for (expiry, kind) in cases {
        let err = h.runtime.expire_approval(expiry).unwrap_err();
        assert_eq!(
            err,
            ExpireApprovalError {
                kind,
                recovery: R::NotNeeded
            }
        );
    }
    assert_eq!(world.total_frames(), base);
    // どれも消費していないので、正しい期限処理はまだ通る。
    assert!(h.runtime.expire_approval(h.expiry(&id, &fp)).is_ok());
}

#[test]
fn adapter_failure_is_an_entry_error_and_recovers_only_a_confirmed_unresolved_request() {
    let opts = || Opts {
        faults: CodexFaults {
            adapter_failure: true,
            ..CodexFaults::default()
        },
        ..Opts::default()
    };
    // 人回答側：照合後・消費前の構築失敗。監督記録で未解決と確認できるので、元の世代を一度だけ回収。
    let (mut h, id, fp) = card_with(opts(), None);
    let err = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap_err();
    assert_eq!(
        err,
        ApprovalAnswerError {
            kind: K::AdapterFailure,
            recovery: R::Reaping
        }
    );
    assert!(h.world().decisions().is_empty());
    let w = h.world();
    wait("回収", || w.closes.load(Ordering::SeqCst) == 1);

    // 期限側も同じ限定（照合後・消費前）。
    let (mut h, id, fp) = card_with(opts(), None);
    let err = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap_err();
    assert_eq!(
        err,
        ExpireApprovalError {
            kind: XK::AdapterFailure,
            recovery: R::Reaping
        }
    );
    assert!(h.world().decisions().is_empty());

    // 束縛喪失：開いた要求が監督記録にない（未知の ID）なら、回収は開始しない。
    let (mut h, _id, fp) = card_with(Opts::default(), None);
    let err = h
        .runtime
        .answer_approval(h.answer("unknown", &fp, ApprovalChoice::AllowOnce))
        .unwrap_err();
    assert_eq!(
        err,
        ApprovalAnswerError {
            kind: K::RpcBindingMissing,
            recovery: R::NotNeeded
        }
    );
    let w = h.world();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        (
            w.kills.load(Ordering::SeqCst),
            w.closes.load(Ordering::SeqCst)
        ),
        (0, 0)
    );
}

// ---- 交差重複（新規C）：runtime 経由 ---------------------------------------------------------

fn assert_dup(err: ApprovalAnswerError) {
    assert_eq!(
        err,
        ApprovalAnswerError {
            kind: K::AlreadyConsumed,
            recovery: R::NotNeeded
        }
    );
}

fn assert_dup_expiry(err: ExpireApprovalError) {
    assert_eq!(
        err,
        ExpireApprovalError {
            kind: XK::AlreadyConsumed,
            recovery: R::NotNeeded
        }
    );
}

#[test]
fn crossing_duplicates_after_delivery_in_all_three_directions() {
    // 期限→期限／期限→人回答
    let (mut h, id, fp) = card_with(Opts::default(), None);
    h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    let w = h.world();
    let snapshot = (
        w.total_frames(),
        w.kills.load(Ordering::SeqCst),
        w.closes.load(Ordering::SeqCst),
    );
    assert_dup_expiry(h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap_err());
    assert_dup(
        h.runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
            .unwrap_err(),
    );
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        snapshot,
        (
            w.total_frames(),
            w.kills.load(Ordering::SeqCst),
            w.closes.load(Ordering::SeqCst)
        )
    );
    assert_eq!(
        w.decisions(),
        vec![(json!(7), "decline".to_string())],
        "先着の送達は変わらない"
    );
    h.assert_closed(&id);

    // 人回答→期限
    let (mut h, id, fp) = card_with(Opts::default(), None);
    h.runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    let w = h.world();
    let snapshot = (
        w.total_frames(),
        w.kills.load(Ordering::SeqCst),
        w.closes.load(Ordering::SeqCst),
    );
    assert_dup_expiry(h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap_err());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        snapshot,
        (
            w.total_frames(),
            w.kills.load(Ordering::SeqCst),
            w.closes.load(Ordering::SeqCst)
        )
    );
    assert_eq!(w.decisions(), vec![(json!(7), "accept".to_string())]);
    h.assert_closed(&id);
}

#[test]
fn crossing_duplicates_while_delivery_is_unknown_and_reaping() {
    // 先着の人回答が送達不明（A6）で回収中。後着の期限処理・人回答は、回収も中断も増やさない。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.world().fault.lock().unwrap() = Some(Fault::Partial);
    let first = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(first.delivery, D::Unknown);
    let w = h.world();
    wait("回収", || w.closes.load(Ordering::SeqCst) == 1);
    let frames = w.total_frames();
    assert_dup_expiry(h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap_err());
    assert_dup(
        h.runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
            .unwrap_err(),
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        (
            w.total_frames(),
            w.closes.load(Ordering::SeqCst),
            w.kills.load(Ordering::SeqCst)
        ),
        (frames, 1, 0)
    );

    // 先着の期限処理が送達不明で回収中。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    *h.world().fault.lock().unwrap() = Some(Fault::Partial);
    let first = h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap();
    assert_eq!(first.approval_delivery, D::Unknown);
    let w = h.world();
    wait("回収", || w.closes.load(Ordering::SeqCst) == 1);
    assert_dup(
        h.runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
            .unwrap_err(),
    );
    assert_dup_expiry(h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap_err());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(w.closes.load(Ordering::SeqCst), 1);
}

#[test]
fn duplicate_after_assembly_deadline_consumed_the_id() {
    let (mut h, id, fp) = card_with(Opts::default(), None);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let first = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(first.cause, C::DeadlineAtAssembly);
    let w = h.world();
    one_interrupt(&h);
    assert_dup(
        h.runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
            .unwrap_err(),
    );
    assert_dup_expiry(h.runtime.expire_approval(h.expiry(&id, &fp)).unwrap_err());
    std::thread::sleep(Duration::from_millis(50));
    one_interrupt(&h);
    assert!(w.decisions().is_empty());
}

#[test]
fn new_generation_other_fingerprint_and_unstamped_ids_are_not_misclassified() {
    let (mut h, id, fp) = card_with(Opts::default(), None);
    h.runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    let mut other_gen = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
    other_gen.generation = LaunchGeneration(h.generation.0 + 1);
    assert_eq!(
        h.runtime.answer_approval(other_gen).unwrap_err().kind,
        K::StaleGeneration
    );
    assert_eq!(
        h.runtime
            .answer_approval(h.answer(&id, "x", ApprovalChoice::AllowOnce))
            .unwrap_err()
            .kind,
        K::FingerprintMismatch
    );
    assert_eq!(
        h.runtime
            .answer_approval(h.answer("stamp-less", &fp, ApprovalChoice::AllowOnce))
            .unwrap_err()
            .kind,
        K::RpcBindingMissing
    );
    let mut other_gen = h.expiry(&id, &fp);
    other_gen.generation = LaunchGeneration(h.generation.0 + 1);
    assert_eq!(
        h.runtime.expire_approval(other_gen).unwrap_err().kind,
        XK::StaleGeneration
    );
    assert_eq!(
        h.runtime
            .expire_approval(h.expiry(&id, "x"))
            .unwrap_err()
            .kind,
        XK::FingerprintMismatch
    );
    assert_eq!(
        h.runtime
            .expire_approval(h.expiry("stamp-less", &fp))
            .unwrap_err()
            .kind,
        XK::RpcBindingMissing
    );
}

// ---- 交差重複：ExecutorSession を直接（writer 前の状態を観測する）-------------------------------

fn direct_session(faults: CodexFaults) -> (Box<dyn ExecutorSession>, String, String) {
    let executor = CodexAppServerExecutor::new(test_profile()).with_faults(faults);
    let spec = LaunchSpec::work("/work");
    let mut session = deck_agent::Executor::session(
        &executor,
        &spec,
        SessionId("s".into()),
        HostId("h".into()),
        0,
    );
    session.set_generation(LaunchGeneration(1));
    let now = ts(T0);
    make_ready(session.as_mut(), "/work");
    let out = session.line(
        &json!({"id": 5, "method": "item/commandExecution/requestApproval",
            "params": {"threadId":"th1","turnId":"tu1","itemId":"i","command":"ls","cwd":"/work"}})
        .to_string(),
        now,
    );
    let id = out
        .events
        .iter()
        .find_map(|e| match e {
            DeckEvent::AttentionOpened(item) => {
                item.permission.as_ref().map(|p| p.request_id.clone())
            }
            _ => None,
        })
        .expect("カード");
    let fp = session.approval_fingerprint(&id).expect("指紋");
    (session, id, fp)
}

fn ans(id: &str, fp: &str, gen_: u128) -> ApprovalAnswer {
    ApprovalAnswer {
        route: ExecutorRoute::CodexAppServer,
        session: SessionId("s".into()),
        generation: LaunchGeneration(gen_),
        request_id: id.into(),
        fingerprint: fp.into(),
        decided_by: "u".into(),
        decided_at: ts(T0),
        choice: ApprovalChoice::AllowOnce,
        deadline: ts(DEADLINE),
        stamp: None,
    }
}

fn exp(id: &str, fp: &str, gen_: u128) -> ApprovalExpiry {
    ApprovalExpiry {
        route: ExecutorRoute::CodexAppServer,
        session: SessionId("s".into()),
        generation: LaunchGeneration(gen_),
        request_id: id.into(),
        fingerprint: fp.into(),
        deadline: ts(DEADLINE),
        expired_at: ts(DEADLINE),
    }
}

#[test]
fn session_level_duplicates_before_the_writer_consume_exactly_once_in_every_direction() {
    let now = ts(T0);
    // 人回答が先着（writer 待機中）：後着の人回答・期限処理は既消費。消費は1、後着の副作用は0。
    let (mut s, id, fp) = direct_session(CodexFaults::default());
    s.line(&started("tu1"), now);
    let plan = s.answer_approval(&ans(&id, &fp, 1), now).unwrap();
    assert!(matches!(&plan, ApprovalAnswerPlan::Reply { output, .. }
        if output.replies.is_empty() && output.closed_requests == [id.as_str()]));
    assert_eq!(s.consumed_stamps(), 1);
    assert_eq!(
        s.answer_approval(&ans(&id, &fp, 1), now).unwrap_err(),
        SE::AlreadyConsumed
    );
    assert_eq!(
        s.expire_approval(&exp(&id, &fp, 1), now).unwrap_err(),
        XK::AlreadyConsumed
    );
    assert_eq!(s.consumed_stamps(), 1);

    // 期限処理が先着：後着の期限処理・人回答は既消費。
    let (mut s, id, fp) = direct_session(CodexFaults::default());
    let plan = s.expire_approval(&exp(&id, &fp, 1), now).unwrap();
    assert!(matches!(&plan, ExpiryPlan::Decline { output, .. }
        if output.replies.is_empty() && output.closed_requests == [id.as_str()]));
    assert_eq!(s.consumed_stamps(), 1);
    assert_eq!(
        s.expire_approval(&exp(&id, &fp, 1), now).unwrap_err(),
        XK::AlreadyConsumed
    );
    assert_eq!(
        s.answer_approval(&ans(&id, &fp, 1), now).unwrap_err(),
        SE::AlreadyConsumed
    );
    assert_eq!(s.consumed_stamps(), 1);

    // 組立て時期限で消費された ID（DeadlineElapsed）への重複。
    let (mut s, id, fp) = direct_session(CodexFaults::default());
    let late = ts(DEADLINE);
    let err = s.answer_approval(&ans(&id, &fp, 1), late).unwrap_err();
    assert!(matches!(err, SE::DeadlineElapsed { .. }));
    assert_eq!(s.consumed_stamps(), 1, "消費1・返信0");
    assert_eq!(
        s.answer_approval(&ans(&id, &fp, 1), late).unwrap_err(),
        SE::AlreadyConsumed
    );
    assert_eq!(
        s.expire_approval(&exp(&id, &fp, 1), late).unwrap_err(),
        XK::AlreadyConsumed
    );
    assert_eq!(s.consumed_stamps(), 1);
}

#[test]
fn session_error_mapping_covers_every_internal_error_with_zero_consumption() {
    let now = ts(T0);
    let (mut s, id, fp) = direct_session(CodexFaults::default());
    let mut claude = ans(&id, &fp, 1);
    claude.route = ExecutorRoute::ClaudeCode;
    assert_eq!(s.answer_approval(&claude, now).unwrap_err(), SE::WrongRoute);
    assert_eq!(
        s.answer_approval(&ans(&id, &fp, 2), now).unwrap_err(),
        SE::StaleGeneration
    );
    let mut other_session = ans(&id, &fp, 1);
    other_session.session = SessionId("other".into());
    assert_eq!(
        s.answer_approval(&other_session, now).unwrap_err(),
        SE::StaleGeneration
    );
    assert_eq!(
        s.answer_approval(&ans(&id, "bad", 1), now).unwrap_err(),
        SE::FingerprintMismatch
    );
    assert_eq!(
        s.answer_approval(&ans("none", &fp, 1), now).unwrap_err(),
        SE::RpcBindingMissing
    );
    assert_eq!(s.consumed_stamps(), 0, "入口の失敗は何も消費しない");
    // 検査順：指紋の不一致は既消費より先。
    s.answer_approval(&ans(&id, &fp, 1), now).unwrap();
    assert_eq!(
        s.answer_approval(&ans(&id, "bad", 1), now).unwrap_err(),
        SE::FingerprintMismatch
    );
    assert_eq!(
        s.answer_approval(&ans(&id, &fp, 1), now).unwrap_err(),
        SE::AlreadyConsumed
    );

    // AdapterFailure：照合後・期限前・消費前。
    let (mut s, id, fp) = direct_session(CodexFaults {
        adapter_failure: true,
        ..CodexFaults::default()
    });
    assert_eq!(
        s.answer_approval(&ans(&id, &fp, 1), now).unwrap_err(),
        SE::AdapterFailure
    );
    assert_eq!(
        s.expire_approval(&exp(&id, &fp, 1), now).unwrap_err(),
        XK::AdapterFailure
    );
    assert_eq!(s.consumed_stamps(), 0);
    // 期限後は、変換より先に DeadlineElapsed（期限前という限定）。
    assert!(matches!(
        s.answer_approval(&ans(&id, &fp, 1), ts(DEADLINE))
            .unwrap_err(),
        SE::DeadlineElapsed { .. }
    ));
}

#[test]
fn consumed_stamps_are_kept_for_the_life_of_the_generation() {
    let now = ts(T0);
    let (mut s, id, fp) = direct_session(CodexFaults::default());
    s.expire_approval(&exp(&id, &fp, 1), now).unwrap();
    for n in 0..200 {
        let out = s.line(
            &json!({"id": 1000 + n, "method": "item/commandExecution/requestApproval",
                "params": {"threadId":"th1","turnId":"tu1","itemId":"i","command":format!("ls {n}"),"cwd":"/work"}})
            .to_string(),
            now,
        );
        let id = out
            .events
            .iter()
            .find_map(|e| match e {
                DeckEvent::AttentionOpened(item) => {
                    item.permission.as_ref().map(|p| p.request_id.clone())
                }
                _ => None,
            })
            .unwrap();
        let fp = s.approval_fingerprint(&id).unwrap();
        s.answer_approval(&ans(&id, &fp, 1), now).unwrap();
    }
    assert_eq!(s.consumed_stamps(), 201, "印の早期削除をしない");
}

// ---- Pool の委譲前拒否（両経路）----------------------------------------------------------------

struct Counting<R> {
    inner: R,
    delegated: Arc<AtomicUsize>,
}

impl<R: AgentRuntime> AgentRuntime for Counting<R> {
    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        self.inner.start(spec)
    }
    fn send(&mut self, session: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        self.inner.send(session, text)
    }
    fn send_with_images(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.inner.send_with_images(session, text, images)
    }
    fn start_turn(
        &mut self,
        session: &SessionId,
        text: &str,
        attempt: &str,
    ) -> Result<(), AgentError> {
        self.inner.start_turn(session, text, attempt)
    }
    fn can_start_turn(&self, session: &SessionId) -> bool {
        self.inner.can_start_turn(session)
    }
    fn answer_permission(
        &mut self,
        session: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        self.inner.answer_permission(session, request_id, decision)
    }
    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.inner.interrupt(session)
    }
    fn close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.inner.close(session)
    }
    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.inner.drain_events()
    }
    fn drain_signals(&mut self) -> Vec<deck_agent::ExecutorSignal> {
        self.inner.drain_signals()
    }
    fn live_sessions(&self) -> Vec<SessionId> {
        self.inner.live_sessions()
    }
    fn executor_name(&self) -> &'static str {
        self.inner.executor_name()
    }
    fn generation(&self, session: &SessionId) -> Option<LaunchGeneration> {
        self.inner.generation(session)
    }
    fn approval_fingerprint(&self, session: &SessionId, request_id: &str) -> Option<String> {
        self.inner.approval_fingerprint(session, request_id)
    }
    fn approval_sender(
        &mut self,
        route: ExecutorRoute,
        session: &SessionId,
        generation: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, K> {
        self.delegated.fetch_add(1, Ordering::SeqCst);
        self.inner.approval_sender(route, session, generation)
    }
}

/// Pool がほかの操作の中で取り込んだ合図も、それより前の出来事を渡すまで見せない。
#[test]
fn pool_shows_a_signal_only_after_the_events_before_it() {
    let mut opts = Opts::default();
    opts.script.silent_start = true;
    let launcher = launcher(&opts);
    let runtime = runtime_for(&launcher, &Arc::default(), &Arc::default(), &opts);
    let mut pool = ProcessPool::new(runtime, PoolLimits::default(), HostId("host".into()))
        .with_codex_max_live(1);
    let id = pool.start(spec(None)).unwrap().id;
    // 発言を渡すと、中の出来事も取り込む。
    start_turn(&mut pool, &id, "a1");
    assert_eq!(pool.drain_signals(), []);
    pool.drain_events();
    let signals = pool.drain_signals();
    assert!(
        matches!(&signals[..], [Signal::Ready { session, prompted: false, .. }] if *session == id)
    );

    // 受け付けられた合図も、その発言の出来事より後。
    let world = launcher.worlds.lock().unwrap()[0].clone();
    world.settle("turn/start");
    let call = world.sent().last().unwrap()["id"].clone();
    world.push_json(json!({ "id": call, "result": { "turn": { "id": "tu1" } } }));
    world.read_all();
    pool.start_turn(&id, "b", "a2").unwrap_err();
    assert_eq!(pool.drain_signals(), []);
    let said = |event: &&DeckEvent| matches!(event, DeckEvent::MessageAppended(_));
    assert_eq!(pool.drain_events().iter().filter(said).count(), 1);
    let signals = pool.drain_signals();
    assert!(
        matches!(&signals[..], [Signal::TurnAccepted { session, attempt, .. }] if *session == id && attempt == "a1")
    );
    assert_eq!(world.count_method("turn/start"), 1);
}

#[test]
fn pool_rejects_before_delegating_and_passes_results_through_unchanged() {
    let opts = Opts::default();
    let launcher = launcher(&opts);
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(T0));
    let runtime = runtime_for(&launcher, &clock, &Arc::default(), &opts);
    let delegated = Arc::new(AtomicUsize::new(0));
    let counting = Counting {
        inner: runtime,
        delegated: Arc::clone(&delegated),
    };
    let limits = PoolLimits::default();
    let host = HostId("host".into());
    let mut pool = ProcessPool::new(counting, limits, host).with_codex_max_live(1);
    let (started, mut events) = start_ready(&mut pool, spec(None)).unwrap();
    start_turn(&mut pool, &started.id, "go");
    let world = launcher.worlds.lock().unwrap()[0].clone();
    world.settle("turn/start");
    world.push_json(
        json!({"id": 7, "method": "item/commandExecution/requestApproval",
        "params": {"threadId":"th1","turnId":"tu1","itemId":"i","command":"ls","cwd":work()}}),
    );
    wait("カード", || {
        events.extend(pool.drain_events());
        events
            .iter()
            .any(|e| matches!(e, DeckEvent::AttentionOpened(_)))
    });
    let id = events
        .iter()
        .find_map(|e| match e {
            DeckEvent::AttentionOpened(i) => i.permission.as_ref().map(|p| p.request_id.clone()),
            _ => None,
        })
        .unwrap();
    let fp = pool.approval_fingerprint(&started.id, &id).unwrap();
    let generation = pool.generation(&started.id).unwrap();
    let mk = |route, session: &SessionId, gen_: LaunchGeneration| ApprovalAnswer {
        route,
        session: session.clone(),
        generation: gen_,
        request_id: id.clone(),
        fingerprint: fp.clone(),
        decided_by: "u".into(),
        decided_at: ts(T0),
        choice: ApprovalChoice::AllowOnce,
        deadline: ts(DEADLINE),
        stamp: None,
    };
    let mk_exp = |route, session: &SessionId, gen_: LaunchGeneration| ApprovalExpiry {
        route,
        session: session.clone(),
        generation: gen_,
        request_id: id.clone(),
        fingerprint: fp.clone(),
        deadline: ts(DEADLINE),
        expired_at: ts(DEADLINE),
    };
    let codex = ExecutorRoute::CodexAppServer;
    // 経路の不一致：wrong_route、委譲0。
    let err = pool
        .answer_approval(mk(ExecutorRoute::ClaudeCode, &started.id, generation))
        .unwrap_err();
    assert_eq!(
        err,
        ApprovalAnswerError {
            kind: K::WrongRoute,
            recovery: R::NotNeeded
        }
    );
    let err = pool
        .expire_approval(mk_exp(ExecutorRoute::ClaudeCode, &started.id, generation))
        .unwrap_err();
    assert_eq!(
        err,
        ExpireApprovalError {
            kind: XK::WrongRoute,
            recovery: R::NotNeeded
        }
    );
    // 経路は一致しても、枠がない／世代が違う：stale_generation、委譲0。
    let ghost = SessionId("ghost".into());
    let err = pool
        .answer_approval(mk(codex, &ghost, generation))
        .unwrap_err();
    assert_eq!(err.kind, K::StaleGeneration);
    let err = pool
        .answer_approval(mk(codex, &started.id, LaunchGeneration(generation.0 + 5)))
        .unwrap_err();
    assert_eq!(
        err,
        ApprovalAnswerError {
            kind: K::StaleGeneration,
            recovery: R::NotNeeded
        }
    );
    let err = pool
        .expire_approval(mk_exp(codex, &ghost, generation))
        .unwrap_err();
    assert_eq!(err.kind, XK::StaleGeneration);
    let err = pool
        .expire_approval(mk_exp(
            codex,
            &started.id,
            LaunchGeneration(generation.0 + 5),
        ))
        .unwrap_err();
    assert_eq!(
        err,
        ExpireApprovalError {
            kind: XK::StaleGeneration,
            recovery: R::NotNeeded
        }
    );
    assert_eq!(delegated.load(Ordering::SeqCst), 0, "委譲前に拒否");
    assert!(world.decisions().is_empty());
    // 委譲後は結果を変換せず伝搬する。取った送り口は、Pool を使っている間も送れる。
    let sender = pool.approval_sender(codex, &started.id, generation);
    let sender = sender.unwrap();
    let busy = &mut pool;
    let mut answer = mk(codex, &started.id, generation);
    answer.stamp = Some(sender.validate(&answer).unwrap());
    let out = sender.answer(answer).unwrap();
    busy.drain_events();
    assert_eq!(out, answer_outcome(D::Written, C::None, R::NotNeeded));
    let dup = pool
        .expire_approval(mk_exp(codex, &started.id, generation))
        .unwrap_err();
    assert_eq!(
        dup,
        ExpireApprovalError {
            kind: XK::AlreadyConsumed,
            recovery: R::NotNeeded
        }
    );
    assert_eq!(delegated.load(Ordering::SeqCst), 2);
    pool.close(&started.id).unwrap();
    let refused = pool.approval_sender(codex, &started.id, generation).err();
    assert_eq!(refused, Some(K::StaleGeneration), "終わらせている途中");
}

/// 承認の入口は、runtime の名前でなく、会話ごとの経路で見る。
#[test]
fn a_mixed_pool_checks_the_route_of_each_session() {
    let opts = Opts::default();
    let launcher = launcher(&opts);
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(T0));
    let codex = runtime_for(&launcher, &clock, &Arc::default(), &opts);
    let host = || HostId("host".into());
    let claude = CliRuntime::new(FakeCliLauncher::with_scripts(vec![vec![]]), host());
    let routed = RoutedRuntime::new(Box::new(claude), Box::new(codex));
    let mut pool = ProcessPool::new(routed, PoolLimits::default(), host()).with_codex_max_live(1);
    let claude = pool.start(LaunchSpec::work("/work")).unwrap().id;
    let codex = start_ready(&mut pool, spec(None)).unwrap().0.id;
    let generation = pool.generation(&codex).unwrap();
    let mut ask = |route, id| pool.approval_sender(route, id, generation).err();
    let (to_claude, to_codex) = (ExecutorRoute::ClaudeCode, ExecutorRoute::CodexAppServer);
    assert_eq!(ask(to_codex, &codex), None);
    assert_eq!(ask(to_claude, &codex), Some(K::WrongRoute));
    assert_eq!(ask(to_codex, &claude), Some(K::WrongRoute));
    assert_eq!(ask(to_claude, &claude), Some(K::StaleGeneration));
}

#[test]
fn claude_runtimes_refuse_the_codex_paths_without_touching_anything() {
    // 既定の AgentRuntime は Claude 互換経路だけを持つ：誤配線は wrong_route。
    let mut fake = deck_agent::fake::FakeAgentRuntime::default();
    let answer = ApprovalAnswer {
        route: ExecutorRoute::CodexAppServer,
        session: SessionId("s".into()),
        generation: LaunchGeneration(1),
        request_id: "r".into(),
        fingerprint: "f".into(),
        decided_by: "u".into(),
        decided_at: ts(T0),
        choice: ApprovalChoice::AllowOnce,
        deadline: ts(DEADLINE),
        stamp: None,
    };
    assert_eq!(
        fake.answer_approval(answer).unwrap_err().kind,
        K::WrongRoute
    );
    let expiry = ApprovalExpiry {
        route: ExecutorRoute::CodexAppServer,
        session: SessionId("s".into()),
        generation: LaunchGeneration(1),
        request_id: "r".into(),
        fingerprint: "f".into(),
        deadline: ts(DEADLINE),
        expired_at: ts(DEADLINE),
    };
    assert_eq!(
        fake.expire_approval(expiry).unwrap_err().kind,
        XK::WrongRoute
    );
    assert!(fake.calls.is_empty(), "どの層でも呼出しは記録されない");
}

/// 許可の範囲の外の要求に、保存の前の検査を通らずに「許可」が来た（A7）。返信は作らず、人の確定を残し、ID は消費する。
#[test]
fn a7_allow_outside_the_scope_is_never_written() {
    let mut h = Harness::new();
    h.command_request(json!(7), "rm -rf /", "/elsewhere", None);
    let (id, fp) = h.card(0);
    let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
    assert_eq!(
        h.runtime.answer_approval(answer.clone()).unwrap(),
        answer_outcome(D::NotSent, C::ScopeRevokedAtAssembly, R::InterruptRequested)
    );
    one_interrupt(&h);
    assert_dup(h.runtime.answer_approval(answer).unwrap_err());
    h.assert_closed(&id);
    assert!(h.world().decisions().is_empty());
}

// ---- 回収は元の世代・ターンだけを対象にする ---------------------------------------

fn target(turn: Option<&str>) -> deck_agent::RecoveryTarget {
    deck_agent::RecoveryTarget {
        session_id: SessionId("s".into()),
        generation: LaunchGeneration(1),
        turn_id: turn.map(|t| deck_agent::ProviderTurnId(t.into())),
    }
}

fn started(turn: &str) -> String {
    json!({"method":"turn/started","params":{"threadId":"th1","turn":{"id":turn}}}).to_string()
}

#[test]
fn interrupt_and_settle_are_scoped_to_the_original_turn_and_generation() {
    let now = ts(T0);
    let (mut s, _id, _fp) = direct_session(CodexFaults::default());
    s.line(&started("tu1"), now);

    // 別のターンを名指しされても、今のターンを止めない（送信なし）。
    let out = s
        .interrupt_target("r", &target(Some("other")), now)
        .unwrap();
    assert!(out.replies.is_empty(), "別ターンへは中断を送らない");
    // ターンIDが無い対象も何も送らない。別の世代の対象も同じ。
    assert!(
        s.interrupt_target("r", &target(None), now)
            .unwrap()
            .replies
            .is_empty()
    );
    let mut other_gen = target(Some("tu1"));
    other_gen.generation = LaunchGeneration(2);
    assert!(
        s.interrupt_target("r", &other_gen, now)
            .unwrap()
            .replies
            .is_empty()
    );
    assert!(
        !s.stopping(&other_gen),
        "別世代の対象は、今の世代の busy では待たない"
    );

    // 元のターンなら、そのターンIDで送る。
    let out = s.interrupt_target("r", &target(Some("tu1")), now).unwrap();
    assert_eq!(out.replies.len(), 1);
    let frame: Value = serde_json::from_str(&out.replies[0]).unwrap();
    assert_eq!(frame["method"], "turn/interrupt");
    assert_eq!(frame["params"]["turnId"], "tu1");
    assert_eq!(frame["params"]["threadId"], "th1");

    // 元のターンが終わり、別のターン（tu2）が始まった：セッションは busy のままでも、元の対象は終端。
    s.line(
        &json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"tu1","status":"interrupted"}}}).to_string(),
        now,
    );
    s.line(&started("tu2"), now);
    assert!(s.busy(), "別ターンが走っている");
    assert!(!s.stopping(&target(Some("tu1"))));
    // 終わった元のターンへ中断を送らない＝走っている tu2 に影響しない。
    assert!(
        s.interrupt_target("r", &target(Some("tu1")), now)
            .unwrap()
            .replies
            .is_empty()
    );
}

/// 次の発言を、何も変えずに断る。
fn refuses_next(s: &mut dyn ExecutorSession, why: &str) {
    let before = s.snapshot();
    let turn = || deck_api::TurnId("d2".into());
    s.start_turn("next", "a", turn(), ts(T0)).unwrap_err();
    s.send("next", &[], turn(), ts(T0)).unwrap_err();
    assert!(!s.can_start_turn() && s.busy(), "{why}");
    assert_eq!(s.snapshot(), before, "{why}");
}

/// 次の発言が渡り、`turn/start` が1件出る。
fn takes_next(s: &mut dyn ExecutorSession) {
    let turn = deck_api::TurnId("d2".into());
    let out = s.start_turn("next", "a", turn, ts(T0)).unwrap();
    let starts = |reply: &&String| reply.contains("\"turn/start\"");
    assert_eq!(out.replies.iter().filter(starts).count(), 1);
}

#[test]
fn recovery_refuses_new_input_until_the_original_turn_ends() {
    let now = ts(T0);
    let (mut s, _id, _fp) = direct_session(CodexFaults::default());
    s.line(&started("tu1"), now);
    let out = s.interrupt_target("r", &target(Some("tu1")), now).unwrap();
    assert_eq!(out.replies.len(), 1, "元ターンへ中断を送る");

    // 元ターンの終了確認まで、新規入力は断る。
    refuses_next(s.as_mut(), "回収中");
    assert!(s.stopping(&target(Some("tu1"))));

    // 元ターンの終了で初めて、次の発言が渡る。
    let out = s.line(
        &json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"tu1","status":"interrupted"}}}).to_string(),
        now,
    );
    assert!(out.replies.is_empty(), "断った発言は残らない");
    takes_next(s.as_mut());
    assert!(!s.stopping(&target(Some("tu1"))));
}

// ---- 親だけの終了は回収済みにしない／別スレッド・別ターンの完了では元ターンを終端にしない ----

#[test]
fn approval_recovery_is_already_gone_only_when_the_whole_supervision_unit_is_gone() {
    // 親は終わったが子孫が残っている：AlreadyGone にせず、回収を続ける。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    let w = h.world();
    w.descendants_alive.store(true, Ordering::SeqCst);
    w.gone.store(true, Ordering::SeqCst);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(out.recovery, R::Reaping, "親だけの終了は回収済みではない");

    // 期限側の拒否も同じ。
    let (mut h, id, fp) = card_with(Opts::default(), None);
    let w = h.world();
    w.descendants_alive.store(true, Ordering::SeqCst);
    w.gone.store(true, Ordering::SeqCst);
    let out = h
        .runtime
        .expire_approval(ApprovalExpiry {
            route: ExecutorRoute::CodexAppServer,
            session: h.session.clone(),
            generation: h.generation,
            request_id: id,
            fingerprint: fp,
            deadline: ts(DEADLINE),
            expired_at: ts(DEADLINE),
        })
        .unwrap();
    assert_eq!(out.recovery, R::Reaping);
}

#[test]
fn completion_of_another_thread_or_turn_neither_settles_the_target_nor_frees_the_session() {
    let now = ts(T0);
    let (mut s, _id, _fp) = direct_session(CodexFaults::default());
    s.line(&started("tu1"), now);
    s.interrupt_target("r", &target(Some("tu1")), now).unwrap();
    let completed = |thread: &str, turn: &str| {
        json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"completed"}}}).to_string()
    };
    // 別スレッド・別ターンの完了：元ターンの終了の証拠にならず、次の発言も渡らない。
    for line in [completed("other", "tu1"), completed("th1", "stale")] {
        s.line(&line, now);
        refuses_next(s.as_mut(), &line);
        assert!(s.stopping(&target(Some("tu1"))), "{line}");
    }
    // 一致する終端で初めて確認済みになり、次の発言が渡る。
    s.line(&completed("th1", "tu1"), now);
    assert!(!s.stopping(&target(Some("tu1"))));
    takes_next(s.as_mut());
}

#[test]
fn reaping_rejects_new_input_and_sends_no_turn_start() {
    let no_turn = Opts {
        prompt: None,
        ..Opts::default()
    };
    let (mut h, id, fp) = card_with(no_turn, None);
    h.clock.store(DEADLINE, Ordering::SeqCst);
    let out = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
        .unwrap();
    assert_eq!(out.recovery, R::Reaping);
    let w = h.world();
    let before = w.count_method("turn/start");
    assert!(
        h.runtime.send(&h.session, "after").is_err(),
        "回収中の通常入力は拒否"
    );
    h.runtime.start_turn(&h.session, "after", "a").unwrap_err();
    assert!(!h.runtime.can_start_turn(&h.session));
    assert_eq!(
        w.count_method("turn/start"),
        before,
        "turn/start を送らない"
    );
}

#[test]
fn false_positive_turn_end_rejects_the_session_and_never_settles_the_target() {
    let now = ts(T0);
    let bad = [
        // thread ID 欠落・ターン ID 欠落・status 欠落・終わっていない status・未知の status。
        json!({"method":"turn/completed","params":{"turn":{"id":"tu1","status":"completed"}}}),
        json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"status":"completed"}}}),
        json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"tu1"}}}),
        json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"tu1","status":"inProgress"}}}),
        json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"tu1","status":"done"}}}),
    ];
    for line in bad {
        let (mut s, _id, _fp) = direct_session(CodexFaults::default());
        s.line(&started("tu1"), now);
        s.interrupt_target("r", &target(Some("tu1")), now).unwrap();
        let out = s.line(&line.to_string(), now);
        assert!(s.fatal(), "偽陽性の終了通知は契約違反: {line}");
        assert_eq!(s.readiness(), deck_agent::Readiness::Rejected, "{line}");
        assert!(!s.nothing_to_recover("x", &target(Some("tu1")), true));
        // 遅れて届いた後片付けでも、「手が空いた」には戻らない。
        s.close_request("x", now);
        assert_eq!(
            s.snapshot().state,
            deck_api::SessionState::Interrupted,
            "{line}"
        );
        assert!(
            !out.replies.iter().any(|r| r.contains("turn/start")),
            "{line}"
        );
    }
}

#[test]
fn switching_to_another_turn_does_not_lift_the_recovery_hold_without_the_original_end() {
    let now = ts(T0);
    let (mut s, _id, _fp) = direct_session(CodexFaults::default());
    s.line(&started("tu1"), now);
    s.interrupt_target("r", &target(Some("tu1")), now).unwrap();
    // 元のターンの終端なしに、別のターンへ切り替わる。そのターンが終わっても、元の終端証拠にはならない。
    s.line(&started("tu2"), now);
    refuses_next(s.as_mut(), "回収中は、別のターンへ切り替わっても止めたまま");
    s.line(
        &json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"tu2","status":"completed"}}}).to_string(),
        now,
    );
    assert!(s.stopping(&target(Some("tu1"))));
    refuses_next(s.as_mut(), "元のターンの終端が無い間は、新規入力を通さない");
    // 渡せないのに「手が空いた」と見せると、渡した発言が断られたままになる。
    assert_eq!(s.snapshot().state, SessionState::Working);
    // 元のターンの終端（thread・ターン ID・終端 status）で初めて解ける。
    let out = s.line(
        &json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"tu1","status":"interrupted"}}}).to_string(),
        now,
    );
    assert!(!s.stopping(&target(Some("tu1"))));
    let idle = |event: &DeckEvent| matches!(event, DeckEvent::SessionUpdated(s) if s.state == SessionState::Idle);
    assert!(out.events.iter().any(idle));
    takes_next(s.as_mut());
}
