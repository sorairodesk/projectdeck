//! 引き戻し（[`super::super::withdraw`]）と、bot の停止・保護・再起動（#773）が重なったときの試験。

use super::ledger::{cancel, drive, drive_later, pause, restart, target};
use super::paused_review::FENCES;
use super::withdraw::*;
use super::*;
use crate::service::bot_control::{FollowUp, Withdraw, WriteTarget};

/// 停止中と保護中に送ってよい書き込み。
const OFF: [&str; 2] = ["auto-merge #1 off", "unlabel #1 queue"];

/// 引き戻す理由。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Reason {
    Wait,
    Push,
    /// Deck が入れた PR と、利用者がカードから入れた PR を、Draft に戻した。
    Draft,
    UserDraft,
}

const REASONS: [Reason; 4] = [Reason::Wait, Reason::Push, Reason::Draft, Reason::UserDraft];

impl Reason {
    /// 自動マージを待っている PR 1。
    pub(super) fn queue(self) -> Harness {
        let h = match self {
            Reason::UserDraft => {
                let h = reviewing(false);
                h.external.lock().unwrap().insert(1);
                h.open_pr(1);
                h.enqueue(1);
                set_pr(&h, 1, |pr| pr.auto_merge = true);
                h
            }
            _ => queued(),
        };
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
        track(&h, "a", None, Column::InProgress);
        track(&h, "b", Some(1), Column::InProgress);
        h
    }

    pub(super) fn arise(self, h: &Harness) {
        match self {
            Reason::Wait => hold(h, "b", "a"),
            Reason::Push => {
                h.reviewer.reject(1, "直す");
                diff(h, "+another change");
                h.push(1, "h1b");
            }
            Reason::Draft | Reason::UserDraft => set_pr(h, 1, |pr| pr.state = PrState::Draft),
        }
    }

    pub(super) fn vanish(self, h: &Harness) {
        match self {
            Reason::Wait => finish_track(h, "a"),
            Reason::Push => {
                h.reviewer.accept(1);
                diff(h, "+change");
                h.push(1, "h1");
            }
            Reason::Draft | Reason::UserDraft => set_pr(h, 1, |pr| pr.state = PrState::Open),
        }
    }
}

/// 停止を済ませてから再開する。結果の分からない印は停止済みを妨げるので、そのときは停止を取り消して保護を解く。
pub(super) fn resume(h: &Harness) {
    drive(h);
    match drive_later(h) {
        deck_api::BotPhase::Paused => super::ledger::resume(h),
        _ => {
            cancel(h);
            h.service.bot_test_clear_exclusions();
        }
    }
}

pub(super) fn settle(h: &Harness) {
    for _ in 0..4 {
        tick_with_workflow(h);
    }
}

/// 引き戻しが終わっている：印が付き、件はキューから外れた。
pub(super) fn assert_withdrawn(h: &Harness, why: &str) {
    assert_eq!(live(h), STOPPED, "{why}");
    assert!(has(h, "merge:held"), "{why}");
    assert_eq!(h.entry(1).state, MergeQueueState::Removed, "{why}");
}

/// キューに戻り、自動マージも有効。
pub(super) fn assert_back(h: &Harness, why: &str) {
    assert_eq!(live(h), (true, true), "{why}: {:?}", h.writes());
    assert!(!has(h, "merge:held"), "{why}");
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting, "{why}");
}

/// 止まっている間は2つの外す操作だけを行い、解けたあとに、理由があれば引き戻しを終え、なければ入れ直す。
#[test]
fn a_reason_that_arises_behind_the_fence_only_takes_off_and_is_followed_up() {
    for fence in FENCES {
        for reason in REASONS {
            for (gone, restarted) in [(false, false), (false, true), (true, false), (true, true)] {
                let why = format!("{fence:?} {reason:?} 理由が消えた={gone} 再起動={restarted}");
                let h = reason.queue();
                fence.close(&h);
                let before = h.writes().len();
                reason.arise(&h);
                for _ in 0..5 {
                    tick_with_workflow(&h);
                }
                assert_eq!(h.writes()[before..], OFF, "{why}");
                assert_eq!(live(&h), STOPPED, "{why}");
                assert_eq!(h.entry(1).state, MergeQueueState::Waiting, "{why}");
                if gone {
                    reason.vanish(&h);
                }
                if restarted {
                    restart(&h);
                }
                tick_with_workflow(&h);
                assert_eq!(h.writes()[before..], OFF, "{why}");
                fence.open(&h);
                settle(&h);
                if !gone {
                    assert_withdrawn(&h, &why);
                    if reason == Reason::UserDraft {
                        continue;
                    }
                    reason.vanish(&h);
                    settle(&h);
                }
                assert_back(&h, &why);
            }
        }
    }
}

/// 引き戻しの途中のどこで停止・再起動しても、印と記録まで終える。理由が消えていれば入れ直す。
#[test]
fn a_withdrawal_cut_short_by_a_pause_or_a_crash_is_finished_or_undone() {
    let steps = ["held-label:+", "auto-merge:off", "queue-label:-"];
    for reason in REASONS {
        for at in ["write", "sending", "sent"] {
            for step in steps {
                for crash in [false, true] {
                    for gone in [false, true] {
                        let point = format!("{at}:{step}");
                        let why = format!("{reason:?} {point} 落ちる={crash} 消えた={gone}");
                        let h = reason.queue();
                        reason.arise(&h);
                        if crash {
                            h.service.bot_test_crash_at(&point);
                            let tick = std::panic::AssertUnwindSafe(|| h.tick());
                            assert!(std::panic::catch_unwind(tick).is_err(), "{why}");
                            restart(&h);
                            pause(&h);
                        } else {
                            h.service.bot_test_pause_at(&point);
                            h.tick();
                        }
                        let before = h.writes().len();
                        h.wait(300);
                        for _ in 0..3 {
                            tick_with_workflow(&h);
                        }
                        let sent = h.writes();
                        assert!(
                            sent[before..].iter().all(|w| OFF.contains(&w.as_str())),
                            "{why}: {sent:?}"
                        );
                        assert_eq!(live(&h), STOPPED, "{why}");
                        // 利用者が入れた件は、引き戻しを終えていれば、Ready に戻っても入れ直さない。
                        let over = reason == Reason::UserDraft
                            && h.entry(1).state == MergeQueueState::Removed;
                        if gone {
                            reason.vanish(&h);
                        }
                        restart(&h);
                        resume(&h);
                        h.wait(300);
                        settle(&h);
                        match gone && !over {
                            false => assert_withdrawn(&h, &why),
                            true => assert_back(&h, &why),
                        }
                    }
                }
            }
        }
    }
}

/// 入れ直しの途中で停止・再起動し、ワークフローも動かなくても、自動マージは有効になる。
#[test]
fn a_return_cut_short_by_a_pause_and_a_restart_is_finished() {
    for point in [
        "write:held-label:-",
        "sending:held-label:-",
        "sent:held-label:-",
        "write:auto-merge:on",
    ] {
        let h = about_to_withdraw(false);
        h.tick();
        finish_track(&h, "a");
        h.service.bot_test_pause_at(point);
        for _ in 0..8 {
            h.tick();
        }
        assert!(!h.service.bot_running(), "{point}");
        assert!(!live(&h).1, "{point}");
        let before = h.writes().len();
        restart(&h);
        h.tick();
        assert_eq!(h.writes().len(), before, "{point}");
        resume(&h);
        for _ in 0..20 {
            h.tick();
        }
        assert_back(&h, point);
        let on = h
            .writes()
            .iter()
            .filter(|w| *w == "auto-merge #1 on")
            .count();
        assert_eq!(on, 1, "{point}");
    }
}

/// 停止中は印がないので、ワークフローが有効にし直したら、また外す。利用者が付け直したラベルは、同じ head では
/// 外さない。読んでいない push があれば外す。
#[test]
fn auto_merge_is_taken_off_again_but_a_label_put_back_is_left() {
    let h = Reason::Wait.queue();
    pause(&h);
    Reason::Wait.arise(&h);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.labels.push("queue".into());
    });
    h.tick();
    assert_eq!(live(&h), (true, false));
    h.push(1, "h1b");
    diff(&h, "+another change");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    resume(&h);
    settle(&h);
    assert_withdrawn(&h, "再開後");
}

/// 結果の分からない外す操作は、停止中も5分は送り直さず、再起動しても続きを忘れない。
#[test]
fn an_unknown_withdrawal_while_paused_waits_and_is_followed_up() {
    let h = Reason::Wait.queue();
    pause(&h);
    Reason::Wait.arise(&h);
    let fail = |error| h.github.repo.lock().unwrap().fail_auto_merge = error;
    fail(Some(SourceError::Failed("時間切れ".into())));
    let off = |h: &Harness| h.writes().iter().filter(|w| *w == OFF[0]).count();
    for _ in 0..9 {
        h.tick();
    }
    assert_eq!(off(&h), 1);
    restart(&h);
    fail(None);
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!((off(&h), live(&h)), (2, STOPPED));
    resume(&h);
    settle(&h);
    assert_withdrawn(&h, "再開後");
}

/// 印を付けられないときも2つは外し、件を「だれかが外した」とは扱わない。
#[test]
fn a_withdrawal_whose_mark_fails_still_stops_the_merge() {
    for error in [
        SourceError::Refused("断られた".into()),
        SourceError::Failed("時間切れ".into()),
    ] {
        let h = Reason::Wait.queue();
        Reason::Wait.arise(&h);
        let failure = deck_sources::fake::FakeWriteFailure {
            write: "label #1 merge:held".into(),
            error,
            applied: false,
        };
        h.github.repo.lock().unwrap().fail_writes.push(failure);
        h.tick();
        h.tick();
        assert_eq!(live(&h), STOPPED);
        assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
        h.github.repo.lock().unwrap().fail_writes.clear();
        h.wait(300);
        settle(&h);
        assert_withdrawn(&h, "付けられた");
        Reason::Wait.vanish(&h);
        settle(&h);
        assert_back(&h, "戻った");
    }
}

/// キューに入れていない見送り中の PR も、停止中に有効になった自動マージを外し、入れるときに戻す。
#[test]
fn a_held_pr_never_queued_loses_auto_merge_while_paused_and_gets_it_back() {
    let h = reviewing(false);
    h.open_pr(1);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Held);
    assert!(h.writes().is_empty());
    pause(&h);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.tick();
    h.tick();
    assert_eq!(h.writes(), [OFF[0]]);
    finish_track(&h, "a");
    restart(&h);
    resume(&h);
    settle(&h);
    assert_back(&h, "再開後");
}

/// 衝突の解けた PR に印を付け外しする途中で停止・再起動しても、自分の印は外す。
#[test]
fn a_mark_put_on_to_let_a_fixed_conflict_go_is_taken_off_after_a_restart() {
    let h = fixed_conflict_without_an_entry();
    h.service.bot_test_pause_at("write:held-label:-");
    h.tick();
    assert!(has(&h, "merge:held") && has(&h, "merge:conflict"));
    restart(&h);
    h.tick();
    resume(&h);
    settle(&h);
    assert!(!has(&h, "merge:held") && !has(&h, "merge:conflict"));
    assert!(live(&h).1);
}

/// 停止中にカードから外すのは利用者の操作なので、印も付けて止める。入れ直したら、再開後に印を外す。
#[test]
fn the_user_can_take_a_pr_out_and_back_while_paused() {
    let h = Reason::Wait.queue();
    pause(&h);
    let request = MergeQueueEntryRequest {
        idempotency_key: h.key(),
    };
    h.service
        .remove_merge_queue_entry(&h.entry(1).id, request)
        .unwrap();
    assert_withdrawn(&h, "停止中");
    assert!(
        h.service
            .bot_test_rows()
            .iter()
            .all(|row| row.operation.is_none())
    );
    h.enqueue(1);
    h.tick();
    assert!(has(&h, "merge:held"));
    resume(&h);
    settle(&h);
    assert_back(&h, "再開後");
}

/// 有効化の結果が分からないときは台帳の5分だけを、断られたときは倍に延びる間隔だけを待つ。
#[test]
fn the_retry_waits_only_once() {
    let mut times = Vec::new();
    for error in [
        SourceError::Failed("時間切れ".into()),
        SourceError::Refused("許していない".into()),
    ] {
        let h = about_to_withdraw(false);
        h.tick();
        finish_track(&h, "a");
        h.github.repo.lock().unwrap().fail_auto_merge = Some(error);
        let mut sent = Vec::new();
        for _ in 0..60 {
            let before = asked(&h);
            h.tick();
            if asked(&h) > before {
                sent.push(h.service.clock.now().unix_secs());
            }
        }
        let gaps: Vec<i64> = sent.windows(2).map(|w| w[1] - w[0]).collect();
        times.push(gaps);
    }
    assert_eq!(
        times[0][..3],
        [360, 360, 360],
        "2分ごとに読み、5分を過ぎた回に送る"
    );
    assert_eq!(times[1][..2], [240, 480]);
}

/// 続きのない行を送り直すときも、今度の操作に続きがあれば、それを行に残す。
#[test]
fn a_follow_up_is_added_to_a_row_that_had_none() {
    let h = queued();
    let repo = repo();
    for (follow_up, answer) in [
        (false, Err(SourceError::Failed("時間切れ".into()))),
        (true, Ok(())),
    ] {
        let target = WriteTarget {
            follow_up,
            ..target(&h, &repo, 1)
        };
        h.service
            .bot_withdraw_begin(Withdraw::AutoMergeOff, &target, || answer);
        h.wait(300);
    }
    let left = h.service.bot_follow_ups(&repo, FollowUp::Withdraw).unwrap();
    assert_eq!(left, HashSet::from([1]));
}

/// 引き戻しを記録し終えたら、続きはその回のうちに消す。
#[test]
fn a_finished_withdrawal_leaves_nothing_to_follow_up() {
    let h = about_to_withdraw(false);
    h.tick();
    assert_withdrawn(&h, "引き戻した");
    let left = h.service.bot_follow_ups(&repo(), FollowUp::Withdraw);
    assert!(left.unwrap().is_empty());
}

/// 印を付けられない Draft は、Ready にしない。付けられたら続ける。
#[test]
fn a_draft_is_not_made_ready_without_the_mark() {
    let h = reviewing(true);
    h.open_pr(1);
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    let refused = SourceError::Refused("断られた".into());
    h.github.repo.lock().unwrap().fail_writes = vec![deck_sources::fake::FakeWriteFailure {
        write: "label #1 merge:held".into(),
        error: refused,
        applied: false,
    }];
    h.tick();
    h.wait(super::super::review::DRAFT_QUIET_SECS);
    h.tick();
    assert_eq!(h.writes(), ["label #1 merge:held"]);
    h.github.repo.lock().unwrap().fail_writes.clear();
    h.tick();
    assert_eq!(h.writes()[1..3], ["label #1 merge:held", "ready #1"]);
}
