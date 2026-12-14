//! Track ごとの時間の使い方（`GET /v2/time-use`、#254 の②）。利用者と MCP の読み取りに使う。
//! [`Route`] には入れないのでここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn time_use(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: TimeUseQuery = query(&uri)?;
            json(s.time_use(&query)?)
        })
        .await
    }

    Router::new().route(TIME_USE_PATH, axum::routing::get(time_use))
}
