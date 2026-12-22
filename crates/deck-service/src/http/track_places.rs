//! Track の場所（`GET /v2/track-places`、#488 の1段目）。画面と CLI の読み取りに使う。
//! [`Route`] には入れないのでここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 引くのは service の [`Service::track_places`] で、問い合わせと応答はどちらも deck-api の型
//! （[`TrackPlacesQuery`]・[`TrackPlacesList`]）のまま。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn places(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        // worktree の変更を読む要求と同じ枠で、同時に動かす git の数を抑える。
        let slot = match service.diff_read_slots().acquire_owned().await {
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
