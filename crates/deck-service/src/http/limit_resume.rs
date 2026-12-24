//! 利用枠が切れて止まった会話の続き（#1223、`service/limit_resume.rs`）の一覧と操作。[`Route`] には入れないので
//! ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

async fn list(State(service): State<Arc<Service>>) -> Response {
    blocking(service, move |s| json(s.limit_resumes()?)).await
}

/// 本文を読んで、書いたあとの一覧を返す。
async fn write<T: DeserializeOwned + Send + 'static>(
    service: Arc<Service>,
    headers: HeaderMap,
    payload: Body,
    run: fn(&Service, T) -> Result<LimitResumeList, ApiError>,
) -> Response {
    let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
        Ok(payload) => payload,
        Err(error) => {
            return body_error_response(error, || {
                format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
            });
        }
    };
    blocking(service, move |s| json(run(&s, body(&headers, &payload)?)?)).await
}

async fn set(State(service): State<Arc<Service>>, headers: HeaderMap, payload: Body) -> Response {
    write(service, headers, payload, Service::set_limit_resume).await
}

async fn cancel(
    State(service): State<Arc<Service>>,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    write(
        service,
        headers,
        payload,
        |s, request: CancelLimitResumeRequest| s.cancel_limit_resume(&request),
    )
    .await
}

pub(super) fn routes() -> Router<Arc<Service>> {
    Router::new()
        .route(LIMIT_RESUME_PATH, axum::routing::get(list).post(set))
        .route(LIMIT_RESUME_CANCEL_PATH, post(cancel))
}
