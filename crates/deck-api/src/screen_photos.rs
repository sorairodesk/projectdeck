//! bot が残した、作っているアプリの画面の写真（#1225）。作業のセッションが `screen_photo` の `keep` で Track に
//! 残したものを、Deck の中だけで見せる。写真の中の文字は伏せられないので、外へは出さない。
//!
//! Swift には書き出さず（typeshare なし）、[`crate::Route`] にも入れない（[`crate::PREVIEW_PATH`] と同じ）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Timestamp, TrackId};

/// Track の写真（`GET`、問い合わせは [`TrackPhotosQuery`]、応答は [`TrackPhotos`]）。
pub const TRACK_PHOTOS_PATH: &str = "/v2/track-photos";
/// 写真の中身（`GET`、問い合わせは [`TrackPhotoQuery`]、応答は PNG）。
pub const TRACK_PHOTO_PATH: &str = "/v2/track-photo";

/// どの Track の写真か。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPhotosQuery {
    pub track: TrackId,
}

/// どの写真か。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPhotoQuery {
    pub track: TrackId,
    /// [`TrackPhoto::id`]。
    pub id: String,
}

/// Track の写真。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPhotos {
    pub track: TrackId,
    /// この Deck が、画面を開く道具を bot に渡しているか。渡していなければ `photos` は空。
    pub enabled: bool,
    /// 幅ごとにいちばん新しいもの（PC、スマホの順）。ない幅は省く。
    pub photos: Vec<TrackPhoto>,
}

/// 1枚の写真。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPhoto {
    pub id: String,
    pub width: PhotoWidth,
    pub taken_at: Timestamp,
    pub state: PhotoState,
    /// [`PhotoState::Unknown`] のわけ（画面に出せる文）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// どの幅で撮ったか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PhotoWidth {
    Pc,
    Phone,
}

/// 写真が、今の画面のものか。画面のファイル（`screen.json` の `files`）の中身で比べる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PhotoState {
    /// 撮ってから、画面のファイルは変わっていない。
    Current,
    /// 撮ったあとに、画面のファイルが変わった。
    Outdated,
    /// 比べられない。
    Unknown,
}
