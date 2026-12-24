//! レビューを通してキューに入れたあとに、待たせる・push・Draft に戻す、があったときの試験
//! （[`super::super::withdraw`]）。GitHub の自動マージは、`auto-merge.yml` が Ready で有効にしたものとして
//! `auto_merge` を手で立てる。

use deck_api::{LinkOrigin, TrackLink};

use super::*;

pub(super) fn track(h: &Harness, id: &str, pr: Option<u32>, column: Column) {
    let now = h.service.clock.now();
    let track = Track {
        id: TrackId(id.into()),
        project: project(),
        title: format!("Track {id}"),
        column,
        priority: None,
        tags: vec![],
        links: pr
            .map(|number| TrackLink {
                item: TrackItem::Pr(item(number)),
                origin: LinkOrigin::Auto,
            })
            .into_iter()
            .collect(),
        created_at: now,
        updated_at: now,
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    };
    record(h, track);
}

fn record(h: &Harness, track: Track) {
    let mut inner = lock(&h.service.inner);
    let now = h.service.clock.now();
    h.service
        .record(&mut inner, now, DeckEvent::TrackUpdated(track))
        .unwrap();
}

/// Track `id` を Done の列にする（PR のない Track は、これで終わる）。
pub(super) fn finish_track(h: &Harness, id: &str) {
    let mut track = tracks(h).into_iter().find(|t| t.id.0 == id).unwrap();
    track.column = Column::Done;
    record(h, track);
}

/// 「待たせる」を選んだときと同じ道（`overlap_watch.rs` の `hold_later`）で、`later` を待たせる。
pub(super) fn hold(h: &Harness, later: &str, earlier: &str) {
    h.service
        .hold_track_after(
            &TrackId(later.into()),
            &TrackId(earlier.into()),
            "続ける",
            &h.key(),
        )
        .unwrap();
}

/// PR 1 をレビューに通してキューに入れ、自動マージが有効になったところ。
pub(super) fn queued() -> Harness {
    queued_with(false)
}

pub(super) fn queued_with(drafts: bool) -> Harness {
    let h = reviewing(drafts);
    h.open_pr(1);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert_eq!(h.writes(), ["label #1 queue"]);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h
}

pub(super) fn diff(h: &Harness, text: &str) {
    let mut repo = h.github.repo.lock().unwrap();
    repo.diffs.insert(1, Some(text.into()));
}

/// PR 1 の今の（キューのラベルが付いているか, 検査が通れば merge されるか）。Draft は自動マージが有効でも
/// merge されない。
pub(super) fn live(h: &Harness) -> (bool, bool) {
    let repo = h.github.repo.lock().unwrap();
    let pr = &repo.prs[&1];
    let queued = pr.labels.iter().any(|l| l == "queue");
    (queued, pr.auto_merge && pr.state == PrState::Open)
}

pub(super) fn has(h: &Harness, name: &str) -> bool {
    h.github.repo.lock().unwrap().prs[&1]
        .labels
        .iter()
        .any(|l| l == name)
}

/// PR 1 のラベル `name` だけを外す。
pub(super) fn unlabel(h: &Harness, name: &str) {
    set_pr(h, 1, |pr| pr.labels.retain(|l| l != name));
}

pub(super) const STOPPED: (bool, bool) = (false, false);

#[test]
fn a_queued_pr_told_to_wait_leaves_and_comes_back_when_the_earlier_track_ends() {
    let h = queued();
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    h.tick();
    assert_eq!(live(&h), (true, true), "待たせるまでは何もしない");

    hold(&h, "b", "a");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.entry(1).state, MergeQueueState::Removed);
    let held = h.review(1);
    assert_eq!(held.state, PrReviewState::Held);
    assert!(
        held.judgment.as_deref().unwrap().contains("Track a"),
        "{held:?}"
    );
    // 待っているあいだは、書き直しも読み直しもしない。
    let writes = h.writes();
    h.tick();
    assert_eq!(h.writes(), writes);

    // 先の Track が終わったら、読み直さずにキューへ戻す（ラベルで自動マージが有効になり直す）。
    finish_track(&h, "a");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    assert_eq!(h.writes().last().unwrap(), "label #1 queue");
    assert_eq!(h.reviewer.requests().len(), 1);
}

#[test]
fn a_push_with_other_changes_leaves_the_queue_and_is_read_again() {
    let h = queued();
    h.reviewer.reject(1, "足した行が壊れている");
    diff(&h, "+another change");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 2, "新しい head を読み直す");
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.entry(1).state, MergeQueueState::Removed);

    // 直して通れば、もう一度入れる。
    h.reviewer.accept(1);
    diff(&h, "+fixed change");
    h.push(1, "h1c");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert_eq!(h.entry(1).head_sha, "h1c");
    assert!(live(&h).0);
}

#[test]
fn a_push_that_only_takes_in_develop_stays_in_the_queue() {
    let h = queued();
    h.push(1, "h1b");
    h.tick();
    h.tick();
    assert_eq!(live(&h), (true, true));
    assert_eq!(h.writes(), ["label #1 queue"]);
    let entry = h.entry(1);
    assert_eq!(
        (entry.state, entry.head_sha.as_str()),
        (MergeQueueState::Waiting, "h1b")
    );
    assert_eq!(h.reviewer.requests().len(), 1);
    assert_eq!(h.review(1).head_sha, "h1b", "次の回から差分を読み直さない");
}

#[test]
fn a_pr_put_back_to_draft_leaves_and_is_not_made_ready_by_deck() {
    let h = queued_with(true);
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.entry(1).state, MergeQueueState::Removed);
    assert_eq!(h.review(1).state, PrReviewState::Held);
    h.wait(super::super::review::DRAFT_QUIET_SECS);
    h.tick();
    assert!(
        !h.writes().iter().any(|w| w.starts_with("ready")),
        "書き手が戻した Draft を Deck が Ready にしない: {:?}",
        h.writes()
    );

    // 書き手が Ready にすれば、読み直さずに入れる。
    set_pr(&h, 1, |pr| pr.state = PrState::Open);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert!(live(&h).0);
    assert_eq!(h.reviewer.requests().len(), 1);
}

#[test]
fn a_hold_label_on_a_queued_pr_takes_it_out_until_it_is_removed() {
    let h = queued();
    h.label(1, &["queue", "hold"]);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.review(1).state, PrReviewState::Held);
    unlabel(&h, "hold");
    h.tick();
    assert!(live(&h).0);
    assert_eq!(h.reviewer.requests().len(), 1);
}

#[test]
fn a_pr_that_must_wait_and_got_a_push_is_read_again_and_still_waits() {
    let h = queued();
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    diff(&h, "+another change");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.reviewer.requests().len(), 2);
    let held = h.review(1);
    assert_eq!(
        (held.state, held.head_sha.as_str()),
        (PrReviewState::Held, "h1b")
    );
    finish_track(&h, "a");
    h.tick();
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    assert_eq!(h.entry(1).head_sha, "h1b");
}

#[test]
fn auto_merge_turned_on_later_is_turned_off_while_the_pr_is_withheld() {
    // 待っている PR。
    let h = queued();
    h.label(1, &["queue", "hold"]);
    h.tick();
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    // push のあと差し戻した PR。
    let h = queued();
    h.reviewer.reject(1, "直す");
    diff(&h, "+another change");
    h.push(1, "h1b");
    h.tick();
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    // Deck が入れたことのない PR も同じ。
    let h = reviewing(false);
    h.open_pr(1);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.reviewer.reject(1, "直す");
    h.tick();
    assert_eq!(live(&h), STOPPED);
}

#[test]
fn a_pr_stays_in_the_queue_until_it_is_really_a_draft() {
    let h = queued();
    let fail = |error| h.github.repo.lock().unwrap().fail_auto_merge = error;
    fail(Some(SourceError::Failed("つながらない".into())));
    h.label(1, &["queue", "hold"]);
    h.tick();
    assert_eq!(live(&h), (true, true));
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    fail(None);
    // 結果の分からない操作は、台帳の間隔をあけて送り直す。
    h.wait(300);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.entry(1).state, MergeQueueState::Removed);
}

#[test]
fn a_pr_the_user_queued_leaves_only_when_it_goes_back_to_draft() {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
    });
    h.external.lock().unwrap().insert(1);
    h.open_pr(1);
    h.enqueue(1);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    diff(&h, "+another change");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(live(&h), (true, true), "利用者が入れた件は決まりで外さない");
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.entry(1).state, MergeQueueState::Removed);
}

#[test]
fn removing_from_the_card_turns_auto_merge_off() {
    let h = queued();
    let request = MergeQueueEntryRequest {
        idempotency_key: h.key(),
    };
    h.service
        .remove_merge_queue_entry(&h.entry(1).id, request)
        .unwrap();
    assert_eq!(live(&h), STOPPED);
    assert!(has(&h, "merge:held"), "遅れて動くワークフローも止める");
    // 外したあとに利用者が自分で有効にした自動マージには、手を出さない。
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.tick();
    assert_eq!(live(&h), (false, true));
}

#[test]
fn a_fixed_conflict_does_not_bring_back_auto_merge_while_the_pr_waits() {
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
    assert!(has(&h, "merge:conflict") && !live(&h).1);
    // 衝突を直した push と一緒に待たせる。
    h.label(1, &["queue", "merge:conflict"]);
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    diff(&h, "+another change");
    h.push(1, "h1b");
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.tick();
    h.tick();
    assert_eq!(live(&h), STOPPED);
    // 先が終わってキューに戻ったら、衝突のラベルも片付ける。
    finish_track(&h, "a");
    h.tick();
    h.tick();
    assert_eq!(live(&h), (true, true));
    assert_eq!(h.writes().last().unwrap(), "unlabel #1 merge:conflict");
}

/// PR 1 の差分の置き場所だけを変える。
fn moved_diff(line: u32, near: &str) -> String {
    format!(
        "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n\
         @@ -{line},2 +{line},3 @@ fn {near}() {{\n {near}\n+    return;\n }}\n"
    )
}

#[test]
fn a_change_is_still_seen_after_a_withdrawal_that_failed_once() {
    let h = queued();
    h.reviewer.reject(1, "直す");
    let fail = |error| h.github.repo.lock().unwrap().fail_auto_merge = error;
    fail(Some(SourceError::Failed("つながらない".into())));
    diff(&h, "+another change");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(live(&h), (true, true));
    fail(None);
    // 結果の分からない操作は、台帳の間隔をあけて送り直す。
    h.wait(300);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.reviewer.requests().len(), 2, "新しい head を読む");
    assert_eq!(h.review(1).state, PrReviewState::Declined);
}

#[test]
fn a_push_to_a_pr_put_back_to_draft_does_not_make_it_ready() {
    let h = queued_with(true);
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    h.tick();
    diff(&h, "+another change");
    h.push(1, "h1b");
    for _ in 0..3 {
        h.wait(super::super::review::DRAFT_QUIET_SECS);
        h.tick();
    }
    assert_eq!(live(&h), STOPPED);
    assert!(
        !h.writes().iter().any(|w| w.starts_with("ready")),
        "{:?}",
        h.writes()
    );
}

#[test]
fn a_pr_that_took_in_develop_and_then_waited_comes_back() {
    let h = queued();
    h.push(1, "h1b");
    h.tick();
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    finish_track(&h, "a");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    assert_eq!(h.reviewer.requests().len(), 1, "同じ変更は読み直さない");
}

#[test]
fn the_same_lines_in_another_place_are_read_again() {
    let h = reviewing(false);
    h.open_pr(1);
    diff(&h, &moved_diff(10, "a"));
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 1);
    diff(&h, &moved_diff(50, "b"));
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 2);
}

#[test]
fn the_held_label_goes_on_before_auto_merge_is_turned_off() {
    // `auto-merge.yml` は動く直前にこの印を見る。逆の順だと、外したすぐあとに有効にし直しうる。
    let h = queued();
    h.label(1, &["queue", "hold"]);
    h.tick();
    assert_eq!(
        h.writes()[1..],
        [
            "label #1 merge:held",
            "auto-merge #1 off",
            "unlabel #1 queue"
        ]
    );
    assert!(has(&h, "merge:held"));
}

#[test]
fn coming_back_takes_the_held_label_off_after_the_queue_label_is_on() {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.label(1, &["queue", "hold"]);
    h.tick();
    unlabel(&h, "hold");
    h.tick();
    assert!(has(&h, "queue") && has(&h, "merge:held"));
    h.tick();
    // 外したことで `auto-merge.yml` が有効にする。
    assert_eq!(h.writes().last().unwrap(), "unlabel #1 merge:held");
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    let writes = h.writes();
    h.wait(600);
    h.tick();
    assert_eq!(h.writes(), writes);
}

#[test]
fn deck_turns_auto_merge_on_when_the_workflow_did_not() {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.label(1, &["queue", "hold"]);
    h.tick();
    unlabel(&h, "hold");
    h.tick();
    h.tick();
    assert_eq!(live(&h), (true, false));
    h.wait(30);
    h.tick();
    assert_eq!(live(&h), (true, false), "ワークフローを待つ");
    h.wait(120);
    h.tick();
    assert_eq!(live(&h), (true, true));
    // そのあと人が外した自動マージは、付け直さない。
    set_pr(&h, 1, |pr| pr.auto_merge = false);
    h.wait(600);
    h.tick();
    assert_eq!(live(&h), (true, false));
}

/// 待たせた PR 1 を、先の PR が入って衝突したままキューに戻したところ。
fn returned_with_a_conflict(catch_up: bool) -> Harness {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.catch_up = catch_up;
    });
    h.open_pr(1);
    h.tick();
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
    finish_track(&h, "a");
    for _ in 0..4 {
        h.wait(120);
        h.tick();
    }
    assert_eq!(live(&h), (true, false));
    h
}

#[test]
fn a_pr_that_comes_back_with_a_conflict_is_told_and_goes_on_when_fixed() {
    let h = returned_with_a_conflict(true);
    assert!(has(&h, "merge:conflict"));
    assert_eq!(h.service.merge_conflict_notices().len(), 1);
    // 両方の行を残す直し方で、差分は同じ。
    h.push(1, "h1b");
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.tick();
    h.tick();
    assert_eq!(live(&h), (true, true));
    assert!(!has(&h, "merge:conflict") && !has(&h, "merge:held"));
    assert_eq!(h.reviewer.requests().len(), 1);
}

#[test]
fn without_catch_up_a_conflicted_pr_keeps_the_label_until_it_is_fixed() {
    let h = returned_with_a_conflict(false);
    assert!(has(&h, "merge:held") && !has(&h, "merge:conflict"));
    h.push(1, "h1b");
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.tick();
    assert!(!has(&h, "merge:held"));
}

#[test]
fn a_pr_that_goes_back_to_the_passed_head_comes_back() {
    let h = queued();
    h.reviewer.reject(1, "直す");
    diff(&h, "+another change");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    diff(&h, "+change");
    h.push(1, "h1");
    h.tick();
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    assert_eq!(h.reviewer.requests().len(), 2, "通した変更は読み直さない");
}

#[test]
fn a_push_whose_diff_cannot_be_read_leaves_the_queue() {
    let h = queued();
    let repo = &h.github.repo;
    repo.lock().unwrap().diffs.insert(1, None);
    h.push(1, "h1b");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert_eq!(h.review(1).state, PrReviewState::Declined);
}

#[test]
fn withheld_prs_are_watched_even_if_another_pr_fails() {
    let h = queued_with(true);
    h.label(1, &["queue", "hold"]);
    h.tick();
    h.open_pr(2);
    set_pr(&h, 2, |pr| pr.state = PrState::Draft);
    h.github.repo.lock().unwrap().fail_ready.insert(2);
    h.tick();
    h.wait(super::super::review::DRAFT_QUIET_SECS);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.tick();
    assert!(h.writes().contains(&"ready #2".into()));
    assert_eq!(live(&h), STOPPED);
}

#[test]
fn a_withheld_pr_is_not_caught_up() {
    let h = harness_with(|c| {
        c.auto_enqueue = true;
        c.agent_review = true;
        c.catch_up = true;
    });
    h.open_pr(1);
    h.tick();
    h.label(1, &["queue", "hold"]);
    h.tick();
    unlabel(&h, "hold");
    h.label(1, &["merge:held"]);
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Behind;
    });
    h.tick();
    assert!(
        !h.writes().iter().any(|w| w.starts_with("update")),
        "{:?}",
        h.writes()
    );
}

#[test]
fn a_label_that_was_removed_although_github_said_it_failed_is_not_a_removal_by_a_person() {
    // 待つ理由が、次の回までに消えたときと、残っているとき。
    for ends_first in [true, false] {
        let h = queued();
        track(&h, "a", None, Column::InProgress);
        track(&h, "b", Some(1), Column::InProgress);
        hold(&h, "b", "a");
        h.github.repo.lock().unwrap().fail_label = Some("queue".into());
        h.tick();
        h.github.repo.lock().unwrap().fail_label = None;
        unlabel(&h, "queue");
        if ends_first {
            finish_track(&h, "a");
        }
        h.tick();
        if !ends_first {
            assert_eq!(h.entry(1).state, MergeQueueState::Removed);
            finish_track(&h, "a");
        }
        h.tick();
        assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
        assert!(has(&h, "queue"));
    }
}

#[test]
fn a_pr_only_the_user_queued_keeps_the_auto_merge_the_user_turned_on() {
    let h = reviewing(false);
    h.open_pr(1);
    h.reviewer.reject(1, "直す");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    // 差し戻しを見た上で利用者が入れ、あとでキューのラベルだけを GitHub で外した。
    h.enqueue(1);
    h.label(1, &[]);
    h.tick();
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.tick();
    h.tick();
    assert_eq!(live(&h), (false, true));
}

#[test]
fn a_withdrawal_that_stopped_halfway_is_finished_next_time() {
    let h = queued();
    let fail = |label: Option<&str>| {
        h.github.repo.lock().unwrap().fail_label = label.map(str::to_owned);
    };
    // 自動マージは外せたが、キューのラベルを外せなかった。
    fail(Some("queue"));
    diff(&h, "+another change");
    h.push(1, "h1b");
    h.tick();
    assert_eq!(live(&h), (true, false), "merge はもうされない");
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    fail(None);
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 2);
    assert_eq!(h.entry(1).head_sha, "h1b");
    assert!(live(&h).0);
    // 続けて待つ理由がなくなっていても、外し終えてから入れ直す。
    fail(Some("queue"));
    h.label(1, &["queue", "hold"]);
    h.tick();
    unlabel(&h, "hold");
    fail(None);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert!(live(&h).0);
}

/// 初めて入れる Draft の PR 1 が、あと1回で読まれて Ready になるところ。
fn quiet_draft() -> Harness {
    let h = reviewing(true);
    h.open_pr(1);
    set_pr(&h, 1, |pr| {
        pr.state = PrState::Draft;
        pr.branch_state = BranchState::Blocked;
    });
    h.tick();
    h.wait(super::super::review::DRAFT_QUIET_SECS);
    h
}

#[test]
fn a_draft_made_ready_is_held_until_its_entry_exists() {
    let h = quiet_draft();
    h.github.repo.lock().unwrap().fail_label = Some("queue".into());
    h.tick();
    assert!(h.writes().contains(&"ready #1".into()), "{:?}", h.writes());
    assert!(has(&h, "merge:held") && !has(&h, "queue"));
    h.github.repo.lock().unwrap().fail_label = None;
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    h.tick();
    assert!(has(&h, "queue") && !has(&h, "merge:held"));
    assert_eq!(h.reviewer.requests().len(), 1);
}

#[test]
fn a_push_while_deck_makes_a_draft_ready_does_not_merge_unread() {
    // Ready が効いたのに失敗と返ったときと、Ready と同時に push があったとき。
    for fails in [true, false] {
        let h = quiet_draft();
        {
            let mut repo = h.github.repo.lock().unwrap();
            repo.ready_then_fail = fails;
            repo.push_on_ready = Some("h1b".into());
        }
        h.tick();
        assert!(has(&h, "merge:held"));
        // 印を見ない前の版のワークフローが有効にした。
        set_pr(&h, 1, |pr| pr.auto_merge = true);
        diff(&h, "+another change");
        h.reviewer.reject(1, "直す");
        h.tick();
        assert_eq!(h.review(1).state, PrReviewState::Declined);
        assert_eq!(live(&h), STOPPED, "fails={fails}");
        assert!(has(&h, "merge:held"));
    }
}

#[test]
fn a_return_that_failed_once_is_tried_again() {
    for push in [false, true] {
        let h = queued();
        h.label(1, &["queue", "hold"]);
        h.tick();
        unlabel(&h, "hold");
        h.github.repo.lock().unwrap().fail_label = Some("queue".into());
        h.tick();
        assert_eq!(h.entry(1).state, MergeQueueState::Removed);
        h.github.repo.lock().unwrap().fail_label = None;
        if push {
            diff(&h, "+another change");
            h.push(1, "h1b");
        }
        h.tick();
        assert_eq!(h.entry(1).state, MergeQueueState::Waiting, "push={push}");
    }
}

/// 決まりで見送った、入れたことのない PR も止める。見送る理由がなくなれば入れる。
#[test]
fn a_pr_held_by_the_rules_before_the_queue_does_not_merge() {
    let h = reviewing(false);
    h.open_pr(1);
    h.label(1, &["hold"]);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.tick();
    assert_eq!(live(&h), STOPPED);
    // 二重（同じ Issue を閉じる、番号の小さい PR が開いている）。
    let h = reviewing(false);
    h.external.lock().unwrap().insert(1);
    h.open_pr(1);
    h.open_pr(2);
    h.body(1, "Closes #9");
    h.body(2, "Closes #9");
    set_pr(&h, 2, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Blocked;
    });
    let on = |h: &Harness| h.github.repo.lock().unwrap().prs[&2].auto_merge;
    h.tick();
    assert_eq!(h.review(2).state, PrReviewState::Held);
    assert!(!on(&h));
    set_pr(&h, 1, |pr| pr.state = PrState::Closed);
    for _ in 0..3 {
        h.tick();
    }
    assert_eq!(h.entry(2).state, MergeQueueState::Waiting);
    assert_eq!(h.writes().last().unwrap(), "unlabel #2 merge:held");
}

#[test]
fn a_pr_that_can_merge_now_is_left_to_the_workflow_once_more() {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
    h.label(1, &["queue", "hold"]);
    h.tick();
    unlabel(&h, "hold");
    h.tick();
    h.tick();
    let before = h.writes().len();
    h.wait(300);
    h.tick();
    // もう merge できる PR に、GitHub の自動マージは付けられない。
    assert_eq!(
        h.writes()[before..],
        ["label #1 merge:held", "unlabel #1 merge:held"]
    );
}

#[test]
fn the_user_can_queue_a_pr_deck_put_back() {
    let h = queued();
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    h.enqueue(1);
    set_pr(&h, 1, |pr| {
        assert!(pr.labels.contains(&"queue".into()));
        pr.auto_merge = true;
    });
    h.tick();
    assert!(!has(&h, "merge:held"));
    assert_eq!(
        live(&h),
        (true, true),
        "利用者が入れたので、待つ決まりでは外さない"
    );
}

#[test]
fn a_draft_the_user_made_is_told_apart_after_deck_put_the_pr_back_once() {
    let h = queued_with(true);
    h.label(1, &["queue", "hold"]);
    h.tick();
    unlabel(&h, "hold");
    h.tick();
    assert!(live(&h).0);
    // 入れ直した PR に印は残らないので、人が戻した Draft は人のものとして扱う。
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    let ready = |h: &Harness| h.writes().iter().filter(|w| *w == "ready #1").count();
    let before = ready(&h);
    h.tick();
    h.wait(super::super::review::DRAFT_QUIET_SECS);
    h.tick();
    assert_eq!(ready(&h), before);
    assert_eq!(live(&h), STOPPED);
}

#[test]
fn deck_does_not_turn_auto_merge_on_while_the_author_holds_the_pr() {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    h.label(1, &["queue", "hold"]);
    h.tick();
    // 保留のまま利用者が入れても、`hold` が付いているあいだは有効にしない。
    h.enqueue(1);
    for _ in 0..3 {
        h.tick();
        h.wait(300);
    }
    assert_eq!(live(&h), (true, false));
    unlabel(&h, "hold");
    h.tick();
    assert!(!has(&h, "merge:held"));
}

/// [`Harness::tick`] のあと、その回の書き込みで動く `auto-merge.yml` をまねる。
pub(super) fn tick_with_workflow(h: &Harness) {
    let from = h.writes().len();
    h.tick();
    for event in &h.writes()[from..] {
        set_pr(h, 1, |pr| {
            let held = pr.labels.iter().any(|l| l == "hold" || l == "merge:held");
            match event.as_str() {
                _ if pr.branch_state == BranchState::Conflicted => {}
                "label #1 merge:held" => pr.auto_merge &= !held,
                "unlabel #1 merge:held" | "ready #1" if !held => pr.auto_merge = true,
                _ => {}
            }
        });
    }
}

/// 検査を待っている PR 1 を、待たせるか（`push` なら）中身の変わる push をしたところ。
pub(super) fn about_to_withdraw(push: bool) -> Harness {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    if push {
        diff(&h, "+another change");
        h.push(1, "h1b");
    } else {
        track(&h, "a", None, Column::InProgress);
        track(&h, "b", Some(1), Column::InProgress);
        hold(&h, "b", "a");
    }
    h
}

#[test]
fn a_withdrawal_that_failed_keeps_the_held_label_in_the_same_round() {
    for push in [false, true] {
        // 自動マージを外せない。
        let h = about_to_withdraw(push);
        h.reviewer.reject(1, "直す");
        h.github.repo.lock().unwrap().fail_auto_merge =
            Some(SourceError::Failed("回数の上限".into()));
        for _ in 0..3 {
            tick_with_workflow(&h);
            assert!(has(&h, "merge:held"), "push={push}");
        }
        assert_eq!(live(&h), STOPPED, "ワークフローが外す。push={push}");
        // キューのラベルを外せない。
        let h = about_to_withdraw(push);
        h.github.repo.lock().unwrap().fail_label = Some("queue".into());
        tick_with_workflow(&h);
        assert!(has(&h, "merge:held") && !live(&h).1, "push={push}");
    }
}

#[test]
fn a_queue_label_removed_with_an_error_does_not_bring_auto_merge_back() {
    for push in [false, true] {
        let h = about_to_withdraw(push);
        h.reviewer.reject(1, "直す");
        h.github.repo.lock().unwrap().fail_label = Some("queue".into());
        tick_with_workflow(&h);
        h.github.repo.lock().unwrap().fail_label = None;
        unlabel(&h, "queue");
        for _ in 0..3 {
            tick_with_workflow(&h);
        }
        assert_eq!(live(&h), STOPPED, "push={push}");
        assert_eq!(h.entry(1).state, MergeQueueState::Removed);
        let reads = if push { 2 } else { 1 };
        assert_eq!(h.reviewer.requests().len(), reads, "push={push}");
    }
}

#[test]
fn a_held_label_removed_with_an_error_during_a_conflict_is_followed_up() {
    let h = about_to_withdraw(false);
    tick_with_workflow(&h);
    finish_track(&h, "a");
    tick_with_workflow(&h);
    assert!(has(&h, "queue") && has(&h, "merge:held"));
    // 印は外れたのに失敗と返り、すぐ衝突したので、ワークフローは動かなかった。
    h.github.repo.lock().unwrap().fail_label = Some("merge:held".into());
    h.tick();
    h.github.repo.lock().unwrap().fail_label = None;
    unlabel(&h, "merge:held");
    h.wait(120);
    tick_with_workflow(&h);
    assert_eq!(live(&h), (true, true));
}

#[test]
fn a_pr_removed_from_the_card_can_come_back() {
    let remove = |h: &Harness| {
        let request = MergeQueueEntryRequest {
            idempotency_key: h.key(),
        };
        let id = h.entry(1).id;
        h.service.remove_merge_queue_entry(&id, request).unwrap();
    };
    // 利用者が入れ直すときと、直した push を Deck が入れ直すとき。
    for push in [false, true] {
        let h = queued();
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
        remove(&h);
        tick_with_workflow(&h);
        assert_eq!(live(&h), STOPPED);
        if push {
            diff(&h, "+fixed");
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
fn a_pr_that_waited_once_also_comes_back_to_the_passed_head() {
    let h = about_to_withdraw(false);
    tick_with_workflow(&h);
    finish_track(&h, "a");
    tick_with_workflow(&h);
    tick_with_workflow(&h);
    assert_eq!(live(&h), (true, true));
    h.reviewer.reject(1, "直す");
    diff(&h, "+another change");
    h.push(1, "h1b");
    tick_with_workflow(&h);
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    diff(&h, "+change");
    h.push(1, "h1");
    for _ in 0..3 {
        tick_with_workflow(&h);
    }
    assert_eq!(live(&h), (true, true));
}

#[test]
fn a_withheld_pr_closed_and_reopened_is_read_again() {
    let h = about_to_withdraw(false);
    tick_with_workflow(&h);
    set_pr(&h, 1, |pr| pr.state = PrState::Closed);
    tick_with_workflow(&h);
    assert_eq!(h.review(1).state, PrReviewState::Closed);
    set_pr(&h, 1, |pr| pr.state = PrState::Open);
    finish_track(&h, "a");
    for _ in 0..3 {
        tick_with_workflow(&h);
    }
    assert_eq!(live(&h), (true, true));
}

/// 引き戻したあとに差し戻された head も、本文だけの直し（#786）で読み直して入れ直す。
#[test]
fn a_withdrawn_pr_that_was_declined_comes_back_after_a_body_fix() {
    let h = queued();
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    diff(&h, "+other");
    h.reviewer.reject(1, "説明が違う");
    h.push(1, "h1b");
    h.tick();
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(live(&h), STOPPED);
    h.body(1, "まだ違う");
    h.tick();
    assert_eq!(live(&h), STOPPED);
    assert!(has(&h, "merge:held"));
    h.reviewer.accept(1);
    h.body(1, "直した");
    h.tick();
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert!(!has(&h, "merge:held"));
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
}

/// キューの件のない PR 1 が衝突し、直って、もう merge できるところ。
pub(super) fn fixed_conflict_without_an_entry() -> Harness {
    let h = catching_up(&[1]);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
    h.tick();
    assert!(has(&h, "merge:conflict") && !live(&h).1);
    h.push(1, "h1b");
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
    h
}

fn fail_label(h: &Harness, name: Option<&str>) {
    h.github.repo.lock().unwrap().fail_label = name.map(str::to_owned);
}

/// `merge:held` の付け外しに失敗し、印だけが残ったところ。
fn stuck_with_the_held_label(h: &Harness) {
    fail_label(h, Some("merge:held"));
    h.tick();
    set_pr(h, 1, |pr| pr.labels.push("merge:held".into()));
    h.tick();
    assert!(has(h, "merge:held") && has(h, "merge:conflict"));
}

#[test]
fn a_held_label_left_after_a_fixed_conflict_is_taken_off_next_time() {
    // そのまま merge できるときと、次の回までに develop が進んで検査を待つとき。
    for next in [BranchState::Mergeable, BranchState::Blocked] {
        let h = fixed_conflict_without_an_entry();
        stuck_with_the_held_label(&h);
        fail_label(&h, None);
        set_pr(&h, 1, |pr| pr.branch_state = next);
        tick_with_workflow(&h);
        assert!(!has(&h, "merge:held"), "{next:?}");
        assert!(!has(&h, "merge:conflict"), "{next:?}");
        assert!(live(&h).1, "{next:?}");
    }
}

#[test]
fn a_held_label_that_became_a_stop_is_not_taken_off() {
    // 付け外しに失敗した印のある PR を、Deck が待たせた。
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
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
    h.wait(120);
    stuck_with_the_held_label(&h);
    fail_label(&h, None);
    track(&h, "a", None, Column::InProgress);
    track(&h, "b", Some(1), Column::InProgress);
    hold(&h, "b", "a");
    for _ in 0..4 {
        h.wait(120);
        tick_with_workflow(&h);
        assert_eq!(live(&h), STOPPED);
        assert!(has(&h, "merge:held"));
    }
    // Draft に戻った PR の印も、Ready にする前に付ける印と同じなので残す。
    let h = fixed_conflict_without_an_entry();
    stuck_with_the_held_label(&h);
    fail_label(&h, None);
    set_pr(&h, 1, |pr| pr.state = PrState::Draft);
    h.tick();
    set_pr(&h, 1, |pr| pr.state = PrState::Open);
    h.tick();
    assert!(has(&h, "merge:held"));
    // 人が付けた印にも、手を出さない。
    let h = fixed_conflict_without_an_entry();
    set_pr(&h, 1, |pr| pr.labels.push("merge:held".into()));
    h.tick();
    assert!(has(&h, "merge:held"));
}

/// 自動マージを有効にするのを頼んだ回数。
pub(super) fn asked(h: &Harness) -> usize {
    let writes = h.writes();
    writes.iter().filter(|w| *w == "auto-merge #1 on").count()
}

/// 自動マージを許していないリポジトリで、キューに戻った PR 1 と、衝突の解けた PR 1。どちらも検査を待つ。
fn refused() -> [Harness; 2] {
    let returned = queued();
    set_pr(&returned, 1, |pr| pr.branch_state = BranchState::Blocked);
    returned.label(1, &["queue", "hold"]);
    returned.tick();
    unlabel(&returned, "hold");
    returned.tick();
    returned.tick();
    assert!(has(&returned, "queue") && !has(&returned, "merge:held"));
    let fixed = fixed_conflict_without_an_entry();
    let both = [returned, fixed];
    for h in &both {
        set_pr(h, 1, |pr| pr.branch_state = BranchState::Blocked);
        h.github.repo.lock().unwrap().fail_auto_merge =
            Some(SourceError::Refused("Auto merge is not allowed".into()));
    }
    both
}

#[test]
fn a_repo_that_does_not_allow_auto_merge_is_asked_less_and_less() {
    for h in refused() {
        // 30秒ごとに2時間。
        let mut counts = Vec::new();
        for _ in 0..4 {
            for _ in 0..60 {
                h.tick();
            }
            counts.push(asked(&h));
        }
        assert!((3..=5).contains(&counts[0]), "{counts:?}");
        assert!(counts[3] <= 7, "{counts:?}");
        assert!(counts[3] > counts[1], "やめはしない: {counts:?}");
        // 許せば、頼み直したときに有効になる。
        h.github.repo.lock().unwrap().fail_auto_merge = None;
        h.wait(3600);
        h.tick();
        assert!(live(&h).1);
    }
}

#[test]
fn a_refused_pr_still_merges_soon_after_its_checks_pass() {
    for h in refused() {
        for _ in 0..100 {
            h.tick();
        }
        let before = h.writes().len();
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Mergeable);
        h.wait(120);
        h.tick();
        // ワークフローは、もう merge できる PR をその場で merge する。
        assert_eq!(
            h.writes()[before..][..2],
            ["label #1 merge:held", "unlabel #1 merge:held"]
        );
    }
}

/// PR 1 に、開いている PR の一覧を読んだあとで push があった回の、印を外す所と衝突の解けた所だけを動かす。
fn push_after_the_list(h: &Harness, sha: &str) {
    let queue = h.service.merge_queue.get().unwrap();
    let config = &queue.repos[0];
    let mut open = queue.github.open_prs(&config.repo, &config.base).unwrap();
    h.push(1, sha);
    h.service
        .release_returned(queue, config, &mut open, &[])
        .unwrap();
    h.service
        .restore_resolved(queue, config, &open, &[])
        .unwrap();
}

#[test]
fn a_head_pushed_after_the_list_is_not_let_in() {
    // キューに戻した PR。印を外す前と、外したあとに Deck が有効にするとき。自動マージが有効なままのときも。
    for (released, auto) in [(false, false), (false, true), (true, false)] {
        for state in [BranchState::Blocked, BranchState::Mergeable] {
            let h = queued();
            set_pr(&h, 1, |pr| pr.branch_state = state);
            h.label(1, &["queue", "hold"]);
            h.tick();
            unlabel(&h, "hold");
            h.tick();
            assert!(has(&h, "queue") && has(&h, "merge:held"));
            if released {
                h.tick();
                assert!(!has(&h, "merge:held"));
                h.wait(120);
            }
            set_pr(&h, 1, |pr| pr.auto_merge = auto);
            let before = h.writes();
            diff(&h, "+another change");
            push_after_the_list(&h, "h1b");
            assert_eq!(h.writes(), before, "{released} {auto} {state:?}");
            // 次の回に、新しい head を読む。
            h.reviewer.reject(1, "直す");
            h.tick();
            assert_eq!(live(&h), STOPPED);
            assert!(has(&h, "merge:held"));
        }
    }
    // 衝突の解けた PR。
    let h = fixed_conflict_without_an_entry();
    let before = h.writes();
    push_after_the_list(&h, "h1c");
    assert_eq!(h.writes(), before);
    h.tick();
    assert!(!has(&h, "merge:conflict"));
}

// ---- 追いつかせで位置だけが動いた PR（#855） ----

/// レビューを通してキューに入れた PR 1 が古くなり、Deck が「Update branch」を頼んだところ。
fn caught_up(fail: Option<SourceError>) -> Harness {
    let h = harness_with(|config| {
        config.auto_enqueue = true;
        config.agent_review = true;
        config.catch_up = true;
    });
    h.open_pr(1);
    diff(&h, &moved_diff(10, "a"));
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    h.github.repo.lock().unwrap().fail_update = fail;
    set_pr(&h, 1, |pr| {
        pr.auto_merge = true;
        pr.branch_state = BranchState::Behind;
    });
    h.tick();
    assert_eq!(updates(&h), ["update #1 h1"]);
    h.github
        .repo
        .lock()
        .unwrap()
        .descendants
        .insert(("d9".into(), "develop".into()));
    h
}

/// PR 1 の head が、`parents` を親に持つコミット `sha` になる。差分は `line` 行目に動く。
fn taken_in(h: &Harness, sha: &str, parents: &[&str], committer: Option<&str>, line: u32) {
    let commit = deck_sources::PrCommit {
        sha: sha.into(),
        parents: parents.iter().map(|p| p.to_string()).collect(),
        author: Some("deck-user".into()),
        committer: committer.map(str::to_owned),
        committed_at: h.service.clock.now(),
    };
    let mut repo = h.github.repo.lock().unwrap();
    repo.commits.entry(1).or_default().push(commit);
    drop(repo);
    diff(h, &moved_diff(line, &format!("near{line}")));
    h.push(1, sha);
    set_pr(h, 1, |pr| pr.branch_state = BranchState::Blocked);
}

const GITHUB: Option<&str> = Some(deck_sources::WEB_FLOW);

#[test]
fn a_catch_up_by_deck_that_only_moves_the_change_stays_in_the_queue() {
    // 頼んだ結果が分からなくても、できたコミットで確かめられれば同じ。
    for unknown in [false, true] {
        let h = caught_up(unknown.then(|| SourceError::Failed("時間切れ".into())));
        h.github.repo.lock().unwrap().fail_update = None;
        taken_in(&h, "h1+", &["h1", "d9"], GITHUB, 50);
        h.tick();
        assert_eq!(live(&h), (true, true), "unknown={unknown}");
        assert_eq!(h.review(1).head_sha, "h1+");
        assert_eq!(h.entry(1).state, MergeQueueState::Waiting);

        // 続けて古くなっても、前の取り込みの続きとして引き継ぐ。
        h.wait(super::super::catch_up::GRACE_SECS);
        set_pr(&h, 1, |pr| pr.branch_state = BranchState::Behind);
        h.tick();
        assert_eq!(updates(&h).last().unwrap(), "update #1 h1+");
        taken_in(&h, "h1++", &["h1+", "d9"], GITHUB, 90);
        h.tick();
        assert_eq!(live(&h), (true, true), "unknown={unknown}");
        assert_eq!(h.review(1).head_sha, "h1++");
        assert_eq!(h.reviewer.requests().len(), 1, "AI は呼ばない");
        assert!(!has(&h, "merge:held"));
    }
}

#[test]
fn a_moved_change_is_read_again_unless_deck_asked_github_for_the_merge() {
    type Case = (&'static str, fn(&Harness));
    let cases: [Case; 10] = [
        ("手元で取り込んだ", |h| {
            taken_in(h, "h1b", &["h1", "d9"], Some("deck-user"), 50)
        }),
        ("署名を確かめられない", |h| {
            taken_in(h, "h1b", &["h1", "d9"], None, 50)
        }),
        ("取り込みでないコミット", |h| {
            taken_in(h, "h1b", &["h1"], GITHUB, 50)
        }),
        ("頼んだ head が親でない", |h| {
            taken_in(h, "h1b", &["h0", "d9"], GITHUB, 50)
        }),
        ("merge 先にないコミットを取り込んだ", |h| {
            taken_in(h, "h1b", &["h1", "x9"], GITHUB, 50)
        }),
        ("取り込みのあとに push した", |h| {
            taken_in(h, "h1+", &["h1", "d9"], GITHUB, 50);
            taken_in(h, "h1b", &["h1+"], GITHUB, 50);
        }),
        (
            "画面で衝突を直して、変えた行が変わった",
            |h| {
                taken_in(h, "h1b", &["h1", "d9"], GITHUB, 50);
                diff(h, &moved_diff(50, "b").replace("return;", "panic!();"));
            },
        ),
        ("題も直した", |h| {
            taken_in(h, "h1b", &["h1", "d9"], GITHUB, 50);
            set_pr(h, 1, |pr| pr.title = "別の題".into());
        }),
        (
            "頼んでから時間がたってできた（画面で衝突を直したかもしれない）",
            |h| {
                h.wait(120);
                taken_in(h, "h1b", &["h1", "d9"], GITHUB, 50);
            },
        ),
        ("取り込んだコミットを読めない", |h| {
            taken_in(h, "h1b", &["h1", "d9"], GITHUB, 50);
            let mut repo = h.github.repo.lock().unwrap();
            repo.fail_contains = Some(SourceError::Failed("時間切れ".into()));
        }),
    ];
    for (name, push) in cases {
        let h = caught_up(None);
        push(&h);
        h.tick();
        assert_eq!(h.reviewer.requests().len(), 2, "{name}");
    }

    // Deck の頼みが届いていない・断られたときは、同じ形のコミットでも読み直す。
    for error in [
        SourceError::Refused("HTTP 422".into()),
        SourceError::Unavailable("error connecting to api.github.com".into()),
    ] {
        let h = caught_up(Some(error.clone()));
        taken_in(&h, "h1b", &["h1", "d9"], GITHUB, 50);
        h.tick();
        assert_eq!(h.reviewer.requests().len(), 2, "{error}");
    }

    // 再起動のあとは、何を頼んだかも何を通したかも覚えていないので、読み直す。
    let h = caught_up(None);
    taken_in(&h, "h1+", &["h1", "d9"], GITHUB, 50);
    super::ledger::restart(&h);
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 2);
}

/// 「Update branch」の結果が分からないまま衝突し、人が GitHub の画面で直した。できるコミットは、Deck の
/// 取り込みと同じ形で、同じ行を別の場所へ移していても、変えた行は同じになる。
#[test]
fn a_conflict_resolved_on_the_web_after_an_unknown_catch_up_is_read_again() {
    let h = caught_up(Some(SourceError::Failed("時間切れ".into())));
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Conflicted);
    h.wait(super::super::catch_up::RESCAN_SECS);
    h.tick();
    assert!(has(&h, "merge:conflict"), "{:?}", h.writes());
    h.reviewer.reject(1, "確認の行が、守る対象から外れた");
    taken_in(&h, "h1w", &["h1", "d9"], GITHUB, 50);
    // 衝突を見たことだけでも読み直す（時刻が頼んだすぐあとでも）。
    let asked = h.service.clock.now().unix_secs() - super::super::catch_up::RESCAN_SECS - 30;
    let mut repo = h.github.repo.lock().unwrap();
    repo.commits.get_mut(&1).unwrap()[0].committed_at = Timestamp::from_unix_secs(asked).unwrap();
    drop(repo);
    h.tick();
    h.tick();
    assert_eq!(h.reviewer.requests().len(), 2);
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(live(&h), STOPPED);
}

// ---- 書き込みの直前の push（#1186） ----

/// PR 1 の、書き込み `write` が届く直前に、読んでいない変更が push される。
fn push_just_before(h: &Harness, write: &str) {
    diff(h, "+another change");
    h.reviewer.reject(1, "直す");
    h.github.repo.lock().unwrap().push_on_write = Some((write.into(), 1, "h1x".into()));
}

#[test]
fn a_push_just_before_the_held_label_comes_off_puts_it_back_at_once() {
    let h = quiet_draft();
    h.tick();
    assert!(has(&h, "queue") && has(&h, "merge:held"));
    push_just_before(&h, "unlabel #1 merge:held");
    h.tick();
    assert!(
        h.writes().contains(&"unlabel #1 merge:held".into()),
        "{:?}",
        h.writes()
    );
    assert!(has(&h, "merge:held"), "次の回を待たない: {:?}", h.writes());
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(live(&h), STOPPED);
    assert!(has(&h, "merge:held"));
}

#[test]
fn a_push_just_before_the_queue_label_is_held_at_once() {
    let h = reviewing(false);
    h.open_pr(1);
    h.github.repo.lock().unwrap().push_on_write = Some(("label #1 queue".into(), 1, "h1x".into()));
    h.tick();
    assert!(
        has(&h, "queue") && has(&h, "merge:held"),
        "{:?}",
        h.writes()
    );
    diff(&h, "+another change");
    h.reviewer.reject(1, "直す");
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Declined);
    assert_eq!(live(&h), STOPPED);
}

#[test]
fn a_push_to_a_pr_the_user_queued_is_not_held() {
    // 利用者が入れた PR は、入れたあとの push も止めない。
    let h = reviewing(false);
    h.open_pr(1);
    h.enqueue(1);
    h.label(1, &["queue", "merge:held"]);
    set_pr(&h, 1, |pr| pr.branch_state = BranchState::Blocked);
    push_just_before(&h, "unlabel #1 merge:held");
    h.tick();
    assert!(
        h.writes().contains(&"unlabel #1 merge:held".into()),
        "{:?}",
        h.writes()
    );
    assert!(!has(&h, "merge:held"));
}
