//! 企画をまたいだ Agent の一覧（`GET /v2/agents`）。
//!
//! 区分、並び、鮮度はサービスが計算する。画面は受け取った順に描くだけにする。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{Effort, ExternalSource, SessionId, SessionRole, SessionState, Timestamp, WorkRef};

/// 一覧の区分。[`AgentList::sections`] はこの並びで返す。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentSectionKind {
    /// 対応が必要。開いた判断待ちがある、許可や回答を待っている、失敗した。
    NeedsAction,
    /// 動いている。
    Active,
    /// そのほか。状態を確かめられない（未確認）もの。
    Others,
    /// Deck の外で開いたもの（読むだけ）。
    Outside,
    /// 終了。5分以内の観測で終了を確かめたものだけ。
    Finished,
}

/// 一覧の1行。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentRow {
    pub session: SessionId,
    /// 紐づく企画の名前。紐づけがなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// 紐づく作業。作業に紐づいていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    /// 作業名。作業にも Track にも紐づかなければ、セッションの名前。
    pub title: String,
    /// 最後の発言の先頭。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// 表示する状態。観測がない・5分以上古いときは `unknown`（未確認）にする。
    pub state: SessionState,
    /// 最後に観測した時刻。観測がなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// 会話用か作業用か。Deck の外のセッションでは省くことがある。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<SessionRole>,
    /// Deck の外のセッションの出どころ。Deck が持つセッションでは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside: Option<ExternalSource>,
}

/// 区分1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSection {
    pub kind: AgentSectionKind,
    /// 最後の観測が新しい順。観測がないものは末尾。
    pub rows: Vec<AgentRow>,
}

/// Agent の一覧。統括 dot のセッションは含めない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentList {
    /// 行のない区分は含めない。
    pub sections: Vec<AgentSection>,
}
