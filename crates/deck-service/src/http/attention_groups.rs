//! `/v2/attention/groups`：似た判断待ちの組の記録（#270）。振り分けは `attention.rs`。

use super::*;

/// `POST`：まとめて送った答えを1件の記録に残す。
pub(super) fn record(
    service: &Arc<Service>,
    headers: &HeaderMap,
    payload: &[u8],
) -> Result<Response, ApiError> {
    json(service.record_group_answer(body(headers, payload)?)?)
}

/// `GET`：まとめて送った答えと、答えの食い違いの記録。
pub(super) fn list(service: &Arc<Service>) -> Result<Response, ApiError> {
    json(service.attention_group_log()?)
}
