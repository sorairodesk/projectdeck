//! 企画のアイコンの提案（`POST /v2/project-icon-suggestions`、#169）。今は Web 版だけが使い、[`Route`] に
//! 入れないので、ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 応答は AI が選び終わるまで返らない。待っている間に画面が閉じても、結果は捨てるだけで何も変わらない。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn suggest(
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
            let request: SuggestIconsRequest = body(&headers, &payload)?;
            json(s.suggest_icons(&request)?)
        })
        .await
    }

    Router::new().route(ICON_SUGGESTIONS_PATH, post(suggest))
}
