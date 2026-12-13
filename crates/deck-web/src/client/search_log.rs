use deck_api::{SearchEvent, SearchLogBatch, search_log_paths};

use super::{ClientError, REQUEST_TIMEOUT_MS, json_text, send_with};

/// 検索1回を送る（`POST /v2/search-log`、#218）。画面を離れる間際にも送るので `keepalive` にする。
/// 応答の本文はない。
pub async fn send_search(event: SearchEvent) -> Result<(), ClientError> {
    let batch = SearchLogBatch {
        events: vec![event],
    };
    send_with(
        "POST",
        search_log_paths::SEARCH_LOG,
        Some(json_text(&batch)?),
        Some(REQUEST_TIMEOUT_MS),
        true,
    )
    .await
    .map(|_| ())
}

/// 検索を送る。失敗しても画面には出さない（記録が欠けるだけ）。
pub fn report_search(event: Option<SearchEvent>) {
    if let Some(event) = event {
        wasm_bindgen_futures::spawn_local(async move {
            let _ = send_search(event).await;
        });
    }
}
