//! 差し戻したあとに題か本文だけを直したときの読み直しの試験（[`super::super::reread`]、#786）。

use super::super::notices::{DRAFT_IDLE_QUIET_SECS, PrNotice, pr_notices};
use super::super::review::DRAFT_QUIET_SECS;
use super::*;

/// 「完了の条件」のある Issue #12 の作業の PR 1 を、結果を書かずに出したところ。
fn undeclared(drafts: bool) -> Harness {
    let h = reviewing(drafts);
    h.open_pr(1);
    h.service.poll_works().unwrap();
    h.service
        .create_track(deck_api::CreateTrackRequest {
            project: project(),
            title: "完了の条件".into(),
            column: deck_api::Column::InProgress,
            priority: None,
            tags: vec![],
            links: vec![
                deck_api::TrackItem::Pr(item(1)),
                deck_api::TrackItem::Issue(item(12)),
            ],
            model: None,
            idempotency_key: h.key(),
        })
        .unwrap();
    h.github
        .repo
        .lock()
        .unwrap()
        .issue_bodies
        .insert(12, "## 完了の条件\n- `cargo test`\n".into());
    h
}

/// [`undeclared`] の PR が、差し戻されたところ。
pub(super) fn declined_without_results(drafts: bool) -> Harness {
    let h = undeclared(drafts);
    if drafts {
        set_pr(&h, 1, |pr| pr.state = PrState::Draft);
        h.tick();
        h.wait(DRAFT_QUIET_SECS);
    }
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    h
}

/// PR 1 の Track に、作業セッションを1つつなぐ（もうあれば、状態だけ変える）。
pub(super) fn writer(h: &Harness, state: deck_api::SessionState) {
    let id = deck_api::SessionId("w".into());
    let session = deck_api::AgentSession {
        id: id.clone(),
        provider: deck_api::Provider::ClaudeCode,
        role: Some(deck_api::SessionRole::Work),
        ownership: deck_api::Ownership::Owned(deck_api::OwnedProcess { pid: 1 }),
        state,
        observed: None,
        freshness: deck_api::Freshness::Fresh,
        host: deck_api::HostId("ubuntu".into()),
        cwd: None,
        name: None,
        model: None,
        effort: None,
        permission_mode: None,
        cli_version: None,
        parent: None,
        usage: None,
        context_tokens: None,
        last_message_preview: None,
        started_at: None,
        restart_handling: None,
        paused_for_update: None,
        paused_hold: None,
    };
    let now = h.service.clock.now();
    let mut inner = lock(&h.service.inner);
    let track = inner.store.state().unwrap().tracks[0].id.clone();
    let bound = deck_api::WorkBinding {
        target: deck_api::BindingTarget::Track(track),
        session: id,
    };
    for event in [
        DeckEvent::SessionUpdated(session),
        DeckEvent::BindingAdded(bound),
    ] {
        h.service.record(&mut inner, now, event).unwrap();
    }
}

fn declined_notices(h: &Harness) -> Vec<PrNotice> {
    let state = lock(&h.service.inner).store.state().unwrap();
    pr_notices(&state)
        .into_iter()
        .filter(|n| n.key.starts_with("review-declined:"))
        .collect()
}

#[test]
fn a_declined_pr_is_read_again_when_only_its_body_is_fixed() {
    for drafts in [false, true] {
        let h = declined_without_results(drafts);
        // 題も本文も同じなら、何度回しても読み直さない。
        for _ in 0..3 {
            h.wait(3600);
            h.tick();
        }
        assert_eq!(h.reviews(1).len(), 1);

        h.body(1, "- `cargo test` → exit 0\n");
        h.tick();
        assert_eq!(h.review(1).state, PrReviewState::Enqueued, "{drafts}");
        assert_eq!(h.reviewer.requests().len(), 1);
        h.tick();
        assert_eq!(h.reviews(1).len(), 2);
    }
}

#[test]
fn a_body_fix_that_is_still_short_is_declined_again_and_told_again() {
    let h = declined_without_results(false);
    let first = declined_notices(&h);
    assert_eq!(first.len(), 1);
    // 前の版が覚えた「知らせ済み」の鍵を変えない（版を上げても、古い差し戻しを知らせ直さない）。
    assert_eq!(first[0].key, "review-declined:example/project-deck#1:h1",);
    h.body(1, "- `cargo test` → exit 101\n");
    h.tick();
    assert_eq!(h.reviews(1).len(), 2);
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert!(h.reviewer.requests().is_empty(), "AI は呼ばない");
    let again = declined_notices(&h);
    assert_eq!(again.len(), 2);
    assert_eq!(again[0].key, first[0].key);
    assert_ne!(
        again[1].key, first[0].key,
        "同じ head でも、新しい理由を知らせる"
    );
    assert!(again[1].text.contains("exit 101"), "{}", again[1].text);
    h.tick();
    assert_eq!(h.reviews(1).len(), 2);
}

#[test]
fn a_wip_title_and_a_reviewer_decline_are_also_read_again_after_a_text_fix() {
    let h = reviewing(false);
    h.open_pr(1);
    set_pr(&h, 1, |pr| pr.title = "ログインを直す [WIP]".into());
    h.reviewer.reject(2, "本文の目的と違う");
    h.open_pr(2);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(h.review(2).state, PrReviewState::Declined);

    set_pr(&h, 1, |pr| pr.title = "ログインを直す".into());
    h.reviewer.accept(2);
    h.body(2, "目的を書き直した");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert_eq!(h.review(2).state, PrReviewState::Enqueued);
    // 本文への指摘を本文で直したのかもしれないので、採った・採らなかったのどちらとも残さない（#249）。
    let lines = findings(&h);
    assert!(lines.iter().all(|l| l["type"] == "verdict"), "{lines:?}");
}

#[test]
fn a_pr_the_user_took_out_of_the_queue_is_not_read_again_for_a_text_fix() {
    let h = declined_without_results(false);
    let entry = h.enqueue(1);
    h.service
        .remove_merge_queue_entry(
            &entry.id,
            MergeQueueEntryRequest {
                idempotency_key: h.key(),
            },
        )
        .unwrap();
    h.body(1, "- `cargo test` → exit 0\n");
    h.tick();
    assert_eq!(h.reviews(1).len(), 1);
}

#[test]
fn records_of_the_previous_version_are_read_again_only_when_no_reviewer_was_called() {
    let h = declined_without_results(false);
    h.reviewer.reject(2, "壊れている");
    h.open_pr(2);
    h.tick();
    // 前の版の記録には、題と本文の指紋がない。
    for number in [1, 2] {
        let mut old = h.review(number);
        assert!(old.text_print.take().is_some());
        h.service.save_review(&old).unwrap();
    }
    h.tick();
    // 決まった検査の差し戻しは、費用がかからないので1回だけ読み直して指紋を残す。
    assert_eq!(h.reviews(1).len(), 2);
    assert!(h.review(1).text_print.is_some());
    assert_eq!(h.reviews(2).len(), 1);
    assert_eq!(h.reviewer.requests().len(), 1);
    h.tick();
    assert_eq!(h.reviews(1).len(), 2);
    // AI が差し戻した件は、初めて見た回に指紋を覚え、そのあとの本文の直しから読み直す（#892）。
    assert!(h.review(2).text_print.is_some());
    assert_eq!(h.reviewer.requests().len(), 1);
    h.reviewer.accept(2);
    h.body(2, "直した");
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 2);
    assert_eq!(h.review(2).state, PrReviewState::Enqueued);
}

/// 手を止めて3分で差し戻した Draft で、次のターンの途中に本文だけ先に直しても、直しの push が
/// これから来ることがある。ターンが終わるまで読まない。
#[test]
fn a_draft_is_not_read_again_while_its_writer_is_in_a_turn() {
    use deck_api::SessionState::{Idle, Working};
    let h = undeclared(true);
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    writer(&h, Idle);
    h.tick();
    h.wait(DRAFT_IDLE_QUIET_SECS);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    writer(&h, Working);
    h.body(1, "- `cargo test` → exit 0\n");
    h.tick();
    assert!(h.reviewer.requests().is_empty(), "{:?}", h.writes());
    writer(&h, Idle);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
}

#[test]
fn a_retry_after_a_failure_remembers_the_text_it_really_read() {
    let h = reviewing(false);
    h.open_pr(1);
    h.reviewer.fail(Some("落ちた"));
    h.tick();
    h.body(1, "直した");
    h.reviewer.fail(None);
    h.reviewer.reject(1, "だめ");
    h.wait(600);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    let read = h.reviewer.requests().len();
    h.tick();
    assert_eq!(h.reviewer.requests().len(), read, "同じ本文を2回読まない");
}

/// 読み直すかを聞く、開いている判断待ち。
fn text_asks(h: &Harness) -> Vec<AttentionItem> {
    let state = lock(&h.service.inner).store.state().unwrap();
    let open = state.open_attention.into_iter();
    open.filter(|a| a.status == AttentionStatus::Open && a.id.0.starts_with("review-text:"))
        .collect()
}

/// PR 1 の同じ head を、AI が3回差し戻したあと、また本文だけを直したところ。
fn argued() -> Harness {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.review_parallel = 1;
    });
    h.reviewer.reject(1, "境目を1つ数え落とす");
    h.open_pr(1);
    h.tick();
    for turn in 2..=3 {
        h.body(1, &format!("言い分 {turn}"));
        h.tick();
    }
    assert_eq!(h.reviewer.requests().len(), 3);
    h.tick();
    assert!(text_asks(&h).is_empty(), "本文を直していないうちは聞かない");
    h.body(1, "言い分 4");
    h
}

#[test]
fn text_fixes_alone_stop_calling_the_reviewer_after_three_declines() {
    let h = argued();
    assert!(
        h.review(1)
            .message
            .unwrap()
            .contains("差分が変わる push があれば")
    );
    for turn in 4..20 {
        h.body(1, &format!("言い分 {turn}"));
        h.tick();
    }
    assert_eq!(h.reviewer.requests().len(), 3, "聞かずに読み直さない");
    let asks = text_asks(&h);
    assert_eq!(asks.len(), 1, "1回だけ聞く: {asks:?}");
    assert!(asks[0].ask.contains("PR #1") && asks[0].ask.contains("3 回"));
    assert!(asks[0].ask.contains("境目を1つ数え落とす"));
    let last = declined_notices(&h).pop().unwrap();
    assert!(last.text.contains("利用者が許すまで"), "{}", last.text);

    // 「もう1度」で読むのは1回だけ。また本文だけで言い返せば、また聞く。
    choose(&h, &asks[0].id, 0);
    h.tick();
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 4);
    h.body(1, "言い分 20");
    h.tick();
    let again = text_asks(&h);
    assert_eq!((again.len(), h.reviewer.requests().len()), (1, 4));
    assert_ne!(again[0].id, asks[0].id);

    // 「読み直さない」なら、本文をいくら直しても読まず、聞き直さない。push は読む。
    choose(&h, &again[0].id, 1);
    for turn in 21..24 {
        h.body(1, &format!("言い分 {turn}"));
        h.tick();
    }
    assert_eq!((text_asks(&h).len(), h.reviewer.requests().len()), (0, 4));
    h.reviewer.accept(1);
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 5);
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
}

#[test]
fn a_text_ask_closes_when_its_answer_is_no_longer_needed() {
    type Ending = fn(&Harness);
    let endings: [(&str, Ending); 4] = [
        ("読まない PR", |h| {
            h.external.lock().unwrap().insert(1);
        }),
        ("push", |h| h.push(1, "h1b")),
        ("閉じた", |h| {
            set_pr(h, 1, |pr| pr.state = PrState::Closed)
        }),
        ("キュー", |h| {
            h.enqueue(1);
        }),
    ];
    for (reason, end) in endings {
        let h = argued();
        h.tick();
        let id = text_asks(&h).pop().unwrap().id;
        end(&h);
        h.tick();
        assert!(text_asks(&h).is_empty(), "{reason}");
        let closed = lock(&h.service.inner).store.attention(&id).unwrap();
        assert_eq!(closed.resolution, Some(AttentionResolution::Superseded));
        let Some(AttentionAnswer::Dismiss(answer)) = closed.answer else {
            panic!("{reason}: {closed:?}");
        };
        assert!(answer.reason.unwrap().contains(reason));
    }
}

#[test]
fn a_text_ask_waits_for_a_paused_bot() {
    let h = argued();
    h.service.bot_test_pause_now();
    h.tick();
    h.tick();
    assert!(text_asks(&h).is_empty());
    assert_eq!(h.reviewer.requests().len(), 3);
}

/// 止まりの見張りに渡す、進まないわけ。
fn stuck(h: &Harness) -> Vec<String> {
    let found = h.service.stuck_prs().prs.into_iter();
    found.map(|stuck| stuck.why).collect()
}

/// 答えの前に push があって閉じた判断待ちは、答えではない。前の head に戻して本文を直せば、1回読む。
#[test]
fn going_back_to_the_argued_head_is_read_once_and_asked_again() {
    for read_between in [false, true] {
        let h = argued();
        h.tick();
        let first = text_asks(&h).pop().unwrap().id;
        h.review_slot_taken(!read_between);
        h.push(1, "h1b");
        h.tick();
        h.tick();
        let read = 3 + usize::from(read_between);
        assert_eq!(h.reviewer.requests().len(), read);
        assert!(text_asks(&h).is_empty());
        h.review_slot_taken(false);
        h.push(1, "h1");
        for turn in 5..8 {
            h.body(1, &format!("言い分 {turn}"));
            h.tick();
        }
        assert_eq!(h.reviewer.requests().len(), read + 1, "{read_between}");
        let again = text_asks(&h);
        assert_eq!(again.len(), 1, "{read_between}");
        assert_ne!(again[0].id, first);
    }
}

/// 「もう1度」のあとに検査が差し戻しても、許しは残る。本文を直せば、聞き直さずに AI が読む。
#[test]
fn a_check_decline_does_not_use_up_the_permission_to_read_again() {
    let h = argued();
    h.tick();
    choose(&h, &text_asks(&h)[0].id, 0);
    set_pr(&h, 1, |pr| pr.title = "WIP: 直す".into());
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(
        h.reviewer.requests().len(),
        3,
        "書きかけの印は AI を呼ばない"
    );
    let last = declined_notices(&h).pop().unwrap();
    assert!(last.text.contains("push は要りません（Deck が"));
    set_pr(&h, 1, |pr| pr.title = "直す".into());
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 4);
    assert!(text_asks(&h).is_empty());
    h.body(1, "言い分 9");
    h.tick();
    assert_eq!((text_asks(&h).len(), h.reviewer.requests().len()), (1, 4));
}

/// 聞いている間と、読まないと決めたあとは知らせない。許したのに順番が来なければ知らせる。
#[test]
fn a_permitted_read_that_does_not_start_is_told_as_stuck() {
    let h = argued();
    h.tick();
    assert!(stuck(&h).is_empty(), "{:?}", stuck(&h));
    h.review_slot_taken(true);
    choose(&h, &text_asks(&h)[0].id, 0);
    h.tick();
    assert_eq!(stuck(&h), ["レビューの順番を待っている"]);
    h.review_slot_taken(false);
    h.tick();
    h.body(1, "言い分 9");
    h.tick();
    choose(&h, &text_asks(&h)[0].id, 1);
    h.tick();
    assert!(stuck(&h).is_empty(), "{:?}", stuck(&h));
}

/// 聞いている間に題と本文を元に戻しても、「もう1度」と答えたら1回読む。
#[test]
fn permission_reads_once_even_if_the_text_went_back() {
    let h = argued();
    h.tick();
    let id = text_asks(&h).pop().unwrap().id;
    h.body(1, "言い分 3");
    h.tick();
    assert_eq!((text_asks(&h).len(), h.reviewer.requests().len()), (1, 3));
    choose(&h, &id, 0);
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!(h.reviewer.requests().len(), 4, "1回だけ");
    assert!(text_asks(&h).is_empty());
}

/// 「読み直さない」と答えた変更に戻しても読まず、止まりとして知らせる。
#[test]
fn going_back_to_a_head_the_user_stopped_is_told_but_not_read() {
    let h = argued();
    h.tick();
    choose(&h, &text_asks(&h)[0].id, 1);
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 4);
    h.push(1, "h1");
    h.body(1, "言い分 9");
    h.tick();
    assert_eq!((text_asks(&h).len(), h.reviewer.requests().len()), (0, 4));
    assert_eq!(stuck(&h), ["前にレビューで差し戻した変更に戻っている"]);
}

/// 閉じて開き直した PR をまた差し戻したら、前と違う節目として知らせる。
#[test]
fn a_decline_after_reopening_is_told_again() {
    let h = reviewing(false);
    h.reviewer.reject(1, "目的が違う");
    h.open_pr(1);
    h.tick();
    let first = declined_notices(&h).pop().unwrap();
    set_pr(&h, 1, |pr| pr.state = PrState::Closed);
    h.tick();
    assert!(declined_notices(&h).is_empty());
    set_pr(&h, 1, |pr| pr.state = PrState::Open);
    h.tick();
    let again = declined_notices(&h);
    assert_eq!((again.len(), h.reviewer.requests().len()), (1, 2));
    assert_eq!(again[0].key, format!("{}:2", first.key));
}

/// 出どころを残す前の版の差し戻しも、AI のものなら数える。
#[test]
fn declines_recorded_without_a_source_count_too() {
    let h = argued();
    for mut old in h.reviews(1) {
        old.basis = None;
        h.service.save_review(&old).unwrap();
    }
    h.tick();
    assert_eq!((text_asks(&h).len(), h.reviewer.requests().len()), (1, 3));
}

/// AI を呼ばない検査の差し戻しは、費用がかからないので数えない。
#[test]
fn declines_without_the_reviewer_do_not_count_toward_the_limit() {
    let h = declined_without_results(false);
    for turn in 1..6 {
        h.body(1, &format!("- `cargo test` → exit {}\n", 100 + turn));
        h.tick();
    }
    assert_eq!(h.reviews(1).len(), 6);
    h.body(1, "- `cargo test` → exit 0\n");
    h.tick();
    assert!(text_asks(&h).is_empty());
    assert_eq!(h.reviewer.requests().len(), 1);
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
}

/// 差し戻した PR を閉じ、本文を直して開き直したら、同じ head でも読む。
#[test]
fn a_declined_pr_closed_and_opened_again_is_read() {
    let h = reviewing(false);
    h.reviewer.reject(1, "目的が違う");
    h.open_pr(1);
    h.tick();
    set_pr(&h, 1, |pr| pr.state = PrState::Closed);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Closed);
    h.reviewer.accept(1);
    h.body(1, "目的を書き直した");
    set_pr(&h, 1, |pr| pr.state = PrState::Open);
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 2);
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
}
