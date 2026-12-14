//! Deck の MCP の窓口で呼ばれた道具の履歴（`GET /v2/mcp-calls`、#244 の最初の段）。
//!
//! 統括 bot（`/mcp/{coordinator}`）、Claude Duet の窓口（`/mcp/duet`）、クラウドのエージェントの MCP
//! （`/mcp-cloud` の Track・掲示板・窓口のエージェント）の `tools/call` を、1回ずつ残す。誰が・いつ・
//! どの道具を・どんな引数で呼び、どうなって・どれだけかかったかを、後から辿るため。
//!
//! 残すのは要約だけで、返却の中身は残さない。引数は名前に `password`・`secret`・`token`・`key`・
//! `credential`・`authorization` を含むものの値を伏せ、長い文字は切る（[`MCP_CALL_ARGUMENTS_CHARS`]）。
//! 失敗の文も先頭だけにする（[`MCP_CALL_ERROR_CHARS`]）。
//!
//! 道具ごとの権限の範囲は [`crate::McpScopes`]（`mcp-scopes.json`）で決める。範囲の外の呼び出しは
//! 実行せず、`out_of_scope` を立てて残す。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::Timestamp;

/// 引数の要約の長さの上限（文字数）。
pub const MCP_CALL_ARGUMENTS_CHARS: u32 = 400;
/// 失敗の文の長さの上限（文字数）。
pub const MCP_CALL_ERROR_CHARS: u32 = 300;
/// 1回に返す件数の既定。
pub const MCP_CALL_DEFAULT_LIMIT: u32 = 100;
/// 1回に返す件数の上限。
pub const MCP_CALL_MAX_LIMIT: u32 = 500;

/// 呼び出し1件の ID。新しいものほど後ろに並ぶ。`before` に入れて、より古いものを取る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct McpCallId(pub String);

/// 呼ばれた入口。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpCallServer {
    /// 統括 bot の MCP（`/mcp/{coordinator}`）。`caller` は bot（統括）の ID。
    Dot,
    /// Claude Duet の窓口の MCP（サービスの PC の `claude` から）。
    Duet,
    /// クラウドのエージェントの MCP の、Track のトークン。`caller` は引数の Track（あれば）。
    CloudTrack,
    /// クラウドのエージェントの MCP の、掲示板のトークン。
    CloudBoard,
    /// クラウドのエージェントの MCP の、窓口のエージェント（Duet・Muse など）。`caller` はその名前。
    CloudAgent,
}

/// 呼び出し1件の記録。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpCall {
    pub id: McpCallId,
    /// 呼ばれた時刻。
    pub at: Timestamp,
    pub server: McpCallServer,
    /// 呼んだもの（bot の ID、エージェントの名前、Track）。分からなければ持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    /// 道具の名前。
    pub tool: String,
    /// 引数の要約（JSON の形の文字。伏せた値と切った文字を含む）。引数がなければ空。
    pub arguments: String,
    /// 道具が失敗を返したか。
    pub failed: bool,
    /// 失敗の文の先頭。成功なら持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 返却の本文の文字数（中身は残さない）。
    pub result_chars: u32,
    /// 呼ばれてから返すまでの時間（ミリ秒）。
    pub duration_ms: u32,
    /// 範囲（`mcp-scopes.json`）の外だったので、実行せずに判断待ちへ回したか。前の版の行は偽。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub out_of_scope: bool,
}

/// `GET /v2/mcp-calls` の問い合わせ。`before` より古いものを、新しい順に返す。絞り込みは全部 AND。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpCallQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<McpCallId>,
    /// 1回に返す件数。省くと [`MCP_CALL_DEFAULT_LIMIT`]、上限は [`MCP_CALL_MAX_LIMIT`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// 入口で絞る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<McpCallServer>,
    /// 呼んだもので絞る（一致）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    /// 道具の名前で絞る（一致）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// 真なら失敗だけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<bool>,
    /// 真なら範囲の外だったものだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_scope: Option<bool>,
}

/// `GET /v2/mcp-calls` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpCallPage {
    pub generated_at: Timestamp,
    /// 新しい順。
    pub calls: Vec<McpCall>,
    /// もっと古いもの（絞り込みに合うもの）があるか。
    pub has_more: bool,
    /// もっと古いものを取るときに `before` に入れる値。`has_more` が偽なら持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<McpCallId>,
    /// 残っている記録のうち最も古いものの時刻。記録は大きさの上限を超えると古い方から消える。
    /// まだ記録がなければ持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_since: Option<Timestamp>,
    /// 絞り込みの選択肢に使う、残っている記録の呼んだものと道具の名前（重なりなし、名前の順）。
    pub callers: Vec<String>,
    pub tools: Vec<String>,
}
