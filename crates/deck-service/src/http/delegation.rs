//! bot の書き込みを、いま聞かずに行うかと、聞かずに行ったものの記録（`GET /v2/delegation`、#236）。[`Route`] には
//! 入れないのでここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn show(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: DelegationQuery = query(&uri)?;
            json(s.delegation(&query)?)
        })
        .await
    }

    Router::new().route(DELEGATION_PATH, axum::routing::get(show))
}
