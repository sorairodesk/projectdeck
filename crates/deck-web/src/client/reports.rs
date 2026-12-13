use deck_api::{HistoryCursor, ProjectActivity, ProjectHistory, ProjectId, Rev, WeeklyReview};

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

/// 週ごとの振り返り（`GET /v2/weekly-review?days=…&project=…`、#230）。`path` は
/// [`crate::weekly_review::api_path`] で作る。
pub async fn fetch_weekly_review(path: &str) -> Result<WeeklyReview, ClientError> {
    json_call("GET", path, None).await
}
