//! 引き戻しのあとに残っていた、まれな重なりの試験（#901）：待たせた PR が衝突の直ったときに入る、閉じて
//! 開き直した PR、利用者が外した PR、書いている途中の Draft、断られた回数。

use deck_sources::fake::FakeWriteFailure;

use super::super::review::DRAFT_QUIET_SECS;
use super::super::withdraw::{Retry, refused_wait};
use super::ledger::{pause, restart};
use super::paused_review::FENCES;
use super::reread::{declined_without_results, writer};
use super::withdraw::{
    STOPPED, about_to_withdraw, diff, finish_track, has, hold, live, queued, queued_with,
    tick_with_workflow, track, unlabel,
};
use super::withdraw_paused::{resume, settle};
use super::*;

/// 独立レビューと追いつかせのあるリポジトリの、キューに入れたことのない PR 1。レビューは差し戻しで、利用者が
/// GitHub で自動マージを有効にしたあと衝突した。
fn conflicted_before_the_queue() -> Harness {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.catch_up = true;
    });
    h.open_pr(1);
    h.reviewer.reject(1, "直す");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Conflicted;
    });
    h.tick();
    assert!(has(&h, "merge:conflict") && !live(&h).1);
    h.reviewer.accept(1);
    h
}

/// PR 1 を待たせる。`by_body` なら本文の `前: #2`、そうでなければ前の Track。
pub(super) fn wait_for_another(h: &Harness, by_body: bool) {
    if by_body {
        h.open_pr(2);
        set_pr(h, 2, |pr| pr.state = PrState::Draft);
        h.body(1, "前: #2");
    } else {
        track(h, "a", None, Column::InProgress);
        track(h, "b", Some(1), Column::InProgress);
        hold(h, "b", "a");
    }
}

pub(super) fn stop_waiting(h: &Harness, by_body: bool) {
    if by_body {
        set_pr(h, 2, |pr| pr.state = PrState::Merged);
    } else {
        finish_track(h, "a");
    }
}

/// 衝突を直した push。もう merge できるか、検査を待つ。
fn fix_the_conflict(h: &Harness, state: BranchState) {
    diff(h, "+fixed");
    h.push(1, "h1b");
    set_pr(h, 1, |pr| pr.branch_state = state);
}

const RESOLVED: [BranchState; 2] = [BranchState::Mergeable, BranchState::Blocked];

#[test]
fn a_waiting_pr_does_not_merge_when_its_conflict_is_fixed() {
    for by_body in [false, true] {
        for state in RESOLVED {
            // 直した push をまだ読んでいない回と、読んで見送りにしたあとの回。
            for read_first in [false, true] {
                let case = format!("by_body={by_body} {state:?} read_first={read_first}");
                let h = conflicted_before_the_queue();
                wait_for_another(&h, by_body);
                if read_first {
                    fix_the_conflict(&h, BranchState::Conflicted);
                    tick_with_workflow(&h);
                    assert_eq!(h.review(1).state, PrReviewState::Held, "{case}");
                    set_pr(&h, 1, |pr| pr.branch_state = state);
                } else {
                    fix_the_conflict(&h, state);
                }
                for _ in 0..4 {
                    h.wait(120);
                    tick_with_workflow(&h);
                    assert_eq!(live(&h), STOPPED, "{case}");
                }
                assert_eq!(h.review(1).state, PrReviewState::Held, "{case}");
                // 待つ理由がなくなれば入れ、衝突のラベルも片付ける。
                stop_waiting(&h, by_body);
                for _ in 0..3 {
                    h.wait(120);
                    tick_with_workflow(&h);
                }
                assert_eq!(live(&h), (true, true), "{case}");
                assert!(!has(&h, "merge:conflict"), "{case}");
            }
        }
    }
}

#[test]
fn a_held_label_left_halfway_stays_while_the_pr_waits() {
    let h = conflicted_before_the_queue();
    // 衝突が直ったので付け外ししたが、外せなかった。そのあとで待たせた。
    h.github.repo.lock().unwrap().fail_label = Some("merge:held".into());
    fix_the_conflict(&h, BranchState::Mergeable);
    h.reviewer.reject(1, "まだ違う");
    h.tick();
    h.github.repo.lock().unwrap().fail_label = None;
    set_pr(&h, 1, |pr| pr.labels.push("merge:held".into()));
    wait_for_another(&h, false);
    for _ in 0..3 {
        h.wait(120);
        tick_with_workflow(&h);
        assert_eq!(live(&h), STOPPED);
        assert!(has(&h, "merge:held"));
    }
    // 待つ理由がなくなっても、差し戻しのうちは外さない。直して通れば入れ、ラベルも片付ける。
    stop_waiting(&h, false);
    h.wait(120);
    tick_with_workflow(&h);
    assert_eq!(live(&h), STOPPED);
    h.reviewer.accept(1);
    diff(&h, "+fixed again");
    h.push(1, "h1c");
    for _ in 0..3 {
        h.wait(120);
        tick_with_workflow(&h);
    }
    assert_eq!(live(&h), (true, true));
    assert!(!has(&h, "merge:held") && !has(&h, "merge:conflict"));
}

/// 差し戻しのうちに衝突だけが直っても、自動マージを付け直さない。
#[test]
fn a_declined_pr_stays_out_when_its_conflict_is_fixed() {
    for state in RESOLVED {
        let h = conflicted_before_the_queue();
        h.reviewer.reject(1, "まだ違う");
        fix_the_conflict(&h, state);
        for _ in 0..3 {
            h.wait(120);
            tick_with_workflow(&h);
            assert_eq!(live(&h), STOPPED, "{state:?}");
        }
        h.reviewer.accept(1);
        diff(&h, "+fixed again");
        h.push(1, "h1c");
        for _ in 0..3 {
            h.wait(120);
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), (true, true), "{state:?}");
        assert!(!has(&h, "merge:conflict"));
    }
}

/// Deck が引き戻した PR から、人が `merge:held` を外しても、衝突の直った読んでいない head は入らない。
#[test]
fn a_withdrawn_pr_without_the_held_label_waits_for_its_review() {
    for state in RESOLVED {
        let h = harness_with(|c| {
            c.auto_enqueue = true;
            c.agent_review = true;
            c.catch_up = true;
        });
        h.open_pr(1);
        h.tick();
        set_pr(&h, 1, |pr| {
            pr.auto_merge = true;
            pr.branch_state = BranchState::Conflicted;
        });
        h.tick();
        h.reviewer.reject(1, "直す");
        fix_the_conflict(&h, BranchState::Conflicted);
        h.tick();
        assert_eq!(h.review(1).state, PrReviewState::Declined);
        assert!(has(&h, "merge:held") && has(&h, "merge:conflict"));
        unlabel(&h, "merge:held");
        set_pr(&h, 1, |pr| pr.branch_state = state);
        for _ in 0..3 {
            h.wait(120);
            tick_with_workflow(&h);
            assert_eq!(live(&h), STOPPED, "{state:?}");
        }
    }
}

/// 利用者がカードから入れた PR は、待つ決まりでは止めない（今までどおり）。
#[test]
fn a_pr_the_user_queued_goes_on_after_its_conflict_although_it_waits() {
    let h = conflicted_before_the_queue();
    h.enqueue(1);
    wait_for_another(&h, false);
    fix_the_conflict(&h, BranchState::Blocked);
    tick_with_workflow(&h);
    assert_eq!(live(&h), (true, true));
}

/// 自動マージを外した結果が分からなかった PR でも、待っているあいだに衝突を知らせる。
#[test]
fn a_waiting_pr_is_still_told_about_its_conflict() {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.catch_up = true;
    });
    h.open_pr(1);
    h.reviewer.reject(1, "直す");
    h.tick();
    wait_for_another(&h, false);
    let off = FakeWriteFailure {
        write: "auto-merge #1 off".into(),
        error: SourceError::Failed("時間切れ".into()),
        applied: true,
    };
    h.github.repo.lock().unwrap().fail_writes.push(off);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Conflicted;
    });
    for _ in 0..12 {
        h.tick();
    }
    assert!(has(&h, "merge:conflict") && !live(&h).1);
    assert_eq!(h.service.merge_conflict_notices().len(), 1);
    // `merge:held` で止めているあいだに直って、また衝突しても同じ。
    assert!(has(&h, "merge:held"));
    for (state, told) in [(BranchState::Blocked, 0), (BranchState::Conflicted, 1)] {
        set_pr(&h, 1, |pr| pr.branch_state = state);
        h.wait(120);
        h.tick();
        assert_eq!(h.service.merge_conflict_notices().len(), told, "{state:?}");
        assert_eq!(live(&h), STOPPED);
    }
}

/// 待っているあいだに一度直り、先の PR が入ってまた衝突したら、もう一度知らせる。
#[test]
fn a_waiting_pr_that_conflicts_again_is_told_again() {
    for push in [false, true] {
        let h = conflicted_before_the_queue();
        wait_for_another(&h, false);
        fix_the_conflict(&h, BranchState::Blocked);
        for _ in 0..3 {
            h.wait(120);
            tick_with_workflow(&h);
        }
        // 直っているあいだは、衝突として扱わない。
        assert!(h.service.merge_conflict_notices().is_empty(), "push={push}");
        if push {
            h.push(1, "h1c");
        }
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
        h.wait(120);
        tick_with_workflow(&h);
        let notices = h.service.merge_conflict_notices();
        let head = if push { ":h1c" } else { ":h1b" };
        assert_eq!(notices.len(), 1, "push={push}");
        assert!(notices[0].key.ends_with(head), "{}", notices[0].key);
        // 待つ理由がなくなり、直せば入る。
        stop_waiting(&h, false);
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
        for _ in 0..4 {
            h.wait(120);
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), (true, true), "push={push}");
        assert!(h.service.merge_conflict_notices().is_empty());
    }
}

/// `merge:held` を外せずに残っているあいだに利用者がカードから外したら、その印は外さない。
#[test]
fn removing_from_the_card_keeps_a_held_label_that_was_left_halfway() {
    let h = conflicted_before_the_queue();
    h.enqueue(1);
    h.github.repo.lock().unwrap().fail_label = Some("merge:held".into());
    fix_the_conflict(&h, BranchState::Mergeable);
    h.tick();
    h.github.repo.lock().unwrap().fail_label = None;
    set_pr(&h, 1, |pr| pr.labels.push("merge:held".into()));
    remove(&h);
    for _ in 0..4 {
        h.wait(120);
        tick_with_workflow(&h);
        assert_eq!(live(&h), STOPPED);
        assert!(has(&h, "merge:held"));
    }
}

/// PR 1 を閉じて、`auto-merge.yml` が開き直しで有効にするところまで進める。
fn close_and_reopen(h: &Harness) {
    set_pr(h, 1, |pr| {
        pr.state = PrState::Closed;
        pr.auto_merge = false;
    });
    tick_with_workflow(h);
    set_pr(h, 1, |pr| {
        pr.state = PrState::Open;
        pr.auto_merge = !pr.labels.iter().any(|l| l == "merge:held");
    });
}

#[test]
fn a_pr_closed_just_after_it_came_back_is_not_stuck_when_reopened() {
    let h = about_to_withdraw(false);
    tick_with_workflow(&h);
    finish_track(&h, "a");
    tick_with_workflow(&h);
    assert!(has(&h, "queue") && has(&h, "merge:held"));
    close_and_reopen(&h);
    assert_eq!(h.review(1).state, PrReviewState::Closed);
    for _ in 0..3 {
        tick_with_workflow(&h);
    }
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    assert_eq!(live(&h), (true, true));
    assert!(!has(&h, "merge:held"));
}

#[test]
fn a_reopened_pr_can_still_be_told_to_wait() {
    // 開き直した回にもう待たせてあるときと、入れ直したあとに待たせるとき。
    for at_once in [true, false] {
        let h = queued();
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
        close_and_reopen(&h);
        if !at_once {
            tick_with_workflow(&h);
            assert_eq!(live(&h), (true, true));
        }
        wait_for_another(&h, false);
        for _ in 0..3 {
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), STOPPED, "at_once={at_once}");
        finish_track(&h, "a");
        for _ in 0..3 {
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), (true, true), "at_once={at_once}");
    }
}

#[test]
fn a_pr_the_user_removed_and_reopened_stays_out() {
    let h = queued();
    remove(&h);
    close_and_reopen(&h);
    for _ in 0..3 {
        tick_with_workflow(&h);
    }
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.reviewer.requests().len(), 1);
}

/// PR 1 を、利用者がカードから外す。
pub(super) fn remove(h: &Harness) {
    let request = MergeQueueEntryRequest {
        idempotency_key: h.key(),
    };
    h.service
        .remove_merge_queue_entry(&h.entry(1).id, request)
        .unwrap();
}

#[test]
fn a_pr_the_user_queued_and_removed_is_not_queued_when_the_wait_ends() {
    let h = about_to_withdraw(false);
    tick_with_workflow(&h);
    assert_eq!(h.review(1).state, PrReviewState::Held);
    h.enqueue(1);
    tick_with_workflow(&h);
    remove(&h);
    tick_with_workflow(&h);
    finish_track(&h, "a");
    for _ in 0..3 {
        tick_with_workflow(&h);
    }
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.entry(1).state, MergeQueueState::Removed);
    let held = h.review(1);
    assert_eq!(held.state, PrReviewState::Held);
    assert!(held.judgment.unwrap().contains("カードから"));
    // カードから入れ直すか、新しい変更を push すれば入る。
    for push in [false, true] {
        if push {
            remove(&h);
            diff(&h, "+another");
            h.push(1, "h1b");
        } else {
            h.enqueue(1);
        }
        for _ in 0..3 {
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), (true, true), "push={push}");
    }
}

#[test]
fn removing_works_on_a_pr_that_went_back_to_the_passed_head() {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.reviewer.reject(1, "直す");
    diff(&h, "+another change");
    h.push(1, "h1b");
    tick_with_workflow(&h);
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    // 前の head に戻したすぐあとに、利用者がカードから入れて、外した。
    diff(&h, "+change");
    h.push(1, "h1");
    h.enqueue(1);
    tick_with_workflow(&h);
    remove(&h);
    for _ in 0..3 {
        tick_with_workflow(&h);
    }
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.entry(1).state, MergeQueueState::Removed);
    // 入れないので、レビューも始めない（h1 と h1b の2件のまま）。
    assert_eq!(h.reviews(1).len(), 2);
}

#[test]
fn a_body_fix_in_the_middle_of_a_turn_does_not_make_the_draft_ready() {
    use deck_api::SessionState::{Idle, WaitingPermission, Working};
    let h = declined_without_results(true);
    h.wait(DRAFT_QUIET_SECS);
    for busy in [Working, WaitingPermission] {
        writer(&h, busy);
        h.body(1, "- `cargo test` → exit 0\n");
        for _ in 0..3 {
            h.tick();
        }
        assert_eq!(h.review(1).state, PrReviewState::Declined, "{busy:?}");
        assert!(!h.writes().iter().any(|w| w.starts_with("ready")));
    }
    // 手を止めたら読む。
    writer(&h, Idle);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
}

/// 自動マージを有効にするのを頼んだ回数。
fn asked(h: &Harness) -> usize {
    let writes = h.writes();
    writes.iter().filter(|w| *w == "auto-merge #1 on").count()
}

/// キューに戻した PR 1 が検査を待ち、有効にするのが `error` で失敗し続けるところ。
fn returned_but_failing(error: SourceError) -> Harness {
    let h = queued_with(false);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.label(1, &["queue", "hold"]);
    h.tick();
    unlabel(&h, "hold");
    h.tick();
    h.tick();
    assert!(has(&h, "queue") && !has(&h, "merge:held"));
    h.github.repo.lock().unwrap().fail_auto_merge = Some(error);
    h
}

#[test]
fn a_connection_that_failed_is_not_counted_as_a_refusal() {
    let h = returned_but_failing(SourceError::Unavailable("つながらない".into()));
    for _ in 0..40 {
        h.tick();
    }
    // 20分のあいだ、2分（4回）ごとに頼む。
    assert!((8..=10).contains(&asked(&h)), "{}", asked(&h));
}

#[test]
fn a_push_to_a_returned_pr_starts_the_refusals_over() {
    let h = returned_but_failing(SourceError::Refused("Auto merge is not allowed".into()));
    // 次に頼むのは1時間近くあと。
    for _ in 0..150 {
        h.tick();
    }
    let before = asked(&h);
    h.github.repo.lock().unwrap().fail_auto_merge = None;
    // develop を取り込んだだけの push。
    h.push(1, "h1b");
    for _ in 0..5 {
        h.tick();
    }
    assert_eq!(asked(&h), before + 1);
    assert_eq!(live(&h), (true, true));
}

/// 入れたことのない Ready の PR 1 の、レビューの進み具合。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Read {
    /// 読む順番が来ていない（同時に読む数が埋まっている）。
    NotYet,
    Reading,
    /// 読めなかった（時間切れ、利用の上限など）。
    Failed,
    Declined,
}

const READS: [Read; 4] = [Read::NotYet, Read::Reading, Read::Failed, Read::Declined];

/// `auto-merge.yml` が開いたときに自動マージを有効にした、入れたことのない PR 1。検査を待っている。レビューは、次の
/// 回に `read` の様子になる。
fn opened_with_auto_merge(read: Read) -> Harness {
    let h = harness_opts(read != Read::Reading, |c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.review_parallel = 1;
    });
    h.open_pr(1);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Blocked;
    });
    match read {
        Read::NotYet => h.review_slot_taken(true),
        Read::Reading => {}
        Read::Failed => h.reviewer.fail(Some("時間切れ")),
        Read::Declined => h.reviewer.reject(1, "直す"),
    }
    h
}

/// [`opened_with_auto_merge`] の PR が、レビューを通るようにする。
fn let_the_review_pass(h: &Harness, read: Read) {
    match read {
        Read::NotYet => h.review_slot_taken(false),
        Read::Reading => {}
        Read::Failed => {
            h.reviewer.fail(None);
            // 続けて読めないと間隔が延びるので、上限まで待つ。
            h.wait(3600);
        }
        Read::Declined => {
            h.reviewer.accept(1);
            diff(h, "+fixed");
            h.push(1, "h1b");
        }
    }
}

/// 入れたことのない PR も、今の head がレビューを通るまで、検査だけで入ることがない。待たせていても同じ。
#[test]
fn a_ready_pr_does_not_merge_before_its_review_passes() {
    for wait in [None, Some(false), Some(true)] {
        for read in READS {
            let case = format!("by_body={wait:?} {read:?}");
            let h = opened_with_auto_merge(read);
            if let Some(by_body) = wait {
                wait_for_another(&h, by_body);
            }
            tick_with_workflow(&h);
            assert_eq!(live(&h), STOPPED, "{case}");
            assert!(has(&h, "merge:held"), "{case}");
            match read {
                Read::NotYet => assert!(h.reviews(1).is_empty(), "{case}"),
                Read::Declined => assert_eq!(h.review(1).state, PrReviewState::Declined, "{case}"),
                Read::Reading | Read::Failed => {
                    assert_eq!(h.review(1).state, PrReviewState::Reviewing, "{case}");
                }
            }
            // 別のスレッドの結果は、いつ届くか決まらない。
            if read == Read::Reading {
                continue;
            }
            if let Some(by_body) = wait {
                stop_waiting(&h, by_body);
            }
            for _ in 0..3 {
                h.wait(120);
                tick_with_workflow(&h);
                assert_eq!(live(&h), STOPPED, "{case}");
            }
            let_the_review_pass(&h, read);
            settle(&h);
            assert_eq!(live(&h), (true, true), "{case}");
            assert!(!has(&h, "merge:held"), "{case}");
        }
    }
}

/// 停止中も外す。再開したあとも、レビューを通るまで入れない。
#[test]
fn a_ready_pr_not_read_yet_loses_auto_merge_while_paused() {
    for read in [Read::NotYet, Read::Failed, Read::Declined] {
        let h = opened_with_auto_merge(read);
        pause(&h);
        h.tick();
        assert_eq!(live(&h), STOPPED, "{read:?}");
        assert!(!has(&h, "merge:held"), "{read:?}");
        if read == Read::NotYet {
            restart(&h);
            h.review_slot_taken(true);
        }
        resume(&h);
        settle(&h);
        assert_eq!(live(&h), STOPPED, "{read:?}");
        let_the_review_pass(&h, read);
        settle(&h);
        assert_eq!(live(&h), (true, true), "{read:?}");
    }
}

/// 停止中に読み終えて通った PR は、停止中は入れず、再開したら入れる。
#[test]
fn a_ready_pr_that_passed_while_paused_goes_in_after_the_resume() {
    let h = opened_with_auto_merge(Read::Failed);
    h.reviewer.fail(None);
    pause(&h);
    h.tick();
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Judging);
    assert_eq!(live(&h), STOPPED);
    resume(&h);
    settle(&h);
    assert_eq!(live(&h), (true, true));
}

/// Deck が読まない PR に印を付けると、だれも外さない。外部 PR と、自動で入れないリポジトリの
/// PR には、待つ決まりがあっても、読んでいなくても、手を出さない。
#[test]
fn a_pr_deck_never_reads_keeps_its_auto_merge() {
    for external in [true, false] {
        let h = harness_with(|c| {
            c.auto_enqueue = external;
            c.agent_review = true;
        });
        h.open_pr(1);
        if external {
            h.external.lock().unwrap().insert(1);
        }
        set_pr(&h, 1, |pr| pr.auto_merge = true);
        h.tick();
        wait_for_another(&h, false);
        h.tick();
        assert_eq!(live(&h), (false, true), "external={external}");
        assert!(h.writes().is_empty(), "{:?}", h.writes());
    }
}

/// 利用者が入れて外した PR は、レビューを通ってまた入るまで、そのあとの衝突を知らせない。
#[test]
fn a_pr_the_user_removed_is_not_told_about_a_new_conflict() {
    let h = conflicted_before_the_queue();
    h.enqueue(1);
    remove(&h);
    // 外す前の衝突の覚えをなくす。
    restart(&h);
    fix_the_conflict(&h, BranchState::Conflicted);
    h.reviewer.reject(1, "まだ違う");
    for _ in 0..3 {
        h.wait(120);
        tick_with_workflow(&h);
    }
    assert!(has(&h, "merge:held") && has(&h, "merge:conflict"));
    assert!(h.service.merge_conflict_notices().is_empty());
}

/// 止めて入れ直しても、有効化を断られた回数は数え直さない。
#[test]
fn letting_a_held_pr_go_keeps_the_refusals() {
    let at = |secs: i64| Timestamp::from_unix_secs(T0 + secs).unwrap();
    let now = at(0);
    let refused = Retry::refused(Some(Retry::refused(None, now)), now).read_now();
    assert!(refused.due(now));
    let wait = refused_wait(2);
    assert!(!refused.may_ask(at(wait - 1)));
    assert!(refused.may_ask(at(wait)));
}

/// 定期の処理と止まりの見張りを、5分おきに `minutes` 分回す。最後に開いている、独立レビューの止まりの判断待ちの文を
/// 返す。
pub(super) fn watch(h: &Harness, minutes: i64) -> Option<String> {
    watch_by(h, minutes, tick_with_workflow)
}

/// [`watch`] を、GitHub Actions が動かないものとして回す（印を外しても、自動マージは有効にならない）。
fn watch_without_actions(h: &Harness, minutes: i64) -> Option<String> {
    watch_by(h, minutes, Harness::tick)
}

fn watch_by(h: &Harness, minutes: i64, tick: fn(&Harness)) -> Option<String> {
    for _ in 0..minutes / 5 {
        // `tick` が30秒進める。
        h.wait(270);
        tick(h);
        h.service.watch_stalls().unwrap();
    }
    review_stall(h)
}

/// 開いている、独立レビューの止まりの判断待ちの文。
fn review_stall(h: &Harness) -> Option<String> {
    let state = h.service.inner.lock().unwrap().store.state().unwrap();
    let mut open = state.open_attention.iter();
    let found = open.find(|a| a.id.0.starts_with("stall:review:"));
    found.map(|a| a.ask.clone())
}

/// レビューが終わらないままの PR は、黙って止めず、1時間で利用者に知らせる。順番待ちのままでも、push があっても
/// 同じ。
#[test]
fn a_pr_whose_review_never_ends_is_told_to_the_user() {
    for (read, why) in [
        (Read::Failed, "時間切れ"),
        (Read::NotYet, "順番を待っている"),
    ] {
        let h = opened_with_auto_merge(read);
        assert_eq!(watch(&h, 30), None, "{read:?}");
        diff(&h, "+another change");
        h.push(1, "h1b");
        assert_eq!(watch(&h, 30), None, "{read:?}");
        let told = watch(&h, 10).unwrap();
        assert!(
            told.contains("project-deck#1（") && told.contains(why),
            "{told}"
        );
        // 読めれば入り、知らせも閉じる。
        let_the_review_pass(&h, read);
        assert_eq!(watch(&h, 20), None, "{read:?}");
        assert_eq!(live(&h), (true, true), "{read:?}");
    }
}

/// 前の知らせが開いたままでも、並べていない PR が増えたら出し直す。続けて増えても、1時間はあける。
#[test]
fn a_new_stuck_pr_is_added_to_the_open_notice() {
    let h = opened_with_auto_merge(Read::Failed);
    watch(&h, 30);
    h.open_pr(2);
    let told = watch(&h, 40).unwrap();
    assert!(!told.contains("project-deck#2（"), "{told}");
    // 2件目の1時間は過ぎたが、前の知らせから1時間たっていない。
    assert_eq!(watch(&h, 30), Some(told));
    let told = watch(&h, 40).unwrap();
    for name in ["project-deck#1（", "project-deck#2（"] {
        assert!(told.contains(name), "{told}");
    }
}

/// 再起動しても、停止して再開しても、続いている止まりを「解けた」にしない。長さも数え直さない。
#[test]
fn a_stuck_review_is_still_counted_after_a_restart() {
    let h = opened_with_auto_merge(Read::Failed);
    assert_eq!(watch(&h, 50), None);
    restart(&h);
    let told = watch(&h, 15);
    assert!(told.is_some());
    for paused in [false, true] {
        if paused {
            pause(&h);
            h.tick();
            assert!(!h.service.stuck_prs().unseen.is_empty());
            assert!(!h.service.unadopted_prs().unseen.is_empty());
            resume(&h);
        } else {
            restart(&h);
        }
        // 定期の処理より先に見張る。
        h.wait(300);
        h.service.watch_stalls().unwrap();
        assert_eq!(watch(&h, 0), told, "paused={paused}");
        assert_eq!(watch(&h, 10), told, "paused={paused}");
    }
}

/// 止めたあとで Deck が読まない PR に変わっても、読んでいない head は入れず、利用者に知らせる。
#[test]
fn a_stopped_pr_deck_no_longer_reads_is_told_to_the_user() {
    for read in [Read::Declined, Read::NotYet] {
        let h = opened_with_auto_merge(read);
        tick_with_workflow(&h);
        h.external.lock().unwrap().insert(1);
        if read == Read::Declined {
            set_pr(&h, 1, |pr| pr.auto_merge = true);
        }
        assert_eq!(watch(&h, 60), None, "{read:?}");
        assert_eq!(live(&h), STOPPED, "{read:?}");
        let told = watch(&h, 10).unwrap();
        assert!(told.contains("読まない PR"), "{told}");
        // 利用者がカードから入れれば解ける。
        h.enqueue(1);
        assert_eq!(watch(&h, 10), None, "{read:?}");
        assert!(live(&h).0 && !has(&h, "merge:held"), "{read:?}");
    }
}

/// ほかの、進まないまま止まる道。
#[test]
fn other_ways_a_pr_stays_stopped_are_told_to_the_user() {
    // レビューは通ったが、キューのラベルを付けられない。
    let h = opened_with_auto_merge(Read::Failed);
    h.reviewer.fail(None);
    h.github.repo.lock().unwrap().fail_label = Some("queue".into());
    let told = watch(&h, 70).unwrap();
    assert!(told.contains("次の回に入れ直す"), "{told}");
    // 差し戻しのあと本文だけを直したが、順番が来ない。
    let h = opened_with_auto_merge(Read::Declined);
    h.tick();
    h.review_slot_taken(true);
    h.body(1, "直した");
    let told = watch(&h, 70).unwrap();
    assert!(told.contains("順番を待っている"), "{told}");
    // キューに入れたすぐあとに、merge 先を変えて戻し、Deck が読まない PR に変わった。利用者がカードから外したときは知らせない。
    for by_user in [false, true] {
        let h = opened_with_auto_merge(Read::NotYet);
        h.tick();
        h.review_slot_taken(false);
        h.tick();
        assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
        match by_user {
            true => remove(&h),
            false => {
                set_pr(&h, 1, |pr| pr.base = "main".into());
                h.tick();
                set_pr(&h, 1, |pr| pr.base = "develop".into());
            }
        }
        h.external.lock().unwrap().insert(1);
        let told = watch(&h, 70);
        assert_eq!(told.is_none(), by_user, "{told:?}");
    }
    // 自動で入れない設定のリポジトリに、印だけが残っている。
    let h = harness_with(|c| c.agent_review = true);
    h.open_pr(1);
    h.label(1, &["merge:held"]);
    let told = watch(&h, 70).unwrap();
    assert!(told.contains("自動でキューに入れない設定"), "{told}");
}

/// 差し戻し・見送り・Draft と、Deck が止めていない PR は、独立レビューの止まりに入れない。
#[test]
fn only_a_pr_that_cannot_move_on_is_told_to_the_user() {
    let h = opened_with_auto_merge(Read::Declined);
    h.open_pr(2);
    h.label(2, &["hold"]);
    h.open_pr(3);
    h.external.lock().unwrap().insert(3);
    assert_eq!(watch(&h, 120), None);
    // 読めないまま、カードから入れるか Draft に戻す。
    for draft in [false, true] {
        let h = opened_with_auto_merge(Read::Failed);
        watch(&h, 30);
        match draft {
            true => set_pr(&h, 1, |pr| pr.state = PrState::Draft),
            false => {
                h.enqueue(1);
            }
        }
        assert_eq!(watch(&h, 120), None, "draft={draft}");
    }
}

/// Deck が読まない PR でも、待たせているあいだは、衝突が直っただけで自動マージを付け直さない。
#[test]
fn a_waiting_external_pr_is_not_restored_after_its_conflict() {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.catch_up = true;
    });
    h.open_pr(1);
    h.external.lock().unwrap().insert(1);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Conflicted;
    });
    h.tick();
    assert!(has(&h, "merge:conflict") && !live(&h).1);
    wait_for_another(&h, false);
    fix_the_conflict(&h, BranchState::Blocked);
    for waiting in [true, false] {
        for _ in 0..3 {
            h.wait(120);
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), (false, !waiting));
        if waiting {
            stop_waiting(&h, false);
        }
    }
}

/// 開いたときにもう検査が通っていて、GitHub Actions が動かないままレビューを通り、キューに入った PR 1。
fn passed_without_actions() -> Harness {
    let h = reviewing(false);
    h.open_pr(1);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    assert_eq!(live(&h), (true, false));
    assert!(!has(&h, "merge:held"));
    h
}

/// `merge:held` を外した（ワークフローに自動マージを頼んだ）回数。
fn let_go(h: &Harness) -> usize {
    let writes = h.writes();
    let off = writes.iter().filter(|w| *w == "unlabel #1 merge:held");
    off.count()
}

/// PR 1 の作業を置く。CI は `ci`。
fn work_with_ci(h: &Harness, state: PrState, ci: CiState) {
    let work = WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: project(),
            repo: repo(),
            issue: IssueNumber(9),
        },
        title: "#9".into(),
        column: Column::InProgress,
        priority: None,
        tags: vec![],
        pr: Some(PrRef {
            number: 1,
            url: String::new(),
            state,
            head_sha: Some("h1".into()),
            ci: Some(ci),
            ci_note: None,
            origin: None,
        }),
        updated_at: None,
    };
    let mut inner = lock(&h.service.inner);
    let now = h.service.clock.now();
    h.service
        .record(&mut inner, now, DeckEvent::WorkUpdated(work))
        .unwrap();
}

/// 開いている、止まりの知らせの数。
fn stalls_told(h: &Harness) -> usize {
    let state = h.service.inner.lock().unwrap().store.state().unwrap();
    let open = state.open_attention.iter();
    open.filter(|a| a.id.0.starts_with("stall:")).count()
}

/// 検査が先に通った PR は、GitHub Actions が動かないと入らない。1時間で利用者に知らせ、Actions が戻れば、人が触ら
/// なくても入って知らせも閉じる。動かなかった job の検査が「失敗」で付いていても同じ（#2207）。
#[test]
fn a_passed_pr_waits_for_actions_and_goes_in_when_they_come_back() {
    for ci in [CiState::Passed, CiState::Failed] {
        let h = passed_without_actions();
        track(&h, "t", Some(1), Column::Preview);
        work_with_ci(&h, PrState::Open, ci);
        assert_eq!(watch_without_actions(&h, 60), None, "{ci:?}");
        let told = watch_without_actions(&h, 10).unwrap();
        for part in [
            "project-deck#1（",
            "GitHub Actions",
            "GitHub で merge",
            "`hold`",
            "許可リスト",
        ] {
            assert!(told.contains(part), "{told}");
        }
        // 半日たっても、同じ知らせ1件のまま。Deck は自分では merge も、自動マージの有効化もしない。
        assert_eq!(watch_without_actions(&h, 12 * 60), Some(told), "{ci:?}");
        assert_eq!(stalls_told(&h), 1, "{ci:?}");
        let label = |w: &String| w.starts_with("label #1 ") || w.starts_with("unlabel #1 ");
        assert!(h.writes().iter().all(label), "{:?}", h.writes());
        let message = h.entry(1).message.unwrap();
        assert!(message.contains("自動マージ"), "{message}");

        assert_eq!(watch(&h, 65), None, "{ci:?}");
        assert_eq!(live(&h), (true, true), "{ci:?}");
        assert_eq!(
            h.entry(1).message.as_deref(),
            Some("Actions のキューで順番を待っている")
        );
        set_pr(&h, 1, |pr| pr.state = PrState::Merged);
        work_with_ci(&h, PrState::Merged, ci);
        assert_eq!(watch(&h, 5), None, "{ci:?}");
        assert_eq!(h.entry(1).state, MergeQueueState::Merged, "{ci:?}");
        assert_eq!(stalls_told(&h), 0, "{ci:?}");
    }
}

/// Actions が動かないあいだの付け外しは、2分・4分・8分と間があき、1時間より長くはあかない。起動し直しても続く。
#[test]
fn the_workflow_is_asked_less_and_less_while_actions_are_down() {
    let h = passed_without_actions();
    let first = let_go(&h);
    // 30秒ごとに2時間ずつ。
    let two_hours = |h: &Harness| {
        let before = let_go(h);
        for _ in 0..240 {
            h.tick();
        }
        let_go(h) - before
    };
    let early = two_hours(&h);
    assert!((5..=7).contains(&early), "{first} {early}");
    assert_eq!(two_hours(&h), 2);
    assert_eq!(two_hours(&h), 2);
    restart(&h);
    assert!((5..=7).contains(&two_hours(&h)));
    assert_eq!(two_hours(&h), 2);
    // 新しい push は、間隔を数え直す。
    h.push(1, "h1b");
    assert!((5..=7).contains(&two_hours(&h)));
    // 検査をやり直していれば、ワークフローを待たずに Deck が有効にする。
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.wait(120);
    h.tick();
    assert_eq!(live(&h), (true, true));
    // 有効になったのを見たあとで人が外した自動マージは、付け直さない。
    h.tick();
    set_pr(&h, 1, |pr| {
        pr.auto_merge = false;
        pr.branch_state = BranchState::Mergeable;
    });
    let before = h.writes();
    assert_eq!(two_hours(&h), 0);
    assert_eq!(h.writes(), before);
}

/// 印を外すのが毎回1度は失敗しても、付け外しの間隔は延びる。
#[test]
fn a_nudge_that_fails_halfway_is_still_counted() {
    let h = passed_without_actions();
    let mut counts = Vec::new();
    for _ in 0..2 {
        let before = let_go(&h);
        for _ in 0..240 {
            let off = FakeWriteFailure {
                write: "unlabel #1 merge:held".into(),
                error: SourceError::Refused("断られた".into()),
                applied: false,
            };
            // 付けた回に外すのは失敗し、次の回に外せる。
            let failing = (!has(&h, "merge:held")).then_some(off);
            h.github.repo.lock().unwrap().fail_writes = failing.into_iter().collect();
            h.tick();
        }
        counts.push(let_go(&h) - before);
    }
    assert!(counts[0] <= 14 && counts[1] <= 4, "{counts:?}");
    assert!(counts[1] > 0, "{counts:?}");
}

/// 衝突が解けて付け外しした PR も、Actions が動かなければ、戻るまで続ける。
#[test]
fn a_fixed_conflict_also_goes_in_when_actions_come_back() {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.catch_up = true;
    });
    h.open_pr(1);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Conflicted;
    });
    for _ in 0..3 {
        h.tick();
    }
    assert!(live(&h).0 && has(&h, "merge:conflict"));
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
    assert!(watch_without_actions(&h, 70).is_some());
    assert!(!has(&h, "merge:conflict") && !live(&h).1);
    assert_eq!(watch(&h, 65), None);
    assert_eq!(live(&h), (true, true));
}

/// 人が自動マージを外したままの PR も、利用者がカードから入れて有効にならない PR も、1時間で知らせる。Deck は
/// 付け直さない。`hold` を付ければ、知らせは閉じる。
#[test]
fn a_queued_pr_without_auto_merge_is_told_but_not_turned_on() {
    for by_user in [false, true] {
        let h = match by_user {
            false => queued(),
            true => {
                let h = reviewing(false);
                h.external.lock().unwrap().insert(1);
                h.open_pr(1);
                h.enqueue(1);
                h
            }
        };
        h.tick();
        set_pr(&h, 1, |pr| pr.auto_merge = false);
        let before = h.writes();
        assert_eq!(watch(&h, 60), None, "by_user={by_user}");
        let told = watch(&h, 10).unwrap();
        assert_eq!(told.contains("レビューは通って"), !by_user, "{told}");
        assert_eq!(h.writes(), before, "by_user={by_user}");
        h.label(1, &["queue", "hold"]);
        assert_eq!(watch(&h, 10), None, "by_user={by_user}");
    }
}

/// 定期の処理と止まりの見張りを、本番と同じ30秒ごとに `ticks` 回まわし、毎回 `check` を呼ぶ。見張りは自分で5分
/// あける。
fn every_30_secs(h: &Harness, ticks: usize, tick: fn(&Harness), check: impl Fn()) {
    for _ in 0..ticks {
        tick(h);
        h.service.watch_stalls().unwrap();
        check();
    }
}

/// レビューの順番を80分ほど待ち、知らせたあとで通った PR が、GitHub Actions が動かずにキューで止まる。前のわけの
/// 知らせは閉じ、キューで1時間たってから、今のわけで知らせる。見張り（5分ごと）のどこで通っても同じ。
#[test]
fn the_notice_changes_when_a_long_waiting_pr_stops_in_the_queue() {
    for shift in 0..10 {
        let h = opened_with_auto_merge(Read::NotYet);
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
        track(&h, "t", Some(1), Column::InProgress);
        work_with_ci(&h, PrState::Open, CiState::Passed);
        let one_at_most = || assert!(stalls_told(&h) <= 1, "{shift}");
        every_30_secs(&h, 160 + shift, Harness::tick, one_at_most);
        let told = review_stall(&h).unwrap();
        assert!(told.contains("順番を待っている"), "{shift}: {told}");

        let_the_review_pass(&h, Read::NotYet);
        every_30_secs(&h, 12, Harness::tick, one_at_most);
        assert_eq!(h.entry(1).state, MergeQueueState::Waiting, "{shift}");
        // キューで1時間たつまでは、ほかの種類の止まりとしても知らせない。
        every_30_secs(&h, 100, Harness::tick, || {
            assert_eq!(stalls_told(&h), 0, "{shift}");
        });
        every_30_secs(&h, 28, Harness::tick, one_at_most);
        let told = review_stall(&h).unwrap();
        assert!(told.contains("GitHub Actions"), "{shift}: {told}");
        assert!(!told.contains("順番を待っている"), "{shift}: {told}");
    }
}

/// レビューの順番を1時間近く待っても、通ってすぐ自動マージが有効になれば、何も知らせない。
#[test]
fn a_pr_that_waited_almost_an_hour_is_not_told_when_it_enters_the_queue() {
    for shift in 0..10 {
        let h = opened_with_auto_merge(Read::NotYet);
        let quiet = || assert_eq!(stalls_told(&h), 0, "{shift}");
        every_30_secs(&h, 119 - shift, tick_with_workflow, quiet);
        let_the_review_pass(&h, Read::NotYet);
        every_30_secs(&h, 140, tick_with_workflow, quiet);
        assert_eq!(live(&h), (true, true), "{shift}");
    }
}

/// 付け外しの途中で `merge:held` を外せなくても、キューで止まっていることは変わらないので、知らせを閉じない。
#[test]
fn a_notice_stays_open_while_the_held_label_cannot_be_removed() {
    let failures = [
        (SourceError::Failed("時間切れ".into()), true),
        (SourceError::Refused("断られた".into()), false),
    ];
    for (error, once) in failures {
        let h = passed_without_actions();
        let told = watch_without_actions(&h, 70);
        assert!(told.is_some());
        let off = FakeWriteFailure {
            write: "unlabel #1 merge:held".into(),
            error: error.clone(),
            applied: false,
        };
        h.github.repo.lock().unwrap().fail_writes = vec![off];
        let still = || assert_eq!(review_stall(&h), told, "{error:?}");
        let mut left = 200;
        while !has(&h, "merge:held") {
            every_30_secs(&h, 1, Harness::tick, still);
            left -= 1;
            assert!(left > 0, "{error:?}");
        }
        if once {
            h.github.repo.lock().unwrap().fail_writes.clear();
        }
        // 時間切れのあと、台帳の間隔（5分）のあいだ印が残る。断られ続ければ、ずっと残る。
        every_30_secs(&h, 5 * 120, Harness::tick, || {
            still();
            let message = h.entry(1).message.unwrap();
            assert!(message.contains("自動マージ"), "{message}");
        });
        assert_eq!(has(&h, "merge:held"), !once, "{error:?}");
    }
    // 初めから外せないときも、1時間で知らせる。
    let h = passed_without_actions();
    h.github.repo.lock().unwrap().fail_writes = vec![FakeWriteFailure {
        write: "unlabel #1 merge:held".into(),
        error: SourceError::Refused("断られた".into()),
        applied: false,
    }];
    let told = watch_without_actions(&h, 75).unwrap();
    assert!(told.contains("`merge:held` も外せていない"), "{told}");
}

/// 引き戻す理由があり、引き戻しを終えられずにいる PR は、キューで自動マージを待つ止まりに数えない。
#[test]
fn a_half_withdrawn_pr_is_not_told_as_waiting_for_auto_merge() {
    let h = about_to_withdraw(false);
    h.github.repo.lock().unwrap().fail_writes = vec![FakeWriteFailure {
        write: "unlabel #1 queue".into(),
        error: SourceError::Refused("断られた".into()),
        applied: false,
    }];
    assert_eq!(watch(&h, 120), None);
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    assert!(has(&h, "merge:held") && !live(&h).1);
}

/// 停止中か保護中に自動マージが有効になったのを見たら、見届けを終える。そのあとで人が外した自動マージは、解けた
/// あとも付け直さない。
#[test]
fn auto_merge_a_person_turned_off_behind_the_fence_stays_off() {
    for fence in FENCES {
        for (state, restarted) in [
            (BranchState::Mergeable, false),
            (BranchState::Blocked, false),
            (BranchState::Blocked, true),
        ] {
            let why = format!("{fence:?} {state:?} 再起動={restarted}");
            let h = passed_without_actions();
            h.wait(120);
            h.tick();
            fence.close(&h);
            let before = h.writes();
            // Actions が戻って有効になったが、検査の走り直しなどで、まだ入らない。
            set_pr(&h, 1, |pr| {
                pr.auto_merge = true;
                pr.branch_state = state;
            });
            h.tick();
            h.tick();
            set_pr(&h, 1, |pr| pr.auto_merge = false);
            h.tick();
            if restarted {
                restart(&h);
            }
            fence.open(&h);
            for _ in 0..240 {
                h.tick();
            }
            assert_eq!(h.writes(), before, "{why}");
            assert_eq!(live(&h), (true, false), "{why}");
        }
    }
}

/// 独立レビューのないリポジトリでは、もう merge できる PR の付け外しは1度だけで、見届けも知らせもしない。衝突が解けた
/// ときも、キューの PR に残った印を外したあとも同じ。
#[test]
fn a_pr_is_nudged_only_once_without_reviews() {
    for conflict in [true, false] {
        let h = harness_with(|c| {
            c.auto_enqueue = true;
            c.catch_up = true;
        });
        h.open_pr(1);
        let state = match conflict {
            true => BranchState::Conflicted,
            false => BranchState::Mergeable,
        };
        set_pr(&h, 1, |pr| {
            pr.auto_merge = conflict;
            pr.branch_state = state;
        });
        for _ in 0..3 {
            h.tick();
        }
        assert_eq!((live(&h).0, has(&h, "merge:conflict")), (true, conflict));
        if !conflict {
            h.label(1, &["queue", "merge:held"]);
        }
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
        every_30_secs(&h, 360, Harness::tick, || assert_eq!(stalls_told(&h), 0));
        // 残った印を外す分と、付け外しの分。
        assert_eq!(let_go(&h), if conflict { 1 } else { 2 }, "{conflict}");
        assert!(!has(&h, "merge:conflict") && !has(&h, "merge:held"));
    }
}
