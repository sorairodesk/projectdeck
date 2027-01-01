//! Idea（思いつきの一言）。保存すると、AI が Issue の題と本文の下書きを作る。GitHub に書くのは、
//! 利用者がボタンを押したときか、作る先の企画の設定が「自動」で下書きができたときだけである。
//!
//! サービスは Idea を自分の保存先の Markdown（`<data_dir>/ideas/<id>.md`）に置く。
//! Vault には書かない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{ApprovalMode, IdeaId, IdempotencyKey, IssueNumber, ProjectId, RepoRef, Timestamp};

/// Idea の本文の長さの上限（文字数）。
pub const IDEA_TEXT_MAX_CHARS: usize = 2000;
/// Issue の題の長さの上限（文字数。GitHub の上限と同じ）。
pub const IDEA_ISSUE_TITLE_MAX_CHARS: usize = 256;
/// Issue の本文の長さの上限（文字数）。GitHub の上限 65536 から、サービスが足す目印の分を残す。
pub const IDEA_ISSUE_BODY_MAX_CHARS: usize = 65_000;

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IdeaState {
    /// 保存しただけ。GitHub には何も書いていない。
    Saved,
    /// Issue の作成を始めたが、結果が分からない（失敗、タイムアウト、サービスの停止）。
    /// もう一度ボタンを押すと、作成済みの Issue を探してから続ける。
    Creating,
    /// Issue は作ったが、GitHub Project の Idea 列に入れられていない。もう一度ボタンを押すと列に入れる。
    ColumnPending,
    /// Issue を作り、Idea 列に入れた（ボードのない企画では、Issue を作っただけ）。
    Promoted,
}

/// Issue を作る先。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaTarget {
    pub project: ProjectId,
    pub repo: RepoRef,
}

/// Idea から作った Issue。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaIssue {
    pub number: IssueNumber,
    pub url: String,
}

/// Issue の題と本文。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IssueText {
    /// 1行。[`IDEA_ISSUE_TITLE_MAX_CHARS`] 文字まで。
    pub title: String,
    /// Markdown。[`IDEA_ISSUE_BODY_MAX_CHARS`] 文字まで。
    pub body: String,
}

/// AI が作る、Issue の下書き。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum IdeaDraft {
    /// 作成中。`GET /v2/ideas/{idea}` で取り直す。
    Pending,
    /// できた。
    Ready(IssueText),
    /// 作れなかった理由。画面に出せる。
    Failed(String),
}
crate::adjacent::adjacent_deserialize!(IdeaDraft, content = "data", {
    "pending" => Pending,
    "ready" => Ready(IssueText),
    "failed" => Failed(String),
});

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Idea {
    pub id: IdeaId,
    pub text: String,
    pub created_at: Timestamp,
    pub state: IdeaState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<IdeaTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<IdeaIssue>,
    /// Issue 化の最後の失敗の理由。画面に出せる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 下書き。下書きを作る機能より前に保存した Idea にはない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<IdeaDraft>,
}

/// 保存した Idea。新しいものから並べる。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaList {
    pub ideas: Vec<Idea>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateIdeaRequest {
    /// 前後の空白を除いて 1〜[`IDEA_TEXT_MAX_CHARS`] 文字。改行とタブ以外の制御文字は入れない。
    pub text: String,
    /// 同じ鍵の再送は、保存済みの Idea を返す。つながらず端末に残した入力の送り直しにも使える。
    pub idempotency_key: IdempotencyKey,
    /// Issue を作る予定の企画。省くと、下書きができても自動では Issue にしない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// `project` を指定するときだけ使う。企画のリポジトリが1つなら省ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
}

/// `PUT /v2/ideas/{idea}/text`。Issue の作成を始める前の Idea の本文を書き直す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateIdeaRequest {
    /// [`CreateIdeaRequest::text`] と同じ決まり。
    pub text: String,
}

/// Idea を Issue にする。同じ Idea から Issue は1つしか作らないので、鍵は持たない
/// （作成済みなら、その Idea をそのまま返す）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PromoteIdeaRequest {
    pub project: ProjectId,
    /// 企画のリポジトリが1つなら省ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
    /// Issue の題と本文（下書きを直したもの）。省くと、1行目を題、全文を本文にする。
    /// 作成の途中で失敗した Issue が GitHub にあった場合は、それを使うので反映されない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<IssueText>,
}

/// 企画の、下書きができたあとの Issue の作り方。[`ApprovalMode::Manual`] は利用者がボタンを押したとき
/// だけ GitHub に書き、[`ApprovalMode::Auto`] は確認なしで書く。保存していない企画は手動
/// （dot の書き込みの承認 [`crate::DotApproval`] とは別の設定で、既定も違う）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaIssueSetting {
    pub project: ProjectId,
    pub mode: ApprovalMode,
}

/// `POST /v2/idea-issue-settings`。保存済みの Idea と下書きは変えない。あとからできる下書きに効く。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetIdeaIssueSettingRequest {
    pub project: ProjectId,
    pub mode: ApprovalMode,
    pub idempotency_key: IdempotencyKey,
}

/// 企画の、精査の確度のしきい値。確度がしきい値以上の Idea には、自動で「精査済み」の印
/// （[`crate::CardIdea::vetted`]）を付ける。自動で進めるのはこの印までで、採用は利用者だけが決める。
///
/// 確度はエージェントの自己申告の目安で、しきい値は権限の境界ではない（権限の確認と予算は別に持つ）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaConfidenceSetting {
    pub project: ProjectId,
    /// しきい値（0〜100）。省くと自動で進めない。保存していない企画も同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u8>,
}

/// `GET /v2/idea-confidence-settings` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaConfidenceSettingList {
    /// 保存してある企画の設定。ここにない企画は、自動で進めない。
    pub settings: Vec<IdeaConfidenceSetting>,
}

/// `POST /v2/idea-confidence-settings`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetIdeaConfidenceSettingRequest {
    pub project: ProjectId,
    /// しきい値（0〜100）。省くと、しきい値を外す（自動で進めない）。100 を超える値は `Invalid`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u8>,
    pub idempotency_key: IdempotencyKey,
}
