//! 作業を始めるのを待たせているわけと、始めた・待った数の集計（`GET /v2/start-stats`、#484）。[`Route`] には入れないので
//! ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn stats(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: StartStatsQuery = query(&uri)?;
            json(s.start_stats(&query)?)
        })
        .await
    }

    Router::new().route(START_STATS_PATH, axum::routing::get(stats))
}
