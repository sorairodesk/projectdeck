use deck_api::{AnswerRequest, AttentionId, AttentionItem, AttentionRoute, ResolvedAttentionList};

use super::{ClientError, json_call, json_text};
use crate::route;

/// 判断待ちに答える（`POST /v2/attention/{attention}/answer`）。
pub async fn answer_attention(
    id: &AttentionId,
    request: &AnswerRequest,
) -> Result<AttentionItem, ClientError> {
    json_call(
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
