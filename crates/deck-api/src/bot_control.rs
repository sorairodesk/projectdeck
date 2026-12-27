//! Deck 内 bot の一時停止（#773）の公開契約。
//!
//! 停止対象は Deck 内の統括 bot と、統括 bot が所有する開発の起動・再開・指示・新規判断・書き込みだけ
//! （deck-agent 全体・Deck サービス・登録済み実行役・外部エージェント・独立した読み取りは止めない）。
//! 世代付きの4状態（[`BotPhase`]）と永続フェンスはサービスが持ち、ここにはその読み方（[`BotControlStatus`]）と
//! 操作（[`BotControlCommand`]）の型を置く。ルートは [`crate::BotControlRoute`]。
//!
//! 拒否の理由は `ApiError::message` の先頭の理由コード（`bot_pause_handoff_scope_held: …`）で返す
//! （[`BOT_PAUSE_REASONS`]）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{SessionId, Timestamp};

/// 停止の4状態。`Pausing` は新規を遮断して排出している途中で、外部作業はまだ始められない。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BotPhase {
    Running,
    Pausing,
    Paused,
    Resuming,
}

/// 引き渡しの種類。省略や空の範囲を `Without` に解釈しない。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BotHandoffMode {
    /// 1件以上の範囲を登録して外部へ引き渡す。
    Registered,
    /// 外部へ引き渡さない全体停止（`none`）。「外部作業開始可」は出さない。
    #[serde(rename = "none")]
    Without,
}

/// 範囲の種類。`Partition` は管理者が登録した区画、`RepoAll` は同じ repo の全区画、`InstanceAll` は
/// この Deck インスタンスの全 repo。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BotScopeKind {
    Partition,
    RepoAll,
    InstanceAll,
}

/// 作業範囲。`repo` は正規の repo ID（`owner/name`、小文字）。`InstanceAll` では持たない。
/// `partition` は `Partition` だけが持つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct BotScope {
    pub kind: BotScopeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<String>,
}

/// 操作の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BotOperation {
    Pause,
    Resume,
    CancelPause,
    ReleaseHandoff,
    ForceInterrupt,
    ForceTerminate,
    ResolveHandoff,
    ResolveLocalHold,
    RetireLocalHold,
    IssueApproval,
    RevokeApproval,
    IssueReadDelegation,
    RevokeReadDelegation,
    IssueGrant,
    RevokeGrant,
}

/// 別承認の種類（`bot_control_approvals`）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BotApprovalKind {
    ForceInterrupt,
    ForceTerminate,
    HandoffRemoveLabel,
    HandoffCancelRun,
}

/// `POST /v2/bot-control` の本文。どの操作も `request_id` と `expected_revision` を持つ。同じ
/// `request_id` の再送は最初の結果を返すだけで、副作用を重ねない。操作ごとに使う欄は決まっていて、
/// 使わない欄を入れた要求は断る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotControlCommand {
    pub op: BotOperation,
    pub request_id: String,
    #[typeshare(serialized_as = "I54")]
    pub expected_revision: i64,
    /// 停止世代。`cancel_pause`・`release_handoff` と、停止世代に束縛する操作が使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<U53>")]
    pub stop_generation: Option<u64>,
    /// `pause`：理由の選択（既定 `external_agent_work`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// `pause`：引き渡しの種類（必須）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_mode: Option<BotHandoffMode>,
    /// `pause`：引き渡す範囲。`release_handoff`：解放した範囲。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<BotScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_id: Option<String>,
    /// `resolve_handoff`：元の台帳の `operation_id`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// `resolve_local_hold`・`retire_local_hold`：保留ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<U53>")]
    pub execution_generation: Option<u64>,
    /// `issue_approval`（`handoff_cancel_run`）：取り消す Actions run とその attempt。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<U53>")]
    pub run_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_attempt: Option<u32>,
    /// 別承認の ID（`force_*`・`resolve_handoff`）、または失効させる承認・委任・grant の ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_kind: Option<BotApprovalKind>,
    /// 証跡の参照・理由（`resolve_local_hold`・`retire_local_hold`・`release_handoff`）。`resolve_handoff`＝何を確かめて閉じるか。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    /// 成果物のリンク（`release_handoff`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// 操作ごとの明示確認。`resume`＝外部作業・引き渡しがない確認（`none` の再開）、`cancel_pause`＝
    /// 引き渡しは開始していない確認、`release_handoff`＝終了・今後書込みなしの確認、`resolve_handoff`＝見た状態のまま閉じる確認。
    #[serde(default)]
    pub confirm: bool,
    /// `issue_grant`：許可する操作（`force_interrupt`／`force_terminate`／`pause`）と主体。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

/// 引き渡し1件（`registered`）の表示。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotHandoffView {
    pub handoff_id: String,
    pub scope: BotScope,
    /// `requested`／`active`／`released`／`cancelled`。
    pub state: String,
}

/// 未確定の項目（確認対象）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotUnresolvedView {
    /// 理由コード（`bot_pause_handoff_unresolved`・`bot_pause_stop_registration_missing` など）。
    pub code: String,
    /// 対象（実行ID・操作ID・保留IDなど）。
    pub target: String,
    pub scope: BotScope,
    /// 不足している証拠・次の確認。
    pub detail: String,
    /// 保留の操作（`resolve_local_hold`・`retire_local_hold`）の `hold_id` に使う ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// 項目が生まれた停止の世代。保留の操作の `stop_generation` に使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<U53>")]
    pub origin_generation: Option<u64>,
    /// 停止済みになるのを妨げているか。停止の途中だけ付く（前の停止で残った保護に覆われた項目などは、解けて
    /// いなくても妨げない）。付いていなければ、妨げるとみなす。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks_pause: Option<bool>,
    /// 実行の項目で、その会話。会話の一覧にあるものだけ。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionId>,
    /// 別の端末（ssh）で動かして残っている実行（会話の ID）。接続先で終わったかを、Deck からは確かめられない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outside: Vec<String>,
    /// 結果の分からない書き込みで、所有者が確かめて閉じられる（`resolve_handoff`）もの。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closing: Option<BotClosingView>,
}

/// 結果の分からない書き込みを、所有者が確かめて閉じるときに見せるもの。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotClosingView {
    /// `resolve_handoff` の `operation_id`。
    pub operation_id: String,
    /// 閉じたあとに、前の送信が遅れて届いたら起きること。
    pub risk: String,
    /// これより前は閉じられない（送った直後の「まだない」を見て閉じないように待つ）。
    pub not_before: Timestamp,
    /// 最後に見た、GitHub の今の状態。まだ見ていなければ付かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<BotSeenView>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotSeenView {
    pub at: Timestamp,
    /// 見た状態。読めなかったときは、そのわけ。
    pub text: String,
    /// 読めなかった。
    pub failed: bool,
    /// これより後は、見直さないと閉じられない。
    pub until: Timestamp,
}

/// 有効な個別排他。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotExclusionView {
    pub exclusion_id: String,
    pub scope: BotScope,
    /// 元の停止世代。
    #[typeshare(serialized_as = "U53")]
    pub origin_generation: u64,
    /// 由来（`cancelled_unconfirmed`・`ledger`・`local_hold`・`persistent_exclusion`・`handoff`）。
    pub source: String,
}

/// 停止中に bot が GitHub へ送った「外す操作」（キューのラベルか自動マージを外す）。停止中に送るのはこの2つ
/// だけで、どちらも PR が merge されにくくなる向きにしか動かない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotWithdrawnView {
    /// `owner/name`。
    pub repo: String,
    pub pr: u32,
    /// 何をしたかと、結果が分かっているか。
    pub detail: String,
    pub at: Timestamp,
}

/// 結果の分からない自動マージの有効化が残り、「遅れて自動マージが入り得る」PR。PR が merge されるか、所有者が確かめて閉じるまで消えない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotLateAutoMergeView {
    /// `owner/name`。
    pub repo: String,
    pub pr: u32,
    /// 残っている危険と、確実に止める手段。
    pub detail: String,
}

/// 停止中・保護中に、merge を止められていないかもしれない PR。GitHub の利用制限などで、キューの PR を確かめられないか、
/// 外す操作を断られたか、その結果を待っているときに出し、30秒ごとの見直しで片付けば消える。停止済みになるのは妨げない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotNotWithdrawnView {
    /// `owner/name`。
    pub repo: String,
    /// PR の一覧を確かめられていなければ付かない（リポジトリの全体のこと）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u32>,
    /// 何が済んでいないかと、そのわけ。
    pub detail: String,
    /// 起き得ることと、確実に止める手段。
    pub note: String,
    /// いつから済んでいないか。止めたか起動した直後で、これから確かめるだけなら付かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
}

impl BotNotWithdrawnView {
    /// 止めたか起動した直後で、最初の見直しがまだなだけか。何も失敗していない。
    pub fn not_checked_yet(&self) -> bool {
        self.since.is_none()
    }
}

/// 過去の起動の確認。停止の途中・停止済みのときだけ付く。残っている・確かめられない起動は `unresolved` に出る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotPriorBootsView {
    /// 実行が残っていないと確かめた起動の数。
    pub ended: u32,
    /// 出所が分からず（この版より前か、別のホストの記録）、確かめていない起動の数。停止済みは妨げない。
    pub unknown: u32,
    /// 人に向けた説明。
    pub detail: String,
}

/// `GET /v2/bot-control` の応答。通信断のときクライアントは最終確認時刻（`checked_at`）と状態未確認を出し、
/// 成功を先取りしない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotControlStatus {
    pub phase: BotPhase,
    #[typeshare(serialized_as = "I54")]
    pub revision: i64,
    /// 稼働世代。停止のたびに進み、旧世代の起点は新規確定できない。
    #[typeshare(serialized_as = "U53")]
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 操作起点（`web`＝Deck の画面、`cli`、`api`＝ほかの要求）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_mode: Option<BotHandoffMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<BotHandoffView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<BotUnresolvedView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusions: Vec<BotExclusionView>,
    /// 解除条件・次にできること（理由コード）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,
    /// 過去の起動（再起動の前の Service）の実行を確かめたか。起動の記録が1件もなければ省く（今の起動だけの停止）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_boots: Option<BotPriorBootsView>,
    /// 停止中に外したもの（この停止の間に送った分）。停止中も、この2つの外す操作だけは GitHub に書く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withdrawn: Vec<BotWithdrawnView>,
    /// 遅れて自動マージが入り得る PR。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub late_auto_merge: Vec<BotLateAutoMergeView>,
    /// 停止中・保護中に、merge を止められていないかもしれない PR。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_withdrawn: Vec<BotNotWithdrawnView>,
    /// 「外部作業開始可」。`Paused` で `registered` の引き渡しが `active` のときだけ真。
    pub external_work_ready: bool,
    /// 停止取消済みで、対象は未確認（Running でも外部作業可と表示しない）。
    pub cancelled_unconfirmed: bool,
    /// 停止が目安（24時間）を超えた。警告だけで、自動再開しない。
    pub overlong: bool,
    pub checked_at: Timestamp,
    /// 画面からは操作できないわけ。画面の印（[`crate::SCREEN_HEADER`] が [`BOT_CONTROL_SCREEN`]）を付けて読んだのに、
    /// 画面を開いている人の要求と認められないときだけ付く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<String>,
}

/// `POST /v2/bot-control` の応答。発行した秘密や ID は一度だけここに返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BotControlResponse {
    pub status: BotControlStatus,
    /// `issue_approval`・`issue_grant`・`issue_read_delegation`・`resolve_handoff` が返す ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_id: Option<String>,
    /// `issue_read_delegation` が一度だけ返す不透明トークン。サービスは平文を保存しない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_token: Option<String>,
}

/// 拒否・保留の理由コード。`ApiError::message` の先頭に付く。
pub const BOT_PAUSE_REASONS: &[&str] = &[
    "bot_pause_handoff_scope_held",
    "bot_pause_handoff_unresolved",
    "bot_pause_stop_registration_missing",
    "bot_pause_stop_registration_failed",
    "bot_pause_stop_evidence_timeout",
    "bot_pause_supervision_unsupported",
    "bot_pause_prior_boot_alive",
    "bot_pause_prior_boot_unverified",
    "bot_pause_force_interrupt",
    "bot_pause_process_terminated",
    "bot_pause_cancelled_by_owner",
    "bot_pause_manual_hold_required",
    "bot_pause_retired_read_only",
    "bot_pause_not_running",
    "bot_pause_fenced",
];

/// 停止の既定理由。
pub const BOT_PAUSE_DEFAULT_REASON: &str = "external_agent_work";

/// 停止がこの秒数を超えたら「長い停止」と表示する（警告だけ。自動再開しない）。
pub const BOT_PAUSE_OVERLONG_SECS: i64 = 24 * 60 * 60;

/// `/v2/bot-control` での [`crate::SCREEN_HEADER`] の値。
pub const BOT_CONTROL_SCREEN: &str = "bot-control";

#[cfg(test)]
mod tests {
    use super::*;

    /// 前の版の応答には `not_withdrawn` がない。前の版の画面が困らないように、ないときは欄も書かない。
    #[test]
    fn a_status_without_the_prs_that_may_still_be_merged_is_read_and_written_back() {
        let old = serde_json::json!({
            "phase": "paused",
            "revision": 4,
            "generation": 2,
            "external_work_ready": false,
            "cancelled_unconfirmed": false,
            "overlong": false,
            "checked_at": "2026-12-18T01:05:00Z",
        });
        let status: BotControlStatus = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(status.not_withdrawn, []);
        assert_eq!(serde_json::to_value(&status).unwrap(), old);
    }
}
