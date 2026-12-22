//! レビューを通してキューに入れたあとに、待たせる・push・Draft に戻す、があったときの試験
//! （[`super::super::withdraw`]）。GitHub の自動マージは、`auto-merge.yml` が Ready で有効にしたものとして
//! `auto_merge` を手で立てる。

use deck_api::{LinkOrigin, TrackLink};

use super::*;

fn track(h: &Harness, id: &str, pr: Option<u32>, column: Column) {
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
fn finish_track(h: &Harness, id: &str) {
    let mut track = tracks(h).into_iter().find(|t| t.id.0 == id).unwrap();
    track.column = Column::Done;
    record(h, track);
}

/// 「待たせる」を選んだときと同じ道（`overlap_watch.rs` の `hold_later`）で、`later` を待たせる。
fn hold(h: &Harness, later: &str, earlier: &str) {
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
fn queued() -> Harness {
    queued_with(false)
}

fn queued_with(drafts: bool) -> Harness {
    let h = reviewing(drafts);
    h.open_pr(1);
    h.tick();
    assert_eq!(h.review(1).state, PrReviewState::Enqueued);
    assert_eq!(h.writes(), ["label #1 queue"]);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h
}

fn diff(h: &Harness, text: &str) {
    let mut repo = h.github.repo.lock().unwrap();
    repo.diffs.insert(1, Some(text.into()));
}

/// PR 1 の今の（キューのラベルが付いているか, 自動マージが有効か）。
fn live(h: &Harness) -> (bool, bool) {
    let repo = h.github.repo.lock().unwrap();
    let pr = &repo.prs[&1];
    (pr.labels.iter().any(|l| l == "queue"), pr.auto_merge)
}

const STOPPED: (bool, bool) = (false, false);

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
    h.label(1, &[]);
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
    // Deck が入れたことのない PR には、差し戻しても手を出さない（今までどおり）。
    let h = reviewing(false);
    h.open_pr(1);
    set_pr(&h, 1, |pr| pr.auto_merge = true);
    h.reviewer.reject(1, "直す");
    h.tick();
    h.tick();
    assert!(h.writes().is_empty(), "{:?}", h.writes());
}

#[test]
fn a_pr_stays_in_the_queue_until_auto_merge_is_really_off() {
    let h = queued();
    let fail = |error| h.github.repo.lock().unwrap().fail_auto_merge = error;
    fail(Some(SourceError::Failed("つながらない".into())));
    h.label(1, &["queue", "hold"]);
    h.tick();
    assert_eq!(live(&h), (true, true));
    assert_eq!(h.entry(1).state, MergeQueueState::Waiting);
    fail(None);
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
    assert_eq!(h.writes().last().unwrap(), "label #1 merge:conflict");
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
