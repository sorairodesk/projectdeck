//! 送る欄の順番待ち（`deck_api::Route` の外。`deck_api::queue_paths`）。

use deck_api::{
    CoordinatorId, QueuedMessage, QueuedMessageId, QueuedMessageList, SessionId,
    UpdateQueuedMessageRequest, queue_paths,
};

use super::{ClientError, json_call, json_text};

/// 作業のセッションへ送って、まだ渡していない発言（`GET /v2/sessions/{session}/queue`）。
pub async fn fetch_session_queue(session: &SessionId) -> Result<QueuedMessageList, ClientError> {
    json_call("GET", &queue_paths::session(session), None).await
}

/// dot へ送って、まだ渡していない発言（`GET /v2/coordinators/{coordinator}/queue`）。
pub async fn fetch_coordinator_queue(id: &CoordinatorId) -> Result<QueuedMessageList, ClientError> {
    json_call("GET", &queue_paths::coordinator(id), None).await
}

/// まだ渡していない発言を書き直す（`PUT /v2/queued-messages/{queued}`）。
pub async fn update_queued_message(
    id: &QueuedMessageId,
    text: &str,
) -> Result<QueuedMessage, ClientError> {
    let body = json_text(&UpdateQueuedMessageRequest { text: text.into() })?;
    json_call("PUT", &queue_paths::message(id), Some(body)).await
}

/// まだ渡していない発言を取り消す（`DELETE /v2/queued-messages/{queued}`）。
pub async fn cancel_queued_message(id: &QueuedMessageId) -> Result<QueuedMessage, ClientError> {
    json_call("DELETE", &queue_paths::message(id), None).await
}
