//! Orca の CLI から読んだ値の型。Deck の API の型（deck-api）には入れない。引き継ぎの書き出し
//! （`deck-orca-export`）が JSON にそのまま書く。

use std::fmt;

use deck_api::Timestamp;
use serde::{Deserialize, Serialize};

/// Orca のセッション ID（UUID）。Claude Code のセッション ID（`deck_api::SessionId`）とは別の値。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaBot {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub specialty: Option<String>,
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrcaAgentKind {
    Chat,
    Terminal,
    Unknown,
}

/// Orca の状態をそのまま持つ。`done` はターンの終了で、作業の完了ではない（画面では「待機中」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrcaAgentRole {
    /// bot のチャット。
    BotChat,
    /// bot の下の workspace か、ほかのエージェントを親に持つエージェント。
    Worker,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaWorkspace {
    pub name: String,
    /// このサービスのホストでの場所。ホームフォルダの下は `~/…` の形にし、絶対パスは出さない
    /// （ホームの外はそのまま）。
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrcaRole {
    User,
    Assistant,
    System,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrcaToolState {
    Running,
    Completed,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaMessage {
    pub role: OrcaRole,
    pub text: String,
    /// 本文が省かれている（Orca か Deck が切り詰めた）。
    pub shortened: bool,
}

/// ほかのエージェントや Orca から届いたメール。利用者の発言とは分けて出す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaTool {
    pub name: String,
    pub state: OrcaToolState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaFailure {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum OrcaEntry {
    Message(OrcaMessage),
    Mail(OrcaMail),
    Tool(OrcaTool),
    Failure(OrcaFailure),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaReply {
    pub label: String,
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaDecision {
    pub question: String,
    pub replies: Vec<OrcaReply>,
}

/// bot の Item の Needs you。回答は Orca の画面で行う。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaQuestion {
    pub item_number: u32,
    pub bot: String,
    pub title: String,
    /// 背景の説明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// 紐づくチャット。読めるチャットのときだけ入る。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<OrcaSessionId>,
    pub decisions: Vec<OrcaDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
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
}
