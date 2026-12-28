use deck_api::{
    PREVIEW_LOG_PATH, PREVIEW_OPEN_PATH, PREVIEW_PATH, PREVIEW_SOURCE_PATH,
    PREVIEW_SOURCE_RESOLVE_PATH, PREVIEW_START_PATH, PREVIEW_STOP_PATH, PREVIEW_TOUCH_PATH,
    PreviewOpening, PreviewRequest, PreviewSource, PreviewSourceMatches,
    ResolvePreviewSourceRequest, TrackId, TrackPreview, TrackPreviewLog,
};
use serde::de::DeserializeOwned;

use super::{ClientError, json_call, json_text};

/// Track の作っているアプリの様子（`GET /v2/track-preview`、#102）。
pub async fn fetch_preview(track: &TrackId) -> Result<TrackPreview, ClientError> {
    json_call("GET", &with_track(PREVIEW_PATH, track), None).await
}

/// アプリの出力の最後（`GET /v2/track-preview/log`）。
pub async fn fetch_preview_log(track: &TrackId) -> Result<TrackPreviewLog, ClientError> {
    json_call("GET", &with_track(PREVIEW_LOG_PATH, track), None).await
}

/// アプリを始める（`POST /v2/track-preview/start`）。使えるようになるのは待たない。
pub async fn start_preview(track: &TrackId) -> Result<TrackPreview, ClientError> {
    write(PREVIEW_START_PATH, track).await
}

/// アプリを止める（`POST /v2/track-preview/stop`）。
pub async fn stop_preview(track: &TrackId) -> Result<TrackPreview, ClientError> {
    write(PREVIEW_STOP_PATH, track).await
}

/// 見ている印を付けて、今の様子を取る（`POST /v2/track-preview/touch`）。
pub async fn touch_preview(track: &TrackId) -> Result<TrackPreview, ClientError> {
    write(PREVIEW_TOUCH_PATH, track).await
}

/// 見る入口の URL を取る（`POST /v2/track-preview/open`）。1回だけ、すぐ使う。
pub async fn open_preview(track: &TrackId) -> Result<PreviewOpening, ClientError> {
    write(PREVIEW_OPEN_PATH, track).await
}

/// 選んだ要素のソースの候補を、worktree のファイルと突き合わせる
/// （`POST /v2/track-preview/source/resolve`）。
pub async fn resolve_preview_source(
    request: &ResolvePreviewSourceRequest,
) -> Result<PreviewSourceMatches, ClientError> {
    json_call(
        "POST",
        PREVIEW_SOURCE_RESOLVE_PATH,
        Some(json_text(request)?),
    )
    .await
}

/// ソースの、`line` の前後（`GET /v2/track-preview/source`）。
pub async fn fetch_preview_source(
    track: &TrackId,
    path: &str,
    line: Option<u32>,
) -> Result<PreviewSource, ClientError> {
    let path = String::from(js_sys::encode_uri_component(path));
    let line = line.map_or(String::new(), |line| format!("&line={line}"));
    let url = format!(
        "{}&path={path}{line}",
        with_track(PREVIEW_SOURCE_PATH, track)
    );
    json_call("GET", &url, None).await
}

fn with_track(path: &str, track: &TrackId) -> String {
    let id = String::from(js_sys::encode_uri_component(&track.0));
    format!("{path}?track={id}")
}

async fn write<T: DeserializeOwned>(path: &str, track: &TrackId) -> Result<T, ClientError> {
    let body = json_text(&PreviewRequest {
        track: track.clone(),
    })?;
    json_call("POST", path, Some(body)).await
}
