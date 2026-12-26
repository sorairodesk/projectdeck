//! 統括 dot。常駐のセッションを1つ持ち、決まりと判断を Markdown の記憶に保ち、
//! コンテキストが大きくなるか1日たったら、引き継ぎを書いて新しいセッションへ移る。
//!
//! dot は全体に1つと、企画ごとに必要なときに作るものがある。会話は
//! `POST /v2/coordinators/{coordinator}/messages` で送り（プロセスがなければ起こす）、
//! 発言は `Coordinator::session` と過去のセッションの `GET /v2/sessions/{session}/messages` で読む。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{CoordinatorId, ProjectId, SendOutcome, SessionId, Timestamp};

/// 定期整理（引き継ぎ）の条件。時間と量のどちらかを満たしたら行う。利用者の発言がまだない
/// 世代は引き継がない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Housekeeping {
    /// 世代を始めてからこの秒数がたったら引き継ぐ。
    pub every_secs: u32,
    /// コンテキストがこのトークン数を超えたら引き継ぐ。
    pub on_tokens: u32,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Coordinator {
    pub id: CoordinatorId,
    pub name: String,
    /// 受け持つ企画。空なら全体の dot。
    pub scope: Vec<ProjectId>,
    /// 今の世代のセッション。引き継いで次の発言を待っているときは `None`。待機が長くてプロセスを
    /// 終えたときは残り、次の発言で同じセッションを再開する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// 引き継いだ回数。
    pub generation: u32,
    /// 今の世代のコンテキストの大きさ。応答がまだなければ持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u32>,
    /// 引き継ぎの途中。この間の送信は `conflict` で断る。
    pub handing_off: bool,
    /// 直前の引き継ぎの失敗。次に引き継げたら消える。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// 無操作がこの秒数を超えたらプロセスを止める。止めない設定では省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_shutdown_after_secs: Option<u32>,
    pub housekeeping: Housekeeping,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_handoff_at: Option<Timestamp>,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Rule,
    Decision,
    Lesson,
    Fact,
}

/// 記憶の1項目。保存は Markdown で、Obsidian でも読める。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryEntry {
    pub at: Timestamp,
    pub kind: MemoryKind,
    pub text: String,
    /// 根拠（利用者の発言、Issue、PR など）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// 引き継ぎ。新しいセッションに渡す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Handoff {
    pub at: Timestamp,
    /// 目的。
    pub purpose: Vec<String>,
    /// 決まったこと。
    pub decided: Vec<String>,
    /// 終わったこと。
    pub done: Vec<String>,
    /// 残りの作業。
    pub open: Vec<String>,
    /// 変更したこと。
    pub changes: Vec<String>,
    /// 検証の状況。
    pub verification: Vec<String>,
    /// 方針。
    pub policies: Vec<String>,
    /// 未確認のこと。
    pub unknowns: Vec<String>,
    /// 検討したが選ばなかった案と、そのわけ（#987。1項目が「案：わけ」）。試さずに見送った案も入る。
    /// なければ省く。この欄を足す前の版の引き継ぎも持たない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<String>,
}

/// 引き継いだ理由。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HandoffReason {
    /// コンテキストが大きくなった。
    Tokens,
    /// 世代を始めてから時間がたった。
    Daily,
}

/// dot の1世代のセッション。過去の世代の会話は `session` の発言で読める。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CoordinatorSession {
    /// 何回引き継いだ後のセッションか（最初は0）。
    pub generation: u32,
    pub session: SessionId,
    pub started_at: Timestamp,
    /// 次の世代へ交代した時刻。今の世代は持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// 引き継いだ理由。引き継ぎなしで終えた世代（再開できなかったなど）は持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<HandoffReason>,
    /// この世代の終わりに書いた引き継ぎ。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Handoff>,
}

/// `GET /v2/coordinators`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CoordinatorList {
    pub coordinators: Vec<Coordinator>,
}

/// `GET /v2/coordinators/{coordinator}`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CoordinatorDetail {
    pub coordinator: Coordinator,
    /// 記憶（Markdown の `memory.md`）の項目。古い順。
    pub memory: Vec<MemoryEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_handoff: Option<Handoff>,
    /// 世代ごとのセッション。新しい順で、最大20件。
    pub sessions: Vec<CoordinatorSession>,
}

/// 企画の dot を作る（`POST /v2/coordinators`）。同じ企画の dot は1つで、もうあればそれを返すので、
/// 同じ要求を何度送っても同じ結果になる（`idempotency_key` を持たない）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateCoordinatorRequest {
    pub project: ProjectId,
}

/// dot への送信（`POST /v2/coordinators/{coordinator}/messages`、要求は [`crate::SendRequest`]）の結果。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CoordinatorSendOutcome {
    /// 発言を受けたセッション。起こしたとき・引き継いだあとは、前の `Coordinator::session` と違う。
    pub session: SessionId,
    pub outcome: SendOutcome,
}
