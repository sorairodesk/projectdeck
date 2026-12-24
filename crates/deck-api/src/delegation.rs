//! bot の書き込みを、いま聞かずに行うかと、聞かずに行ったものの記録（`GET /v2/delegation`、#236）。
//!
//! 今は利用者と CLI の読み取りだけに使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`]
//! に入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AttentionId, ProjectId, SessionId, StartWait, Timestamp, TrackId};

/// 見る口のパス。読み取りだけ。
pub const DELEGATION_PATH: &str = "/v2/delegation";
/// 返す記録の件数（新しい順）。
pub const DELEGATED_ACTS_SHOWN: usize = 50;

/// 絞り込み（`GET /v2/delegation` のクエリ）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DelegationQuery {
    /// 省けば、全部の企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
}

/// bot の書き込みの種類。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BotOp {
    CreateTrack,
    MoveTrack,
    StartSession,
    SendMessage,
    CreateIssue,
    /// Idea の Issue に精査のコメントを書く。
    ReviewIdea,
    /// Deck 自身の不具合を報告する。
    ReportDeckIssue,
    /// マージキューに入れる。
    EnqueuePr,
}

impl BotOp {
    pub const ALL: [Self; 8] = [
        Self::CreateTrack,
        Self::MoveTrack,
        Self::StartSession,
        Self::SendMessage,
        Self::CreateIssue,
        Self::ReviewIdea,
        Self::ReportDeckIssue,
        Self::EnqueuePr,
    ];
}

/// 書き込みが届く先。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BotReach {
    /// Deck の中（看板とラベルへは写る）。
    Deck,
    /// 作業フォルダと、その作業の枝と PR。
    Work,
    /// 企画のリポジトリの Issue。
    Issues,
    /// Deck 自身のリポジトリ。
    DeckRepo,
    /// マージキューの merge 先の枝。
    MergeTarget,
}

/// 聞かずに行ってよいとした決まり。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActBasis {
    /// 企画の承認の設定（Issue は、Idea から Issue を作るときの設定）が「自動」。
    ProjectSetting,
    /// config.json の `merge_queue` の `dot_enqueue` が `auto`。
    DotEnqueue,
    /// 携帯の「使っていいよ」が ON。
    GoAhead,
    /// おやすみモードの夜。待っている作業を始めるときだけ。
    Overnight,
    /// 利用者が、画面で自動の開始を付けた（待ちの一覧だけに出る）。
    UserSet,
    /// 利用者が、1件ずつ許可した（待ちの一覧だけに出る）。
    UserApproved,
}

/// 行った結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActState {
    /// 行った。
    Done,
    /// 前の Track・区画・空きなどを待っていて、まだ始めていない。
    Waiting,
    /// 待ったあとに始めた。
    Started,
    /// 待つのをやめたか、別の頼みに代わった。始まった行を書く前にサービスが落ちたものも。
    Dropped,
    /// 送ったが、届いたか分からない。
    Unconfirmed,
    /// 途中まで行った。
    Partial,
}

/// いま聞くかと、聞かずに行ったもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Delegation {
    pub at: Timestamp,
    /// 「使っていいよ」が切れる時刻。OFF なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_ahead_until: Option<Timestamp>,
    /// おやすみモードの夜の終わり。この間に聞いたもののうち、戻せるものは Deck が答える。OFF なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overnight_until: Option<Timestamp>,
    /// bot の停止中か。停止中は、聞きも行いもせずに断る。
    pub bot_paused: bool,
    /// 企画ごと（Deck の並び）。
    pub projects: Vec<ProjectDelegation>,
    /// 始めるのを待っている作業。利用枠が切れて止まった作業の続きは含まない。
    pub waits: Vec<WaitingStart>,
    /// `waits` のうち、始めてよい許しがなくなったものの数。
    pub waits_unpermitted: usize,
    /// 聞かずに行ったもの。新しい順に [`DELEGATED_ACTS_SHOWN`] 件まで。
    pub acts: Vec<DelegatedAct>,
    /// 記録を読めなかったわけ。読めれば省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acts_error: Option<String>,
}

/// 始めるのを待っている作業1件に、いまの決まりを当てたもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitingStart {
    pub track: TrackId,
    /// Track の題（秘密は伏せてある）。
    pub title: String,
    pub project: ProjectId,
    /// 始める Issue（`owner/repo#番号`）。
    pub issue: String,
    /// 待ち始めた時刻と、待っているわけ。まだ見回りが見ていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<StartWait>,
    /// 番が来たら始めてよいとする決まり。始めないなら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<ActBasis>,
    /// 許しがなくなり、利用者の答えを待つか。`false` で `basis` もなければ、採用されるのを待っている。
    pub unpermitted: bool,
    /// 開いている、始めてよいかの判断待ち。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<AttentionId>,
}

/// 1つの企画の、いまの決まり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectDelegation {
    pub project: ProjectId,
    /// [`BotOp::ALL`] の順。
    pub ops: Vec<OpDelegation>,
    /// 作業のセッションの中の操作を、確認なしで進める設定（`docs/work-autonomy.md`）が入っているか。入って
    /// いなければ、聞かずに始めた作業も、途中の確認で止まることがある。
    pub work_autonomy: bool,
}

/// 1つの種類を、いま聞くか。道具そのものを使わせない範囲の設定（`/v2/mcp-scopes`）は含まない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpDelegation {
    pub op: BotOp,
    pub reach: BotReach,
    /// いま頼まれたら、利用者に聞くか。頼まれても断るもの（マージキューのない企画のキュー入れなど）も `true`。
    pub asks: bool,
    /// 聞かないときの決まり。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<ActBasis>,
    /// 聞かないのがいつまでか。期限がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    /// 聞かない設定でも、聞く場合（マージキューに、聞くリポジトリも混じるときなど）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_asks: Option<String>,
}

/// 聞かずに行ったもの1件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DelegatedAct {
    /// 頼まれた時刻。
    pub at: Timestamp,
    pub projects: Vec<ProjectId>,
    pub op: BotOp,
    pub basis: ActBasis,
    pub state: ActState,
    pub target: ActTarget,
    /// 待ったあとに始めた時刻（届いたか分からないなら、頼んだ時刻）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// 戻し方。戻せないか、まだ始めていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<String>,
}

/// 書き込みの対象。当てはまるものだけ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    /// Track か Issue の題（秘密は伏せてある）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Issue（`owner/repo#番号`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
    /// PR（`owner/repo#番号`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}
