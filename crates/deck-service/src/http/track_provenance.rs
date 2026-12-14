//! Track の出所（`GET /v2/track-provenance?track=…`、#319）。[`Route`] には入れないのでここで足す。
//! ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn provenance(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: TrackProvenanceQuery = query(&uri)?;
            json(s.track_provenance(&query.track)?)
        })
        .await
    }

    Router::new().route(TRACK_PROVENANCE_PATH, axum::routing::get(provenance))
}
