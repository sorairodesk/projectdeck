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

    async fn open(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let Some(origin) = deck_origin(&headers) else {
            return error_response(invalid("Host がない".into()));
        };
        let mut response = write(service, headers, payload, move |s, track| {
            s.open_track_preview(track, &origin)
        })
        .await;
        // 切符が入っている。
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    async fn resolve(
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
        reading(service, move |s| {
            let request: ResolvePreviewSourceRequest = body(&headers, &payload)?;
            json(s.resolve_preview_source(&request)?)
        })
        .await
    }
    async fn source(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        reading(service, move |s| {
            let query: PreviewSourceQuery = query(&uri)?;
            json(s.preview_source(&query)?)
        })
        .await
    }

    Router::new()
        .route(PREVIEW_SOURCE_RESOLVE_PATH, post(resolve))
        .route(PREVIEW_SOURCE_PATH, get(source))
        .route(PREVIEW_OPEN_PATH, post(open))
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

/// `git` を動かして読む要求。変更（diff）と同じ枠が空くのを待つ。
async fn reading(
    service: Arc<Service>,
    run: impl FnOnce(&Service) -> Result<Response, ApiError> + Send + 'static,
) -> Response {
    let slot = match service.diff_read_slots().acquire_owned().await {
        Ok(slot) => slot,
        Err(error) => return error_response(internal(error.to_string())),
    };
    blocking(service, move |s| {
        let _slot = slot;
        run(s)
    })
    .await
}

/// Deck を開いているオリジン。`Host` と `Origin` は、ここへ来る前に確かめてある（合っている）。
fn deck_origin(headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let https = headers
        .get(header::ORIGIN)
        .is_some_and(|origin| origin.as_bytes().starts_with(b"https://"));
    Some(format!("{}://{host}", if https { "https" } else { "http" }))
}

/// 本文の Track に `run` を行い、その結果を返す。
async fn write<T: Serialize + 'static>(
    service: Arc<Service>,
    headers: HeaderMap,
    payload: Body,
    run: impl FnOnce(&Service, &TrackId) -> Result<T, ApiError> + Send + 'static,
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
