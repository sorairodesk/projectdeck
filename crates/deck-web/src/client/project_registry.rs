use deck_api::{
    AddProjectRequest, CheckProjectRequest, CloneProjectRequest, PROJECT_REGISTRY_SCREEN,
    ProjectCheck, ProjectId, ProjectRegistry, RemoveProjectRequest,
    project_registry_paths as paths,
};

use super::{ClientError, json_text, screen_call, screen_call_within};

/// 確かめる・足すときに待つ長さ。サービスが `gh` を何度か呼ぶ。
const GH_TIMEOUT_MS: u32 = 90_000;

/// 画面から足した企画と、設定のファイルの企画の ID（#419）。
pub async fn fetch_project_registry() -> Result<ProjectRegistry, ClientError> {
    screen_call(paths::PROJECT_REGISTRY, PROJECT_REGISTRY_SCREEN, None).await
}

/// 足す前に、リポジトリと起点の枝を確かめる。何も書かない。
pub async fn check_project(
    repo: String,
    base: Option<String>,
) -> Result<ProjectCheck, ClientError> {
    let body = json_text(&CheckProjectRequest { repo, base })?;
    gh_call(paths::CHECK, body).await
}

/// 企画を足す。同じ中身なら、何度送ってもよい。
pub async fn add_project(request: &AddProjectRequest) -> Result<ProjectRegistry, ClientError> {
    gh_call(paths::PROJECT_REGISTRY, json_text(request)?).await
}

/// 足してある企画の手元の clone の用意を始めるか、失敗したものをやり直す。何度送ってもよい。
pub async fn prepare_project_clone(
    id: ProjectId,
    base: Option<String>,
) -> Result<ProjectRegistry, ClientError> {
    // 起点の枝があるかを `gh` で見る。
    gh_call(paths::CLONE, json_text(&CloneProjectRequest { id, base })?).await
}

/// 足した企画を外す。何度送ってもよい。
pub async fn remove_project(id: ProjectId) -> Result<ProjectRegistry, ClientError> {
    let body = json_text(&RemoveProjectRequest { id })?;
    screen_call(paths::REMOVE, PROJECT_REGISTRY_SCREEN, Some(body)).await
}

async fn gh_call<T: serde::de::DeserializeOwned>(
    path: &str,
    body: String,
) -> Result<T, ClientError> {
    screen_call_within(path, PROJECT_REGISTRY_SCREEN, Some(body), GH_TIMEOUT_MS).await
}
