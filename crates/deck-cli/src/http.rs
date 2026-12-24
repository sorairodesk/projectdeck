//! サービスへの要求の共通部分。ファイルの投稿（報告とスレッド）と、JSON を送る要求で使う。

use std::fs::File;
use std::path::Path;

use deck_api::{ApiError, REPORT_CONTENT_TYPES, TOKEN_FILE_ENV, token_from_file_text};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{CliError, Endpoint};

/// ファイルの拡張子から、送るときの `Content-Type` を決める。
pub(crate) fn content_type(file: &Path) -> Result<&'static str, CliError> {
    let extension = file
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("mp4") => Ok("video/mp4"),
        Some("png") => Ok("image/png"),
        Some("jpg" | "jpeg") => Ok("image/jpeg"),
        _ => Err(CliError::Usage(format!(
            "投稿できるのは {}（.mp4 .png .jpg）",
            REPORT_CONTENT_TYPES.join("、")
        ))),
    }
}

/// 環境変数 [`TOKEN_FILE_ENV`] が指すファイルのトークン（サービスが `api_token_file` を設定しているとき要る）。
/// 変数がなければ `None`（トークンなしで送る）。
fn bearer() -> Result<Option<String>, CliError> {
    match std::env::var_os(TOKEN_FILE_ENV).filter(|value| !value.is_empty()) {
        Some(path) => bearer_from(Path::new(&path)).map(Some),
        None => Ok(None),
    }
}

/// `path` のファイルから `Authorization` の値を作る。
fn bearer_from(path: &Path) -> Result<String, CliError> {
    let shown = path.display();
    let text = std::fs::read_to_string(path)
        .map_err(|error| CliError::Usage(format!("{TOKEN_FILE_ENV}（{shown}）: {error}")))?;
    let token = token_from_file_text(&text)
        .map_err(|error| CliError::Usage(format!("{TOKEN_FILE_ENV}（{shown}）: {error}")))?;
    Ok(format!("Bearer {token}"))
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        // 失敗の本文（ApiError）を読むため。
        .http_status_as_error(false)
        .build()
        .into()
}

/// ファイルを本文にして `path` へ POST し、応答を読む。`query` は `idempotency_key` のあとに
/// 並べる。
pub(crate) fn send_file<T: DeserializeOwned>(
    server: &Endpoint,
    path: &str,
    key: &str,
    query: &[(&str, &str)],
    file: &Path,
) -> Result<T, CliError> {
    let content_type = content_type(file)?;
    let unreadable =
        |error: std::io::Error| CliError::Usage(format!("{}: {error}", file.display()));
    let opened = File::open(file).map_err(unreadable)?;
    let length = opened.metadata().map_err(unreadable)?.len();
    let mut request = agent()
        .post(server.url(path))
        .header("Content-Type", content_type)
        .header("Content-Length", length.to_string())
        // 断られる投稿は、本文を送る前に理由を受け取る。
        .header("Expect", "100-continue")
        .query("idempotency_key", key);
    if let Some(value) = bearer()? {
        request = request.header("Authorization", value);
    }
    for (name, value) in query {
        request = request.query(*name, *value);
    }
    let unreachable = |error: ureq::Error| {
        CliError::Unreachable(format!(
            "{error}（同じ投稿を送り直すときは --key {key} を付ける）"
        ))
    };
    let mut response = request.send(opened).map_err(unreachable)?;
    let status = response.status();
    let body = response.body_mut().read_to_string().map_err(unreachable)?;
    reply(status, &body)
}

/// `body` を JSON にして `path` へ PUT し、応答を読む。
pub(crate) fn put_json<T: DeserializeOwned>(
    server: &Endpoint,
    path: &str,
    body: &impl Serialize,
) -> Result<T, CliError> {
    send_json(agent().put(server.url(path)), body)
}

/// `body` を JSON にして `path` へ POST し、応答を読む。
pub(crate) fn post_json<T: DeserializeOwned>(
    server: &Endpoint,
    path: &str,
    body: &impl Serialize,
) -> Result<T, CliError> {
    send_json(agent().post(server.url(path)), body)
}

/// `body` を JSON にして `path` へ POST する。応答の本文のない口（`204 No Content`）に使う。
pub(crate) fn post_no_content(
    server: &Endpoint,
    path: &str,
    body: &impl Serialize,
) -> Result<(), CliError> {
    let (status, text) = send(agent().post(server.url(path)), body)?;
    if status.is_success() {
        Ok(())
    } else {
        reply::<serde::de::IgnoredAny>(status, &text).map(|_| ())
    }
}

fn send_json<T: DeserializeOwned>(
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    body: &impl Serialize,
) -> Result<T, CliError> {
    let (status, text) = send(request, body)?;
    reply(status, &text)
}

fn send(
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    body: &impl Serialize,
) -> Result<(ureq::http::StatusCode, String), CliError> {
    let body = serde_json::to_string(body)
        .map_err(|e| CliError::Unreachable(format!("リクエストを作れない: {e}")))?;
    let unreachable = |e: ureq::Error| CliError::Unreachable(format!("{e}"));
    // bot の停止（#773）が、どこから止めたかを残すのに使う。
    let mut request = request
        .header("Content-Type", "application/json")
        .header("X-Deck-Client", "cli");
    if let Some(value) = bearer()? {
        request = request.header("Authorization", value);
    }
    let mut response = request.send(body.as_bytes()).map_err(unreachable)?;
    let status = response.status();
    let text = response.body_mut().read_to_string().map_err(unreachable)?;
    Ok((status, text))
}

/// `path` を GET し、応答を読む。
pub(crate) fn get_json<T: DeserializeOwned>(server: &Endpoint, path: &str) -> Result<T, CliError> {
    let (status, text) = get(server, path)?;
    reply(status, &text)
}

/// `path` を GET し、成功なら応答の本文をそのまま返す（型に通さないので、新しいサービスが足した欄も
/// 落とさない）。失敗ならサービスが返した [`ApiError`] を返す。応答が `limit` バイトを超えたら、
/// 読むのをやめて `None`。
pub(crate) fn get_text(
    server: &Endpoint,
    path: &str,
    limit: u64,
) -> Result<Option<String>, CliError> {
    let mut response = call(server, path)?;
    let status = response.status();
    let read = response
        .body_mut()
        .with_config()
        .limit(limit)
        // 上限のほかは、ほかの呼び出しの `Body::read_to_string` と同じに読む。
        .lossy_utf8(true)
        .read_to_string();
    let text = match read {
        Ok(text) => text,
        Err(ureq::Error::BodyExceedsLimit(_)) => return Ok(None),
        Err(error) => return Err(CliError::Unreachable(format!("{error}"))),
    };
    if status.is_success() {
        Ok(Some(text))
    } else {
        reply::<serde_json::Value>(status, &text).map(|_| Some(text))
    }
}

fn get(server: &Endpoint, path: &str) -> Result<(ureq::http::StatusCode, String), CliError> {
    let mut response = call(server, path)?;
    let status = response.status();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|e| CliError::Unreachable(format!("{e}")))?;
    Ok((status, text))
}

/// `path` を GET する。応答の本文は、呼ぶ側が読む。
fn call(server: &Endpoint, path: &str) -> Result<ureq::http::Response<ureq::Body>, CliError> {
    let mut request = agent().get(server.url(path));
    if let Some(value) = bearer()? {
        request = request.header("Authorization", value);
    }
    request
        .call()
        .map_err(|e| CliError::Unreachable(format!("{e}")))
}

/// 成功なら応答の値を、失敗ならサービスが返した [`ApiError`] を返す。
fn reply<T: DeserializeOwned>(status: ureq::http::StatusCode, body: &str) -> Result<T, CliError> {
    let broken = |error: serde_json::Error| {
        CliError::Unreachable(format!("{status} の応答を読めない: {error}"))
    };
    if status.is_success() {
        serde_json::from_str(body).map_err(broken)
    } else {
        Err(CliError::Api(
            serde_json::from_str::<ApiError>(body).map_err(broken)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_is_read_from_the_token_file() {
        let path = std::env::temp_dir().join(format!("deck-cli-token-{}", std::process::id()));
        let token = "0123456789abcdef".repeat(4);
        std::fs::write(&path, format!("{token}\n")).unwrap();
        assert_eq!(bearer_from(&path).unwrap(), format!("Bearer {token}"));
        std::fs::write(&path, "short").unwrap();
        assert!(matches!(bearer_from(&path), Err(CliError::Usage(_))));
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(bearer_from(&path), Err(CliError::Usage(_))));
    }
}
