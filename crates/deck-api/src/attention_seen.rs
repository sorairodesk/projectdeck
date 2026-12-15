//! 判断待ちを「見た」時刻（#237・#254）。
//!
//! 画面やアプリが判断待ちを開いたときに `POST /v2/attention/{attention}/seen` を送る。サービスは判断待ち
//! ごとに最初に見た時刻と最後に見た時刻だけを残し、知らせ直しの文（まだ見ていないか、見たがまだ答えて
//! いないか）と、判断1件ごとの人の時間（最初に見てから答えるまで、[`DecisionTime`]）に使う。
//!
//! この時刻は仕組み（知らせ方・判断の流れ）を見直すためのもので、人の評価には使わない。開いていた長さは
//! 測らない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttentionId, IdempotencyKey, ProjectId, Timestamp, TrackId};

/// 判断待ちを見たことを知らせる（`POST /v2/attention/{attention}/seen`）。応答は [`AttentionSeen`]。
/// 何度送ってもよい。同じ鍵の再送は最初の応答を返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SeenRequest {
    /// 再送しても二重に数えないための鍵。
    pub idempotency_key: IdempotencyKey,
}

/// 判断待ちを見た時刻の覚え（`POST /v2/attention/{attention}/seen` の応答）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionSeen {
    pub attention: AttentionId,
    /// 今も開いているか。閉じた判断待ちに送られた見た印は残さない（`false`、時刻は省く）。
    pub open: bool,
    /// 最初に見た時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_at: Option<Timestamp>,
    /// 最後に見た時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<Timestamp>,
}

/// 判断1件の人の時間（`GET /v2/time-use` の [`crate::TimeUseReport::decisions`]）。最初に見てから
/// 答えるまで。期間に答えたもののうち、見た記録のあるものだけ。仕組みを見直すための数字で、人の評価には
/// 使わない。今は Web 版・CLI・MCP が読むだけなので、Swift には書き出さない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionTime {
    pub attention: AttentionId,
    /// 判断待ちの企画。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 判断待ちの Track。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    /// 問いの頭（長いものは切る）。
    pub ask: String,
    /// 最初に見た時刻。
    pub first_seen_at: Timestamp,
    /// 答えた（取り下げた）時刻。
    pub answered_at: Timestamp,
    /// 最初に見てから答えるまでの秒数。
    pub human_secs: i64,
}
