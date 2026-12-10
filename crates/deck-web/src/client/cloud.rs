use deck_api::TrackId;
use serde::Serialize;

use super::{ClientError, REQUEST_TIMEOUT_MS, json_call, json_text, send};
use crate::cloud::{CloudReads, CloudStatus, NewCloudToken};

/// クラウド接続の管理の道（`deck_api::Route` の外。`deck-service` の `cloud.rs`）。
const CLOUD_PATH: &str = "/v2/cloud";

fn cloud_track_path(track: &TrackId) -> String {
    format!("{CLOUD_PATH}/tracks/{}", deck_api::percent_encode(&track.0))
}

/// クラウド接続の様子（`GET /v2/cloud`）。
pub async fn fetch_cloud() -> Result<CloudStatus, ClientError> {
    json_call("GET", CLOUD_PATH, None).await
}

/// トークンを作り直す。前のトークンは使えなくなる（`POST /v2/cloud/token`）。
pub async fn new_cloud_token() -> Result<NewCloudToken, ClientError> {
    json_call("POST", &format!("{CLOUD_PATH}/token"), None).await
}

/// トークンを取り消す（`DELETE /v2/cloud/token`）。
pub async fn revoke_cloud_token() -> Result<(), ClientError> {
    send(
        "DELETE",
        &format!("{CLOUD_PATH}/token"),
        None,
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    .map(drop)
}

/// 掲示板のトークンを作り直す（`POST /v2/cloud/board/token`）。
pub async fn new_board_token() -> Result<NewCloudToken, ClientError> {
    json_call("POST", &format!("{CLOUD_PATH}/board/token"), None).await
}

/// 掲示板のトークンを取り消す（`DELETE /v2/cloud/board/token`）。
pub async fn revoke_board_token() -> Result<(), ClientError> {
    send(
        "DELETE",
        &format!("{CLOUD_PATH}/board/token"),
        None,
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    .map(drop)
}

/// Track に「クラウドで動かす」の印を付ける。付いていれば読めるものを変える
/// （`PUT /v2/cloud/tracks/{track}`）。
pub async fn set_cloud_track(
    track: &TrackId,
    reads: Option<CloudReads>,
) -> Result<(), ClientError> {
    #[derive(Serialize)]
    struct Body {
        #[serde(skip_serializing_if = "Option::is_none")]
        reads: Option<CloudReads>,
    }
    let body = json_text(&Body { reads })?;
    send(
        "PUT",
        &cloud_track_path(track),
        Some(body),
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    .map(drop)
}

/// 印を外す（`DELETE /v2/cloud/tracks/{track}`）。
pub async fn clear_cloud_track(track: &TrackId) -> Result<(), ClientError> {
    send(
        "DELETE",
        &cloud_track_path(track),
        None,
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    .map(drop)
}
