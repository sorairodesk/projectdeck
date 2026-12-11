//! マージキュー。PR を入れた順に develop（設定の `base`）へ squash で merge し、merge したあとの develop の
//! CI が通ったら本番へ入れる。
//!
//! 流れは「merge → update → CI」の順にする。キューの先頭の PR は、その PR 自身の CI が通っていれば
//! すぐに merge する。ほかの待っている PR は、develop より遅れていれば develop を取り込み（GitHub の
//! update branch）、その PR の CI を回し直す。CI が落ちた PR と develop と衝突した PR は、キューから外す。
//! 本番投入は、merge したあとの develop の CI が通ってから行う。
//!
//! キューに入れることが、その PR の develop への merge と、そのあとの本番投入の承認になる。入れたあとに
//! サービス以外が PR に push すると、承認した内容と変わるので、キューから外す。
//!
//! 状態は保存し（出来事は [`crate::DeckEvent::MergeQueueUpdated`]）、看板のカードのバッジ
//! （[`crate::CardDisplay::queue`]）はサービスが応答を作るときに計算する。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{CoordinatorId, GitHubItem, IdempotencyKey, ProjectId, Timestamp};

/// マージキューの1件の ID。サービスが `mq{入れた時刻の秒の16進}-{乱数16桁の16進}` の形で作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct MergeQueueEntryId(pub String);

impl std::fmt::Display for MergeQueueEntryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// マージキューの1件の状態。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeQueueState {
    /// キューで順番と CI を待っている。develop を取り込んでいる途中も含む。
    Waiting,
    /// develop に merge した。merge したあとの develop の CI と、本番投入を待っている。
    Merged,
    /// 本番に入れている。
    Deploying,
    /// 本番に入った。本番投入を設定していないリポジトリでは、merge したところで終わる。
    Deployed,
    /// 途中で止まった（CI の失敗、develop との衝突、承認のあとの push、本番の確認の失敗など）。
    /// 理由は `message` にある。
    Failed,
    /// 利用者が外した。
    Removed,
}

impl MergeQueueState {
    /// キューの処理が続いている状態。
    pub fn is_active(self) -> bool {
        matches!(
            self,
            MergeQueueState::Waiting | MergeQueueState::Merged | MergeQueueState::Deploying
        )
    }
}

/// マージキューの1件。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MergeQueueEntry {
    pub id: MergeQueueEntryId,
    pub project: ProjectId,
    pub pr: GitHubItem,
    /// PR の題（入れたときの値）。
    pub title: String,
    /// PR のページ。
    pub url: String,
    /// merge する先のブランチ（設定の `base`。ふつうは `develop`）。
    pub base: String,
    /// 承認した head。サービスが develop を取り込んだら、その結果の head に進める。
    pub head_sha: String,
    pub state: MergeQueueState,
    /// 待っている件の中の並び。小さいほど先で、画面はこの値の昇順に並べる。待っていない件では
    /// 最後に待っていたときの値のまま残る。
    pub position: u32,
    pub enqueued_at: Timestamp,
    pub updated_at: Timestamp,
    /// dot が頼んで利用者が許可した件なら、その dot。結果をその dot に知らせる。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<CoordinatorId>,
    /// develop を取り込んでいる途中なら、取り込む前の head。新しい head がこの head と develop を
    /// 親に持つときだけ、承認した内容の続きとして受け取る。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updating_from: Option<String>,
    /// merge してできた develop のコミット。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_sha: Option<String>,
    /// 最後の動きか、止まった理由。画面にそのまま出す1行。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl MergeQueueEntry {
    /// 画面に出す状態の名前。
    pub fn state_label(&self) -> &'static str {
        match self.state {
            MergeQueueState::Waiting if self.updating_from.is_some() => "develop を取り込み中",
            MergeQueueState::Waiting => "キューで待ち",
            MergeQueueState::Merged => "merge 済み",
            MergeQueueState::Deploying => "本番に投入中",
            MergeQueueState::Deployed => "本番に投入済み",
            MergeQueueState::Failed => "キューで停止",
            MergeQueueState::Removed => "キューから外した",
        }
    }
}

/// `POST /v2/merge-queue` の本文。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnqueuePrRequest {
    pub project: ProjectId,
    pub pr: GitHubItem,
    pub idempotency_key: IdempotencyKey,
}

/// `POST /v2/merge-queue/{entry}/remove` の本文。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MergeQueueEntryRequest {
    pub idempotency_key: IdempotencyKey,
}

/// `POST /v2/merge-queue/{entry}/move` の本文。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MoveMergeQueueEntryRequest {
    /// 同じリポジトリの待っている件の中で、何番目にするか（0 が先頭）。件数より大きければ最後。
    pub index: u32,
    pub idempotency_key: IdempotencyKey,
}
