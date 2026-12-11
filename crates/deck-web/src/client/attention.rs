use deck_api::{AnswerRequest, AttentionId, AttentionItem, AttentionRoute, ResolvedAttentionList};

use super::{ClientError, json_call, json_call_keepalive, json_text};
use crate::route;

/// 判断待ちに答える（`POST /v2/attention/{attention}/answer`）。画面が隠れる間際（`pagehide`）にも送るので、
/// `keepalive` で送り、ページが捨てられても答えが途中で消えないようにする（本文は小さく、上限の 64 KB に遠い）。
pub async fn answer_attention(
    id: &AttentionId,
    request: &AnswerRequest,
) -> Result<AttentionItem, ClientError> {
    json_call_keepalive(
        "POST",
        &route::api_path(AttentionRoute::AnswerAttention, &[&id.0]),
        Some(json_text(request)?),
    )
    .await
}

/// 閉じた判断待ち（`GET /v2/attention/resolved`）。
pub async fn fetch_resolved_attention() -> Result<ResolvedAttentionList, ClientError> {
    json_call("GET", AttentionRoute::ListResolvedAttention.path(), None).await
}
