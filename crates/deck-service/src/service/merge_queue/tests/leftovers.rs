//! 引き戻しのあとに残っていた、まれな重なりの試験（#901）：待たせた PR が衝突の直ったときに入る、閉じて
//! 開き直した PR、利用者が外した PR、書いている途中の Draft、断られた回数。

use deck_sources::fake::FakeWriteFailure;

use super::super::review::DRAFT_QUIET_SECS;
use super::reread::{declined_without_results, writer};
use super::withdraw::{
    STOPPED, about_to_withdraw, diff, finish_track, has, hold, live, queued, queued_with,
    tick_with_workflow, track, unlabel,
};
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
fn wait_for_another(h: &Harness, by_body: bool) {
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

fn stop_waiting(h: &Harness, by_body: bool) {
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
    // 待つ理由がなくなれば、前と同じく外す（差し戻しでは、利用者が有効にした自動マージを止めない）。
    stop_waiting(&h, false);
    h.wait(120);
    tick_with_workflow(&h);
    assert!(!has(&h, "merge:held") && !has(&h, "merge:conflict"));
    assert!(live(&h).1);
}

#[test]
fn a_declined_pr_that_does_not_wait_gets_its_auto_merge_back() {
    for state in RESOLVED {
        let h = conflicted_before_the_queue();
        h.reviewer.reject(1, "まだ違う");
        fix_the_conflict(&h, state);
        tick_with_workflow(&h);
        assert_eq!(live(&h), (false, true), "{state:?}");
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
fn remove(h: &Harness) {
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
