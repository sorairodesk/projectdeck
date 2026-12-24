use deck_api::{
    AddTextPostRequest, AttachmentId, ConfirmDraftRequest, CreateTextThreadRequest, IdempotencyKey,
    NewThread, ProjectId, SESSIONS_SCREEN, SendRequest, ThreadAnchor, ThreadId, ThreadListPage,
    ThreadPage, ThreadPost, ThreadPostId, ThreadRoute, ThreadSendOutcome, UpdateDraftRequest,
};
use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::JsFuture;
use web_sys::Blob;

use super::{ClientError, NO_TIMEOUT, json_call, json_text, offline, screen_call, send};
use crate::route;

/// 企画のスレッドの一覧（`GET /v2/projects/{project}/threads`）。
pub async fn fetch_threads(project: &ProjectId) -> Result<ThreadListPage, ClientError> {
    json_call(
        "GET",
        &route::api_path(ThreadRoute::ListThreads, &[&project.0]),
        None,
    )
    .await
}

/// スレッド1件と、その投稿（`GET /v2/threads/{thread}`）。
pub async fn fetch_thread(thread: &ThreadId) -> Result<ThreadPage, ClientError> {
    json_call(
        "GET",
        &route::api_path(ThreadRoute::GetThread, &[&thread.0]),
        None,
    )
    .await
}

/// 下書きを保存する。状態は `draft` に戻る（`PUT /v2/thread-posts/{post}/draft`）。
pub async fn save_draft(post: &ThreadPostId, text: &str) -> Result<ThreadPost, ClientError> {
    let body = json_text(&UpdateDraftRequest { text: text.into() })?;
    json_call(
        "PUT",
        &route::api_path(ThreadRoute::UpdateThreadPostDraft, &[&post.0]),
        Some(body),
    )
    .await
}

/// 保存した下書きを確認済みにする。文が食い違えば `conflict`（`POST …/draft/confirm`）。
pub async fn confirm_draft(post: &ThreadPostId, text: &str) -> Result<ThreadPost, ClientError> {
    let body = json_text(&ConfirmDraftRequest { text: text.into() })?;
    json_call(
        "POST",
        &route::api_path(ThreadRoute::ConfirmThreadPostDraft, &[&post.0]),
        Some(body),
    )
    .await
}

/// 起点の発言からスレッドを始める。題名はサービスが発言の最初の行から付ける
/// （`POST /v2/projects/{project}/threads`）。
pub async fn create_thread(
    project: &ProjectId,
    anchor: ThreadAnchor,
    key: IdempotencyKey,
) -> Result<NewThread, ClientError> {
    let body = json_text(&CreateTextThreadRequest {
        idempotency_key: key,
        title: String::new(),
        body: String::new(),
        author: None,
        anchor: Some(anchor),
    })?;
    json_call(
        "POST",
        &route::api_path(ThreadRoute::CreateThread, &[&project.0]),
        Some(body),
    )
    .await
}

/// 起点の発言なしで、企画のチャンネルに題名と最初の投稿だけのスレッドを作る
/// （`POST /v2/projects/{project}/threads`）。`body` は空でもよい。
pub async fn create_plain_thread(
    project: &ProjectId,
    title: &str,
    body: &str,
    key: IdempotencyKey,
) -> Result<NewThread, ClientError> {
    let body = json_text(&CreateTextThreadRequest {
        idempotency_key: key,
        title: title.into(),
        body: body.into(),
        author: None,
        anchor: None,
    })?;
    json_call(
        "POST",
        &route::api_path(ThreadRoute::CreateThread, &[&project.0]),
        Some(body),
    )
    .await
}

/// 起点の発言なしで、`anchor` のチャンネルに題名と最初の投稿のスレッドを作る
/// （`POST /v2/projects/{project}/threads`）。Claude は動かさない。
pub async fn create_channel_thread(
    project: &ProjectId,
    anchor: ThreadAnchor,
    title: &str,
    body: &str,
    key: IdempotencyKey,
) -> Result<NewThread, ClientError> {
    let body = json_text(&CreateTextThreadRequest {
        idempotency_key: key,
        title: title.into(),
        body: body.into(),
        author: None,
        anchor: Some(anchor),
    })?;
    json_call(
        "POST",
        &route::api_path(ThreadRoute::CreateThread, &[&project.0]),
        Some(body),
    )
    .await
}

/// スレッドに文だけの投稿を足す。Claude は動かさない（`POST /v2/threads/{thread}/posts`）。
pub async fn add_text_post(
    thread: &ThreadId,
    text: &str,
    key: IdempotencyKey,
) -> Result<ThreadPost, ClientError> {
    let body = json_text(&AddTextPostRequest {
        idempotency_key: key,
        body: text.into(),
        author: None,
    })?;
    json_call(
        "POST",
        &route::api_path(ThreadRoute::AddThreadPost, &[&thread.0]),
        Some(body),
    )
    .await
}

/// スレッドの会話に送る。同じ鍵の再送は二重に送られない（`POST /v2/threads/{thread}/messages`）。
pub async fn send_to_thread(
    thread: &ThreadId,
    text: &str,
    attachments: Vec<AttachmentId>,
    key: IdempotencyKey,
) -> Result<ThreadSendOutcome, ClientError> {
    let body = json_text(&SendRequest {
        text: text.into(),
        attachments,
        interrupt: false,
        idempotency_key: key,
    })?;
    screen_call(
        &route::api_path(ThreadRoute::SendThreadMessage, &[&thread.0]),
        SESSIONS_SCREEN,
        Some(body),
    )
    .await
}

/// 投稿の動画か画像の本体を取る（`GET /v2/thread-posts/{post}/media`）。
/// 大きいので、時間の上限は付けない。
pub async fn fetch_media(post: &ThreadPostId) -> Result<Blob, ClientError> {
    let path = route::api_path(ThreadRoute::GetThreadPostMedia, &[&post.0]);
    let response = send("GET", &path, None, NO_TIMEOUT).await?;
    JsFuture::from(response.blob().map_err(offline)?)
        .await
        .map_err(offline)?
        .dyn_into()
        .map_err(offline)
}
