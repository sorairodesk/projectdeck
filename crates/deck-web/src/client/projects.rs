use deck_api::{
    ICON_SUGGESTIONS_PATH, IconSuggestions, ProjectId, ProjectKind, ProjectRoute, ProjectSummary,
    SetProjectActiveRequest, SetProjectKindsRequest, SetSlowRunSettingRequest, SlowRunSetting,
    SlowRunSettingList, SuggestIconsRequest, TrackRoute,
};
use web_sys::{AbortSignal, Blob, RequestInit};

use super::{ClientError, REQUEST_TIMEOUT_MS, fetch, json_call, json_call_within, json_text, send};
use crate::route;

/// 企画の Active を切り替える（`POST /v2/projects/{project}/active`）。
pub async fn set_project_active(
    project: &ProjectId,
    active: bool,
) -> Result<ProjectSummary, ClientError> {
    let body = json_text(&SetProjectActiveRequest { active })?;
    let path = route::api_path(ProjectRoute::SetProjectActive, &[&project.0]);
    json_call("POST", &path, Some(body)).await
}

/// 企画ごとの「遅い」のしきい値（`GET /v2/slow-run-settings`、#1769）。
pub async fn fetch_slow_run_settings() -> Result<SlowRunSettingList, ClientError> {
    json_call("GET", TrackRoute::GetSlowRunSettings.path(), None).await
}

/// 「遅い」のしきい値を保存する（`POST /v2/slow-run-settings`）。省くと既定に戻す。
pub async fn set_slow_run_setting(
    request: &SetSlowRunSettingRequest,
) -> Result<SlowRunSetting, ClientError> {
    let body = json_text(request)?;
    json_call("POST", TrackRoute::SetSlowRunSetting.path(), Some(body)).await
}

/// 企画の種類のタグを置き換える（`POST /v2/projects/{project}/kinds`）。
pub async fn set_project_kinds(
    project: &ProjectId,
    kinds: Vec<ProjectKind>,
) -> Result<ProjectSummary, ClientError> {
    let body = json_text(&SetProjectKindsRequest { kinds })?;
    let path = route::api_path(ProjectRoute::SetProjectKinds, &[&project.0]);
    json_call("POST", &path, Some(body)).await
}

/// 企画のアイコンを登録・変更する（`POST /v2/projects/{project}/icon`）。本文は画像そのもので、
/// `Content-Type` はブラウザが画像の種類から付ける。反映は出来事のストリームで届く。
pub async fn set_project_icon(project: &ProjectId, image: &Blob) -> Result<(), ClientError> {
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_signal(Some(&AbortSignal::timeout_with_u32(REQUEST_TIMEOUT_MS)));
    init.set_body(image);
    fetch(
        &route::api_path(ProjectRoute::SetProjectIcon, &[&project.0]),
        &init,
    )
    .await
    .map(drop)
}

/// 企画のアイコンを削除する（`POST /v2/projects/{project}/icon/remove`）。
pub async fn remove_project_icon(project: &ProjectId) -> Result<(), ClientError> {
    send(
        "POST",
        &route::api_path(ProjectRoute::RemoveProjectIcon, &[&project.0]),
        None,
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    .map(drop)
}

/// アイコンの提案を待つ時間の上限。サービスの上限（README の取得と AI の呼び出し）より少し長くする。
const ICON_SUGGEST_TIMEOUT_MS: u32 = 180_000;

/// 企画のアイコンの候補を AI に選んでもらう（`POST /v2/project-icon-suggestions`、#169）。企画は変わらない。
pub async fn suggest_icons(project: &ProjectId) -> Result<IconSuggestions, ClientError> {
    let body = json_text(&SuggestIconsRequest {
        project: project.clone(),
    })?;
    json_call_within(
        "POST",
        ICON_SUGGESTIONS_PATH,
        Some(body),
        ICON_SUGGEST_TIMEOUT_MS,
    )
    .await
}
