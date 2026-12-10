//! merge_queue の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{
    Case, case, envelope, merge_queue_entry, merge_queue_merged, pr_review_enqueued,
    pr_review_held, schema,
};

pub fn cases() -> Vec<Case> {
    vec![
        case("merge_queue_entry", merge_queue_entry()),
        case("merge_queue_entry_merged", merge_queue_merged()),
        case(
            "event_merge_queue_updated",
            envelope(1220, DeckEvent::MergeQueueUpdated(merge_queue_merged())),
        ),
        case("pr_review_held", pr_review_held()),
        case("pr_review_enqueued", pr_review_enqueued()),
        case(
            "event_pr_review_updated",
            envelope(1221, DeckEvent::PrReviewUpdated(pr_review_held())),
        ),
        case(
            "enqueue_pr_request",
            EnqueuePrRequest {
                project: ProjectId("project-deck".into()),
                pr: GitHubItem::new(
                    RepoRef {
                        owner: "example".into(),
                        name: "project-deck".into(),
                    },
                    IssueNumber(134),
                ),
                idempotency_key: IdempotencyKey("9b2d6c1e-enqueue-0001".into()),
            },
        ),
        case(
            "merge_queue_entry_request",
            MergeQueueEntryRequest {
                idempotency_key: IdempotencyKey("9b2d6c1e-queue-remove-0001".into()),
            },
        ),
        case(
            "move_merge_queue_entry_request",
            MoveMergeQueueEntryRequest {
                index: 0,
                idempotency_key: IdempotencyKey("9b2d6c1e-queue-move-0001".into()),
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<MergeQueueEntry>(),
        schema::<PrReview>(),
        schema::<EnqueuePrRequest>(),
        schema::<MergeQueueEntryRequest>(),
        schema::<MoveMergeQueueEntryRequest>(),
    ]
}
