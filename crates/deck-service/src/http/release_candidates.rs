//! main へ入れる前の材料（[`deck_api::release_paths`]、#252）。今は Web 版だけが使い、[`Route`] に入れないので、
//! ここで足す。材料には PR の題と本文の行が入るので、MCP にも出さない。ほかの API と同じく、Host・トークン・
//! Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::get;
    use deck_api::{ReleaseMaterialQuery, ReleaseQuery, StartReleaseRequest, release_paths};

    async fn list(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: ReleaseQuery = query(&uri)?;
            json(s.releases(&query.project)?)
        })
        .await
    }
    async fn material(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: ReleaseMaterialQuery = query(&uri)?;
            json(s.release_material(&query.id)?)
        })
        .await
    }
    // 材料は裏で集めるので、すぐ返る。
    async fn start(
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
        let shared = service.clone();
        blocking(service, move |_| {
            let request: StartReleaseRequest = body(&headers, &payload)?;
            json(shared.start_release(&request)?)
        })
        .await
    }

    Router::new()
        .route(release_paths::RELEASE_CANDIDATES, get(list).post(start))
        .route(release_paths::RELEASE_MATERIAL, get(material))
}
