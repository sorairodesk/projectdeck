//! 停止中と保護中の自動レビュー（#773）の試験。読むことと結果の保存は続き、GitHub への書き込みと判断待ちは
//! 再開後に、その時点の PR と head で決める。

use super::ledger::{drive, pause, restart, resume};
use super::*;

/// 停止か、個別の保護。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Fence {
    Paused,
    Protected,
}

pub(super) const FENCES: [Fence; 2] = [Fence::Paused, Fence::Protected];

impl Fence {
    pub(super) fn close(self, h: &Harness) {
        match self {
            Fence::Paused => {
                pause(h);
                assert_eq!(drive(h), deck_api::BotPhase::Paused);
            }
            Fence::Protected => h.service.bot_test_exclusion(this_repo_scope(), true),
        }
    }

    pub(super) fn open(self, h: &Harness) {
        match self {
            Fence::Paused => resume(h),
            Fence::Protected => h.service.bot_test_clear_exclusions(),
        }
    }
}

fn open_questions(h: &Harness) -> usize {
    let state = lock(&h.service.inner).store.state().unwrap();
    state.open_attention.len()
}

/// 止まっている間に bot の経路から何も出ていない。
fn assert_nothing_went_out(h: &Harness, why: &str) {
    assert!(h.writes().is_empty(), "{why}: {:?}", h.writes());
    assert!(h.service.bot_test_rows().is_empty(), "{why}");
    assert_eq!(open_questions(h), 0, "{why}");
    assert!(h.issues.created().is_empty(), "{why}");
    assert!(h.service.queue_entries().unwrap().is_empty(), "{why}");
}

fn ticks(h: &Harness, count: usize) {
    for _ in 0..count {
        h.tick();
    }
}

/// 停止中・保護中にレビューを始め、結果を保存する。書き込みと判断待ちは、解けたあとに1回だけ。
#[test]
fn reviews_run_and_are_saved_behind_the_fence_and_go_on_once_after_it() {
    for fence in FENCES {
        let h = reviewing(true);
        pr_with_test_ideas(&h, 1);
        set_pr(&h, 1, |pr| pr.state = PrState::Draft);
        fence.close(&h);
        h.tick();
        h.wait(review::DRAFT_QUIET_SECS);
        ticks(&h, 5);
        let review = h.review(1);
        assert_eq!(review.state, PrReviewState::Judging, "{fence:?}");
        assert!(review.review.is_some());
        assert_eq!(
            review.message.as_deref(),
            Some("レビューを通した。停止中なので、再開後にキューに入れるかを決める")
        );
        assert_nothing_went_out(&h, &format!("{fence:?}"));

        fence.open(&h);
        ticks(&h, 4);
        assert_eq!(
            h.writes(),
            ["label #1 merge:held", "ready #1", "label #1 queue"],
            "{fence:?}"
        );
        assert_eq!(open_questions(&h), 1);
        assert_eq!(h.reviewer.requests().len(), 1, "読み直さない");
        assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    }
}

/// 差し戻しと、読めなかったことも、止まっている間に保存する。
#[test]
fn declines_and_failures_are_saved_behind_the_fence() {
    for fence in FENCES {
        let h = reviewing(false);
        h.open_pr(1);
        fence.close(&h);
        h.reviewer.fail(Some("落ちた"));
        h.tick();
        assert!(h.review(1).message.unwrap().contains("落ちた"));
        h.reviewer.fail(None);
        h.reviewer.reject(1, "境界で落ちる");
        h.wait(3600);
        ticks(&h, 2);
        assert_eq!(h.review(1).state, PrReviewState::Declined, "{fence:?}");
        assert!(h.review(1).review.unwrap().contains("境界で落ちる"));
        assert_nothing_went_out(&h, &format!("{fence:?}"));
        // 記録は残り、起こし直しても同じ head を読み直さない。
        restart(&h);
        let read = h.reviewer.requests().len();
        ticks(&h, 3);
        assert_eq!(h.reviewer.requests().len(), read);
    }
}

/// 止まっている間に head が変わったら、古い head の合格では入れない。変わるのが止まっている間でも、解けた直後でも。
#[test]
fn a_pass_of_an_old_head_never_enqueues_the_new_one() {
    for fence in FENCES {
        for reviewed_behind in [false, true] {
            let h = reviewing(false);
            pr_with_test_ideas(&h, 1);
            fence.close(&h);
            ticks(&h, 2);
            assert_eq!(h.review(1).state, PrReviewState::Judging);
            h.push(1, "h1b");
            set_pr(&h, 1, |pr| pr.body = "別の変更".into());
            h.reviewer.reject(1, "新しい head はだめ");
            if reviewed_behind {
                ticks(&h, 2);
                assert_nothing_went_out(&h, "新しい head");
            }
            fence.open(&h);
            ticks(&h, 4);
            assert!(h.writes().is_empty(), "{fence:?}: {:?}", h.writes());
            assert_eq!(open_questions(&h), 0, "古い案を聞いた");
            let old = h.reviews(1).into_iter().find(|r| r.head_sha == "h1");
            assert_eq!(old.unwrap().state, PrReviewState::Closed);
            assert_eq!(h.review(1).head_sha, "h1b");
            assert_eq!(h.review(1).state, PrReviewState::Declined);
        }
    }
}

/// 読んでいる間に対象から外れた PR の結果も保存する。
#[test]
fn a_result_is_saved_even_if_the_pr_left_the_scope_meanwhile() {
    type Leave = fn(&Harness);
    let leaves: [(&str, Leave); 3] = [
        ("外部 PR", |h| {
            h.external.lock().unwrap().insert(1);
        }),
        ("Draft", |h| set_pr(h, 1, |pr| pr.state = PrState::Draft)),
        ("手でキューに入れた", |h| {
            h.enqueue(1);
        }),
    ];
    for (what, leave) in leaves {
        for paused in [false, true] {
            let h = harness_opts(false, |c| {
                c.auto_enqueue = true;
                c.agent_review = true;
            });
            h.open_pr(1);
            h.tick();
            let key = ("example/project-deck".to_string(), 1, "h1".to_string());
            let queue = h.service.merge_queue.get().unwrap();
            for _ in 0..500 {
                if queue.has_result(&key) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            leave(&h);
            let writes = h.writes();
            if paused {
                pause(&h);
            }
            ticks(&h, 2);
            assert_eq!(h.review(1).state, PrReviewState::Judging, "{what} {paused}");
            assert!(h.review(1).review.is_some());
            assert_eq!(h.writes(), writes, "{what}: 書き込んだ");
        }
    }
}

/// 判断待ちを開く保存に失敗したら、判断中のまま残り、次の回にやり直す。
#[test]
fn a_failed_question_leaves_the_pr_in_judging() {
    let h = reviewing(false);
    pr_with_test_ideas(&h, 1);
    h.fail_attention.store(true, Ordering::SeqCst);
    ticks(&h, 3);
    assert_eq!(h.review(1).state, PrReviewState::Judging);
    assert_nothing_went_out(&h, "失敗中");
    h.fail_attention.store(false, Ordering::SeqCst);
    ticks(&h, 2);
    assert_eq!(open_questions(&h), 1);
    assert_eq!(h.writes(), ["label #1 merge:held", "label #1 queue"]);
    assert_eq!(h.reviewer.requests().len(), 1);
}

/// 判断待ちを開く直前の停止では、開かない。
#[test]
fn a_pause_right_before_the_question_opens_none() {
    let h = reviewing(false);
    pr_with_test_ideas(&h, 1);
    h.service.bot_test_pause_at("open-attention");
    ticks(&h, 3);
    assert_nothing_went_out(&h, "停止中");
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    resume(&h);
    ticks(&h, 3);
    assert_eq!(open_questions(&h), 1);
}

/// 変更の指紋が同じ head に合格が引き継がれても、案は失われない。引き継ぎが続いても、読んだ head が残る。
#[test]
fn a_carried_over_pass_keeps_its_ideas_and_the_head_that_was_read() {
    for fence in FENCES {
        let h = reviewing(false);
        pr_with_test_ideas(&h, 1);
        fence.close(&h);
        ticks(&h, 2);
        for head in ["h1b", "h1c"] {
            h.push(1, head);
            ticks(&h, 2);
            let review = h.review(1);
            assert_eq!(review.head_sha, head);
            assert!(
                review
                    .review
                    .as_deref()
                    .unwrap()
                    .contains("レビュー担当が読んだ head は h1）"),
                "{review:?}"
            );
        }
        assert_nothing_went_out(&h, &format!("{fence:?}"));
        assert_eq!(h.reviewer.requests().len(), 1);
        fence.open(&h);
        ticks(&h, 3);
        let asked = test_ideas_attention(&h, 1).expect("案を聞く");
        assert!(asked.ask.contains("空の入力で n が落ちないか"));
        assert_eq!(open_questions(&h), 1);
        assert_eq!(h.writes(), ["label #1 merge:held", "label #1 queue"]);
    }
}

/// 新しい合格に案がなければ、前の合格の案は聞かない。
#[test]
fn a_new_pass_without_ideas_drops_the_old_ones() {
    let h = reviewing(false);
    pr_with_test_ideas(&h, 1);
    pause(&h);
    ticks(&h, 2);
    h.push(1, "h1b");
    set_pr(&h, 1, |pr| pr.body = "直した".into());
    h.reviewer.accept(1);
    ticks(&h, 2);
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    resume(&h);
    ticks(&h, 3);
    assert_eq!(open_questions(&h), 0);
    assert_eq!(h.writes(), ["label #1 merge:held", "label #1 queue"]);
    assert_eq!(h.entry(1).head_sha, "h1b");
}

/// レビューの文にある節の印からは、案を作らない（本文・理由・前の版の記録）。
#[test]
fn the_section_mark_in_the_review_text_is_never_read_as_ideas() {
    let mark = format!("{}\n- にせの案", super::super::test_ideas::SECTION);
    let h = reviewing(false);
    h.open_pr(1);
    let body = mark.clone();
    set_pr(&h, 1, |pr| pr.body = body);
    pause(&h);
    ticks(&h, 2);
    // 記録の文に印があっても（前の版が書いたもの、レビュー担当が引用したもの）、行がなければ聞かない。
    let mut review = h.review(1);
    assert_eq!(review.state, PrReviewState::Judging);
    review.review = Some(format!("理由\n\n{mark}"));
    h.service.save_review(&review).unwrap();
    assert_eq!(drive(&h), deck_api::BotPhase::Paused);
    restart(&h);
    resume(&h);
    ticks(&h, 3);
    assert_eq!(h.writes(), ["label #1 merge:held", "label #1 queue"]);
    assert_eq!(open_questions(&h), 0);
}

/// 停止中の回は、外す操作とレビューの両方を行う。
#[test]
fn the_withdrawal_and_the_reviews_both_run_while_paused() {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
    });
    h.open_pr(1);
    h.enqueue(1);
    pause(&h);
    set_pr(&h, 1, |pr| pr.base = "main".into());
    h.open_pr(2);
    ticks(&h, 2);
    assert_eq!(h.writes(), ["label #1 queue", "unlabel #1 queue"]);
    assert_eq!(h.review(2).state, PrReviewState::Judging);
}
