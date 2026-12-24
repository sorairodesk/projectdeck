use deck_api::schedule_paths::CHECK;
use deck_api::{ProjectId, SCHEDULES_SCREEN, ScheduleList, ScheduleRef, ScheduleTest};

use super::{ClientError, json_text, screen_call, screen_call_within};
use crate::schedules;

/// 「試す」を待つ上限。コマンドの上限（300秒）に、始めと終わりの分を足す。
const CHECK_TIMEOUT_MS: u32 = 330_000;

/// 企画の予定の一覧（`GET /v2/schedules?project=…`、#843）。
pub async fn fetch_schedules(project: ProjectId) -> Result<ScheduleList, ClientError> {
    screen_call(&schedules::api_path(&project), SCHEDULES_SCREEN, None).await
}

/// 予定に書く。`path` は [`deck_api::schedule_paths`] のもの、`body` はその要求の JSON。書いたあとの一覧が返る。
pub async fn write_schedules(path: &str, body: String) -> Result<ScheduleList, ClientError> {
    screen_call(path, SCHEDULES_SCREEN, Some(body)).await
}

/// 確かめのコマンドを、その場で1回動かす（`POST /v2/schedules/check`）。
pub async fn check_schedule(target: &ScheduleRef) -> Result<ScheduleTest, ClientError> {
    let body = Some(json_text(target)?);
    screen_call_within(CHECK, SCHEDULES_SCREEN, body, CHECK_TIMEOUT_MS).await
}
