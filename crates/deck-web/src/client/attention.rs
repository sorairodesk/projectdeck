use deck_api::attention_groups::{GroupAnswer, RecordGroupAnswerRequest};
use deck_api::{
    ATTENTION_FEEDBACK_PATH, AnswerRequest, AttentionId, AttentionItem, AttentionRoute,
    AttentionSeen, DecisionPresentation, ExplainedAnswerRequest, MaterialMarks,
    ResolvedAttentionList, SeenRequest, SetMaterialMarkRequest, decision_explanation_paths,
};

use super::REQUEST_TIMEOUT_MS;
use super::{ClientError, json_call, json_call_keepalive, json_text, new_key, send};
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

/// 判断待ちを開いて見たことを知らせる（`POST /v2/attention/{attention}/seen`、#237・#254）。いつ送るかは
/// [`crate::attention_seen`] が決める。開いてすぐ画面を閉じても届くよう `keepalive` で送る。
pub async fn mark_attention_seen(id: &AttentionId) -> Result<AttentionSeen, ClientError> {
    let request = SeenRequest {
        idempotency_key: new_key(),
    };
    json_call_keepalive(
        "POST",
        &route::api_path(AttentionRoute::MarkAttentionSeen, &[&id.0]),
        Some(json_text(&request)?),
    )
    .await
}

/// 組へ同じ答えをまとめて送ったことの記録を残す（`POST /v2/attention/groups`、#270）。
pub async fn record_group_answer(
    request: &RecordGroupAnswerRequest,
) -> Result<GroupAnswer, ClientError> {
    json_call_keepalive(
        "POST",
        AttentionRoute::RecordAttentionGroup.path(),
        Some(json_text(request)?),
    )
    .await
}

/// 閉じた判断待ち（`GET /v2/attention/resolved`）。
pub async fn fetch_resolved_attention() -> Result<ResolvedAttentionList, ClientError> {
    json_call("GET", AttentionRoute::ListResolvedAttention.path(), None).await
}

/// 答えたあとに付けた「材料が足りなかった」の印（`GET /v2/attention-feedback`、#226）。
pub async fn fetch_material_marks() -> Result<MaterialMarks, ClientError> {
    json_call("GET", ATTENTION_FEEDBACK_PATH, None).await
}

/// 「材料が足りなかった」を付ける・外す（`PUT /v2/attention-feedback`）。応答の本文はなく、何度送っても結果は
/// 同じ。
pub async fn set_material_mark(attention: AttentionId, short: bool) -> Result<(), ClientError> {
    let body = json_text(&SetMaterialMarkRequest { attention, short })?;
    send(
        "PUT",
        ATTENTION_FEEDBACK_PATH,
        Some(body),
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    .map(|_| ())
}

/// 判断待ちの集計（`GET /v2/attention-stats`）。看板の上の注意の予算（#272）で「今日答えた数」を読む。
/// `utc_offset_secs` はブラウザの時間帯で、「今日」の区切りに使う。
pub async fn fetch_attention_stats(
    utc_offset_secs: i64,
) -> Result<deck_api::AttentionStats, ClientError> {
    json_call(
        "GET",
        &format!(
            "{}?utc_offset_secs={utc_offset_secs}",
            deck_api::ATTENTION_STATS_PATH
        ),
        None,
    )
    .await
}

/// 正式パックの対象の判断待ちの提示版を保存して返す（`POST /v2/attention/{attention}/presentation`）。
/// 対象でなければ 409（[`deck_api::DECISION_NOT_ENROLLED`]）。
pub async fn fetch_presentation(id: &AttentionId) -> Result<DecisionPresentation, ClientError> {
    json_call(
        "POST",
        &decision_explanation_paths::PRESENTATION
            .replace("{attention}", &deck_api::percent_encode(&id.0)),
        None,
    )
    .await
}

/// 見せた提示版つきで答える（`POST /v2/attention/{attention}/explained-answer`）。
/// 対象でなくなっていれば 409（[`deck_api::DECISION_NOT_ENROLLED`]）で、確定しない。
pub async fn explained_answer(
    id: &AttentionId,
    request: &ExplainedAnswerRequest,
) -> Result<AttentionItem, ClientError> {
    json_call_keepalive(
        "POST",
        &decision_explanation_paths::EXPLAINED_ANSWER
            .replace("{attention}", &deck_api::percent_encode(&id.0)),
        Some(json_text(request)?),
    )
    .await
}
