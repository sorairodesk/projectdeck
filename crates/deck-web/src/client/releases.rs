use deck_api::{
    AttentionId, ProjectId, ReleaseList, ReleaseMaterialText, RepoRef, StartReleaseRequest,
    release_paths,
};

use super::{ClientError, json_call, json_text};
use crate::releases;

/// main へ入れる前の材料の一覧（`GET /v2/release-candidates?project=…`、#252）。
pub async fn fetch_releases(project: ProjectId) -> Result<ReleaseList, ClientError> {
    json_call("GET", &releases::api_path(&project), None).await
}

/// 材料の全部（`GET /v2/release-candidates/material?id=…`）。
pub async fn fetch_release_material(id: &AttentionId) -> Result<ReleaseMaterialText, ClientError> {
    json_call("GET", &releases::material_path(id), None).await
}

/// 材料を裏で集め始める（`POST /v2/release-candidates`）。
pub async fn start_release(project: ProjectId, repo: RepoRef) -> Result<ReleaseList, ClientError> {
    let body = json_text(&StartReleaseRequest {
        project,
        repo: Some(repo),
    })?;
    json_call("POST", release_paths::RELEASE_CANDIDATES, Some(body)).await
}
