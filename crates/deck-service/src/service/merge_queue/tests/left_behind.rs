//! キューの件と GitHub の自動マージが食い違ったまま残る PR の試験（#901）：衝突したまま Ready にした PR、`queue`
//! ラベルだけが外れた PR、merge 先を変えて戻した PR。

use super::ledger::{pause, restart};
use super::leftovers::{remove, stop_waiting, wait_for_another, watch};
use super::withdraw::{STOPPED, diff, has, live, queued, tick_with_workflow, unlabel};
use super::withdraw_paused::{resume, settle};
use super::*;

/// 衝突したまま Ready で開いた PR 1。`auto-merge.yml` は動いていない。
fn opened_with_a_conflict() -> Harness {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.catch_up = true;
    });
    h.open_pr(1);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
    h
}

/// 衝突が解けてからレビューを通っても、通ってから解けても、自動マージが有効になって入る。
#[test]
fn a_pr_opened_with_a_conflict_goes_in_once_it_is_fixed() {
    for fixed_first in [true, false] {
        for restarted in [false, true] {
            let case = format!("fixed_first={fixed_first} restarted={restarted}");
            let h = opened_with_a_conflict();
            let fix = |sha: &str| {
                diff(&h, "+fixed");
                h.push(1, sha);
                set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
            };
            if fixed_first {
                h.reviewer.reject(1, "衝突を直す");
                tick_with_workflow(&h);
                assert_eq!(live(&h), STOPPED, "{case}");
                h.reviewer.accept(1);
                fix("h1b");
            }
            tick_with_workflow(&h);
            assert_eq!(h.entry(1).state, MergeQueueState::Waiting, "{case}");
            if restarted {
                restart(&h);
            }
            for _ in 0..3 {
                tick_with_workflow(&h);
            }
            if !fixed_first {
                // 衝突したまま入った PR は、書いているセッションに知らせて待つ。
                assert!(has(&h, "merge:conflict") && !live(&h).1, "{case}");
                fix("h1b");
                for _ in 0..3 {
                    tick_with_workflow(&h);
                }
            }
            assert_eq!(live(&h), (true, true), "{case}");
            assert!(
                !has(&h, "merge:held") && !has(&h, "merge:conflict"),
                "{case}"
            );
        }
    }
}

/// ワークフローが動かなくても、2分たてば Deck が有効にする。
#[test]
fn deck_turns_auto_merge_on_for_an_entered_pr_the_workflow_missed() {
    let h = opened_with_a_conflict();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!(live(&h), (true, false));
    h.wait(120);
    h.tick();
    assert_eq!(live(&h), (true, true));
}

/// 停止中は、新しく有効にしない。再開したら続ける。
#[test]
fn an_entered_pr_is_not_turned_on_while_paused() {
    let h = opened_with_a_conflict();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.tick();
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    pause(&h);
    let before = h.writes().len();
    for _ in 0..5 {
        h.wait(120);
        tick_with_workflow(&h);
    }
    assert_eq!(h.writes().len(), before, "{:?}", h.writes());
    assert!(!live(&h).1);
    resume(&h);
    settle(&h);
    assert_eq!(live(&h), (true, true));
}

/// 入ったあとに人が自動マージを外した PR と、利用者がカードから入れた PR には、Deck は付けない。
#[test]
fn auto_merge_a_person_turned_off_stays_off() {
    let h = queued();
    h.tick();
    set_pr(&h, 1, |pr| pr.auto_merge = false);
    let by_user = harness();
    by_user.open_pr(1);
    by_user.enqueue(1);
    for h in [h, by_user] {
        let before = h.writes().len();
        for _ in 0..5 {
            h.wait(120);
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), (true, false));
        assert_eq!(h.writes().len(), before, "{:?}", h.writes());
    }
}

/// 自動マージが有効なまま、件だけが終わる2つの形。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Lost {
    /// だれかが `queue` ラベルだけを外した。
    Label,
    /// merge 先を変えて、戻した。
    Base,
}

const LOSTS: [Lost; 2] = [Lost::Label, Lost::Base];

fn left_behind(lost: Lost) -> Harness {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    match lost {
        Lost::Label => unlabel(&h, "queue"),
        Lost::Base => {
            set_pr(&h, 1, |pr| pr.base = "other".into());
            tick_with_workflow(&h);
            set_pr(&h, 1, |pr| pr.base = "develop".into());
        }
    }
    tick_with_workflow(&h);
    assert_eq!(h.entry(1).state, MergeQueueState::Failed, "{lost:?}");
    assert_eq!(live(&h), (false, true), "{lost:?}");
    h
}

#[test]
fn a_pr_that_lost_its_entry_can_still_be_told_to_wait() {
    for lost in LOSTS {
        for by_body in [false, true] {
            let case = format!("{lost:?} by_body={by_body}");
            let h = left_behind(lost);
            wait_for_another(&h, by_body);
            for _ in 0..3 {
                tick_with_workflow(&h);
                assert_eq!(live(&h), STOPPED, "{case}");
            }
            assert!(has(&h, "merge:held"), "{case}");
            assert_eq!(h.review(1).state, PrReviewState::Held, "{case}");
            // 待つ理由がなくなれば、読み直さずに入れ直す。
            stop_waiting(&h, by_body);
            settle(&h);
            assert_eq!(live(&h), (true, true), "{case}");
            assert_eq!(h.reviewer.requests().len(), 1, "{case}");
        }
    }
}

/// 停止中に待たせたら、自動マージだけを外す。再開したあと、待つ理由がなくなれば入る。
#[test]
fn a_pr_that_lost_its_entry_loses_auto_merge_while_paused() {
    for lost in LOSTS {
        for ends_early in [false, true] {
            let case = format!("{lost:?} ends_early={ends_early}");
            let h = left_behind(lost);
            wait_for_another(&h, false);
            pause(&h);
            h.tick();
            assert_eq!(live(&h), STOPPED, "{case}");
            assert!(!has(&h, "merge:held"), "{case}");
            if ends_early {
                stop_waiting(&h, false);
            }
            resume(&h);
            if !ends_early {
                settle(&h);
                assert_eq!(live(&h), STOPPED, "{case}");
                stop_waiting(&h, false);
            }
            settle(&h);
            assert_eq!(live(&h), (true, true), "{case}");
        }
    }
}

/// 前に通した head へ force-push で戻したら、`merge:held` を残さずに入れ直す。
#[test]
fn a_pr_that_lost_its_entry_comes_back_to_the_passed_head() {
    for lost in LOSTS {
        let h = left_behind(lost);
        h.reviewer.reject(1, "直す");
        diff(&h, "+another change");
        h.push(1, "h1b");
        tick_with_workflow(&h);
        assert_eq!(h.review(1).state, PrReviewState::Declined, "{lost:?}");
        assert_eq!(live(&h), STOPPED, "{lost:?}");
        diff(&h, "+change");
        h.push(1, "h1");
        settle(&h);
        assert_eq!(live(&h), (true, true), "{lost:?}");
        assert!(!has(&h, "merge:held"), "{lost:?}");
        assert_eq!(h.reviewer.requests().len(), 2, "通した変更は読み直さない");
    }
}

/// 待たせていなければ、件だけが終わった PR には手を出さない。利用者が入れた PR と、Deck が読まなくなった PR は、
/// 待たせても同じ。
#[test]
fn a_pr_that_lost_its_entry_is_left_alone_when_deck_has_no_say() {
    for case in ["待たせない", "利用者が入れた", "読まなくなった"] {
        let h = match case {
            "利用者が入れた" => {
                let h = queued();
                set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
                remove(&h);
                h.enqueue(1);
                settle(&h);
                assert_eq!(live(&h), (true, true));
                unlabel(&h, "queue");
                tick_with_workflow(&h);
                assert_eq!(h.entry(1).state, MergeQueueState::Failed);
                h
            }
            _ => left_behind(Lost::Label),
        };
        if case == "読まなくなった" {
            h.external.lock().unwrap().insert(1);
        }
        if case != "待たせない" {
            wait_for_another(&h, false);
        }
        let before = h.writes().len();
        for _ in 0..3 {
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), (false, true), "{case}");
        assert_eq!(h.writes().len(), before, "{case} {:?}", h.writes());
    }
}

/// PR 1 に `head` を push する。`h1` は、初めに通した head。
fn push(h: &Harness, head: &str) {
    let change = if head == "h1" { "+change" } else { head };
    diff(h, change);
    h.push(1, head);
}

/// 利用者がカードから外したら、別の head を push してから前に通した head に戻しても、入れ直さない。
#[test]
fn a_pr_the_user_removed_stays_out_after_a_force_push_back() {
    // Deck が入れた件を外した。
    let first = queued();
    remove(&first);
    first.reviewer.reject(1, "直す");
    push(&first, "h1b");
    settle(&first);
    // 件だけが終わったあと、利用者が入れて外した。そのあと別の head が通って入った。
    let own = left_behind(Lost::Label);
    own.enqueue(1);
    settle(&own);
    remove(&own);
    settle(&own);
    assert_eq!(live(&own), STOPPED);
    push(&own, "h1b");
    settle(&own);
    assert_eq!(live(&own), (true, true));
    // 件だけが終わったあと、別の head が通って入り、利用者がそれを外した。
    let other = left_behind(Lost::Label);
    push(&other, "h1b");
    settle(&other);
    assert_eq!(live(&other), (true, true));
    remove(&other);
    for (case, h) in [
        ("初めの件", first),
        ("利用者の件", own),
        ("別の head", other),
    ] {
        push(&h, "h1");
        settle(&h);
        settle(&h);
        assert_eq!(live(&h), STOPPED, "{case}");
        assert_ne!(h.entry(1).state, MergeQueueState::Waiting, "{case}");
    }
}

/// 停止中は件の head が進まない。develop を取り込んだ head を停止中に外しても、外したことを忘れない。
#[test]
fn a_removal_while_paused_is_remembered_for_the_head_that_took_in_develop() {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    pause(&h);
    h.push(1, "h1m");
    h.tick();
    remove(&h);
    resume(&h);
    settle(&h);
    assert_eq!(live(&h), STOPPED);
    assert_eq!(watch(&h, 70), None);
    push(&h, "h1b");
    settle(&h);
    assert_eq!(live(&h), (true, true));
    push(&h, "h1");
    h.push(1, "h1m");
    settle(&h);
    settle(&h);
    assert_eq!(live(&h), STOPPED);
    assert_eq!(watch(&h, 70), None);
}

/// 別の head を差し戻したあとで前に通した head に戻った PR も、待たせていなければ `queue` を付け直さない。
#[test]
fn a_queue_label_removed_after_a_force_push_back_is_not_put_back() {
    let h = left_behind(Lost::Label);
    h.reviewer.reject(1, "直す");
    push(&h, "h1b");
    settle(&h);
    push(&h, "h1");
    settle(&h);
    assert_eq!(live(&h), (true, true));
    unlabel(&h, "queue");
    let before = h.writes().len();
    settle(&h);
    assert_eq!(live(&h), (false, true));
    assert_eq!(h.writes().len(), before, "{:?}", h.writes());
    // 検査が長くても、入るのを待っているだけなので知らせない。
    assert_eq!(watch(&h, 70), None);
}

/// 衝突で自動マージが外れたまま件が終わり、別の head を差し戻したあとで、前に通した head に戻った PR も、衝突が
/// 解ければ入る。
#[test]
fn a_conflict_left_behind_is_resolved_after_a_force_push_back() {
    let h = opened_with_a_conflict();
    set_pr(&h, 1, |pr| {
        pr.branch_state = BranchState::Blocked;
        pr.auto_merge = true;
    });
    settle(&h);
    assert_eq!(live(&h), (true, true));
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
    h.wait(600);
    settle(&h);
    assert!(has(&h, "merge:conflict") && !live(&h).1);
    unlabel(&h, "queue");
    settle(&h);
    h.reviewer.reject(1, "直す");
    push(&h, "h1b");
    settle(&h);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    push(&h, "h1");
    settle(&h);
    assert!(live(&h).1 && !has(&h, "merge:conflict"));
}

/// 前の head に戻した PR のカードには、別の head の記録が出る。進まなければ、今の head の理由で知らせる。
#[test]
fn a_pr_pushed_back_to_an_old_head_that_cannot_move_on_is_told_to_the_user() {
    // 前に差し戻した head に戻した。
    let declined = reviewing(false);
    declined.open_pr(1);
    set_pr(&declined, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Blocked;
    });
    declined.reviewer.reject(1, "直す");
    settle(&declined);
    declined.reviewer.accept(1);
    push(&declined, "h1b");
    settle(&declined);
    assert_eq!(live(&declined), (true, true));
    // 前に通した head に戻して、待たせた。
    let waits = left_behind(Lost::Label);
    waits.reviewer.reject(1, "直す");
    push(&waits, "h1b");
    settle(&waits);
    wait_for_another(&waits, false);
    // 別の head を利用者が外してから、前に通した head に戻した。
    let removed = left_behind(Lost::Label);
    push(&removed, "h1b");
    settle(&removed);
    remove(&removed);
    // 戻した先の head を、利用者が外していた。知らせない。
    let own = queued();
    remove(&own);
    own.reviewer.reject(1, "直す");
    push(&own, "h1b");
    settle(&own);
    for (h, why) in [
        (declined, Some("差し戻した変更に戻っている")),
        (waits, Some("まだ終わっていないので見送った")),
        (removed, Some("入れ直せていない")),
        (own, None),
    ] {
        push(&h, "h1");
        settle(&h);
        assert_eq!(live(&h), STOPPED, "{why:?}");
        let told = watch(&h, 70);
        assert_eq!(told.is_some(), why.is_some(), "{why:?} {told:?}");
        assert!(told.unwrap_or_default().contains(why.unwrap_or_default()));
    }
}
