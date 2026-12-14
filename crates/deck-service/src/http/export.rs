//! 判断の記録の書き出し（[`deck_api::export_paths`]、#207）。今は CLI と手で読むためのもので、
//! [`Route`] に入れないので、ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::get;
    use deck_api::{ExportQuery, export_paths};

    async fn export(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: ExportQuery = query(&uri)?;
            json(s.export(&query)?)
        })
        .await
    }

    Router::new().route(export_paths::EXPORT, get(export))
}
