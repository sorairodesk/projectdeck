use deck_api::{TRACK_PHOTO_PATH, TRACK_PHOTOS_PATH, TrackId, TrackPhotos, percent_encode};

use super::{ClientError, json_call};

/// bot が Track に残した画面の写真（`GET /v2/track-photos`、#1225）。
pub async fn fetch_track_photos(track: &TrackId) -> Result<TrackPhotos, ClientError> {
    let url = format!("{TRACK_PHOTOS_PATH}?track={}", percent_encode(&track.0));
    json_call("GET", &url, None).await
}

/// 写真の中身の URL（`GET /v2/track-photo`）。
pub fn track_photo_url(track: &TrackId, id: &str) -> String {
    let (track, id) = (percent_encode(&track.0), percent_encode(id));
    format!("{TRACK_PHOTO_PATH}?track={track}&id={id}")
}
