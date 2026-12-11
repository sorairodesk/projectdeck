use deck_api::{ProjectId, ProjectMod, ProjectModList, SetProjectModRequest, UiPickRoute};

use super::{ClientError, json_call, json_text};
use crate::route;

/// 企画の mod の設定（`GET /v2/projects/{project}/mods`）。
pub async fn fetch_project_mods(project: &ProjectId) -> Result<ProjectModList, ClientError> {
    json_call(
        "GET",
        &route::api_path(UiPickRoute::ListProjectMods, &[&project.0]),
        None,
    )
    .await
}

/// mod の設定を置き換える（`POST …/mods`）。条件が重なれば `conflict`。
pub async fn set_project_mod(
    project: &ProjectId,
    request: &SetProjectModRequest,
) -> Result<ProjectMod, ClientError> {
    let body = json_text(request)?;
    json_call(
        "POST",
        &route::api_path(UiPickRoute::SetProjectMod, &[&project.0]),
        Some(body),
    )
    .await
}
