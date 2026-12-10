//! 判断待ち。権限の確認、質問、決めてほしいこと、レビューの依頼、止まっていることを1つの型で扱う。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttentionId, BlockId, IdempotencyKey, SessionId, Timestamp, Truncation, WorkRef};

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// ツールを使ってよいかの確認（stream-json の `can_use_tool`）。`permission` を持つ。
    Permission,
    /// 選択肢から決めてほしいこと。
    Decision,
    /// 自由に答える質問。
    Question,
    ReviewRequest,
    Blocked,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionStatus {
    Open,
    Answered,
    Dismissed,
}

/// 権限の確認の中身。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PermissionRequest {
    /// CLI の `control_request` の ID。答えるときにサービスが使う。
    pub request_id: String,
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// 入力の全文を `GET /v2/sessions/{session}/blocks/{block}` で取るための ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
    pub input_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
    /// 作業フォルダの外への書き込みなどで止められたパス。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_path: Option<String>,
}

impl PermissionRequest {
    /// `GET /v2/sessions/{session}/blocks/{block}` で取った `full` が、省く前の入力の全文か。
    /// `input_preview` の続きで、長さが `truncation` の元の大きさと同じときだけ認める。
    /// 省いた入力は、これを確かめるまで画面で許可させない。
    pub fn is_full_input(&self, full: &str) -> bool {
        self.truncation.as_ref().is_some_and(|truncation| {
            full.starts_with(&self.input_preview)
                && u32::try_from(full.len()) == Ok(truncation.total_bytes)
        })
    }
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChoiceAnswer {
    /// 選んだ `options` の添字。`multi_select` でなければ1つだけ。
    pub indexes: Vec<u32>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextAnswer {
    pub text: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AllowAnswer {
    /// 同じ種類の操作を、このセッションでは以後も許可する。
    pub remember: bool,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DenyAnswer {
    /// Agent に返す理由。
    pub message: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DismissAnswer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 判断待ちへの答え。`allow`・`deny` は `permission` の判断待ちにだけ使える。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum AttentionAnswer {
    Choice(ChoiceAnswer),
    Text(TextAnswer),
    Allow(AllowAnswer),
    Deny(DenyAnswer),
    Dismiss(DismissAnswer),
}

/// 判断待ち。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionItem {
    pub id: AttentionId,
    pub kind: AttentionKind,
    pub status: AttentionStatus,
    /// 何を聞いているか（画面にそのまま出す1〜2文）。
    pub ask: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// `options` から複数を選べるか。1つの判断待ちは1つの問いにし、問いが複数あるときは判断待ちを分ける。
    #[serde(default)]
    pub multi_select: bool,
    /// 推す選択肢の添字。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<AttentionAnswer>,
    pub created_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<Timestamp>,
    /// 画面に出す文言。サービスが応答と出来事を返すときに入れる。保存はしない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<AttentionDisplay>,
}

/// 判断待ちの画面に出す文言。クライアントは組み立てず、受け取ったものを描く。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionDisplay {
    /// 種類の名前（「権限の確認」など）。
    pub kind_label: String,
    /// 一覧と詳細の題名。CLI の権限の確認はツール名を入れた問い、ほか（dot の書き込みの承認を含む）は
    /// `ask`。
    pub title: String,
    /// 推す選択肢の1行（「推奨：A（ほか1案）」）。推す選択肢がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// 権限の確認の入力を読む形にしたもの。省いた入力は、省いたままの文字列。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_input: Option<String>,
    /// 閉じた判断待ちの答えの要約。開いている間は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_summary: Option<String>,
    /// 許可するときに「以後も許可」を選べる。
    pub can_remember: bool,
}

/// 閉じた判断待ち（回答済みと取り下げ）。閉じたのが新しいものから、サービスの上限の件数まで。
/// 開いている判断待ちは [`crate::StateSnapshot`] の `attention` にある。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedAttentionList {
    pub items: Vec<AttentionItem>,
}

/// 判断待ちに答える（`POST /v2/attention/{attention}/answer`）。応答は更新後の [`AttentionItem`]。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnswerRequest {
    pub answer: AttentionAnswer,
    /// 電車の中などで再送しても、二重に答えないための鍵。
    pub idempotency_key: IdempotencyKey,
}

/// 判断待ちが閉じた出来事の中身。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionResolved {
    pub id: AttentionId,
    pub status: AttentionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<AttentionAnswer>,
    pub resolved_at: Timestamp,
}
