//! MCP の道具の範囲（[`deck_api::mcp_scope_paths`]、#244）。今は Web 版だけが使い、[`Route`] に
//! 入れないので、ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::get;
    use deck_api::{McpScopes, mcp_scope_paths};

    async fn read(State(service): State<Arc<Service>>) -> Response {
        blocking(service, move |s| json(s.mcp_scopes())).await
    }
    async fn write(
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
            let scopes: McpScopes = body(&headers, &payload)?;
            json(s.save_mcp_scopes(&scopes)?)
        })
        .await
    }

    Router::new().route(mcp_scope_paths::MCP_SCOPES, get(read).put(write))
}
