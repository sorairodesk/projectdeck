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
