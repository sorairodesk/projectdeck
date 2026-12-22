use deck_api::{
    CalibrationStats, HistoryCursor, ProjectActivity, ProjectHistory, ProjectId, Rev,
    TimeUseReport, WeeklyPicksRequest, WeeklyReview, weekly_review_paths,
};

use super::{ClientError, json_call, json_call_within, json_text};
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

/// 判断の答え合わせの集計（`GET /v2/calibration-stats?weeks=…&project=…`、#216）。`path` は
/// [`crate::weekly_review::calibration_path`] で作る。
pub async fn fetch_calibration_stats(path: &str) -> Result<CalibrationStats, ClientError> {
    json_call("GET", path, None).await
}

/// 期間を決めた時間の使い方（`GET /v2/time-use?since=…&until=…&project=…`、#254）。`path` は
/// [`crate::weekly_review::decision_times_path`] で作る。
pub async fn fetch_time_use_at(path: &str) -> Result<TimeUseReport, ClientError> {
    json_call("GET", path, None).await
}

/// 来週の材料を選ぶのを待つ時間。サービスは `claude` を最大3分待つ。
const PICKS_TIMEOUT_MS: u32 = 200_000;

/// 来週の材料を AI に選ばせる（`POST /v2/weekly-review/picks`、#230）。答えは振り返り全体。
pub async fn ask_weekly_picks(request: &WeeklyPicksRequest) -> Result<WeeklyReview, ClientError> {
    let body = json_text(request)?;
    json_call_within(
        "POST",
        weekly_review_paths::WEEKLY_PICKS,
        Some(body),
        PICKS_TIMEOUT_MS,
    )
    .await
}
