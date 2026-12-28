//! Track の場所（`GET /v2/track-places`、#488 の1段目）。画面と CLI の読み取りに使う。
//! [`Route`] には入れないのでここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 引くのは service の [`Service::track_places`] で、問い合わせと応答はどちらも deck-api の型
//! （[`TrackPlacesQuery`]・[`TrackPlacesList`]）のまま。

use tokio::sync::Semaphore;

use super::*;

/// 同時に引く数。変更（diff）を読む枠は1つの要求が長く持つことがあるので、待たないよう別にする。
static READS: Semaphore = Semaphore::const_new(2);

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn places(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        let slot = match READS.acquire().await {
            Ok(slot) => slot,
            Err(error) => return error_response(internal(error.to_string())),
        };
        blocking(service, move |s| {
            let _slot = slot;
            let query: TrackPlacesQuery = query(&uri)?;
            json(s.track_places(&query)?)
        })
        .await
    }

    Router::new().route(TRACK_PLACES_PATH, axum::routing::get(places))
}
