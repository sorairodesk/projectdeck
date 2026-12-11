//! チャンネルとスレッド。
//!
//! チャンネル（[`ChannelRef`]）は保存せず、企画と Track から決める。企画のチャンネルは dot との会話、
//! Track のチャンネルはその Track の作業と会話のセッションを表す。スレッドは起点（[`ThreadAnchor`]）を
//! 持ち、報告の投稿と、必要なら自分のセッションでの会話を持つ。
//!
//! # スレッドの作成（`POST /v2/projects/{project}/threads`）
//!
//! - `Content-Type` が動画か画像なら、本文はファイル。クエリに `CreateThreadQuery` を入れる。
//! - `Content-Type: application/json` なら、本文は `CreateTextThreadRequest`。
//!
//! # 投稿の追加（`POST /v2/threads/{thread}/posts`）
//!
//! - `Content-Type` が動画か画像なら、本文はファイル。クエリに `AddThreadPostQuery` を入れる。
//! - `Content-Type: application/json` なら、本文は `AddTextPostRequest`。
//!
//! # スレッドでの会話（`POST /v2/threads/{thread}/messages`）
//!
//! 要求は [`SendRequest`](crate::SendRequest)、応答は [`ThreadSendOutcome`]。スレッドのセッションが
//! まだなければ作る。起点の発言のセッションがあれば、そこから fork する。どちらもリポジトリを
//! 書き換えない会話用のセッションになる。会話の中身は `ThreadPage::session` のセッションを
//! `GET /v2/sessions/{session}/messages` で読む。
//!
//! # ファイルの取得
//!
//! `GET /v2/thread-posts/{post}/media` は本体、`…/thumbnail` は縮小版（JPEG）を返す。
//! 移行した投稿（旧報告）のファイルは `reports/{id}/` にある。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    ChannelRef, ConversationMessage, IdempotencyKey, ProjectId, ReportMedia, SendOutcome,
    SessionId, ThreadId, ThreadPostId, Timestamp,
};

/// 会話の中の1つの発言の指し方。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct MessageRef {
    pub session: SessionId,
    /// [`ConversationMessage::seq`]。
    pub seq: u32,
}

/// スレッドの起点。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct ThreadAnchor {
    pub channel: ChannelRef,
    /// 起点の発言。報告だけを投稿して作ったスレッドは `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageRef>,
}

impl ThreadAnchor {
    /// 企画のチャンネルの、起点の発言がない起点。
    pub fn project(project: ProjectId) -> Self {
        Self {
            channel: ChannelRef::Project(project),
            message: None,
        }
    }
}

/// スレッドに紐づく会話のセッション（出来事用）。1つのスレッドに1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSession {
    pub thread: ThreadId,
    pub session: SessionId,
}

/// `POST /v2/threads/{thread}/messages` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSendOutcome {
    /// 発言を受けた、スレッドのセッション。
    pub session: SessionId,
    pub outcome: SendOutcome,
}

/// 報告文の下書きの状態。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftState {
    /// 編集中の下書き。
    Draft,
    /// 利用者が内容を確認済み。共有のボタンを出す。
    Confirmed,
}

/// 報告文の下書き。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostDraft {
    pub text: String,
    pub state: DraftState,
    pub updated_at: Timestamp,
}

/// スレッドの1件の投稿。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadPost {
    pub id: ThreadPostId,
    pub thread: ThreadId,
    /// スレッド内の位置（0 始まり）。
    pub pos: u32,
    /// 説明文（Markdown）。空でもよい。
    pub body: String,
    /// 投稿した人や Agent の名乗り。確かめていない値（認証はない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// 動画か画像。文字だけの投稿は `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<ReportMedia>,
    pub posted_at: Timestamp,
    /// 報告文の下書き。まだ付けていなければ `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<PostDraft>,
}

/// 新しいスレッドの作成データ（イベント用）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewThread {
    pub thread: ThreadId,
    pub project: ProjectId,
    pub title: String,
    pub created_at: Timestamp,
    pub first_post: ThreadPost,
    /// 起点。`None` は企画のチャンネルで、起点の発言がない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<ThreadAnchor>,
}

impl NewThread {
    /// 省いた起点を埋めた値。
    pub fn full_anchor(&self) -> ThreadAnchor {
        self.anchor
            .clone()
            .unwrap_or_else(|| ThreadAnchor::project(self.project.clone()))
    }
}

/// スレッドの一覧の行。進捗ページにも使う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadListItem {
    pub id: ThreadId,
    pub project: ProjectId,
    pub title: String,
    pub post_count: u32,
    pub created_at: Timestamp,
    pub last_post_at: Timestamp,
    /// サムネイルと動画を取るための最新の投稿の ID。
    pub latest_post_id: ThreadPostId,
    /// 最新の投稿のメディア情報。文字だけの投稿は `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_media: Option<ReportMedia>,
    pub anchor: ThreadAnchor,
    /// スレッドの会話のセッション（[`ThreadPage::session`]）。まだ会話していなければ省く。
    /// 画面は [`crate::StateSnapshot::said`] と合わせて、会話の未読の印に使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

/// `GET /v2/projects/{project}/threads` の応答。新しい順。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadListPage {
    pub project: ProjectId,
    pub threads: Vec<ThreadListItem>,
}

/// `GET /v2/threads/{thread}` の応答。投稿は古い順。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadPage {
    pub id: ThreadId,
    pub project: ProjectId,
    pub title: String,
    pub created_at: Timestamp,
    pub posts: Vec<ThreadPost>,
    pub anchor: ThreadAnchor,
    /// スレッドの会話のセッション。まだ会話していなければ `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// 起点の発言の本文。起点がないか、会話の記録を読めなければ `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<ConversationMessage>,
}

/// スレッドを作るときのクエリ文字列（バイナリ投稿）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateThreadQuery {
    pub idempotency_key: IdempotencyKey,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// スレッドを作るときのリクエスト本文（文字だけ）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateTextThreadRequest {
    pub idempotency_key: IdempotencyKey,
    /// 起点の発言があるときは、空ならその発言の最初の行を使う。
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// 起点。`None` はパスの企画のチャンネルで、起点の発言なし。チャンネルの企画は
    /// パスの企画と一致する必要がある。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<ThreadAnchor>,
}

/// 投稿を追加するときのクエリ文字列（バイナリ投稿）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddThreadPostQuery {
    pub idempotency_key: IdempotencyKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// 投稿を追加するときのリクエスト本文（文字だけ）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddTextPostRequest {
    pub idempotency_key: IdempotencyKey,
    #[serde(default)]
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// 下書きを保存するときのリクエスト本文（`PUT /v2/thread-posts/{post}/draft`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateDraftRequest {
    pub text: String,
}

/// 下書きを確認済みにするときのリクエスト本文（`POST /v2/thread-posts/{post}/draft/confirm`）。
/// 今の下書きの文と一致するときだけ確認済みにする。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfirmDraftRequest {
    pub text: String,
}
