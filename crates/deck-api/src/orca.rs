//! Orca の窓（読み取り専用の viewer）の型とルート。Deck 本体の [`crate::AgentSession`] と
//! [`crate::AttentionItem`] には混ぜない。値はすべて Orca の CLI が返したもので、Deck は保存しない。
//!
//! # HTTP の取り決め
//!
//! - ルートはすべて `GET`。送信と回答のルートは持たない。
//! - 応答には、本文から作った `ETag` を付ける（`generated_at` と `fetched_at` は含めない）。
//!   `If-None-Match` が同じなら 304 を返す。
//! - `?detail=`（[`OrcaQuery`]）の既定は `summary`。一覧の直近の発言を短くし、会話の長い本文を
//!   切り詰め（`shortened`）、判断待ちの背景は要点だけにする。
//! - ツールの入力と出力は返さない（型に欄がない）。
//! - 失敗は [`crate::ApiError`]。設定していないサービスは `not_found`、Orca の CLI の失敗は `upstream`。
//!
//! # 新しさ
//!
//! クライアントは `fetched_at`（304 を受けたらその時刻）から [`crate::STALE_AFTER_SECS`] 秒以上
//! たったら、状態を「未確認」にする。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{Detail, Method, Timestamp};

/// Orca の窓のルート。パスの `{…}` は ID で置き換える。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrcaRoute {
    /// `?detail=` → [`OrcaOverview`]
    Overview,
    /// `?detail=` → [`OrcaConversation`]。最新の100件まで。
    Conversation,
    /// `?detail=` → [`OrcaQuestionList`]
    Questions,
    /// → [`OrcaCapabilities`]
    Capabilities,
}

impl OrcaRoute {
    pub const ALL: [OrcaRoute; 4] = [
        OrcaRoute::Overview,
        OrcaRoute::Conversation,
        OrcaRoute::Questions,
        OrcaRoute::Capabilities,
    ];

    /// 読み取りだけなので、どれも `GET`。
    pub fn method(self) -> Method {
        Method::Get
    }

    pub fn path(self) -> &'static str {
        match self {
            OrcaRoute::Overview => "/v2/orca/overview",
            OrcaRoute::Conversation => "/v2/orca/agents/{agent}/conversation",
            OrcaRoute::Questions => "/v2/orca/questions",
            OrcaRoute::Capabilities => "/v2/orca/capabilities",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            OrcaRoute::Overview => "orca_overview",
            OrcaRoute::Conversation => "orca_conversation",
            OrcaRoute::Questions => "orca_questions",
            OrcaRoute::Capabilities => "orca_capabilities",
        }
    }
}

/// 詳細度の指定。
#[typeshare]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaQuery {
    #[serde(default)]
    pub detail: Detail,
}

/// Orca のセッション ID（UUID）。Claude Code のセッション ID（[`crate::SessionId`]）とは別の値。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct OrcaSessionId(pub String);

impl OrcaSessionId {
    /// UUID の形だけを受ける。CLI の引数に渡すので、`-` で始まる値などを通さない。
    pub fn parse(text: &str) -> Option<Self> {
        let groups: Vec<&str> = text.split('-').collect();
        let shape = [8, 4, 4, 4, 12];
        let valid = groups.len() == shape.len()
            && groups.iter().zip(shape).all(|(group, len)| {
                group.len() == len && group.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
        valid.then(|| Self(text.to_string()))
    }
}

impl fmt::Display for OrcaSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaBot {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub specialty: Option<String>,
    pub paused: bool,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrcaAgentKind {
    Chat,
    Terminal,
    Unknown,
}

/// Orca の状態をそのまま持つ。`done` はターンの終了で、作業の完了ではない（画面では「待機中」）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrcaAgentState {
    Working,
    /// 人の対応を待っている。
    Blocked,
    /// 人の対応を待っている。
    Waiting,
    Done,
    /// 開いていない、または知らない値。
    Unknown,
}

/// 一覧での分け方。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrcaAgentRole {
    /// bot のチャット。
    BotChat,
    /// bot の下の workspace か、ほかのエージェントを親に持つエージェント。
    Worker,
    Other,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaWorkspace {
    pub name: String,
    /// このサービスのホストでの場所。ホームフォルダの下は `~/…` の形にし、絶対パスは出さない
    /// （ホームの外はそのまま）。
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaAgent {
    pub id: OrcaSessionId,
    pub kind: OrcaAgentKind,
    pub role: OrcaAgentRole,
    pub state: OrcaAgentState,
    /// 開いているエージェントなら `true`。bot の閉じたチャットは `false`。
    pub open: bool,
    /// bot の Home Chat。
    pub home: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot: Option<String>,
    pub workspace: OrcaWorkspace,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<OrcaSessionId>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaOverview {
    pub generated_at: Timestamp,
    /// Orca の CLI で取得した時刻。
    pub fetched_at: Timestamp,
    pub bots: Vec<OrcaBot>,
    pub agents: Vec<OrcaAgent>,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrcaRole {
    User,
    Assistant,
    System,
    Unknown,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrcaToolState {
    Running,
    Completed,
    Failed,
    Unknown,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaMessage {
    pub role: OrcaRole,
    pub text: String,
    /// 本文が省かれている（Orca か Deck が切り詰めた）。
    pub shortened: bool,
}

/// ほかのエージェントや Orca から届いたメール。利用者の発言とは分けて出す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaMail {
    /// 送り主の表示名か番号。
    pub from: String,
    /// `status`、`handoff`、`question` など。
    pub mail_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub text: String,
    pub shortened: bool,
}

/// ツールの呼び出し。入力と出力は持たない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaTool {
    pub name: String,
    pub state: OrcaToolState,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaFailure {
    pub text: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum OrcaEntry {
    Message(OrcaMessage),
    Mail(OrcaMail),
    Tool(OrcaTool),
    Failure(OrcaFailure),
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaConversation {
    pub generated_at: Timestamp,
    pub fetched_at: Timestamp,
    pub agent: OrcaAgent,
    /// 古い順。
    pub entries: Vec<OrcaEntry>,
    /// これより前の発言がある（Orca の CLI は最新の100件までしか返さない）。
    pub limited: bool,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaReply {
    pub label: String,
    pub recommended: bool,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaDecision {
    pub question: String,
    pub replies: Vec<OrcaReply>,
}

/// bot の Item の Needs you。回答は Orca の画面で行う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaQuestion {
    pub item_number: u32,
    pub bot: String,
    pub title: String,
    /// 背景の説明。`summary` では要点だけ。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// 紐づくチャット。読めるチャットのときだけ入る。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<OrcaSessionId>,
    pub decisions: Vec<OrcaDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaQuestionList {
    pub generated_at: Timestamp,
    pub fetched_at: Timestamp,
    pub questions: Vec<OrcaQuestion>,
}

/// この窓でできる操作。最初の段はどちらも `false`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OrcaCapabilities {
    pub can_send: bool,
    pub can_answer: bool,
    /// できない理由。画面にそのまま出せる。
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_accepts_only_uuid() {
        assert!(OrcaSessionId::parse("00000000-0000-4000-8000-00000000abcd").is_some());
        for bad in [
            "",
            "-h",
            "--from",
            "00000000-0000-4000-8000-00000000abc",
            "00000000-0000-4000-8000-00000000abcg",
            "00000000-0000-4000-8000-00000000abcd ",
            "orca_session_id:00000000-0000-4000-8000-00000000abcd",
        ] {
            assert!(OrcaSessionId::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn routes_are_read_only_and_under_orca() {
        for route in OrcaRoute::ALL {
            assert_eq!(route.method(), Method::Get);
            assert!(route.path().starts_with("/v2/orca/"));
        }
    }
}
