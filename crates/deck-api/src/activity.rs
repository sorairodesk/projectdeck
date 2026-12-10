//! 企画ごとの「動き」（全体の流れの出来事を企画で絞り、木に組んだもの）と、dot の報告欄。
//!
//! どちらも読み取りだけで、サービスが保存から組み立てる。木の組み方と表示名はサービスが決め、
//! 画面は受け取った順に描く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttentionItem, ProjectId, Rev, SessionId, TimelineEntry, Timestamp, TrackId, WorkRef};

/// `limit` を省いたときに返す出来事の件数。
pub const ACTIVITY_DEFAULT_LIMIT: u32 = 50;
/// dot の報告欄に出す進捗の行数の上限。
pub const DOT_REPORT_LINES: u32 = 3;
/// dot の報告欄に出す判断待ちの件数の上限。
pub const DOT_REPORT_ATTENTION: u32 = 3;

/// `GET /v2/projects/{project}/activity` の問い合わせ。`before` より前（`rev` が小さい）の出来事を返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectActivityQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Rev>,
    /// 1回に返す出来事の件数。省くと [`ACTIVITY_DEFAULT_LIMIT`]。上限は全体の流れと同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// 枝の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityBranchKind {
    /// Track。`track` を持つ。
    Track,
    /// 企画に直接紐づけたセッション（企画の dot など）。
    Project,
    /// どの Track にも入っていない作業と、そのセッション。
    Untracked,
}

/// 項目の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActivityItemKind {
    /// 列の移動と、セッションを持たない判断待ち。`work` を持つ。
    Issue,
    /// PR を開いた・merge した出来事。`work` は PR に対応する作業。
    Pr,
    /// セッションの開始と終了、セッションが出した判断待ち。`session` を持つ。
    Session,
}

/// 枝の下の項目（Issue・PR・セッションのどれか）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActivityItem {
    pub kind: ActivityItemKind,
    /// 画面にそのまま出す名前（`#44 題`、`PR #51（#44）`、セッションの名前）。
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// `rev` の降順。1件以上ある。
    pub entries: Vec<TimelineEntry>,
}

/// 企画の下の枝。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActivityBranch {
    pub kind: ActivityBranchKind,
    /// 画面にそのまま出す名前（Track の題、「企画に直接」、「Track なし」）。
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    /// いちばん新しい出来事の新しい順。1件以上ある。
    pub items: Vec<ActivityItem>,
}

/// 企画の「動き」（`GET /v2/projects/{project}/activity`）。企画 → 枝 → 項目 → 出来事の木。
///
/// 企画の出来事として扱うのは、作業（Issue）がその企画のものである出来事と、セッションがその企画に
/// 紐づいている出来事（紐づけ先は企画、その企画の作業、その企画の Track のどれでもよい）。
/// 画面に出さないセッションの出来事は入らない。出来事が1つもない枝は返さない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectActivity {
    pub generated_at: Timestamp,
    pub project: ProjectId,
    /// 企画の名前。木の根に出す。
    pub name: String,
    /// いちばん新しい出来事の新しい順。
    pub branches: Vec<ActivityBranch>,
    /// これより古い出来事が残っている。
    pub has_more: bool,
    /// 続きを取るときに `before` へ渡す値。`has_more` のときだけ持つ。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<Rev>,
}

/// 進捗の行が、引き継ぎのどの欄から来たか。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DotProgressKind {
    /// 終わったこと。
    Done,
    /// 残りの作業。
    Open,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DotProgressLine {
    pub kind: DotProgressKind,
    pub text: String,
}

/// dot からの進捗の報告。企画の dot の最新の引き継ぎ（[`crate::Handoff`]）から作る。
///
/// dot が引き継ぎを書くのは世代が替わるときだけなので、今の状態より古いことがある。画面には `at` を出す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DotProgress {
    /// 引き継ぎの時刻。
    pub at: Timestamp,
    /// 「終わったこと」「残りの作業」の順に、合わせて [`DOT_REPORT_LINES`] 行まで。
    pub lines: Vec<DotProgressLine>,
}

/// 企画の画面の dot の報告欄（`GET /v2/projects/{project}/dot-report`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DotReport {
    pub generated_at: Timestamp,
    pub project: ProjectId,
    /// 企画の dot がいないときと、dot がまだ引き継いでいないときは持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<DotProgress>,
    /// その企画の開いている判断待ち。新しい順に [`DOT_REPORT_ATTENTION`] 件まで。
    /// 企画の判断待ちとして扱う条件は、[`ProjectActivity`] の出来事と同じ。
    pub attention: Vec<AttentionItem>,
    /// 件数を絞る前の、開いている判断待ちの数。
    pub attention_total: u32,
}
