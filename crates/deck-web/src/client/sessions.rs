use deck_api::{
    AgentList, AttachmentId, AttachmentRef, BlockBody, BlockId, ChatPage, Detail, IdempotencyKey,
    MessagePage, SendOutcome, SendRequest, SessionDiff, SessionId, SessionResponse, SessionRoute,
    StartSessionRequest,
};

use super::{
    ClientError, detail_param, fetch, json_call, json_call_within, json_text, offline,
    response_text,
};
use crate::route;
use wasm_bindgen::JsValue;
use web_sys::{Blob, Headers, RequestInit};

/// 企画をまたいだ Agent の一覧（`GET /v2/agents`）。
pub async fn fetch_agents() -> Result<AgentList, ClientError> {
    json_call("GET", SessionRoute::ListAgents.path(), None).await
}

/// 起動は、作業用では worktree の用意と GitHub からの取得を待つ。
const START_TIMEOUT_MS: u32 = 90_000;

/// セッションを起動する（`POST /v2/sessions`）。
pub async fn start_session(request: &StartSessionRequest) -> Result<SessionResponse, ClientError> {
    let body = json_text(request)?;
    json_call_within(
        "POST",
        SessionRoute::StartSession.path(),
        Some(body),
        START_TIMEOUT_MS,
    )
    .await
}

/// セッション1件（`GET /v2/sessions/{session}`）。
pub async fn fetch_session(session: &SessionId) -> Result<SessionResponse, ClientError> {
    json_call(
        "GET",
        &route::api_path(SessionRoute::GetSession, &[&session.0]),
        None,
    )
    .await
}

/// 会話のページ（`GET /v2/sessions/{session}/messages`）。`before` がなければ最新の分。
/// 変わっていないページは、ブラウザが ETag で確かめて本文を受け取り直さない。
pub async fn fetch_messages(
    session: &SessionId,
    before: Option<u32>,
    limit: u32,
    detail: Detail,
) -> Result<MessagePage, ClientError> {
    let path = route::api_path(SessionRoute::ListMessages, &[&session.0]);
    let before = before.map_or_else(String::new, |seq| format!("before={seq}&"));
    json_call(
        "GET",
        &format!(
            "{path}?{before}limit={limit}&detail={}",
            detail_param(detail)
        ),
        None,
    )
    .await
}

/// スレッドの会話に出す最新の発言（`GET /v2/sessions/{session}/chat`）。
pub async fn fetch_chat(
    session: &SessionId,
    limit: u32,
    detail: Detail,
) -> Result<ChatPage, ClientError> {
    let path = route::api_path(SessionRoute::ListChat, &[&session.0]);
    json_call(
        "GET",
        &format!("{path}?limit={limit}&detail={}", detail_param(detail)),
        None,
    )
    .await
}

/// 発言を送る（`POST /v2/sessions/{session}/messages`）。
pub async fn send_message(
    session: &SessionId,
    text: &str,
    attachments: Vec<AttachmentId>,
    key: IdempotencyKey,
) -> Result<SendOutcome, ClientError> {
    let body = json_text(&SendRequest {
        text: text.into(),
        attachments,
        idempotency_key: key,
    })?;
    json_call(
        "POST",
        &route::api_path(SessionRoute::SendMessage, &[&session.0]),
        Some(body),
    )
    .await
}

/// 処理中のターンを止める（`POST /v2/sessions/{session}/interrupt`）。
pub async fn interrupt_session(session: &SessionId) -> Result<SessionResponse, ClientError> {
    json_call(
        "POST",
        &route::api_path(SessionRoute::InterruptSession, &[&session.0]),
        None,
    )
    .await
}

/// worktree の変更は git を何度か動かすので、ふつうの要求より長く待つ。
const DIFF_TIMEOUT_MS: u32 = 60_000;

/// 作業用のセッションの worktree の変更（`GET /v2/sessions/{session}/diff`）。
pub async fn fetch_session_diff(session: &SessionId) -> Result<SessionDiff, ClientError> {
    json_call_within(
        "GET",
        &route::api_path(SessionRoute::GetSessionDiff, &[&session.0]),
        None,
        DIFF_TIMEOUT_MS,
    )
    .await
}

/// 省かれた本文の全部（`GET /v2/sessions/{session}/blocks/{block}`）。
pub async fn fetch_block(session: &SessionId, block: &BlockId) -> Result<BlockBody, ClientError> {
    json_call(
        "GET",
        &route::api_path(SessionRoute::GetBlock, &[&session.0, &block.0]),
        None,
    )
    .await
}

/// 画像を上げる時間の上限。
const UPLOAD_TIMEOUT_MS: u32 = 60_000;

/// 会話に添える画像を上げる（`POST /v2/attachments`）。本文は画像そのもの。
pub async fn upload_attachment(
    image: &Blob,
    content_type: &str,
    key: IdempotencyKey,
) -> Result<AttachmentRef, ClientError> {
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_signal(Some(&web_sys::AbortSignal::timeout_with_u32(
        UPLOAD_TIMEOUT_MS,
    )));
    let headers = Headers::new().map_err(offline)?;
    headers.set("content-type", content_type).map_err(offline)?;
    init.set_headers(&headers);
    init.set_body(&JsValue::from(image));
    let path = format!(
        "{}?idempotency_key={}",
        SessionRoute::UploadAttachment.path(),
        key.0
    );
    let response = fetch(&path, &init).await?;
    let text = response_text(&response).await?;
    serde_json::from_str(&text).map_err(|error| ClientError::Decode(error.to_string()))
}
