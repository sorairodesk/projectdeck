use deck_api::schedule_paths::CHECK;
use deck_api::{
    ProjectId, SCHEDULES_SCREEN, SCREEN_HEADER, ScheduleList, ScheduleRef, ScheduleTest,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsValue;
use web_sys::{AbortSignal, Headers, RequestInit};

use super::{ClientError, REQUEST_TIMEOUT_MS, decode, fetch, json_text, offline};
use crate::schedules;

/// 「試す」を待つ上限。コマンドの上限（300秒）に、始めと終わりの分を足す。
const CHECK_TIMEOUT_MS: u32 = 330_000;

/// 企画の予定の一覧（`GET /v2/schedules?project=…`、#843）。
pub async fn fetch_schedules(project: ProjectId) -> Result<ScheduleList, ClientError> {
    call(&schedules::api_path(&project), None, REQUEST_TIMEOUT_MS).await
}

/// 予定に書く。`path` は [`deck_api::schedule_paths`] のもの。書いたあとの一覧が返る。
pub async fn write_schedules(
    path: &str,
    body: &impl Serialize,
) -> Result<ScheduleList, ClientError> {
    call(path, Some(json_text(body)?), REQUEST_TIMEOUT_MS).await
}

/// 確かめのコマンドを、その場で1回動かす（`POST /v2/schedules/check`）。
pub async fn check_schedule(target: &ScheduleRef) -> Result<ScheduleTest, ClientError> {
    call(CHECK, Some(json_text(target)?), CHECK_TIMEOUT_MS).await
}

/// 本文があれば `POST`、なければ `GET`。サービスは、画面の印（[`SCREEN_HEADER`]）のある要求だけを
/// 人のものとみなし、印がなければ書き込みを断り、読んでもコマンドを返さない。
async fn call<T: DeserializeOwned>(
    path: &str,
    body: Option<String>,
    timeout_ms: u32,
) -> Result<T, ClientError> {
    let headers = Headers::new().map_err(offline)?;
    headers
        .set(SCREEN_HEADER, SCHEDULES_SCREEN)
        .map_err(offline)?;
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_signal(Some(&AbortSignal::timeout_with_u32(timeout_ms)));
    if let Some(body) = body {
        init.set_method("POST");
        headers
            .set("content-type", "application/json")
            .map_err(offline)?;
        init.set_body(&JsValue::from_str(&body));
    }
    init.set_headers(&headers);
    decode(&fetch(path, &init).await?).await
}
