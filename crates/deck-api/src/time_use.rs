//! Track ごとの時間の使い方（`GET /v2/time-use`、#254 の②）。
//!
//! 期間の中で、Track がどの列（着手待ち・作業中・Preview）に何秒いたかと、その Track に判断待ちが
//! 開いていた時間。週の振り返り（[`crate::WeeklyReview::time_use`]）と同じ行を、期間を決めて読む口。
//! 利用者と MCP の読み取りに使う。
//!
//! この数字は仕組み（判断の流れ・委任の範囲・確認の待ち）を見直すためのもので、人の評価には使わない。
//! 今は Web 版・CLI・MCP が読むだけなので、型は Swift に書き出さず、[`crate::Route`] にも入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ProjectId, Timestamp, WeeklyTimeUse};

/// 時間の使い方のパス。読み取りだけ。
pub const TIME_USE_PATH: &str = "/v2/time-use";
/// `since` を省いたときに、`until` からさかのぼる日数。
pub const TIME_USE_DAYS: u32 = 7;
/// 1回に数えられる期間の上限（日）。
pub const TIME_USE_MAX_DAYS: u32 = 31;

/// `GET /v2/time-use` の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimeUseQuery {
    /// この企画の Track だけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 期間の始まり（含む）。省けば `until` の [`TIME_USE_DAYS`] 日前。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    /// 期間の終わり（含まない）。省けば今。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

/// Track ごとの時間の使い方（`GET /v2/time-use` の応答）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimeUseReport {
    /// 数えた期間の始まり（含む）。
    pub since: Timestamp,
    /// 数えた期間の終わり（含まない）。
    pub until: Timestamp,
    /// 絞った企画。全部の企画なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// Track ごとの行。列にいた時間の長い順。
    pub rows: Vec<WeeklyTimeUse>,
}
