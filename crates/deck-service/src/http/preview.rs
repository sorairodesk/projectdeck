//! 作っているアプリのプレビュー（[`deck_api::PREVIEW_PATH`] から下、#102）。[`Route`] には入れないので
//! ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::{get, post};

    async fn status(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: PreviewQuery = query(&uri)?;
            json(s.track_preview(&query.track)?)
        })
        .await
    }
    async fn log(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: PreviewQuery = query(&uri)?;
            json(s.track_preview_log(&query.track)?)
        })
        .await
    }

    Router::new()
        .route(PREVIEW_PATH, get(status))
        .route(PREVIEW_LOG_PATH, get(log))
        .route(
            PREVIEW_START_PATH,
            post(|State(service), headers, payload| {
                write(service, headers, payload, Service::start_track_preview)
            }),
        )
        .route(
            PREVIEW_STOP_PATH,
            post(|State(service), headers, payload| {
                write(service, headers, payload, Service::stop_track_preview)
            }),
        )
        .route(
            PREVIEW_TOUCH_PATH,
            post(|State(service), headers, payload| {
                write(service, headers, payload, Service::touch_track_preview)
            }),
        )
}

/// 本文の Track に `run` を行い、そのあとの様子を返す。
async fn write(
    service: Arc<Service>,
    headers: HeaderMap,
    payload: Body,
    run: fn(&Service, &TrackId) -> Result<TrackPreview, ApiError>,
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
        let request: PreviewRequest = body(&headers, &payload)?;
        json(run(s, &request.track)?)
    })
    .await
}
