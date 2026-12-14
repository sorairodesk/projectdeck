//! 節目の報告と、企画ごとの進捗。
//!
//! # 報告の投稿（`POST /v2/projects/{project}/reports`）
//!
//! - 本文は動画か画像のファイルそのもの。`Content-Type` は [`REPORT_CONTENT_TYPES`] のどれか。
//!   multipart は使わない（`application/json` 以外では、この3つだけを受ける）。
//! - 題、説明、関係する Issue・PR、再送の鍵は問い合わせ文字列（[`ReportUploadQuery`]）に入れる。
//! - 上限は画像が [`MAX_IMAGE_BYTES`]、動画が [`MAX_VIDEO_BYTES`]。サービスは中身を調べて、
//!   `Content-Type` と合わないもの、H.264 でない動画を `invalid` で断る。
//!
//! # ファイルの取得
//!
//! `GET /v2/reports/{report}/media` は本体、`…/thumbnail` は縮小版（JPEG）を返す。どちらも
//! `Range: bytes=…`（1つの範囲）を受ける。投稿したファイルは変わらないので、長くキャッシュしてよい。
//! 省通信のときは、クライアントが縮小版だけを取る。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    AttentionItem, IdempotencyKey, ProjectId, RepoRef, ReportId, ThreadId, ThreadListItem,
    ThreadPost, Timestamp, WorkRef, WorkSummary,
};

/// 投稿できる画像の大きさの上限（バイト）。
pub const MAX_IMAGE_BYTES: u32 = 20 * 1024 * 1024;
/// 投稿できる動画の大きさの上限（バイト）。
pub const MAX_VIDEO_BYTES: u32 = 200 * 1024 * 1024;
/// 投稿できるファイルの `Content-Type`。
pub const REPORT_CONTENT_TYPES: [&str; 3] = ["video/mp4", "image/png", "image/jpeg"];

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReportMediaKind {
    Video,
    Image,
}

/// 報告の動画か画像。本体と縮小版は別のルートで取る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReportMedia {
    pub kind: ReportMediaKind,
    /// [`REPORT_CONTENT_TYPES`] のどれか。
    pub content_type: String,
    pub size_bytes: u32,
    pub width: u32,
    pub height: u32,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReportLinkKind {
    Issue,
    PullRequest,
}

/// 報告に関係する Issue か PR。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReportLink {
    pub kind: ReportLinkKind,
    pub repo: RepoRef,
    pub number: u32,
}

/// 節目の報告。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgressReport {
    pub id: ReportId,
    pub project: ProjectId,
    pub title: String,
    /// 短い説明。空でもよい。
    pub summary: String,
    /// 投稿した人や Agent の名乗り。確かめていない値（認証はない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub posted_at: Timestamp,
    pub media: ReportMedia,
    pub links: Vec<ReportLink>,
}

/// 投稿の問い合わせ文字列。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReportUploadQuery {
    pub idempotency_key: IdempotencyKey,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// 関係する Issue。`owner/repo#番号` を `,` で区切る。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues: Option<String>,
    /// 関係する PR。書き方は `issues` と同じ。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pulls: Option<String>,
}

/// 進捗の1件の中身。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
// 判断待ちは表示の文面を持つので大きい。少数を渡すだけなので Box にしない。
#[allow(clippy::large_enum_variant)]
pub enum ProgressContent {
    /// 旧形式の報告（移行前）。移行後は `Thread` を使う。
    Report(ProgressReport),
    /// スレッド（移行後の報告を含む）。
    Thread(ThreadListItem),
    /// 最近 Done になった作業。
    Done(WorkSummary),
    /// 最近動いた、Done でない作業の PR（下書き、レビュー中、merge 済み）。
    PullRequest(WorkSummary),
    /// 開いている判断待ち。
    Attention(AttentionItem),
}
crate::adjacent::adjacent_deserialize!(ProgressContent, content = "data", {
    "report" => Report(ProgressReport),
    "thread" => Thread(ThreadListItem),
    "done" => Done(WorkSummary),
    "pull_request" => PullRequest(WorkSummary),
    "attention" => Attention(AttentionItem),
});

#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProgressItem {
    /// 並べ替えに使う時刻。報告は投稿、判断待ちは発生、作業は GitHub の Issue の更新の時刻
    /// （Done になった時刻そのものではない）。
    pub at: Timestamp,
    pub content: ProgressContent,
}

/// `GET /v2/projects/{project}/progress`。`items` は `at` の新しい順。
///
/// 完了と PR は直近14日の30件まで、報告は新しい200件まで、開いている判断待ちはすべて。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProgressPage {
    pub generated_at: Timestamp,
    pub project: ProjectId,
    pub items: Vec<ProgressItem>,
}

/// 履歴（`GET /v2/projects/{project}/history`）で、`limit` を省いたときに返す件数。
pub const HISTORY_DEFAULT_LIMIT: u32 = 30;

/// 履歴の続きの位置。中身はサービスが決める。クライアントは [`ProjectHistory::next_before`] を
/// そのまま `before` に入れて送る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct HistoryCursor(pub String);

/// `GET /v2/projects/{project}/history` の問い合わせ。`before` より古い項目を、新しい順に返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectHistoryQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<HistoryCursor>,
    /// 1回に返す件数。省くと [`HISTORY_DEFAULT_LIMIT`]。上限は全体の流れと同じ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// 履歴の1行の項目の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HistoryLineKind {
    /// Issue の列の移動（Done になった＝完了を含む）。`work` を持つ。
    Column,
    /// PR を作った。`work` は PR に対応する作業。
    PrOpened,
    /// PR を merge した。
    PrMerged,
    /// 動画も画像も持たない、スレッドへの報告の投稿。`thread` を持つ。
    Post,
}

/// 文字だけの項目。画面には1行で出す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryLine {
    pub kind: HistoryLineKind,
    /// 画面にそのまま出す1行。
    pub text: String,
    /// 押したときに開く元（GitHub の Issue か PR）。スレッドの投稿は持たず、`thread` を開く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadId>,
    /// スレッドの投稿を書いた人や Agent の名乗り（[`ThreadPost::author`]）。確かめていない値。
    /// 名乗りのない投稿と、投稿でない行は `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// 履歴の1件の中身。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum HistoryContent {
    /// 文字だけの項目（Issue の列の移動、PR の作成と merge、文字だけの報告）。
    Line(HistoryLine),
    /// 動画か画像を持つ、スレッドへの報告の投稿。スレッドの題は [`ProjectHistory::threads`] にある。
    Post(ThreadPost),
}
crate::adjacent::adjacent_deserialize!(HistoryContent, content = "data", {
    "line" => Line(HistoryLine),
    "post" => Post(ThreadPost),
});

#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryItem {
    pub at: Timestamp,
    pub content: HistoryContent,
}

/// `GET /v2/projects/{project}/history`。企画の履歴を期間で切らずに、新しい方から `limit` 件ずつ返す。
/// `items` は `at` の新しい順。チャットの形で出すときは、逆に並べて新しい項目を下にする。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectHistory {
    pub generated_at: Timestamp,
    pub project: ProjectId,
    pub items: Vec<HistoryItem>,
    /// `items` が指すスレッド（投稿の題と、開くときに使う）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<ThreadListItem>,
    /// もっと古い項目があるか。
    pub has_more: bool,
    /// もっと古い項目を取るときに `before` に入れる値。`has_more` が偽なら持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<HistoryCursor>,
}
