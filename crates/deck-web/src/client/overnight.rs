use deck_api::{OvernightMode, SetOvernightRequest, SettingsRoute, Timestamp};

use super::{ClientError, json_call, json_text};

/// おやすみモード（#412）の今の状態と、最後に終わった夜（`GET /v2/overnight`）。
pub async fn fetch_overnight() -> Result<OvernightMode, ClientError> {
    json_call("GET", SettingsRoute::GetOvernight.path(), None).await
}

/// おやすみモードを ON にする（`until` は終わる時刻）、ON の間に終わる時刻を変える、OFF にする
/// （`until` は `None`）。`POST /v2/overnight`。何度送っても同じ状態になるので、鍵は付けない。
pub async fn set_overnight(until: Option<Timestamp>) -> Result<OvernightMode, ClientError> {
    let body = json_text(&SetOvernightRequest {
        on: until.is_some(),
        until,
    })?;
    json_call("POST", SettingsRoute::SetOvernight.path(), Some(body)).await
}
