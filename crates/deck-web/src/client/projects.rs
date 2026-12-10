use deck_api::{
    ProjectId, ProjectKind, ProjectRoute, ProjectSummary, SetProjectActiveRequest,
    SetProjectKindsRequest,
};
use web_sys::{AbortSignal, File, RequestInit};

use super::{ClientError, REQUEST_TIMEOUT_MS, fetch, json_call, json_text, send};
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
/// `Content-Type` はブラウザがファイルの種類から付ける。反映は出来事のストリームで届く。
pub async fn set_project_icon(project: &ProjectId, image: &File) -> Result<(), ClientError> {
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
