//! サービスへの要求の共通部分。ファイルの投稿（報告とスレッド）と、JSON を送る要求で使う。

use std::fs::File;
use std::path::Path;

use deck_api::{ApiError, REPORT_CONTENT_TYPES};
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
    let body = serde_json::to_string(body)
        .map_err(|e| CliError::Unreachable(format!("リクエストを作れない: {e}")))?;
    let unreachable = |e: ureq::Error| CliError::Unreachable(format!("{e}"));
    let mut response = agent()
        .put(server.url(path))
        .header("Content-Type", "application/json")
        .send(body.as_bytes())
        .map_err(unreachable)?;
    let status = response.status();
    let text = response.body_mut().read_to_string().map_err(unreachable)?;
    reply(status, &text)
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
