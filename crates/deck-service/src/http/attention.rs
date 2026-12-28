//! `Attention` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: AttentionRoute,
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
        AttentionRoute::AnswerAttention => {
            let id = AttentionId(param(0));
            json(service.answer_attention(&id, body(headers, payload)?)?)
        }
        AttentionRoute::ListResolvedAttention => with_etag(headers, &service.resolved_attention()?),
        AttentionRoute::MarkAttentionSeen => {
            let id = AttentionId(param(0));
            json(service.mark_attention_seen(&id, body(headers, payload)?)?)
        }
        AttentionRoute::RecordAttentionGroup => attention_groups::record(service, headers, payload),
        AttentionRoute::ListAttentionGroups => attention_groups::list(service),
    }
}
