use deck_api::{
    Detail, Rev, SourceStatus, StateRoute, StateSnapshot, TimelinePage, WorkDetail, WorkRef,
};

use super::{
    ClientError, REQUEST_TIMEOUT_MS, decode_text, detail_param, json_call, response_text, send,
};
use crate::route;
use crate::timeline;

/// 全体のスナップショットを取る（`GET /v2/state`）。届いた文字列も返す（ブラウザに残すのに使う、[`crate::cache`]）。
pub async fn fetch_state() -> Result<(StateSnapshot, String), ClientError> {
    let path = StateRoute::GetState.path();
    let response = send("GET", path, None, Some(REQUEST_TIMEOUT_MS)).await?;
    let text = response_text(&response).await?;
    Ok((decode_text(&text)?, text))
}

/// 作業の Issue と PR（`GET /v2/projects/{project}/works/{owner}/{repo}/{issue}?detail=…`）。
/// 通常は差分も受け取り、省通信では差分を省く。
pub async fn fetch_work_detail(work: &WorkRef, detail: Detail) -> Result<WorkDetail, ClientError> {
    let path = route::api_path(
        StateRoute::GetWorkDetail,
        &[
            &work.project.0,
            &work.repo.owner,
            &work.repo.name,
            &work.issue.0.to_string(),
        ],
    );
    json_call(
        "GET",
        &format!("{path}?detail={}", detail_param(detail)),
        None,
    )
    .await
}

/// GitHub から取り直すよう頼む（`POST /v2/sources/refresh`）。上のバーの「更新」から呼ぶ。
pub async fn refresh_sources() -> Result<SourceStatus, ClientError> {
    json_call("POST", StateRoute::RefreshSources.path(), None).await
}

/// 全体の流れの1ページ（`GET /v2/timeline?before=…&limit=…`）。版の降順。
pub async fn fetch_timeline(before: Option<Rev>) -> Result<TimelinePage, ClientError> {
    json_call("GET", &timeline::api_path(before), None).await
}
