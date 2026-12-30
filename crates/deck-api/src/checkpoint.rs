//! 作業のチェックポイント（#100）。
//!
//! Deck が持つ作業用のセッションの worktree の、ある時点のファイルの状態を残し（[`Checkpoint`]）、
//! あとでファイルをその時点へ戻す。残すのは、追跡しているファイルの変更（コミットしていないものも）と、
//! git が無視しない追跡していないファイル。git が無視するファイル（`target/` など）は残さず、戻すときも
//! 消さない・書き換えない。
//!
//! - 残す（`POST /v2/sessions/{session}/checkpoints`）：利用者の索引・`HEAD`・ブランチには触らない。
//!   一時の索引で tree を作り、`HEAD` を親にしたコミットを `refs/deck/checkpoints/<セッション>/<番号>` に
//!   置く。会話のどこまで進んでいたか（[`Checkpoint::message_seq`]・[`Checkpoint::message_uuid`]）も
//!   残す。1つのセッションに [`MAX_CHECKPOINTS_PER_SESSION`] 個まで持ち、超えたら古いものから消す。
//! - 一覧（`GET /v2/sessions/{session}/checkpoints`）：新しい順。ref と残したときの記録だけを読み、
//!   worktree は読まない（今の worktree との違いの数 [`Checkpoint::changes`] は今は付けない）。
//! - 戻す（`POST /v2/sessions/{session}/checkpoints/{checkpoint}/restore`）：worktree のファイルを
//!   チェックポイントの時点へ戻す。戻す前に今の状態を「戻す前」のチェックポイントとして残すので、戻す
//!   こと自体も戻せる。戻すのはファイルだけで、会話・`HEAD`・ブランチ・利用者の索引は戻さない（エージェン
//!   トが後で積んだコミットはブランチに残り、ファイルの中身だけがその時点に戻る）。作業中（ターンを処理
//!   している、判断や入力を待っている、起こす順番を待っている）のセッションでは断る。
//! - 差分（`GET /v2/sessions/{session}/checkpoints/{checkpoint}/diff`、[`CheckpointDiff`]）：チェックポイント
//!   から、別のチェックポイントか今の worktree までの変更を返す。今は型とルートだけで、サービスは
//!   まだ対応せず `conflict` を返す。
//!
//! 会話をその時点から分けて続ける（fork）は、まだない（`deck-service` の `service/checkpoints.rs` の
//! 先頭の説明）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{DiffFile, IdempotencyKey, SessionId, Timestamp};

/// 1つのセッションが持つチェックポイントの数の上限。超えたら古いもの（番号の小さいもの）から消す。
pub const MAX_CHECKPOINTS_PER_SESSION: u32 = 50;
/// チェックポイントの名前の長さの上限（文字）。超えた分は切る。
pub const MAX_CHECKPOINT_LABEL_CHARS: u32 = 80;

/// チェックポイントの種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointKind {
    /// 利用者が「いまを残す」で残した。
    Manual,
    /// 戻す前に、サービスが今の状態を自動で残した（「戻す前」）。
    BeforeRestore,
}

/// チェックポイント1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Checkpoint {
    /// セッションの中の番号（1から、残すたびに増える）。戻すときのパスの `{checkpoint}`。
    pub number: u32,
    /// 残したコミット（短い形）。
    pub commit: String,
    /// 残したときの `HEAD`（短い形）。
    pub head: String,
    /// 利用者が付けた名前。「戻す前」には付けない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub kind: CheckpointKind,
    pub created_at: Timestamp,
    /// 残したときの、会話の最新の発言の `seq`。発言がまだなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_seq: Option<u32>,
    /// 残したときの、Claude の最新の返答（サブエージェントの中のものを除く）の、CLI が付けた UUID
    /// （会話の記録の行の `uuid`）。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_uuid: Option<String>,
    /// 今の worktree との違い。今のサービスは付けない（一覧で worktree のファイルを全部読み直すのを
    /// 避けるため）。省いてあれば数えていない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<CheckpointChanges>,
}

/// チェックポイントと今の worktree の違いの数（`git diff --numstat` の形。バイナリは行を数えない）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointChanges {
    pub files: u32,
    pub additions: u32,
    pub deletions: u32,
}

/// チェックポイントの一覧（`GET /v2/sessions/{session}/checkpoints`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointList {
    pub generated_at: Timestamp,
    pub session: SessionId,
    /// 新しい順（番号の大きい順）。
    pub checkpoints: Vec<Checkpoint>,
    /// 持てる数の上限（[`MAX_CHECKPOINTS_PER_SESSION`]）。
    pub max_checkpoints: u32,
}

/// 今の状態を残す（`POST /v2/sessions/{session}/checkpoints`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateCheckpointRequest {
    /// 名前。前後の空白を落とし、改行などの制御文字は空白にし、[`MAX_CHECKPOINT_LABEL_CHARS`] 文字で
    /// 切る。空なら名前なし。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub idempotency_key: IdempotencyKey,
}

/// ファイルをチェックポイントへ戻す（`POST /v2/sessions/{session}/checkpoints/{checkpoint}/restore`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RestoreCheckpointRequest {
    /// 利用者が戻すことを確かめた（画面の確かめる窓で「戻す」を押した）。`true` でなければ `invalid`
    /// （うっかり送った要求で worktree を書き換えないため）。
    pub confirm: bool,
    pub idempotency_key: IdempotencyKey,
}

/// 戻した結果。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RestoreCheckpointOutcome {
    pub session: SessionId,
    /// 戻した先。
    pub restored: Checkpoint,
    /// 戻す前に残した、今の状態（「戻す前」）。これへ戻せば、戻したことを取り消せる。
    pub kept: Checkpoint,
}

/// `GET /v2/sessions/{session}/checkpoints/{checkpoint}/diff` の問い合わせ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointDiffQuery {
    /// 比べる先のチェックポイントの番号。省くと今の worktree と比べる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u32>,
}

/// チェックポイントからの変更。起点のブランチとの差分（[`crate::SessionDiff`]）とは別の型。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckpointDiff {
    /// この応答を作った時刻。
    pub generated_at: Timestamp,
    pub session: SessionId,
    /// 比べる元（パスの `{checkpoint}`）。
    pub from: Checkpoint,
    /// 比べた先。今の worktree と比べたときは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<Checkpoint>,
    pub files: Vec<DiffFile>,
    /// 上限（[`crate::MAX_DIFF_FILES`]）を超えて並べなかったファイルの数。
    pub omitted_files: u32,
    /// どこかを上限で切った（ファイルを省いた、行を省いた、出力が大きすぎて読み切らなかった）。
    pub truncated: bool,
}
