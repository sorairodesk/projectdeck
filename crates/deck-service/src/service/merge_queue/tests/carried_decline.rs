//! 同じ変更の差し戻しの引き継ぎと、読めないレビューのやり直しの間隔の試験（#2216）。

use deck_api::ReviewSource;

use super::super::notices::pr_notices;
use super::*;

const REASON: &str = "境目を1つ数え落とす";

/// AI が PR 1 を差し戻したところ。
fn declined() -> Harness {
    let h = reviewing(false);
    h.open_pr(1);
    h.reviewer.reject(1, REASON);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    h
}

fn set_diff(h: &Harness, diff: &str) {
    h.github
        .repo
        .lock()
        .unwrap()
        .diffs
        .insert(1, Some(diff.into()));
}

fn last_notice(h: &Harness) -> String {
    let state = lock(&h.service.inner).store.state().unwrap();
    let notices = pr_notices(&state).into_iter();
    let mut declined = notices.filter(|n| n.key.starts_with("review-declined:"));
    declined.next_back().unwrap().text
}

#[test]
fn pushes_with_the_same_change_call_the_reviewer_once() {
    let h = declined();
    let read = h.review(1);
    let written = findings(&h);
    assert_eq!(written.len(), 1, "{written:?}");

    for head in ["h1b", "h1c", "h1d", "h1e"] {
        h.push(1, head);
        h.tick();
        h.tick();
        let carried = h.review(1);
        assert_eq!(carried.head_sha, head);
        assert_eq!(carried.state, PrReviewState::Declined);
        let text = carried.review.unwrap();
        assert!(text.contains(REASON), "{text}");
        assert_eq!(text.matches("読み直していない").count(), 1, "{text}");
        assert!(text.contains("読んだ head は h1）"), "{text}");
        assert!(carried.message.unwrap().contains("読み直していない"));
        let basis = carried.basis.unwrap();
        assert_eq!(basis.source, ReviewSource::Inherited);
        assert_eq!(basis.reviewers, ["fake"]);
        assert!(basis.evidence.contains(&read.id.0), "{}", basis.evidence);
        // 作業への知らせにも元の理由が出る。
        let told = last_notice(&h);
        assert!(told.contains(REASON), "{told}");
    }
    assert_eq!(h.reviewer.requests().len(), 1);
    assert!(
        h.service.queue_entries().unwrap().is_empty(),
        "merge しない"
    );
    // 当たり外れの記録には、判断も結果（「棄却」）も足さない。
    assert_eq!(findings(&h), written);
}

#[test]
fn a_changed_title_body_or_diff_is_read_again() {
    type Change = fn(&Harness);
    let changes: [(&str, Change); 3] = [
        ("題", |h| set_pr(h, 1, |pr| pr.title = "直した題".into())),
        ("本文", |h| h.body(1, "直した本文")),
        ("差分", |h| set_diff(h, "+fixed")),
    ];
    for (what, change) in changes {
        let h = declined();
        change(&h);
        h.push(1, "h1b");
        h.tick();
        assert_eq!(h.reviewer.requests().len(), 2, "{what}");
        assert_eq!(h.review(1).state, PrReviewState::Declined, "{what}");
        // 読み直して差し戻した変更が、次の引き継ぎの元になる。
        h.push(1, "h1c");
        h.tick();
        assert_eq!(h.reviewer.requests().len(), 2, "{what}");
        let text = h.review(1).review.unwrap();
        assert!(text.contains("読んだ head は h1b）"), "{what}: {text}");
    }
}

/// AI を呼ばない検査は、引き継ぎより先に見る。
#[test]
fn a_check_still_comes_before_the_carried_decline() {
    let h = declined();
    set_pr(&h, 1, |pr| pr.title = "WIP: 直す".into());
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.review(1).basis.unwrap().source, ReviewSource::Check);
    // 元の題に戻せば、前の AI の差し戻しを引き継ぐ。
    set_pr(&h, 1, |pr| pr.title = "PR 1".into());
    h.push(1, "h1c");
    h.tick();
    assert_eq!(h.review(1).basis.unwrap().source, ReviewSource::Inherited);
    assert_eq!(h.reviewer.requests().len(), 1);
}

/// 通したあとは、前の差し戻しを引き継がない。
#[test]
fn a_pass_drops_the_carried_decline() {
    let h = declined();
    h.label(1, &["hold"]);
    h.reviewer.accept(1);
    h.body(1, "言い直し");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Held);
    h.body(1, "");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 3);
}

/// `secs` 秒の間隔のあとに、読み直すことを確かめる。
fn retried_after(h: &Harness, secs: i64) {
    let read = h.reviewer.requests().len();
    // `tick` は時計を30秒進める。
    h.wait(secs - 60);
    h.tick();
    assert_eq!(h.reviewer.requests().len(), read, "{secs} 秒より前");
    h.tick();
    assert_eq!(h.reviewer.requests().len(), read + 1, "{secs} 秒たった");
}

#[test]
fn repeated_failures_stretch_the_retry_up_to_an_hour_and_a_success_resets_it() {
    let h = reviewing(false);
    h.open_pr(1);
    h.reviewer.fail(Some("落ちた"));
    h.tick();
    for secs in [600, 1200, 2400, 3600, 3600] {
        retried_after(&h, secs);
    }
    h.reviewer.fail(None);
    h.reviewer.reject(1, REASON);
    retried_after(&h, 3600);
    assert_eq!(h.review(1).state, PrReviewState::Declined);

    h.reviewer.fail(Some("また落ちた"));
    set_diff(&h, "+fixed");
    h.push(1, "h1b");
    h.tick();
    retried_after(&h, 600);
}
