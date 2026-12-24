//! bot が残した画面の写真（[`deck_api::TRACK_PHOTOS_PATH`]・[`deck_api::TRACK_PHOTO_PATH`]、#1225）。
//! [`Route`] には入れないのでここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use tokio::sync::Semaphore;

use super::*;

/// 同時に比べる数。画面のファイルを全部読むので、変更（diff）などを待たせないよう別に数える。
static READS: Semaphore = Semaphore::const_new(2);

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::get;

    async fn photos(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        let slot = match READS.acquire().await {
            Ok(slot) => slot,
            Err(error) => return error_response(internal(error.to_string())),
        };
        blocking(service, move |s| {
            let _slot = slot;
            let query: TrackPhotosQuery = query(&uri)?;
            json(s.track_photos(&query.track)?)
        })
        .await
    }

    async fn photo(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let TrackPhotoQuery { track, id } = query(&uri)?;
            let png = s.track_photo(&track, &id)?;
            let mut response = ([(header::CONTENT_TYPE, "image/png")], png).into_response();
            let out = response.headers_mut();
            // 同じ ID の中身は変わらない。
            out.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=3600"),
            );
            guard_image(out);
            Ok(response)
        })
        .await
    }

    Router::new()
        .route(TRACK_PHOTOS_PATH, get(photos))
        .route(TRACK_PHOTO_PATH, get(photo))
}
