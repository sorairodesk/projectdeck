use deck_api::{
    DataHostChoice, Device, DeviceList, DeviceRoute, HostCapacityList, HostId, HostStatus,
    McpCallPage, McpCallQuery, McpImportPreview, McpImportRequest, McpServerList,
    McpServerNameRequest, McpServerTest, ProjectHosts, ProjectId, SetDeviceAvailableRequest,
    SetMcpServerRequest, SetProjectHostsRequest, SettingsRoute, WorkHostChoice,
};

use super::{ClientError, json_call, json_text};
use crate::route;

/// サービスの PC の稼働状況（`GET /v2/host-status`）。
pub async fn fetch_host_status() -> Result<HostStatus, ClientError> {
    json_call("GET", DeviceRoute::GetHostStatus.path(), None).await
}

/// ホストごとの空き（`GET /v2/host-capacity`）。
pub async fn fetch_host_capacity() -> Result<HostCapacityList, ClientError> {
    json_call("GET", DeviceRoute::GetHostCapacity.path(), None).await
}

/// 費用の台帳（`GET /v2/cost-ledger`、#229）。期間は省いて直近7日。
pub async fn fetch_cost_ledger() -> Result<deck_api::CostLedger, ClientError> {
    json_call("GET", DeviceRoute::GetCostLedger.path(), None).await
}

/// 期間を決めた費用の台帳（#229）。`path` は [`crate::cost_ledger::api_path`] で作る。
pub async fn fetch_cost_ledger_at(path: &str) -> Result<deck_api::CostLedger, ClientError> {
    json_call("GET", path, None).await
}

/// 実績表（`GET /v2/run-tally`、#247 の③）。企画で絞れる。
pub async fn fetch_run_tally(
    query: &deck_api::RunTallyQuery,
) -> Result<deck_api::RunTallyTable, ClientError> {
    json_call("GET", &crate::run_tally::api_path(query), None).await
}

/// 開発に使う端末と、その「開発に使える」の印（`GET /v2/devices`）。
pub async fn fetch_devices() -> Result<DeviceList, ClientError> {
    json_call("GET", DeviceRoute::ListDevices.path(), None).await
}

/// 端末の「開発に使える」の印を切り替える（`POST /v2/devices/{device}/available`）。
pub async fn set_device_available(device: &HostId, available: bool) -> Result<Device, ClientError> {
    let body = json_text(&SetDeviceAvailableRequest { available })?;
    let path = route::api_path(DeviceRoute::SetDeviceAvailable, &[&device.0]);
    json_call("POST", &path, Some(body)).await
}

/// 企画の作業の PC とデータの PC を決める（`POST /v2/projects/{project}/hosts`）。`None` は変えない。
pub async fn set_project_hosts(
    project: &ProjectId,
    work: Option<WorkHostChoice>,
    data: Option<DataHostChoice>,
) -> Result<ProjectHosts, ClientError> {
    let body = json_text(&SetProjectHostsRequest { work, data })?;
    let path = route::api_path(DeviceRoute::SetProjectHosts, &[&project.0]);
    json_call("POST", &path, Some(body)).await
}

/// MCP の窓口で呼ばれた道具の履歴の1ページ（`GET /v2/mcp-calls`）。
pub async fn fetch_mcp_calls(query: &McpCallQuery) -> Result<McpCallPage, ClientError> {
    json_call("GET", &crate::mcp_calls::api_path(query), None).await
}

/// MCP の道具の範囲と、道具の種類の一覧（`GET /v2/mcp-scopes`、#244）。
pub async fn fetch_mcp_scopes() -> Result<deck_api::McpScopesView, ClientError> {
    json_call("GET", deck_api::mcp_scope_paths::MCP_SCOPES, None).await
}

/// MCP の道具の範囲を保存する（`PUT /v2/mcp-scopes`、#244）。
pub async fn save_mcp_scopes(
    scopes: &deck_api::McpScopes,
) -> Result<deck_api::McpScopesView, ClientError> {
    let body = json_text(scopes)?;
    json_call("PUT", deck_api::mcp_scope_paths::MCP_SCOPES, Some(body)).await
}

/// Deck の側が使う MCP サーバーの一覧（`GET /v2/mcp-servers`、#88）。値は返らない。
pub async fn fetch_mcp_servers() -> Result<McpServerList, ClientError> {
    json_call("GET", SettingsRoute::ListMcpServers.path(), None).await
}

/// MCP サーバーを足すか直す（`POST /v2/mcp-servers`）。
pub async fn set_mcp_server(request: &SetMcpServerRequest) -> Result<McpServerList, ClientError> {
    let body = json_text(request)?;
    json_call("POST", SettingsRoute::SetMcpServer.path(), Some(body)).await
}

/// MCP サーバーを消す（`POST /v2/mcp-servers/delete`）。
pub async fn delete_mcp_server(name: &str) -> Result<McpServerList, ClientError> {
    let body = json_text(&McpServerNameRequest { name: name.into() })?;
    json_call("POST", SettingsRoute::DeleteMcpServer.path(), Some(body)).await
}

/// MCP サーバーにつながるか試す（`POST /v2/mcp-servers/test`）。
pub async fn test_mcp_server(name: &str) -> Result<McpServerTest, ClientError> {
    let body = json_text(&McpServerNameRequest { name: name.into() })?;
    json_call("POST", SettingsRoute::TestMcpServer.path(), Some(body)).await
}

/// MCP サーバーの取り込みの候補を見る（`POST /v2/mcp-servers/import/preview`）。
pub async fn preview_mcp_import(
    request: &McpImportRequest,
) -> Result<McpImportPreview, ClientError> {
    let body = json_text(request)?;
    json_call("POST", SettingsRoute::PreviewMcpImport.path(), Some(body)).await
}

/// 選んだ候補を取り込む（`POST /v2/mcp-servers/import`）。
pub async fn import_mcp_servers(request: &McpImportRequest) -> Result<McpServerList, ClientError> {
    let body = json_text(request)?;
    json_call("POST", SettingsRoute::ImportMcpServers.path(), Some(body)).await
}
