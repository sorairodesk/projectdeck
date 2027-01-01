//! 出来事のストリーム（`GET /v2/events`、SSE）と、全体の流れ（Timeline）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    AgentSession, AgentSettings, AttentionItem, AttentionResolved, ConversationMessage, Detail,
    DotApproval, IdeaIssueSetting, MergeQueueEntry, NewThread, PrReview, ProgressReport,
    ProjectSummary, Rev, SessionId, SourceStatus, ThreadPost, ThreadSession, Timestamp, Track,
    TurnId, Usage, WorkBinding, WorkRef, WorkSummary,
};

/// 出来事のストリームの問い合わせ。
///
/// `since` より後の出来事を `rev` の順に送る。SSE の `id:` には `rev` を入れるので、
/// 切れたら `Last-Event-ID` か `since` で続きから受け直せる。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<Rev>,
    #[serde(default)]
    pub detail: Detail,
    /// 真なら、つながっている印として名前つきの出来事 `event: ping`（`data` は `1`）を
    /// 決まった間隔で送る。偽ならコメント行（`: keep-alive`）を送る。
    /// ブラウザの EventSource はコメント行を出来事にしないので、Web 版は真にして、
    /// 黙って死んだ接続に気づくのに使う。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ping: bool,
}

/// SSE の `data:` に入れる1件。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventEnvelope {
    pub rev: Rev,
    pub at: Timestamp,
    pub event: DeckEvent,
}

/// 出来事。クライアントは知らない `kind` を読み飛ばす（サービスを先に更新しても古いアプリが壊れないように）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
// 判断待ちは表示の文面を持つので大きい。少数を渡すだけなので Box にしない。
#[allow(clippy::large_enum_variant)]
pub enum DeckEvent {
    ProjectUpdated(ProjectSummary),
    WorkUpdated(WorkSummary),
    /// セッションの画面に出る値（`state`、`freshness` など）が変わった。値はセッション全体。
    /// 観測の時刻（`observed.at`）だけの変化では出さない（`api.rs` の「版番号（rev）を上げるとき」）。
    SessionUpdated(AgentSession),
    BindingAdded(WorkBinding),
    BindingRemoved(WorkBinding),
    /// 発言が1つ増えた。本文は `detail` に応じて省く。
    MessageAppended(ConversationMessage),
    /// 途中経過の文字。サービスが間隔をおいてまとめてから送る。`detail=summary` では送らない。
    MessageDelta(MessageDelta),
    TurnFinished(TurnFinished),
    AttentionOpened(AttentionItem),
    AttentionResolved(AttentionResolved),
    TimelineAppended(TimelineEntry),
    /// `since` が古すぎて続きを送れない。クライアントはスナップショットを取り直す。
    Gap(Gap),
    /// 取得元の状態（`state` か `message`）が変わった。`last_success_at` だけの更新では出さない。
    SourceUpdated(SourceStatus),
    /// 企画かセッションのモデルと推論の強さの設定が変わった。`model` も `effort` もなければ消した。
    AgentSettingsUpdated(AgentSettings),
    /// 企画の dot の書き込みの承認の設定が変わった。`manual` が空なら、すべて「自動」に戻した。
    DotApprovalUpdated(DotApproval),
    /// 節目の報告が投稿された。
    ReportPosted(ProgressReport),
    /// 新しいスレッドが最初の投稿つきで作られた。
    ThreadCreated(NewThread),
    /// 既存のスレッドに投稿が追加された。
    ThreadPostAdded(ThreadPost),
    /// スレッドの投稿の下書きが保存または確認済みになった。
    ThreadPostDraftUpdated(ThreadPost),
    /// Track が作られたか変わった（しまったときも）。カードの計算した欄は含まない。
    TrackUpdated(Track),
    /// スレッドの会話のセッションができた。
    ThreadSessionStarted(ThreadSession),
    /// 企画の「Idea を Issue にするときの設定」が変わった。`manual` は既定に戻したことを表す。
    IdeaIssueSettingUpdated(IdeaIssueSetting),
    /// マージキューの1件が入ったか変わった（状態、並び、取り込んだ head など）。
    MergeQueueUpdated(MergeQueueEntry),
    /// マージキューの前のレビューの1件が始まったか変わった（独立レビューの結果、bot の判断など）。
    PrReviewUpdated(PrReview),
}
crate::adjacent::adjacent_deserialize!(DeckEvent, content = "data", {
    "project_updated" => ProjectUpdated(ProjectSummary),
    "work_updated" => WorkUpdated(WorkSummary),
    "session_updated" => SessionUpdated(AgentSession),
    "binding_added" => BindingAdded(WorkBinding),
    "binding_removed" => BindingRemoved(WorkBinding),
    "message_appended" => MessageAppended(ConversationMessage),
    "message_delta" => MessageDelta(MessageDelta),
    "turn_finished" => TurnFinished(TurnFinished),
    "attention_opened" => AttentionOpened(AttentionItem),
    "attention_resolved" => AttentionResolved(AttentionResolved),
    "timeline_appended" => TimelineAppended(TimelineEntry),
    "gap" => Gap(Gap),
    "source_updated" => SourceUpdated(SourceStatus),
    "agent_settings_updated" => AgentSettingsUpdated(AgentSettings),
    "dot_approval_updated" => DotApprovalUpdated(DotApproval),
    "report_posted" => ReportPosted(ProgressReport),
    "thread_created" => ThreadCreated(NewThread),
    "thread_post_added" => ThreadPostAdded(ThreadPost),
    "thread_post_draft_updated" => ThreadPostDraftUpdated(ThreadPost),
    "track_updated" => TrackUpdated(Track),
    "thread_session_started" => ThreadSessionStarted(ThreadSession),
    "idea_issue_setting_updated" => IdeaIssueSettingUpdated(IdeaIssueSetting),
    "merge_queue_updated" => MergeQueueUpdated(MergeQueueEntry),
    "pr_review_updated" => PrReviewUpdated(PrReview),
});

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageDelta {
    pub session: SessionId,
    /// どのターンの途中経過か。そのターンの `MessageAppended`（同じ `turn_id` の assistant の発言）が
    /// 届いたら、クライアントはこのターンの途中経過を捨てて発言に置き換える。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    pub text: String,
}

/// ターンの終わり（stream-json の `result`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnFinished {
    pub session: SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    pub is_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    pub duration_ms: u32,
    pub usage: Usage,
    /// このターンで実際に動いたモデルの ID。先頭が主なモデル。分からないターンと、この欄を足す前の版の
    /// 記録では空で、省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Gap {
    pub since: Rev,
    pub reason: String,
}

/// 全体の流れに出す出来事の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimelineKind {
    ColumnChanged,
    PrOpened,
    PrMerged,
    SessionStarted,
    SessionEnded,
    AttentionOpened,
    AttentionAnswered,
    /// 会話の要約（長い会話の区切りなど）。
    MessageSummary,
}

/// 全体の流れ（チャットの右側に出す）の1行。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimelineEntry {
    pub rev: Rev,
    pub at: Timestamp,
    pub kind: TimelineKind,
    /// 画面にそのまま出す1行。
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

/// `GET /v2/timeline` の問い合わせ。`before` より前（`rev` が小さい）を新しい順に返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimelineQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Rev>,
    pub limit: u32,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimelinePage {
    /// `rev` の降順。
    pub entries: Vec<TimelineEntry>,
    pub has_more: bool,
}
