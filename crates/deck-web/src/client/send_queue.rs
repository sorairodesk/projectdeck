//! 送る欄の順番待ち（`deck_api::Route` の外。`deck_api::queue_paths`）。

use deck_api::{
    CoordinatorId, QueuedMessage, QueuedMessageId, QueuedMessageList, SESSIONS_SCREEN, SessionId,
    UpdateQueuedMessageRequest, queue_paths,
};

use super::{ClientError, REQUEST_TIMEOUT_MS, json_call, json_text, screen_send};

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
    // 画面の印がないと、サービスは、画面の外から書き直したものとして扱う（#1455）。
    let path = queue_paths::message(id);
    screen_send(
        "PUT",
        &path,
        SESSIONS_SCREEN,
        Some(body),
        REQUEST_TIMEOUT_MS,
    )
    .await
}

/// まだ渡していない発言を取り消す（`DELETE /v2/queued-messages/{queued}`）。
pub async fn cancel_queued_message(id: &QueuedMessageId) -> Result<QueuedMessage, ClientError> {
    json_call("DELETE", &queue_paths::message(id), None).await
}
