use deck_api::{
    OpenTerminalRequest, OpenedTerminal, SessionId, TERMINAL_SCREEN, TERMINAL_SCREEN_HEADER,
    TerminalList, TerminalSettings, TerminalSummary, percent_encode, terminal_paths,
};
use web_sys::{AbortSignal, Headers, RequestInit, Response};

use super::{ClientError, REQUEST_TIMEOUT_MS, decode, fetch, json_text, offline};

/// 画面からの要求だと分かる見出しを付けて送る。これがないと、サービスは人の要求とみなさない。
async fn send(method: &str, path: &str, body: Option<String>) -> Result<Response, ClientError> {
    let init = RequestInit::new();
    init.set_method(method);
    init.set_signal(Some(&AbortSignal::timeout_with_u32(REQUEST_TIMEOUT_MS)));
    let headers = Headers::new().map_err(offline)?;
    headers
        .set(TERMINAL_SCREEN_HEADER, TERMINAL_SCREEN)
        .map_err(offline)?;
    if let Some(body) = body {
        headers
            .set("content-type", "application/json")
            .map_err(offline)?;
        init.set_body(&wasm_bindgen::JsValue::from_str(&body));
    }
    init.set_headers(&headers);
    fetch(path, &init).await
}

/// 使えるか・スイッチ・開いている端末（`GET /v2/terminals`、#170）。
pub async fn fetch_terminals() -> Result<TerminalList, ClientError> {
    decode(&send("GET", terminal_paths::TERMINALS, None).await?).await
}

/// スイッチを変える（`PUT /v2/terminals/settings`）。
pub async fn set_terminal_settings(
    settings: TerminalSettings,
) -> Result<TerminalList, ClientError> {
    let body = json_text(&settings)?;
    decode(&send("PUT", terminal_paths::SETTINGS, Some(body)).await?).await
}

/// 作業場所で端末を開く（`POST /v2/terminals`）。大きさは、つないだあとに画面に合わせる。
pub async fn open_terminal(session: SessionId) -> Result<TerminalSummary, ClientError> {
    let body = json_text(&OpenTerminalRequest {
        session,
        cols: 80,
        rows: 24,
    })?;
    let opened: OpenedTerminal =
        decode(&send("POST", terminal_paths::TERMINALS, Some(body)).await?).await?;
    Ok(opened.terminal)
}

/// 1つ閉じる（`POST /v2/terminals/{id}/close`）。閉じ終えてから答える。
pub async fn close_terminal(id: &str) -> Result<(), ClientError> {
    let path = terminal_paths::CLOSE.replace("{id}", &percent_encode(id));
    send("POST", &path, None).await.map(|_| ())
}

/// 全部閉じる（`POST /v2/terminals/close-all`）。
pub async fn close_all_terminals() -> Result<(), ClientError> {
    send("POST", terminal_paths::CLOSE_ALL, None)
        .await
        .map(|_| ())
}
