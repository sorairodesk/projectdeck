//! 検索の質の記録（[`deck_api::search_log_paths`]、#218）。今は Web 版と CLI だけが使い、[`Route`] に
//! 入れないので、ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::{get, post};
    use deck_api::{SearchLogBatch, SearchStatsQuery, search_log_paths};

    async fn stats(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: SearchStatsQuery = query(&uri)?;
            json(s.search_stats(&query)?)
        })
        .await
    }
    async fn record(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        blocking(service, move |s| {
            let batch: SearchLogBatch = body(&headers, &payload)?;
            s.record_searches(&batch)?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
        .await
    }

    Router::new()
        .route(search_log_paths::SEARCH_LOG, post(record))
        .route(search_log_paths::SEARCH_STATS, get(stats))
}
