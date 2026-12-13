use deck_api::{
    EnqueuePrRequest, GitHubItem, MergeQueueEntry, MergeQueueEntryId, MergeQueueEntryRequest,
    MergeQueueRoute, ProjectId, ReviewScores,
};

use super::{ClientError, json_call, json_text, new_key};
use crate::route;

/// PR をマージキューに入れる（`POST /v2/merge-queue`）。入れると Actions のキューにラベルが付き、merge と本番投入の承認になる。
pub async fn enqueue_pr(
    project: &ProjectId,
    pr: &GitHubItem,
) -> Result<MergeQueueEntry, ClientError> {
    let body = json_text(&EnqueuePrRequest {
        project: project.clone(),
        pr: pr.clone(),
        idempotency_key: new_key(),
    })?;
    json_call("POST", MergeQueueRoute::EnqueuePr.path(), Some(body)).await
}

/// 待っている件をマージキューから外す（`POST /v2/merge-queue/{entry}/remove`）。
pub async fn remove_merge_queue_entry(
    entry: &MergeQueueEntryId,
) -> Result<MergeQueueEntry, ClientError> {
    let body = json_text(&MergeQueueEntryRequest {
        idempotency_key: new_key(),
    })?;
    let path = route::api_path(MergeQueueRoute::RemoveMergeQueueEntry, &[&entry.0]);
    json_call("POST", &path, Some(body)).await
}

/// レビュー担当ごとの採点表（`GET /v2/review-scores?days=…&project=…`、#249）。`path` は
/// [`crate::review_scores::api_path`] で作る。
pub async fn fetch_review_scores(path: &str) -> Result<ReviewScores, ClientError> {
    json_call("GET", path, None).await
}
