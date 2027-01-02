use deck_api::{
    AgentList, AttachmentId, AttachmentRef, BindingRequest, BlockBody, BlockId, ChatPage,
    Checkpoint, CheckpointDiff, CheckpointList, CreateCheckpointRequest, Detail, IdempotencyKey,
    MessagePage, RestoreCheckpointOutcome, RestoreCheckpointRequest, SESSIONS_SCREEN, SendOutcome,
    SendRequest, SessionDiff, SessionId, SessionResponse, SessionRoute, SessionSkillList,
    SpanQuery, StartSessionRequest, TraceList, WorkBinding, trace_paths,
};

use super::{
    ClientError, detail_param, fetch, json_call, json_call_within, json_text, offline,
    response_text, screen_call, screen_call_within,
};
use crate::route;
use wasm_bindgen::JsValue;
use web_sys::{Blob, Headers, RequestInit};

/// 企画をまたいだ Agent の一覧（`GET /v2/agents`）。
pub async fn fetch_agents() -> Result<AgentList, ClientError> {
    json_call("GET", SessionRoute::ListAgents.path(), None).await
}

/// セッションの実行の記録（`GET /v2/sessions/{session}/traces`）。新しいターンから `turns` 個。
pub async fn fetch_session_traces(
    session: &SessionId,
    turns: u32,
) -> Result<TraceList, ClientError> {
    json_call(
        "GET",
        &format!("{}?turns={turns}", trace_paths::session(session)),
        None,
    )
    .await
}

/// 条件に合う呼び出しを長い順に（`GET /v2/trace-spans`）。
pub async fn fetch_trace_spans(query: &SpanQuery) -> Result<TraceList, ClientError> {
    json_call(
        "GET",
        &format!(
            "{}{}",
            trace_paths::SPANS,
            crate::trace::query_string(query)
        ),
        None,
    )
    .await
}

/// 起動は、作業用では worktree の用意と GitHub からの取得を待つ。
const START_TIMEOUT_MS: u32 = 90_000;

/// セッションを起動する（`POST /v2/sessions`）。画面の印があるので、bot の停止中も始められる（#1455）。
pub async fn start_session(request: &StartSessionRequest) -> Result<SessionResponse, ClientError> {
    let body = json_text(request)?;
    screen_call_within(
        SessionRoute::StartSession.path(),
        SESSIONS_SCREEN,
        Some(body),
        START_TIMEOUT_MS,
    )
    .await
}

/// 既存のセッションを企画・作業・Track に紐づける（`POST /v2/bindings`）。
pub async fn add_binding(request: &BindingRequest) -> Result<WorkBinding, ClientError> {
    json_call(
        "POST",
        SessionRoute::AddBinding.path(),
        Some(json_text(request)?),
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

/// 会話の技能の一覧（`GET /v2/sessions/{session}/skills`、#2431）。
pub async fn fetch_session_skills(session: &SessionId) -> Result<SessionSkillList, ClientError> {
    json_call(
        "GET",
        &route::api_path(SessionRoute::GetSessionSkills, &[&session.0]),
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

/// 発言を送る（`POST /v2/sessions/{session}/messages`）。`interrupt` なら、作業中でも順番待ちを追い越して
/// 今すぐ渡すよう頼む（#487）。
pub async fn send_message(
    session: &SessionId,
    text: &str,
    attachments: Vec<AttachmentId>,
    interrupt: bool,
    key: IdempotencyKey,
) -> Result<SendOutcome, ClientError> {
    let body = json_text(&SendRequest {
        text: text.into(),
        attachments,
        interrupt,
        idempotency_key: key,
    })?;
    screen_call(
        &route::api_path(SessionRoute::SendMessage, &[&session.0]),
        SESSIONS_SCREEN,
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

/// 会話を終わらせる（`POST /v2/sessions/{session}/close`）。もう一度頼んでも、終わった会話はそのまま返る。
pub async fn close_session(session: &SessionId) -> Result<SessionResponse, ClientError> {
    json_call(
        "POST",
        &route::api_path(SessionRoute::CloseSession, &[&session.0]),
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

/// チェックポイントは git で worktree の全部を見る（戻すときは書き換えもする）ので、ふつうの要求より
/// 長く待つ。サービスの締め切りは git を1回動かすごとに 60 秒で、手順がいくつもあり、同じ worktree の
/// 別の操作の後ろで待つこともあるので、全体ではこれより長くかかりうる。時間切れでもサービスでは
/// 続いていて済むことがあるので、同じ操作をやり直すときは同じ再送の鍵で送る（画面が覚えておく。
/// [`crate::checkpoint::key_for`]）。サービスは同じ鍵の要求を、先のものが終わってから記録した結果で返す。
const CHECKPOINT_TIMEOUT_MS: u32 = 90_000;

/// 作業のチェックポイントの一覧（`GET /v2/sessions/{session}/checkpoints`）。
pub async fn fetch_checkpoints(session: &SessionId) -> Result<CheckpointList, ClientError> {
    json_call_within(
        "GET",
        &route::api_path(SessionRoute::ListCheckpoints, &[&session.0]),
        None,
        CHECKPOINT_TIMEOUT_MS,
    )
    .await
}

/// チェックポイントから、`to` のチェックポイントか今の worktree までの変更
/// （`GET /v2/sessions/{session}/checkpoints/{n}/diff`）。
pub async fn fetch_checkpoint_diff(
    session: &SessionId,
    from: u32,
    to: Option<u32>,
) -> Result<CheckpointDiff, ClientError> {
    let mut path = route::api_path(
        SessionRoute::GetCheckpointDiff,
        &[&session.0, &from.to_string()],
    );
    if let Some(to) = to {
        path.push_str(&format!("?to={to}"));
    }
    json_call_within("GET", &path, None, CHECKPOINT_TIMEOUT_MS).await
}

/// 今の worktree を残す（`POST /v2/sessions/{session}/checkpoints`）。
pub async fn create_checkpoint(
    session: &SessionId,
    label: Option<String>,
    key: IdempotencyKey,
) -> Result<Checkpoint, ClientError> {
    let body = json_text(&CreateCheckpointRequest {
        label,
        idempotency_key: key,
    })?;
    json_call_within(
        "POST",
        &route::api_path(SessionRoute::CreateCheckpoint, &[&session.0]),
        Some(body),
        CHECKPOINT_TIMEOUT_MS,
    )
    .await
}

/// worktree のファイルをチェックポイントへ戻す（`POST /v2/sessions/{session}/checkpoints/{n}/restore`）。
/// 利用者が確かめる窓で「戻す」を押したあとにだけ呼ぶ。
pub async fn restore_checkpoint(
    session: &SessionId,
    number: u32,
    key: IdempotencyKey,
) -> Result<RestoreCheckpointOutcome, ClientError> {
    let body = json_text(&RestoreCheckpointRequest {
        confirm: true,
        idempotency_key: key,
    })?;
    json_call_within(
        "POST",
        &route::api_path(
            SessionRoute::RestoreCheckpoint,
            &[&session.0, &number.to_string()],
        ),
        Some(body),
        CHECKPOINT_TIMEOUT_MS,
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
