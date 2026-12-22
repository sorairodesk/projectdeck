//! 答えたあとの判断待ちに付ける「材料が足りなかった」の印（[`deck_api::ATTENTION_FEEDBACK_PATH`]、#226）。
//! 今は Web 版だけが使い、[`Route`] に入れないので、ここで足す。ほかの API と同じく、Host・トークン・Origin の
//! 確かめを通る。bot・クラウドのエージェント・窓口の道具にはない。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use deck_api::{ATTENTION_FEEDBACK_PATH, SetMaterialMarkRequest};

    async fn list(State(service): State<Arc<Service>>) -> Response {
        blocking(service, |s| json(s.material_marks()?)).await
    }
    async fn set(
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
            let request: SetMaterialMarkRequest = body(&headers, &payload)?;
            s.set_material_mark(&request)?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
        .await
    }

    Router::new().route(ATTENTION_FEEDBACK_PATH, axum::routing::get(list).put(set))
}
