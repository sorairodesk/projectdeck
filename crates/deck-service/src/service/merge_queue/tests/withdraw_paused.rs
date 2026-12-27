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

// ---- 外せていないことを、停止の状態に出す（#2208） ----

fn rate_limited() -> SourceError {
    let why =
        "gh api repos/example/project-deck: API rate limit exceeded for user ID 1. (HTTP 403)";
    SourceError::Refused(why.into())
}

/// 自動マージの付け外し（GraphQL）の利用制限。HTTP の番号のない文で来る。
fn graphql_limited() -> SourceError {
    let why = "#1 の自動マージを外せない: gh api graphql: gh: API rate limit already exceeded for user ID 1.";
    SourceError::Refused(why.into())
}

fn timed_out() -> SourceError {
    SourceError::Failed("時間切れ".into())
}

/// 停止の状態に出た「merge を止められていないかもしれない PR」。
fn left(h: &Harness) -> Vec<deck_api::BotNotWithdrawnView> {
    h.service.bot_status().unwrap().not_withdrawn
}

/// `left` の、PR の番号と文。
fn told(h: &Harness) -> Vec<(Option<u32>, String)> {
    left(h).into_iter().map(|l| (l.pr, l.detail)).collect()
}

const LIST_LIMITED: &str = "GitHub の利用制限で、キューの PR を確かめられない";
const AUTO_MERGE_LIMITED: &str = "GitHub の利用制限で外せず、自動マージは有効なまま";
const AUTO_MERGE_WAITS: &str =
    "外す操作の結果を待っていて、最後に見たときは、自動マージは有効なまま";
const UNCHECKED: &str = "止めたか Deck を起動した直後で、まだ PR を確かめていない";

/// 停止中に外したものに出た文。
fn withdrawn(h: &Harness) -> Vec<String> {
    let status = h.service.bot_status().unwrap();
    status.withdrawn.into_iter().map(|w| w.detail).collect()
}

fn fail_all(h: &Harness, error: Option<SourceError>) {
    h.github.repo.lock().unwrap().fail_with = error;
}

fn fail_auto_merge(h: &Harness, error: Option<SourceError>) {
    h.github.repo.lock().unwrap().fail_auto_merge = error;
}

/// 利用制限の間は、読んでいない push の PR を引き戻せない。停止中にはなるが、確かめられていないことを出し、
/// 解けて外せたら消す。
#[test]
fn a_pause_while_the_list_is_rate_limited_tells_what_is_not_checked() {
    let h = Reason::Push.queue();
    Reason::Push.arise(&h);
    fail_all(&h, Some(rate_limited()));
    pause(&h);
    h.tick();
    let since = left(&h)[0].since;
    assert_eq!(since, Some(h.service.clock.now()));
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    assert_eq!(live(&h), (true, true));
    let [shown] = <[_; 1]>::try_from(left(&h)).unwrap();
    assert_eq!(shown.repo, "example/project-deck");
    assert_eq!((shown.pr, shown.detail.as_str()), (None, LIST_LIMITED));
    assert!(shown.note.contains("Draft に戻す"), "{}", shown.note);
    assert_eq!(shown.since, since, "始まりの時刻は変えない");
    fail_all(&h, None);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(left(&h), []);
}

/// 外す書き込みを断られたら、その PR と、自動マージが有効なままなことを出す。
#[test]
fn a_refused_withdrawal_while_paused_is_shown_until_it_is_done() {
    let h = Reason::Push.queue();
    pause(&h);
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    Reason::Push.arise(&h);
    fail_auto_merge(&h, Some(graphql_limited()));
    h.tick();
    assert_eq!(live(&h), (false, true));
    assert_eq!(told(&h), [(Some(1), AUTO_MERGE_LIMITED.into())]);
    let since = left(&h)[0].since;

    // 続けて一覧も読めなくなったら、前に分かった PR も残す。
    fail_all(&h, Some(rate_limited()));
    h.tick();
    assert_eq!(
        told(&h),
        [
            (None, LIST_LIMITED.into()),
            (Some(1), AUTO_MERGE_LIMITED.into())
        ]
    );
    assert_eq!(left(&h)[1].since, since);
    fail_all(&h, None);
    h.tick();
    assert_eq!(told(&h), [(Some(1), AUTO_MERGE_LIMITED.into())]);

    // 利用制限のほかのわけは、そのまま出す。ラベルも外せていなければ、一緒に出す。
    fail_auto_merge(&h, Some(SourceError::Refused("権限がない".into())));
    h.github.repo.lock().unwrap().fail_writes = vec![deck_sources::fake::FakeWriteFailure {
        write: "unlabel #1 queue".into(),
        error: rate_limited(),
        applied: false,
    }];
    h.label(1, &["queue"]);
    h.push(1, "h1c");
    h.tick();
    let both = "GitHub のエラー（断られた: 権限がない）で外せず、自動マージは有効なままで、キューのラベルも残っている";
    assert_eq!(told(&h), [(Some(1), both.into())]);

    // Draft に戻せば merge されない。
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    h.tick();
    assert!(left(&h)[0].note.contains("Draft の間は merge されない"));

    // 利用者が GitHub で外したら、次の見直しで消える。
    set_pr(&h, 1, |pr| {
        pr.auto_merge = false;
        pr.labels.clear();
    });
    h.tick();
    assert_eq!(left(&h), []);
}

/// 結果の分からない外す操作の送り直しを断られ、次の送り直しを待つ間も、外せていないことを出し続ける。
#[test]
fn a_refused_resend_stays_shown_while_it_waits() {
    let h = Reason::Push.queue();
    pause(&h);
    Reason::Push.arise(&h);
    fail_auto_merge(&h, Some(timed_out()));
    for _ in 0..3 {
        h.tick();
        assert_eq!(told(&h), [(Some(1), AUTO_MERGE_WAITS.into())]);
    }
    let since = left(&h)[0].since;
    fail_auto_merge(&h, Some(graphql_limited()));
    h.wait(300);
    for _ in 0..5 {
        h.tick();
        assert_eq!(told(&h), [(Some(1), AUTO_MERGE_LIMITED.into())]);
        assert_eq!(left(&h)[0].since, since, "始まりの時刻は変えない");
    }

    // 起動し直すと断られたことは忘れるが、まだ有効なことは出し続ける。
    restart(&h);
    h.tick();
    assert_eq!(told(&h), [(Some(1), AUTO_MERGE_WAITS.into())]);
    assert_eq!(withdrawn(&h), ["キューのラベルを外した"]);
    fail_auto_merge(&h, None);
    h.wait(300);
    h.tick();
    assert_eq!((live(&h), left(&h)), (STOPPED, vec![]));
}

/// 止める前か、止めている間に送った「外す」が時間切れなら、結果を待つ間も、自動マージが有効なままの PR を出す。
/// 停止中に外したものには、同じ操作を重ねて出さない。
#[test]
fn a_pr_whose_withdrawal_timed_out_is_shown_while_its_result_is_awaited() {
    for fence in FENCES {
        for before in [false, true] {
            let why = format!("{fence:?} 止める前に送った={before}");
            let h = Reason::Push.queue();
            fail_auto_merge(&h, Some(timed_out()));
            if before {
                Reason::Push.arise(&h);
                h.tick();
                fence.close(&h);
            } else {
                fence.close(&h);
                Reason::Push.arise(&h);
            }
            for _ in 0..3 {
                h.tick();
                assert_eq!(told(&h), [(Some(1), AUTO_MERGE_WAITS.into())], "{why}");
                let shown = withdrawn(&h);
                assert!(
                    !shown.iter().any(|w| w.contains("自動マージ")),
                    "{why}: {shown:?}"
                );
            }
            if fence == super::paused_review::Fence::Paused {
                assert_eq!(drive_later(&h), deck_api::BotPhase::Paused, "{why}");
            }

            // 時間切れでも GitHub の側で外れていれば、次の見直しで消える。
            set_pr(&h, 1, |pr| pr.auto_merge = false);
            h.tick();
            assert_eq!(told(&h), [], "{why}");
        }
    }
}

/// キューのラベルを外す操作だけが時間切れでも、同じように出す。
#[test]
fn a_label_whose_removal_timed_out_is_shown_while_its_result_is_awaited() {
    let h = Reason::Push.queue();
    pause(&h);
    Reason::Push.arise(&h);
    h.github.repo.lock().unwrap().fail_writes = vec![deck_sources::fake::FakeWriteFailure {
        write: "unlabel #1 queue".into(),
        error: timed_out(),
        applied: false,
    }];
    let label = "外す操作の結果を待っていて、最後に見たときは、キューのラベルが残っている";
    for _ in 0..2 {
        h.tick();
        assert_eq!(told(&h), [(Some(1), label.into())]);
        assert_eq!(withdrawn(&h), ["自動マージを外した"]);
    }
}

/// つながらずに送れなかったときも、外せていないことを出す。
#[test]
fn a_withdrawal_that_never_reached_github_is_shown() {
    let h = Reason::Push.queue();
    pause(&h);
    Reason::Push.arise(&h);
    let error = SourceError::Unavailable("error connecting to api.github.com".into());
    let why = format!("GitHub のエラー（{error}）で外せず、自動マージは有効なまま");
    fail_auto_merge(&h, Some(error));
    h.tick();
    assert_eq!(told(&h), [(Some(1), why)]);
}

/// 待っている PR が一覧になく、1件で読んでも読めなければ、そのことを出す。
#[test]
fn a_waiting_pr_that_cannot_be_read_is_shown() {
    let h = Reason::Wait.queue();
    pause(&h);
    let pr = h.github.repo.lock().unwrap().prs.remove(&1).unwrap();
    h.tick();
    let [(number, detail)] = <[_; 1]>::try_from(told(&h)).unwrap();
    assert_eq!(number, Some(1));
    assert!(detail.ends_with("で、今の様子を確かめられない"), "{detail}");
    h.github.repo.lock().unwrap().prs.insert(1, pr);
    h.tick();
    assert_eq!(told(&h), []);
}

/// 前の停止で分かったことは、次の停止に持ち越さない。
#[test]
fn a_new_pause_forgets_what_the_last_one_could_not_do() {
    let h = Reason::Push.queue();
    pause(&h);
    Reason::Push.arise(&h);
    fail_auto_merge(&h, Some(graphql_limited()));
    h.tick();
    assert_eq!(told(&h), [(Some(1), AUTO_MERGE_LIMITED.into())]);
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    super::ledger::resume(&h);
    assert_eq!(told(&h), []);
    pause(&h);
    assert_eq!(told(&h), [(None, UNCHECKED.into())]);
}

/// merge 先の変わった PR は5分おきに読むので、その間も、外せていないことを残す。
#[test]
fn a_retargeted_pr_that_cannot_be_checked_stays_shown_until_it_is_read_again() {
    let h = Reason::Wait.queue();
    pause(&h);
    set_pr(&h, 1, |pr| pr.base = "main".into());
    h.github.repo.lock().unwrap().fail_writes = vec![deck_sources::fake::FakeWriteFailure {
        write: "unlabel #1 queue".into(),
        error: rate_limited(),
        applied: false,
    }];
    let label = "GitHub の利用制限で外せず、キューのラベルが残っている";
    for _ in 0..5 {
        h.tick();
        assert_eq!(told(&h), [(Some(1), label.into())]);
    }
    h.github.repo.lock().unwrap().fail_writes.clear();
    h.wait(300);
    h.tick();
    assert_eq!(left(&h), []);
}

/// 引き戻す理由のない PR は、停止しても自動マージが有効なまま残り、検査が通れば入る（止める前の確かめの文の
/// 「続くもの」）。外せていないものには出さない。
#[test]
fn a_ready_pr_stays_in_the_queue_while_paused() {
    let h = Reason::Push.queue();
    pause(&h);
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    assert_eq!(live(&h), (true, true));
    assert_eq!(left(&h), []);
}

/// 止めたか起動したあとの、最初の見直しが済むまでは、まだ確かめていないと出す。動いている間と、作業を引き渡した
/// リポジトリでは出さない。
#[test]
fn a_repo_is_unchecked_until_the_first_look_behind_the_fence() {
    let unchecked = [(None, UNCHECKED.to_string())];
    for fence in FENCES {
        let h = Reason::Push.queue();
        assert_eq!(told(&h), [], "{fence:?}");
        fail_all(&h, Some(rate_limited()));
        h.tick();
        assert_eq!(told(&h), [], "{fence:?}: 動いている間");
        fail_all(&h, None);
        fence.close(&h);
        assert_eq!(told(&h), unchecked, "{fence:?}");
        assert_eq!(left(&h)[0].since, None);
        h.tick();
        assert_eq!(told(&h), [], "{fence:?}");

        // 覚えはメモリだけなので、起動し直すと消える。
        restart(&h);
        *lock(&h.service.merge_queue.get().unwrap().take_offs) = Default::default();
        assert_eq!(told(&h), unchecked, "{fence:?}: 起動し直した");
        h.service.bot_test_handoff(this_repo_scope());
        assert_eq!(told(&h), [], "{fence:?}: 引き渡した");
        h.service.bot_test_clear_exclusions();
    }
}

/// 停止の操作は、マージキューの見直しの途中でも状態を返す（`queue_lock` を待たない）。
#[test]
fn the_state_is_read_while_the_queue_is_being_advanced() {
    let h = Reason::Push.queue();
    let _queue = lock(&h.service.queue_lock);
    pause(&h);
    assert_eq!(left(&h).len(), 1);
}
