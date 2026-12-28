//! 結果の分からない書き込みのあとの進み方（#773）：いつ送り直し、いつやめ、済んでいたときにどう続けるか。

use deck_sources::SourceError;

use super::ledger::{conflicted, drive, fail, heal, pause, restart, row, rows, timeout};
use super::withdraw::*;
use super::withdraw_paused::{Reason, assert_back, resume, settle};
use super::*;
use crate::service::bot_control::ledger::{AttemptState, IssuanceRow, IssuanceState};

const OFF: &str = "auto-merge #1 off";
const QUEUE: &str = "label #1 queue";

fn count(h: &Harness, write: &str) -> usize {
    h.writes().iter().filter(|w| *w == write).count()
}

fn ticks(h: &Harness, times: usize) {
    for _ in 0..times {
        tick_with_workflow(h);
    }
}

// ---- 外す理由が消えた「自動マージを外す」 ----

/// 衝突で外した結果が分からないまま衝突が解けたら、停止中に送り直さない。実は外れていたら、再開後に戻す。
#[test]
fn an_unknown_auto_merge_off_is_dropped_once_the_conflict_is_gone() {
    for landed in [false, true] {
        for paused_first in [false, true] {
            let why = format!("外れていた={landed} 先に停止={paused_first}");
            let h = conflicted();
            fail(&h, OFF, timeout(), landed);
            h.tick();
            heal(&h);
            if paused_first {
                pause(&h);
            }
            set_pr(&h, 1, |pr| {
                pr.head_sha = "h1b".into();
                pr.branch_state = BranchState::Blocked;
            });
            h.tick();
            if !paused_first {
                // 前の要求が届き得る間は、行を閉じずに待つ。待つ間に止めても、送り直さない。
                assert_eq!(has(&h, "merge:conflict"), !landed, "{why}");
                pause(&h);
            }
            let before = h.writes();
            for _ in 0..30 {
                h.tick();
            }
            assert_eq!(h.writes(), before, "{why}: 停止中に送り直した");
            assert_eq!(row(&h, "auto-merge:off").state, IssuanceState::Settled);
            assert_eq!(drive(&h), deck_api::BotPhase::Paused, "{why}");
            resume(&h);
            h.wait(300);
            settle(&h);
            assert!(live(&h).1, "{why}: 戻らない");
            assert!(!has(&h, "merge:conflict"), "{why}");
            assert_eq!(count(&h, OFF), 1, "{why}");
        }
    }
}

/// 引き戻しで外した結果が分からないまま理由が消えたときも同じ。
#[test]
fn an_unknown_auto_merge_off_is_dropped_once_the_reason_to_withdraw_is_gone() {
    for landed in [false, true] {
        for paused_first in [false, true] {
            let why = format!("外れていた={landed} 先に停止={paused_first}");
            let h = Reason::Wait.queue();
            fail(&h, OFF, timeout(), landed);
            Reason::Wait.arise(&h);
            if paused_first {
                pause(&h);
            }
            h.tick();
            assert_eq!(count(&h, OFF), 1, "{why}");
            heal(&h);
            Reason::Wait.vanish(&h);
            if !paused_first {
                settle(&h);
                if !landed {
                    h.wait(300);
                    settle(&h);
                }
                assert_back(&h, &why);
                pause(&h);
            }
            for _ in 0..30 {
                h.tick();
            }
            assert_eq!(count(&h, OFF), 1, "{why}: 停止中に送り直した");
            assert_eq!(row(&h, "auto-merge:off").state, IssuanceState::Settled);
            resume(&h);
            h.wait(300);
            settle(&h);
            assert_back(&h, &why);
        }
    }
}

/// 衝突しているかを GitHub がまだ決めていない間は、送り直しも、やめることもしない。
#[test]
fn an_unknown_auto_merge_off_waits_while_the_conflict_is_undecided() {
    let h = conflicted();
    fail(&h, OFF, timeout(), false);
    h.tick();
    heal(&h);
    pause(&h);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Unknown);
    for _ in 0..30 {
        h.tick();
    }
    assert_eq!(count(&h, OFF), 1);
    assert_eq!(row(&h, "auto-merge:off").state, IssuanceState::Unresolved);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
    for _ in 0..12 {
        h.tick();
    }
    assert_eq!(count(&h, OFF), 2, "衝突していると分かれば送り直す");
}

/// `Running` では、外す理由が消えても、最後に送ってから5分は行を閉じずに待つ。その間に前の要求が届いて外れても、
/// 5分過ぎても外れなくても、自動マージの有効な元の姿に戻る。理由のない「外す」は送り直さない。
#[test]
fn a_late_auto_merge_off_is_noticed_for_five_minutes_after_the_reason_is_gone() {
    // 衝突で外した、引き戻しで外した、件のない PR から外した。
    for case in ["conflict", "withdraw", "no entry"] {
        for lands in [false, true] {
            let why = format!("{case} 届く={lands}");
            let h = match case {
                "conflict" => conflicted(),
                "withdraw" => Reason::Wait.queue(),
                _ => {
                    let h = reviewing(false);
                    track(&h, "a", None, Column::InProgress);
                    track(&h, "b", Some(1), Column::InProgress);
                    hold(&h, "b", "a");
                    h.open_pr(1);
                    h.tick();
                    set_pr(&h, 1, |pr| {
                        pr.auto_merge = true;
                        pr.branch_state = BranchState::Blocked;
                    });
                    h
                }
            };
            fail(&h, OFF, timeout(), false);
            if case == "withdraw" {
                Reason::Wait.arise(&h);
            }
            h.tick();
            assert_eq!(count(&h, OFF), 1, "{why}");
            heal(&h);
            match case {
                "conflict" => set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked),
                _ => finish_track(&h, "a"),
            }
            ticks(&h, 7);
            assert_eq!(row(&h, "auto-merge:off").state, IssuanceState::Unresolved);
            assert!(live(&h).1, "{why}");
            if lands {
                set_pr(&h, 1, |pr| pr.auto_merge = false);
            } else {
                ticks(&h, 4);
                assert_eq!(row(&h, "auto-merge:off").state, IssuanceState::Settled);
            }
            settle(&h);
            h.wait(300);
            settle(&h);
            assert!(live(&h).1, "{why}: 外れたまま: {:?}", h.writes());
            assert!(
                !has(&h, "merge:conflict") && !has(&h, "merge:held"),
                "{why}"
            );
            assert_eq!(count(&h, OFF), 1, "{why}: 送り直した");
            assert_eq!(row(&h, "auto-merge:off").state, IssuanceState::Settled);
        }
    }
}

/// 衝突の解けた PR に付けた `merge:held` を外す操作の結果が分からず、残っている間、付け直さない。
#[test]
fn a_held_label_left_on_a_resolved_conflict_is_not_added_again() {
    let h = conflicted();
    h.tick();
    assert!(has(&h, "merge:conflict"));
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
    fail(&h, "unlabel #1 merge:held", timeout(), false);
    h.wait(120);
    h.tick();
    heal(&h);
    assert!(has(&h, "merge:held"));
    ticks(&h, 8);
    assert_eq!(count(&h, "label #1 merge:held"), 1, "{:?}", h.writes());
    assert_eq!(rows(&h, "held-label:+").len(), 1);
    ticks(&h, 4);
    assert_eq!(count(&h, "unlabel #1 merge:held"), 2, "{:?}", h.writes());
    assert_eq!(count(&h, "label #1 merge:held"), 1);
    assert!(!has(&h, "merge:held") && !has(&h, "merge:conflict"));
}

// ---- `Running` での送り直し（キューのラベル、Ready 化） ----

/// 結果の分からない `write` のあと、反映されていなければ5分あけて1回だけ送り直し、反映されていれば送らずに進む。
/// `done` は進んだか。前の試行は、停止の確認対象に残る。
fn resent(h: &Harness, write: &str, landed: bool, why: &str, done: impl Fn(&Harness) -> bool) {
    assert_eq!(count(h, write), 1, "{why}: {:?}", h.writes());
    heal(h);
    h.github.repo.lock().unwrap().fail_ready.clear();
    h.github.repo.lock().unwrap().ready_error = None;
    restart(h);
    ticks(h, 8);
    assert_eq!(count(h, write), 1, "{why}: 5分より前に送り直した");
    assert_eq!(done(h), landed, "{why}: 途中");
    ticks(h, 8);
    assert_eq!(count(h, write), 2 - usize::from(landed), "{why}");
    assert!(done(h), "{why}: 進まない");
    ticks(h, 30);
    assert_eq!(
        count(h, write),
        2 - usize::from(landed),
        "{why}: 繰り返した"
    );
    let open: Vec<IssuanceRow> = h
        .service
        .bot_test_rows()
        .into_iter()
        .filter(|row| row.operation.is_none() && row.state.open())
        .collect();
    assert_eq!(open.len(), 1, "{why}: {open:?}");
    if !landed {
        let states: Vec<_> = open[0].attempts.iter().map(|a| a.state).collect();
        assert_eq!(states, [AttemptState::Indeterminate, AttemptState::Applied]);
    }
    pause(h);
    assert_eq!(drive(h), deck_api::BotPhase::Pausing, "{why}");
}

fn waiting(h: &Harness) -> bool {
    let entries = h.service.queue_entries().unwrap();
    entries.iter().any(|e| e.state == MergeQueueState::Waiting) && has(h, "queue")
}

#[test]
fn an_unknown_queue_label_is_resent_when_the_reviewed_pr_is_added() {
    for landed in [false, true] {
        let h = reviewing(false);
        h.open_pr(1);
        fail(&h, QUEUE, timeout(), landed);
        h.tick();
        resent(&h, QUEUE, landed, &format!("auto_add {landed}"), |h| {
            waiting(h) && h.review(1).state == PrReviewState::Enqueued
        });
    }
}

#[test]
fn an_unknown_queue_label_is_resent_when_a_withdrawn_entry_returns() {
    // 利用者が入れた件はそのまま戻し（`put_back`）、Deck が入れた件は外し終えてから入れ直す（`auto_add`）。
    for reason in [Reason::UserDraft, Reason::Wait] {
        for landed in [false, true] {
            let h = reason.queue();
            pause(&h);
            reason.arise(&h);
            h.tick();
            assert_eq!(live(&h), STOPPED);
            reason.vanish(&h);
            resume(&h);
            h.github.repo.lock().unwrap().writes.clear();
            fail(&h, QUEUE, timeout(), landed);
            h.tick();
            let why = format!("戻す {reason:?} {landed}");
            resent(&h, QUEUE, landed, &why, |h| {
                waiting(h) && live(h) == (true, true)
            });
        }
    }
}

#[test]
fn an_unknown_queue_label_is_resent_when_an_old_entry_is_taken_over() {
    for landed in [false, true] {
        let h = harness();
        h.open_pr(1);
        old_entry(&h, 1, MergeQueueState::Waiting);
        fail(&h, QUEUE, timeout(), landed);
        h.tick();
        resent(&h, QUEUE, landed, &format!("take_over {landed}"), waiting);
    }
}

/// dot が頼んだ件は、もう一度頼めば進む。
#[test]
fn an_unknown_queue_label_is_resent_when_the_dot_asks_again() {
    for landed in [false, true] {
        let h = harness();
        h.open_pr(1);
        let ask = |h: &Harness| {
            let dot = deck_api::CoordinatorId("dot".into());
            h.service.enqueue_for_dot(&project(), &item(1), &dot)
        };
        fail(&h, QUEUE, timeout(), landed);
        assert!(ask(&h).is_err());
        heal(&h);
        h.wait(299);
        assert_eq!(ask(&h).is_ok(), landed);
        h.wait(1);
        assert_eq!(ask(&h).is_ok(), !landed, "もうキューにある件は断る");
        assert!(waiting(&h));
        assert_eq!(count(&h, QUEUE), 2 - usize::from(landed));
    }
}

#[test]
fn an_unknown_ready_is_resent() {
    for landed in [false, true] {
        let h = reviewing(true);
        h.open_pr(1);
        set_pr(&h, 1, |pr| pr.state = PrState::Draft);
        h.tick();
        h.wait(review::DRAFT_QUIET_SECS);
        {
            let mut repo = h.github.repo.lock().unwrap();
            match landed {
                true => repo.ready_error = Some(timeout()),
                false => drop(repo.fail_ready.insert(1)),
            }
        }
        h.tick();
        resent(&h, "ready #1", landed, &format!("ready {landed}"), |h| {
            waiting(h) && h.review(1).state == PrReviewState::Enqueued
        });
    }
}

/// 送り直しも、停止・保護のあとには送らない。
#[test]
fn a_resend_of_the_queue_label_is_refused_behind_the_fence() {
    for landed in [false, true] {
        for held in [false, true] {
            let h = reviewing(false);
            h.open_pr(1);
            fail(&h, QUEUE, timeout(), landed);
            h.tick();
            heal(&h);
            h.wait(300);
            match held {
                true => h.service.bot_test_exclusion(this_repo_scope(), true),
                false => pause(&h),
            }
            ticks(&h, 5);
            assert_eq!(count(&h, QUEUE), 1);
            assert!(h.service.queue_entries().unwrap().is_empty());
        }
    }
}

// ---- 追いつかせ ----

/// 断られ続ける PR があっても、次の PR に進む。断られた PR は、間隔をあけてまた頼む。
#[test]
fn a_refused_update_does_not_hold_the_next_pr() {
    let h = catching_up(&[1, 2]);
    let update = |error| h.github.repo.lock().unwrap().fail_update = error;
    update(Some(SourceError::Refused("422".into())));
    h.tick();
    update(None);
    h.tick();
    assert_eq!(updates(&h), ["update #1 h1", "update #2 h2"]);
    // 次の PR が片づけば、断られた PR を、間隔をあけてまた頼む。毎回は押さない。
    set_pr(&h, 2, |pr| pr.state = PrState::Merged);
    update(Some(SourceError::Refused("422".into())));
    ticks(&h, 20);
    let again = updates(&h).len() - 2;
    assert!((2..=3).contains(&again), "10分に {again} 回");
    assert_eq!(rows(&h, "update-branch").len(), 2);
}

/// 前の4本が断られ続けても、まだ断られていない5本目に順番が回る。利用制限かもしれない断り（403）のあとは、
/// リポジトリごと間隔をあける。
#[test]
fn four_refused_updates_do_not_starve_the_fifth_pr() {
    for (status, within) in [("HTTP 422", 6), ("HTTP 403", 20)] {
        let h = catching_up(&[1, 2, 3, 4, 5]);
        for number in 1..=4 {
            let error = SourceError::Refused(format!("追いつかせ: gh: no ({status})"));
            fail(&h, &format!("update #{number} "), error, false);
        }
        let fifth = |h: &Harness| updates(h).contains(&"update #5 h5".to_owned());
        let mut gaps = Vec::new();
        for _ in 0..within {
            let before = updates(&h).len();
            h.tick();
            gaps.push(updates(&h).len() - before);
            if fifth(&h) {
                break;
            }
        }
        assert!(fifth(&h), "{status}: {:?}", updates(&h));
        assert_eq!(updates(&h).len(), 5, "{status}: {:?}", updates(&h));
        if status != "HTTP 422" {
            assert!(
                gaps.windows(4).all(|w| w.iter().sum::<usize>() <= 1),
                "{status}: {gaps:?}"
            );
        }
    }
}

/// 利用制限と、つながらない・認証切れで送れなかった分は、その PR が断られた回数に数えない（#1186）。通るように
/// なったら、後回しにせず、同じ PR から送る。その間は、リポジトリごと間隔をあける。
#[test]
fn an_update_github_never_judged_is_not_counted_against_the_pr() {
    let refused = |text: &str| SourceError::Refused(format!("追いつかせ: gh: {text}"));
    for error in [
        refused("no (HTTP 429)"),
        refused("API rate limit exceeded for user (HTTP 403)"),
        refused("You have exceeded a secondary rate limit (HTTP 403)"),
        SourceError::Unavailable("error connecting to api.github.com".into()),
        SourceError::Unauthorized("HTTP 401".into()),
    ] {
        let h = catching_up(&[1, 2]);
        let update = |error| h.github.repo.lock().unwrap().fail_update = error;
        update(Some(error.clone()));
        ticks(&h, 20);
        let sent = updates(&h);
        assert!(
            sent.iter().all(|w| w == "update #1 h1"),
            "{error}: {sent:?}"
        );
        assert!(
            (3..=5).contains(&sent.len()),
            "10分に {}: {error}",
            sent.len()
        );
        update(None);
        ticks(&h, 4);
        let sent = updates(&h).split_off(sent.len());
        assert_eq!(sent, ["update #1 h1"], "{error}");
    }
}

/// 全部の PR が断られ続けても、送る回数と GitHub の読み取りは増え続けない。
#[test]
fn updates_that_are_all_refused_are_tried_less_and_less_often() {
    let numbers: Vec<u32> = (1..=10).collect();
    let h = catching_up(&numbers);
    let error = SourceError::Refused("追いつかせ: gh: no (HTTP 422)".into());
    fail(&h, "update ", error, false);
    // 1時間に（送った回数, 読んだ PR の数）。
    let hour = |h: &Harness| {
        let reads = |h: &Harness| h.github.repo.lock().unwrap().pr_reads;
        let before = (updates(h).len(), reads(h));
        for _ in 0..120 {
            h.tick();
        }
        (updates(h).len() - before.0, reads(h) - before.1)
    };
    let hours = [hour(&h), hour(&h), hour(&h)];
    let (sent, read) = hours[2];
    assert!((5..=20).contains(&sent), "送った回数と読んだ数: {hours:?}");
    assert!(read <= 500, "送った回数と読んだ数: {hours:?}");
}

/// 引き戻しを終えられなかった PR は、同じ回に衝突が解けていても、自動マージを付け直さない。
#[test]
fn an_unfinished_withdrawal_is_not_undone_by_a_resolved_conflict() {
    let h = harness_with(|config| {
        config.auto_enqueue = true;
        config.agent_review = true;
        config.catch_up = true;
    });
    h.open_pr(1);
    h.tick();
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Conflicted;
    });
    h.tick();
    assert!(has(&h, "merge:conflict") && !live(&h).1);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    fail(&h, "label #1 merge:held", timeout(), false);
    Reason::Wait.arise(&h);
    let before = h.writes().len();
    for _ in 0..3 {
        h.tick();
    }
    let after = h.writes()[before..].to_vec();
    assert!(after.contains(&"label #1 merge:held".into()), "{after:?}");
    assert!(!after.contains(&"auto-merge #1 on".into()), "{after:?}");
}

/// 前の head で結果の分からなかった行を新しい head の送り直しに使っても、利用者が付け直したラベルをもう1度外さない。
#[test]
fn a_withdrawal_resent_at_a_new_head_is_remembered_for_that_head() {
    let unlabel = "unlabel #1 queue";
    let h = Reason::Wait.queue();
    pause(&h);
    fail(&h, unlabel, timeout(), false);
    Reason::Wait.arise(&h);
    h.tick();
    assert_eq!(count(&h, unlabel), 1);
    heal(&h);
    h.push(1, "h2");
    h.wait(600);
    h.tick();
    assert_eq!(count(&h, unlabel), 2, "新しい head でも送り直す");
    h.label(1, &["queue"]);
    for _ in 0..12 {
        h.tick();
    }
    assert_eq!(count(&h, unlabel), 2, "付け直したラベルを外した");
}

/// 見つからない Issue の作成を探す間隔は、`Running` の間は1日を過ぎると6時間まで延びる。現れれば閉じる。
/// 停止の途中は、最初の数分のあとは5分にする。
#[test]
fn a_lost_issue_creation_is_searched_for_less_and_less_often() {
    use super::ledger::{create_now, fault, request_row};
    use crate::service::bot_control::ledger::RequestEnd;

    let h = harness();
    fault(&h, Some(timeout()), true, true);
    assert!(create_now(&h, "r").is_err());
    let end = RequestEnd::Abandoned;
    h.service.bot_issue_request_end(&repo(), "r", end).unwrap();
    let lists = |h: &Harness| h.issues.1.lock().unwrap().lists;
    // 5分ごとに `hours` 時間見回る間に、探した回数。
    let watch = |hours: i64| {
        let before = lists(&h);
        for _ in 0..hours * 12 {
            h.wait(300);
            h.service.bot_settle_ledger().unwrap();
        }
        lists(&h) - before
    };
    let first = watch(24);
    assert!(first > 250, "1日目に {first} 回");
    watch(48);
    let later = watch(24);
    assert!((3..=5).contains(&later), "4日目に {later} 回");
    // 停止の途中は、最初の数分だけ短い間隔で探し、そのあとは延ばす。
    pause(&h);
    let drives = |times: usize| {
        let before = lists(&h);
        for _ in 0..times {
            super::ledger::drive_later(&h);
        }
        lists(&h) - before
    };
    assert!(drives(4) >= 3, "停止した直後は延ばさない");
    drives(20);
    let slow = drives(90);
    assert!((3..=8).contains(&slow), "停止の途中の30分に {slow} 回");
    super::ledger::cancel(&h);
    h.service.bot_test_clear_exclusions();
    fault(&h, None, false, false);
    watch(7);
    assert_eq!(request_row(&h, "r").state, IssuanceState::Settled);
}
