//! 費用の台帳（`GET /v2/cost-ledger`、#229）。
//!
//! Deck が動かしたセッションのターンの費用を、企画・Track・実行役（セッションの役割とモデル）ごとに
//! 数える。利用枠（[`crate::ClaudeUsage`]）が「この PC でどれだけ使ったか」を見るのに対し、台帳は
//! 「どこにいくら使ったか」を見る。
//!
//! - 数えるのは、Deck の保存先に残っているターンの終わり（[`crate::TurnFinished`]）の費用だけ。
//!   Deck の外のセッションと、Deck が観測しているだけのセッションは入らない。
//! - 費用は Claude Code がターンごとに出す金額（`total_cost_usd` の差分）で、API の単価に直した
//!   目安。サブスクリプションで払う額や請求額とは一致しない。
//! - 企画と Track は、今の紐づけで決める（数えた期間の途中で紐づけを変えたセッションも、今の先に入る）。
//!   紐づけのないセッションは「紐づけなし」、いくつもの企画に紐づくセッション（統括 dot など）は
//!   「いくつもの企画」にまとめ、どこにも二重に数えない。
//! - 金額は 100万分の1ドル、トークン数は `i64` を 54 ビットの範囲（`I54`）として書き出す
//!   （[`crate::ClaudeUsageBlock`] と同じ）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{ProjectId, SessionRole, Timestamp, TrackId};

/// 台帳の期間。どちらも省けば直近7日。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CostLedgerQuery {
    /// この時刻以後に終わったターンを数える。省けば `until` の7日前。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    /// この時刻より前に終わったターンを数える。省けば今。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

/// 費用の台帳。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CostLedger {
    pub generated_at: Timestamp,
    /// 数えた期間の始まり（含む）。
    pub since: Timestamp,
    /// 数えた期間の終わり（含まない）。
    pub until: Timestamp,
    /// 期間の合計。
    pub total: CostTally,
    /// 企画ごと（金額の多い順）。「紐づけなし」と「いくつもの企画」も1行ずつ入る。
    pub by_project: Vec<CostLedgerRow>,
    /// Track ごと（金額の多い順）。Track に紐づいていないセッションは入らない。
    pub by_track: Vec<CostLedgerRow>,
    /// 実行役（セッションの役割とモデルの組）ごと（金額の多い順）。
    pub by_executor: Vec<CostLedgerRow>,
}

/// 台帳の1行の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostLedgerRowKind {
    /// 企画1つ（`project`）。
    Project,
    /// Track 1つ（`track` と、その `project`）。
    Track,
    /// 実行役1つ（`role` と `model`。分からなければ省く）。
    Executor,
    /// どの企画にも紐づいていないセッションをまとめたもの。
    Unbound,
    /// いくつもの企画に紐づくセッションをまとめたもの。
    Shared,
}

/// 台帳の1行。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CostLedgerRow {
    pub kind: CostLedgerRowKind,
    /// 画面に出す名前（企画や Track の名前、「Work / claude-opus-5-5」など）。
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<SessionRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub tally: CostTally,
}

/// 費用とトークンの合計。
#[typeshare]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CostTally {
    /// 金額の目安（100万分の1ドル）。
    #[typeshare(serialized_as = "I54")]
    pub cost_micro_usd: i64,
    #[typeshare(serialized_as = "I54")]
    pub input_tokens: i64,
    #[typeshare(serialized_as = "I54")]
    pub output_tokens: i64,
    #[typeshare(serialized_as = "I54")]
    pub cache_read_tokens: i64,
    /// 数えたターンの数。
    pub turns: u32,
    /// ターンを数えたセッションの数。
    pub sessions: u32,
}
