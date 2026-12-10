use deck_api::{HistoryCursor, ProjectActivity, ProjectHistory, ProjectId, Rev};

use super::{ClientError, json_call};
use crate::{activity, reports};

/// 企画の「動き」の1ページ（`GET /v2/projects/{project}/activity?before=…&limit=…`）。
pub async fn fetch_project_activity(
    project: &ProjectId,
    before: Option<Rev>,
) -> Result<ProjectActivity, ClientError> {
    json_call("GET", &activity::api_path(project, before), None).await
}

/// 企画の履歴の1ページ（`GET /v2/projects/{project}/history?before=…&limit=…`）。
pub async fn fetch_project_history(
    project: &ProjectId,
    before: Option<&HistoryCursor>,
) -> Result<ProjectHistory, ClientError> {
    json_call("GET", &reports::api_path(project, before), None).await
}
