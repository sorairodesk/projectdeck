//! 永続する制御状態（`bot_control` の1行の本文）。deck-store は中身を読まず、JSON として保存する。

use deck_api::{BotHandoffMode, BotPhase, BotScope, Timestamp};
use serde::{Deserialize, Serialize};

/// 引き渡し（`registered`）の状態。`requested → active → released`。停止取消は `requested → cancelled`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandoffState {
    Requested,
    Active,
    Released,
    Cancelled,
}

impl HandoffState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            HandoffState::Requested => "requested",
            HandoffState::Active => "active",
            HandoffState::Released => "released",
            HandoffState::Cancelled => "cancelled",
        }
    }
}

/// 解放の記録（Deck 管理外は利用者確認）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Release {
    pub actor: String,
    pub at: Timestamp,
    pub link: Option<String>,
    pub evidence_ref: Option<String>,
    /// `user_confirmed`（Deck 管理外）。自動検知と混同しない。
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Handoff {
    pub id: String,
    pub scope: BotScope,
    pub state: HandoffState,
    pub stop_generation: u64,
    #[serde(default)]
    pub release: Option<Release>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ItemKind {
    /// 登録されていない・証拠が得られていない実行。
    Execution,
    /// 外部発行台帳の項目（`bot_external_issuance`）。
    Ledger,
    /// 有効な永続除外（`label_retained_inert`、run 履歴期限切れ）。
    PersistentExclusion,
    /// 取消後の局所保留（`bot_pause_manual_hold_required`）。
    LocalHold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ItemStatus {
    Open,
    Resolved,
    /// 読取り専用で終結（終端）。排他・台帳・監査は維持し、`released` へは遷移しない。
    RetiredReadOnly,
}

/// 確認対象の項目。`scope` は項目の種類ごとに §2.2 の規則で正規化済み。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Item {
    pub id: String,
    pub kind: ItemKind,
    pub scope: BotScope,
    /// 項目が生まれた停止世代。
    pub origin_generation: u64,
    pub status: ItemStatus,
    /// 理由コード。
    pub code: String,
    /// 不足している証拠・次の確認。
    pub detail: String,
    /// 実行ID・台帳の `operation_id`・保留の元になった実行IDなど。
    pub reference: String,
    /// 実行の起動世代（`bot_service_boots` と結ぶ）。
    #[serde(default)]
    pub service_boot: Option<u64>,
    /// 残っているのが別の端末（ssh）で動かした実行だけで、サービスの PC の実行ではない。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExclusionSource {
    CancelledUnconfirmed,
    Ledger,
    PersistentExclusion,
    LocalHold,
    /// 引き渡し中の外部リース。停止世代の項目の除外には使わない。
    Handoff,
}

impl ExclusionSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ExclusionSource::CancelledUnconfirmed => "cancelled_unconfirmed",
            ExclusionSource::Ledger => "ledger",
            ExclusionSource::PersistentExclusion => "persistent_exclusion",
            ExclusionSource::LocalHold => "local_hold",
            ExclusionSource::Handoff => "handoff",
        }
    }
}

/// 個別排他（保護範囲への新規起動・再接続・同じ副作用の再発行を拒否する）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Exclusion {
    pub id: String,
    pub scope: BotScope,
    pub origin_generation: u64,
    pub source: ExclusionSource,
    /// 守っている項目。すべてが `Resolved` になったら失効する（`RetiredReadOnly` では失効しない）。
    #[serde(default)]
    pub item_ids: Vec<String>,
    #[serde(default)]
    pub handoff_id: Option<String>,
    /// 保存したときの制御状態の版（監査に残す）。
    pub created_revision: i64,
    pub active: bool,
}

/// 過去の起動の判定の件数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PriorBootsSeen {
    /// 実行が残っていないと確かめた。
    pub ended: u32,
    /// 出所が分からず、確かめていない。
    pub unknown: u32,
}

/// 制御状態の全体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BotState {
    pub phase: BotPhase,
    /// 稼働世代。フェンスを閉じる・開けるたびに1つ進める。
    pub generation: u64,
    /// 今の停止世代（`Pausing`／`Paused`／`Resuming` のとき）。
    #[serde(default)]
    pub stop_generation: Option<u64>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub since: Option<Timestamp>,
    #[serde(default)]
    pub handoff_mode: Option<BotHandoffMode>,
    #[serde(default)]
    pub handoffs: Vec<Handoff>,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub exclusions: Vec<Exclusion>,
    /// `Pausing → Paused` を妨げている理由（`bot_pause_handoff_scope_held` など）。表示用。
    #[serde(default)]
    pub blocked: Option<String>,
    /// 今の停止で見た、過去の起動の件数。記録が1件もなければ `None`。
    #[serde(default)]
    pub prior_boots: Option<PriorBootsSeen>,
    /// 連番（項目・排他・引き渡しの ID を作る）。
    #[serde(default)]
    pub seq: u64,
}

impl Default for BotState {
    fn default() -> Self {
        Self {
            phase: BotPhase::Running,
            generation: 0,
            stop_generation: None,
            reason: None,
            note: None,
            origin: None,
            actor: None,
            since: None,
            handoff_mode: None,
            handoffs: Vec::new(),
            items: Vec::new(),
            exclusions: Vec::new(),
            blocked: None,
            prior_boots: None,
            seq: 0,
        }
    }
}

impl BotState {
    pub(crate) fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}-{:04}", self.seq)
    }
}
