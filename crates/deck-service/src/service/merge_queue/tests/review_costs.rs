//! 独立レビューの担当を呼ぶたびに、費用の記録が1行残ることの試験（#2832）。

use super::super::review_costs::{self, ReviewCost};
use super::*;

fn kept(h: &Harness) -> Vec<ReviewCost> {
    let file = review_costs::file_beside(&h._home.path().join("review-findings.jsonl"));
    let end = Timestamp::from_unix_secs(i64::from(u32::MAX)).unwrap();
    review_costs::between(&file, Timestamp::from_unix_secs(0).unwrap(), end)
}

fn seen(h: &Harness) -> Vec<(String, u32, String, bool, Option<f64>)> {
    kept(h)
        .into_iter()
        .map(|c| (c.reviewer, c.pr, c.head, c.ok, c.cost_usd))
        .collect()
}

#[test]
fn both_reviewers_leave_a_line_even_without_a_cost() {
    let h = second_reviewing();
    pr_touching(&h, 1, "crates/s/src/q/run.rs");
    h.tick();
    assert_eq!(
        seen(&h),
        [
            ("fake".into(), 1, "h1".into(), true, None),
            ("second".into(), 1, "h1".into(), true, None),
        ]
    );
}

#[test]
fn a_failed_review_and_its_retry_are_both_kept_and_a_skip_is_not() {
    let h = reviewing(false);
    h.open_pr(1);
    h.reviewer.fail(Some("claude が失敗した"));
    h.tick();
    h.reviewer.fail(None);
    h.wait(600);
    h.tick();
    let ok: Vec<bool> = kept(&h).iter().map(|c| c.ok).collect();
    assert_eq!(ok, [false, true]);

    let h = reviewing(false);
    h.open_pr(1);
    h.reviewer.skip(Some("ログインしていない"));
    h.tick();
    assert!(kept(&h).is_empty());
}
