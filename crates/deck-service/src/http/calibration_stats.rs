//! 答え合わせの集計（`GET /v2/calibration-stats`、#216 の②）。利用者と CLI の読み取りに使う。
//! [`Route`] には入れないのでここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 数えるのは service の [`Service::calibration_stats`] で、問い合わせと応答はどちらも deck-api の型
//! （[`CalibrationStatsQuery`]・[`CalibrationStats`]）のまま。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn stats(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: CalibrationStatsQuery = query(&uri)?;
            json(s.calibration_stats(&query)?)
        })
        .await
    }

    Router::new().route(CALIBRATION_STATS_PATH, axum::routing::get(stats))
}
