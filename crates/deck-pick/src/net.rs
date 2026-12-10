//! deck-service の呼び出し。画面の側の通信の状態に頼らず、ここで完結させる。

use deck_api::{
    ApiError, CreateUiNoteIssueRequest, CreateUiNoteRequest, IdempotencyKey, PickContext,
    PickImageRef, ProjectId, ResendUiNoteRequest, UiNote, UiNoteId,
};
use serde::de::DeserializeOwned;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortSignal, Headers, Request, RequestInit, Response};

use crate::dom::window;
use crate::paths;

const TIMEOUT_MS: u32 = 30_000;
const UPLOAD_TIMEOUT_MS: u32 = 120_000;

async fn call<T: DeserializeOwned>(
    method: &str,
    url: &str,
    body: Option<(&str, &JsValue)>,
    timeout_ms: u32,
) -> Result<T, String> {
    let offline = |_: JsValue| "サービスに接続できません。".to_owned();
    let init = RequestInit::new();
    init.set_method(method);
    init.set_signal(Some(&AbortSignal::timeout_with_u32(timeout_ms)));
    if let Some((content_type, body)) = body {
        let headers = Headers::new().map_err(offline)?;
        headers.set("content-type", content_type).map_err(offline)?;
        init.set_headers(&headers);
        init.set_body(body);
    }
    let request = Request::new_with_str_and_init(url, &init).map_err(offline)?;
    let response: Response = JsFuture::from(window().fetch_with_request(&request))
        .await
        .map_err(offline)?
        .dyn_into()
        .map_err(offline)?;
    let text = JsFuture::from(response.text().map_err(offline)?)
        .await
        .map_err(offline)?
        .as_string()
        .unwrap_or_default();
    if !response.ok() {
        return Err(match serde_json::from_str::<ApiError>(&text) {
            Ok(error) => error.message,
            Err(_) => format!("サービスの応答が {} でした。", response.status()),
        });
    }
    serde_json::from_str(&text).map_err(|_| "サービスの応答を読めません。".to_owned())
}

async fn post_json<T: DeserializeOwned>(url: &str, json: String) -> Result<T, String> {
    let body = JsValue::from_str(&json);
    call("POST", url, Some(("application/json", &body)), TIMEOUT_MS).await
}

pub async fn context(base: &str, page_url: &str) -> Result<PickContext, String> {
    let url = format!("{base}{}", paths::context(page_url));
    call("GET", &url, None, TIMEOUT_MS).await
}

pub async fn upload_image(
    base: &str,
    project: &ProjectId,
    key: &IdempotencyKey,
    file: &web_sys::File,
) -> Result<PickImageRef, String> {
    let url = format!("{base}{}", paths::upload_image(project, key));
    call(
        "POST",
        &url,
        Some((&file.type_(), file.as_ref())),
        UPLOAD_TIMEOUT_MS,
    )
    .await
}

pub async fn create_note(
    base: &str,
    project: &ProjectId,
    request: &CreateUiNoteRequest,
) -> Result<UiNote, String> {
    let url = format!("{base}{}", paths::create_note(project));
    let json = serde_json::to_string(request).map_err(|e| e.to_string())?;
    post_json(&url, json).await
}

pub async fn resend_note(
    base: &str,
    note: &UiNoteId,
    request: &ResendUiNoteRequest,
) -> Result<UiNote, String> {
    let url = format!("{base}{}", paths::resend_note(note));
    let json = serde_json::to_string(request).map_err(|e| e.to_string())?;
    post_json(&url, json).await
}

pub async fn create_issue(
    base: &str,
    note: &UiNoteId,
    request: &CreateUiNoteIssueRequest,
) -> Result<UiNote, String> {
    let url = format!("{base}{}", paths::create_issue(note));
    let json = serde_json::to_string(request).map_err(|e| e.to_string())?;
    post_json(&url, json).await
}
