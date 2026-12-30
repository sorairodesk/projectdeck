//! レビューの判断に、理由と出どころが必ず残ることの試験（#302）。

use deck_api::{ReviewBasis, ReviewSource};

use super::ledger::{pause, restart};
use super::reread::declined_without_results;
use super::*;

/// PR 1 の判断の出どころ。理由があることも確かめる。
fn basis(h: &Harness) -> ReviewBasis {
    let review = h.review(1);
    let reason = review.review.unwrap_or_default();
    assert!(!reason.trim().is_empty(), "{:?}", review.state);
    review.basis.unwrap()
}

fn findings_of(id: &deck_api::PrReviewId) -> String {
    format!("review-findings.jsonl の review {id}")
}

#[test]
fn every_check_leaves_its_reason_and_name() {
    let wip = reviewing(false);
    wip.open_pr(1);
    set_pr(&wip, 1, |pr| pr.title = "WIP: まだ途中".into());
    let fork = reviewing(false);
    fork.open_pr(1);
    set_pr(&fork, 1, |pr| pr.from_fork = true);
    let large = reviewing(false);
    large.open_pr(1);
    large.github.repo.lock().unwrap().diffs.insert(1, None);
    for (h, name) in [
        (wip, "書きかけの印と秘密の形"),
        (fork, "fork からの PR"),
        (large, "差分の大きさ"),
        (declined_without_results(false), "Issue の完了の条件"),
    ] {
        h.tick();
        assert_eq!(h.review(1).state, PrReviewState::Declined, "{name}");
        let basis = basis(&h);
        assert_eq!(basis.source, ReviewSource::Check, "{name}");
        assert_eq!(basis.evidence, format!("決まった検査：{name}"));
        assert!(basis.reviewers.is_empty(), "{name}");
    }
}

#[test]
fn the_reviewer_and_the_record_are_kept_through_an_inherited_pass() {
    let h = reviewing(false);
    h.open_pr(1);
    h.reviewer.reject(1, "直す");
    h.tick();
    let declined = h.review(1);
    assert_eq!(
        basis(&h),
        ReviewBasis {
            source: ReviewSource::Ai,
            reviewers: vec!["fake".into()],
            evidence: findings_of(&declined.id),
        }
    );
    // 直して通し、待たせたまま develop を2回取り込む。2回目も、実際に読んだ記録を指す。
    h.reviewer.accept(1);
    h.label(1, &["hold"]);
    h.github
        .repo
        .lock()
        .unwrap()
        .diffs
        .insert(1, Some("+b".into()));
    h.push(1, "h1b");
    h.tick();
    let read = h.review(1);
    assert_eq!(basis(&h).source, ReviewSource::Ai);
    for head in ["h1c", "h1d"] {
        h.push(1, head);
        h.tick();
        assert_eq!(h.review(1).head_sha, head);
        assert_eq!(
            basis(&h),
            ReviewBasis {
                source: ReviewSource::Inherited,
                reviewers: vec!["fake".into()],
                evidence: findings_of(&read.id),
            }
        );
    }
}

/// 引き継いだ判断が指すのは、同じ PR の、その head を AI が読んで通した記録。同じ head の差し戻し、引き継いだ
/// 記録、ほかの PR の記録は指さない。
#[test]
fn an_inherited_pass_points_at_the_record_that_was_read() {
    let h = reviewing(false);
    h.open_pr(1);
    h.label(1, &["hold"]);
    h.reviewer.reject(1, "本文を直す");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    h.reviewer.accept(1);
    set_pr(&h, 1, |pr| pr.body = "直した本文".into());
    h.wait(super::super::review::DRAFT_QUIET_SECS);
    h.tick();
    let read = h.review(1);
    assert_eq!(basis(&h).evidence, findings_of(&read.id));
    // ほかの PR が、同じ head をあとから読む。
    h.open_pr(2);
    set_pr(&h, 2, |pr| pr.head_sha = "h1".into());
    h.tick();
    assert_eq!(h.review(2).head_sha, "h1");
    // 別の head で引き継ぎ、前の head に戻って引き継ぎ、また進む。
    for head in ["h1b", "h1", "h1c"] {
        h.push(1, head);
        h.tick();
        assert_eq!(h.review(1).head_sha, head);
        let basis = basis(&h);
        assert_eq!(basis.evidence, findings_of(&read.id), "{head}");
    }
    assert_eq!(h.reviewer.requests().len(), 3);
}

#[test]
fn both_reviewers_are_named_and_the_one_who_decided_comes_first() {
    let h = second_reviewing();
    pr_touching(&h, 1, "crates/s/src/q/run.rs");
    h.tick();
    assert_eq!(basis(&h).reviewers, ["fake", "second"]);
    h.second
        .reject_as(1, KIND_NEEDS_REPRO, "落ちる\n\n再現:\nテストが失敗する");
    pr_touching(&h, 1, "crates/s/src/q/other.rs");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(basis(&h).reviewers, ["second", "fake"]);
    // 2人目の理由が空なら、読めなかったのと同じ。1人目の判断は変えない。
    h.second.pass_with(1, " \n");
    pr_touching(&h, 1, "crates/s/src/q/third.rs");
    h.push(1, "h1c");
    h.tick();
    assert_eq!(basis(&h).reviewers, ["fake"]);
    let text = h.review(1).review.unwrap();
    assert!(
        text.contains("別の目のレビューなし（読めなかった"),
        "{text}"
    );
}

/// 理由が空なら、合格にも差し戻しにもしない。停止中も同じ。
#[test]
fn a_verdict_without_a_reason_is_a_failed_review() {
    for paused in [false, true] {
        for pass in [true, false] {
            let case = format!("paused={paused} pass={pass}");
            let h = reviewing(false);
            h.open_pr(1);
            match pass {
                true => h.reviewer.pass_with(1, " \n"),
                false => h.reviewer.reject(1, ""),
            }
            if paused {
                pause(&h);
            }
            for _ in 0..3 {
                h.tick();
                h.wait(600);
                let review = h.review(1);
                assert_eq!(review.state, PrReviewState::Reviewing, "{case}");
                assert_eq!((&review.review, &review.basis), (&None, &None), "{case}");
                assert!(review.message.unwrap().contains("理由がない"), "{case}");
            }
            assert!(h.writes().is_empty() && findings(&h).is_empty(), "{case}");
            h.reviewer.accept(1);
            // 続けて読めないと間隔が延びるので、上限まで待つ。
            h.wait(3600);
            h.tick();
            let passed = match paused {
                true => PrReviewState::Judging,
                false => PrReviewState::Enqueued,
            };
            assert_eq!(h.review(1).state, passed, "{case}");
            assert_eq!(basis(&h).source, ReviewSource::Ai, "{case}");
        }
    }
}

/// 理由のない前の版の記録では、キューに入れず、読み直す。
#[test]
fn an_old_record_without_a_reason_is_read_again() {
    for state in [
        PrReviewState::Judging,
        PrReviewState::Held,
        PrReviewState::Declined,
    ] {
        let h = reviewing(false);
        h.open_pr(1);
        h.label(1, &["hold"]);
        h.tick();
        let mut old = h.review(1);
        old.state = state;
        (old.review, old.basis) = (Some(String::new()), None);
        h.service.save_review(&old).unwrap();
        restart(&h);
        h.label(1, &[]);
        h.reviewer.reject(1, "直す");
        h.tick();
        assert_eq!(h.reviewer.requests().len(), 2, "{state:?}");
        assert_eq!(h.review(1).state, PrReviewState::Declined, "{state:?}");
        assert_eq!(h.review(1).review.as_deref(), Some("直す"), "{state:?}");
        // 理由のある前の版の記録は、出どころがなくてもそのまま使う。
        let mut old = h.review(1);
        old.basis = None;
        h.service.save_review(&old).unwrap();
        h.tick();
        assert_eq!(h.reviewer.requests().len(), 2, "{state:?}");
    }
}

/// 理由に秘密の形が混ざっても、記録には残さない。
#[test]
fn a_secret_in_the_reason_is_masked() {
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let h = second_reviewing();
    pr_touching(&h, 1, "crates/s/src/q/run.rs");
    h.reviewer.pass_with(1, &format!("鍵 {token} を見た"));
    h.second.pass_with(1, &format!("鍵 {token} がある"));
    h.tick();
    let text = h.review(1).review.unwrap();
    assert!(!text.contains(&token) && text.contains("伏字"), "{text}");
    let lines = format!("{:?}", findings(&h));
    assert!(!lines.contains(&token) && lines.contains("伏字"), "{lines}");
    // 2人目を読めなかったときの文も。
    h.second.fail(Some(&format!("{}{token}", "あ".repeat(180))));
    pr_touching(&h, 1, "crates/s/src/q/other.rs");
    h.push(1, "h1b");
    h.tick();
    let text = h.review(1).review.unwrap();
    assert!(
        !text.contains("ghp_") && text.contains("読めなかった"),
        "{text}"
    );
}

/// 1人目の理由に秘密鍵の頭の行だけがあっても、直す点と2人目の指摘は残る。
#[test]
fn a_key_header_in_the_reason_does_not_cut_the_rest() {
    let dashes = "-".repeat(5);
    let header = format!("{dashes}BEGIN {}{dashes}", "PRIVATE KEY");
    let h = second_reviewing();
    pr_touching(&h, 1, "crates/s/src/q/run.rs");
    h.reviewer
        .pass_with(1, &format!("表に `{header}` がないが、問題ない。"));
    h.second.pass_with(1, "ほかも見た");
    h.tick();
    let text = h.review(1).review.unwrap();
    assert!(!text.contains(&header), "{text}");
    assert!(
        text.contains("問題ない。") && text.contains("ほかも見た"),
        "{text}"
    );

    // 理由に頭の行、再現に終わりの行があっても、2人目の再現つきの差し戻しは効く。
    let footer = format!("{dashes}END {}{dashes}", "PRIVATE KEY");
    let reason =
        format!("`{header}` のあとを消す。\n\n再現:\nredacted(\"{header} abc {footer}\") が落ちる");
    h.second.reject_as(1, KIND_NEEDS_REPRO, &reason);
    pr_touching(&h, 1, "crates/s/src/q/other.rs");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    let text = h.review(1).review.unwrap();
    assert!(
        text.contains("のあとを消す。") && text.contains("が落ちる"),
        "{text}"
    );
    assert!(!text.contains(&header) && !text.contains(&footer), "{text}");
}

/// 1人目の失敗、2人目を飛ばした理由、テストの案、当たった項目にも、秘密の形を残さない。
#[test]
fn a_secret_outside_the_reason_is_masked_too() {
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let h = second_reviewing();
    pr_touching(&h, 1, "crates/s/src/q/run.rs");
    h.reviewer.fail(Some(&token));
    h.tick();
    let message = h.review(1).message.unwrap();
    assert!(
        message.contains("伏字") && !message.contains(&token),
        "{message}"
    );
    h.reviewer.fail(None);
    h.reviewer.suggest_tests(1, &format!("{token} を試す"));
    h.second.skip(Some(&token));
    h.wait(600);
    h.tick();
    let text = h.review(1).review.unwrap();
    assert_eq!(text.matches("伏字").count(), 2, "{text}");
    assert!(!text.contains(&token), "{text}");
    h.second.skip(None);
    h.second.reject_as(1, &token, "直す");
    pr_touching(&h, 1, "crates/s/src/q/other.rs");
    h.push(1, "h1b");
    h.tick();
    let text = h.review(1).review.unwrap();
    assert!(
        text.contains("差し戻し相当（[伏字") && !text.contains(&token),
        "{text}"
    );
}
