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
