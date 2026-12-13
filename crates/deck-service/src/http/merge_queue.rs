//! `MergeQueue` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: MergeQueueRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        headers,
        payload,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        MergeQueueRoute::EnqueuePr => json(service.enqueue_pr(body(headers, payload)?)?),
        MergeQueueRoute::RemoveMergeQueueEntry => {
            let id = MergeQueueEntryId(param(0));
            json(service.remove_merge_queue_entry(&id, body(headers, payload)?)?)
        }
        MergeQueueRoute::MoveMergeQueueEntry => {
            let id = MergeQueueEntryId(param(0));
            json(service.move_merge_queue_entry(&id, body(headers, payload)?)?)
        }
    }
}

/// レビュー担当ごとの採点表（[`deck_api::review_score_paths`]、#249）。読み取りだけ。今は CLI だけが使い、
/// [`Route`] に入れないので、ここで足す。
pub(super) fn review_score_routes() -> Router<Arc<Service>> {
    use axum::routing::get;
    use deck_api::{ReviewScoresQuery, review_score_paths};

    async fn scores(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: ReviewScoresQuery = query(&uri)?;
            json(s.review_scores(&query)?)
        })
        .await
    }

    Router::new().route(review_score_paths::REVIEW_SCORES, get(scores))
}
