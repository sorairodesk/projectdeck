//! Codex の変更の取り込み（#90）の口。

use deck_api::{
    BindingTarget, CODEX_IMPORT_CONTINUE_PATH, CODEX_IMPORT_DROP_PATH, CODEX_IMPORT_PATH,
    CODEX_IMPORT_SCREEN, CODEX_IMPORT_TAKE_PATH, CODEX_IMPORT_WAITS_PATH, CODEX_UNCOMMITTED_PATH,
    CodexImport, CodexImportWaits, CodexTargetRequest, CodexUncommitted, SessionId,
    TakeCodexChangesRequest,
};

use super::{ClientError, json_call, json_text, screen_send};

/// 変更を調べるのと取り込むのは、写しの大きさに応じて数分かかる。
const LONG_MS: u32 = 10 * 60 * 1000;

fn path(template: &str, session: &SessionId) -> String {
    let id = String::from(js_sys::encode_uri_component(&session.0));
    template.replace("{session}", &id)
}

pub async fn fetch_codex_import(session: &SessionId) -> Result<CodexImport, ClientError> {
    let path = path(CODEX_IMPORT_PATH, session);
    screen_send("GET", &path, CODEX_IMPORT_SCREEN, None, LONG_MS).await
}

async fn write(
    template: &str,
    session: &SessionId,
    body: Option<String>,
) -> Result<CodexImport, ClientError> {
    let path = path(template, session);
    screen_send("POST", &path, CODEX_IMPORT_SCREEN, body, LONG_MS).await
}

pub async fn take_codex_changes(
    session: &SessionId,
    request: &TakeCodexChangesRequest,
) -> Result<CodexImport, ClientError> {
    let body = json_text(request)?;
    write(CODEX_IMPORT_TAKE_PATH, session, Some(body)).await
}

pub async fn continue_codex_changes(session: &SessionId) -> Result<CodexImport, ClientError> {
    write(CODEX_IMPORT_CONTINUE_PATH, session, None).await
}

pub async fn drop_codex_changes(session: &SessionId) -> Result<CodexImport, ClientError> {
    write(CODEX_IMPORT_DROP_PATH, session, None).await
}

pub async fn fetch_codex_uncommitted(target: BindingTarget) -> Result<usize, ClientError> {
    let body = json_text(&CodexTargetRequest { target })?;
    let answer: CodexUncommitted = screen_send(
        "POST",
        CODEX_UNCOMMITTED_PATH,
        CODEX_IMPORT_SCREEN,
        Some(body),
        LONG_MS,
    )
    .await?;
    Ok(answer.uncommitted)
}

pub async fn fetch_codex_import_waits(target: BindingTarget) -> Result<bool, ClientError> {
    let body = json_text(&CodexTargetRequest { target })?;
    let answer: CodexImportWaits = json_call("POST", CODEX_IMPORT_WAITS_PATH, Some(body)).await?;
    Ok(answer.waiting)
}
