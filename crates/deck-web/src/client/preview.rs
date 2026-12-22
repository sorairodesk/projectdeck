use deck_api::{
    PREVIEW_LOG_PATH, PREVIEW_OPEN_PATH, PREVIEW_PATH, PREVIEW_START_PATH, PREVIEW_STOP_PATH,
    PREVIEW_TOUCH_PATH, PreviewOpening, PreviewRequest, TrackId, TrackPreview, TrackPreviewLog,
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
