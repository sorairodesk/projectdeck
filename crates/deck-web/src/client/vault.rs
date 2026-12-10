//! 企画の書類（Deck の Vault、#240・#241）の API。

use deck_api::{
    CreateVaultDocRequest, ProjectId, SaveVaultDocRequest, TrackId, VaultDoc, VaultDocLinks,
    VaultList, VaultRoute, VaultSearchResult, percent_encode,
};

use super::{ClientError, json_call, json_text, new_key};
use crate::route;

fn path_of(route: VaultRoute, project: &ProjectId) -> String {
    route::api_path(route, &[&project.0])
}

/// 書類の一覧（`GET /v2/projects/{project}/vault`）。
pub async fn fetch_vault(project: &ProjectId) -> Result<VaultList, ClientError> {
    json_call("GET", &path_of(VaultRoute::ListVault, project), None).await
}

/// 書類1つの版と本文（`GET …/vault/doc?path=`）。
pub async fn fetch_vault_doc(project: &ProjectId, path: &str) -> Result<VaultDoc, ClientError> {
    let url = format!(
        "{}?path={}",
        path_of(VaultRoute::GetVaultDoc, project),
        percent_encode(path)
    );
    json_call("GET", &url, None).await
}

/// ファイルの中身そのものの URL（`GET …/vault/file?path=`）。画像と PDF を開くのに使う。
pub fn vault_file_url(project: &ProjectId, path: &str) -> String {
    format!(
        "{}?path={}",
        path_of(VaultRoute::GetVaultFile, project),
        percent_encode(path)
    )
}

/// 書類のリンク先・バックリンク・タグ（`GET …/vault/links?path=`）。
pub async fn fetch_vault_links(
    project: &ProjectId,
    path: &str,
) -> Result<VaultDocLinks, ClientError> {
    let url = format!(
        "{}?path={}",
        path_of(VaultRoute::GetVaultLinks, project),
        percent_encode(path)
    );
    json_call("GET", &url, None).await
}

/// 本文とパスの検索（`GET …/vault/search?q=`）。
pub async fn search_vault(project: &ProjectId, q: &str) -> Result<VaultSearchResult, ClientError> {
    let url = format!(
        "{}?q={}",
        path_of(VaultRoute::SearchVault, project),
        percent_encode(q)
    );
    json_call("GET", &url, None).await
}

/// 新しい書類を作る（`POST …/vault/docs`）。`track` を渡すと、その Track に結ぶ。
pub async fn create_vault_doc(
    project: &ProjectId,
    path: &str,
    text: &str,
    track: Option<TrackId>,
) -> Result<VaultDoc, ClientError> {
    let body = json_text(&CreateVaultDocRequest {
        path: path.to_owned(),
        text: text.to_owned(),
        track,
        idempotency_key: new_key(),
    })?;
    json_call(
        "POST",
        &path_of(VaultRoute::CreateVaultDoc, project),
        Some(body),
    )
    .await
}

/// 版を確かめて書類を保存する（`POST …/vault/doc`）。他で書き換わっていれば `conflict`。
pub async fn save_vault_doc(
    project: &ProjectId,
    path: &str,
    text: &str,
    version: &str,
) -> Result<VaultDoc, ClientError> {
    let body = json_text(&SaveVaultDocRequest {
        path: path.to_owned(),
        text: text.to_owned(),
        version: version.to_owned(),
    })?;
    json_call(
        "POST",
        &path_of(VaultRoute::SaveVaultDoc, project),
        Some(body),
    )
    .await
}
