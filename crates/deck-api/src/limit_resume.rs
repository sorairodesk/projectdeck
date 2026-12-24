//! 利用枠が切れて止まった会話を、枠が戻ったあとに同じ会話で続けるところの一覧と操作（#1223）。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{CoordinatorId, SessionId, Timestamp, TrackId};

/// 一覧（`GET`）と、全体の入・切（`POST`、本文は [`SetLimitResumeRequest`]）。応答はどちらも [`LimitResumeList`]。
/// 書き込みには [`crate::SCREEN_HEADER`] が要る。
pub const LIMIT_RESUME_PATH: &str = "/v2/limit-resume";
/// [`LIMIT_RESUME_PATH`] での [`crate::SCREEN_HEADER`] の値。
pub const LIMIT_RESUME_SCREEN: &str = "limit-resume";
/// 1つの会話の自動の続きをやめる（`POST`、本文は [`CancelLimitResumeRequest`]。応答は [`LimitResumeList`]）。
pub const LIMIT_RESUME_CANCEL_PATH: &str = "/v2/limit-resume/cancel";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LimitResumeList {
    /// 枠が戻ったら自動で続けるか。
    pub enabled: bool,
    /// 止まった会話。止まったのが早い順。
    pub stops: Vec<LimitStopped>,
}

/// 利用枠が切れて止まった会話1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LimitStopped {
    pub session: SessionId,
    /// bot 自身の会話なら、その bot。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator: Option<CoordinatorId>,
    /// 会話の名前。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    /// `track` の題。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_title: Option<String>,
    pub stopped_at: Timestamp,
    /// 枠が戻る時刻。分からないか、もう戻っていれば省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back_at: Option<Timestamp>,
    pub state: LimitStopState,
}

/// 止まった会話を、これからどうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimitStopState {
    /// 枠が戻ったら続ける。
    Waiting,
    /// 続きを頼んで、返事を待っている。
    Asked,
    /// 止まってから24時間を過ぎた（枠が戻るのが24時間より先のものを含む）ので、自動では続けない。
    Expired,
    /// 続きが枠切れで3回続けて止まったので、自動では続けない。
    GaveUp,
    /// 全体の設定が切なので、続けない。
    Off,
    /// 採用していない Track か、Track のない作業なので、続けない。
    NotAdopted,
    /// Track の作業の失敗が続いて止めている（#1052）ので、利用者が再開するまで続けない。
    TrackStopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetLimitResumeRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CancelLimitResumeRequest {
    pub session: SessionId,
}
