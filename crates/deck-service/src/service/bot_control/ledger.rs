//! 外部発行台帳（`bot_external_issuance`）と、別承認（`bot_control_approvals`）。
//!
//! 送信前に追跡を永続化する：外部発行ロックの内側で Running と世代と保護範囲を再照合し、送信着手の記録が
//! コミットできた場合だけ通信へ渡す。記録直後のクラッシュで送信有無が確定できなければ「結果不明」で扱い、
//! 発行成功とも未送信とも決めない。台帳の更新に `save_entry` は使わず、`MergeQueueUpdated` も出さない。

use deck_api::{BotApprovalKind, BotScope, Timestamp};
use serde::{Deserialize, Serialize};

use super::scope;

/// 台帳の操作の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IssuanceKind {
    LabelAdd,
    LabelRemove,
    RunCancel,
    /// Draft の PR を Ready にする送信（`mark_ready`）。ラベルは持たない。
    MarkReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IssuanceState {
    /// 送信に着手した（結果は未記録）。
    Sending,
    /// 送信は成功と受領したが、ローカルの entry が未保存・回収が未確認。
    Sent,
    /// 通常の entry を保存した（台帳の追跡は終わり）。
    Settled,
    /// 送られなかったと確定した（コマンドが起動できない・認証切れ）。
    NotSent,
    /// 通信失敗・結果不明・帰属不明・保存失敗。
    Unresolved,
    /// `label_absent` で回収済み。
    RecoveredLabelAbsent,
    /// `label_retained_inert` で回収済み（有効な永続除外が付く）。
    RetainedInert,
}

impl IssuanceState {
    /// 台帳の追跡が終わっていない（停止の確認対象になり得る）。
    pub(crate) fn open(self) -> bool {
        matches!(
            self,
            IssuanceState::Sending | IssuanceState::Sent | IssuanceState::Unresolved
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IssuanceRow {
    pub operation_id: String,
    #[serde(default)]
    pub parent_operation_id: Option<String>,
    #[serde(default)]
    pub approval_id: Option<String>,
    pub kind: IssuanceKind,
    /// 停止前の稼働世代。
    pub generation: u64,
    /// 停止の確認対象になった停止世代（元の停止世代。不変）。
    #[serde(default)]
    pub stop_generation: Option<u64>,
    /// 正規の repo ID（`owner/name`）。確定できなければ `None`（範囲は `instance_all`）。
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub pr: Option<u32>,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    /// 予定されていた entry の ID。照合用の参照欄で、マージキューに非実行 entry は作らない。
    #[serde(default)]
    pub entry_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<u64>,
    #[serde(default)]
    pub run_attempt: Option<u32>,
    /// 対象 fingerprint（承認と束縛する）。
    pub fingerprint: String,
    pub state: IssuanceState,
    /// 回収の証拠（`label_absent`／`label_retained_inert`）と検証の根拠。
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl IssuanceRow {
    pub(crate) fn scope(&self) -> deck_api::BotScope {
        scope::item_scope(self.repo.as_deref())
    }
}

/// 対象の fingerprint。承認は、この値が変わると失効する（対象の置換を許さない）。
pub(crate) fn fingerprint(
    kind: IssuanceKind,
    repo: Option<&str>,
    pr: Option<u32>,
    head_sha: Option<&str>,
    label: Option<&str>,
    run: Option<(u64, u32)>,
) -> String {
    format!(
        "{kind:?}|{}|{}|{}|{}|{}",
        repo.unwrap_or("-"),
        pr.map_or("-".into(), |n| n.to_string()),
        head_sha.unwrap_or("-"),
        label.unwrap_or("-"),
        run.map_or("-".into(), |(id, attempt)| format!("{id}@{attempt}"))
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ApprovalStatus {
    Issued,
    Consumed,
    Revoked,
}

/// 操作ごとの別承認（一回限り）。発行できるのは所有者だけ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Approval {
    pub approval_id: String,
    pub kind: BotApprovalKind,
    pub owner: String,
    pub issued_at: Timestamp,
    pub expires_at: Timestamp,
    /// 発行時の稼働世代。取消をまたいだ古い承認は使えない。
    pub issued_generation: u64,
    pub stop_generation: Option<u64>,
    /// 強制操作：実行ID・実行世代。
    #[serde(default)]
    pub execution_id: Option<String>,
    #[serde(default)]
    pub execution_generation: Option<u64>,
    /// 回収：元の台帳の操作ID・対象 fingerprint。
    #[serde(default)]
    pub operation_id: Option<String>,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub run_id: Option<u64>,
    #[serde(default)]
    pub run_attempt: Option<u32>,
    pub request_id: String,
    pub status: ApprovalStatus,
    #[serde(default)]
    pub consumed_by: Option<String>,
}

/// 承認の有効期間（発行から10分）。判定は消費の取引内だけで行い、消費後の遅延・結果不明には適用しない。
pub(crate) const APPROVAL_TTL_SECS: i64 = 10 * 60;

impl Approval {
    /// `now >= expires_at` は失効。
    pub(crate) fn expired(&self, now: Timestamp) -> bool {
        now.unix_secs() >= self.expires_at.unix_secs()
    }
}

/// 運営管理者への追加権限（`bot_control_grants`）。回収の承認種別は持たない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Grant {
    pub grant_id: String,
    pub subject: String,
    /// `pause`／`force_interrupt`／`force_terminate`。
    pub operation: String,
    pub issued_by: String,
    pub issued_at: Timestamp,
    pub expires_at: Timestamp,
    pub revoked: bool,
    /// この grant が許す対象範囲（正規化済み）。範囲を持たない（空の）grant は何も許さない。
    #[serde(default)]
    pub scopes: Vec<BotScope>,
}

impl Grant {
    /// 要求された範囲の**すべて**が、この grant の範囲のどれかに包含されるか。
    pub(crate) fn covers_all(&self, required: &[BotScope]) -> bool {
        !required.is_empty()
            && required.iter().all(|need| {
                self.scopes
                    .iter()
                    .any(|held| super::scope::covers(held, need))
            })
    }

    pub(crate) fn valid_for(&self, subject: &str, operation: &str, now: Timestamp) -> bool {
        !self.revoked
            && self.subject == subject
            && self.operation == operation
            && now.unix_secs() < self.expires_at.unix_secs()
    }
}

/// Duet 向けの状態閲覧の委任（`bot_control_read_delegations`）。平文のトークンは保存しない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReadDelegation {
    pub delegation_id: String,
    pub issuer: String,
    /// 対象のインスタンスと、固定の範囲（`bot_control_status` だけ）。
    pub target: String,
    pub scope: String,
    pub token_digest: String,
    pub issued_at: Timestamp,
    pub expires_at: Timestamp,
    #[serde(default)]
    pub revoked_at: Option<Timestamp>,
}

/// 委任の期限（発行から15分。更新なし）。
pub(crate) const READ_DELEGATION_TTL_SECS: i64 = 15 * 60;

/// 委任の固定の範囲。
pub(crate) const READ_DELEGATION_SCOPE: &str = "bot_control_status";

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    #[test]
    fn approval_expires_exactly_at_the_limit() {
        let approval = Approval {
            approval_id: "a".into(),
            kind: BotApprovalKind::HandoffRemoveLabel,
            owner: "owner".into(),
            issued_at: at(0),
            expires_at: at(APPROVAL_TTL_SECS),
            issued_generation: 1,
            stop_generation: Some(1),
            execution_id: None,
            execution_generation: None,
            operation_id: Some("op".into()),
            fingerprint: None,
            run_id: None,
            run_attempt: None,
            request_id: "r".into(),
            status: ApprovalStatus::Issued,
            consumed_by: None,
        };
        assert!(!approval.expired(at(APPROVAL_TTL_SECS - 1)));
        assert!(
            approval.expired(at(APPROVAL_TTL_SECS)),
            "now >= expires_at は失効"
        );
    }

    #[test]
    fn fingerprint_changes_with_any_target_field() {
        let base = fingerprint(
            IssuanceKind::LabelAdd,
            Some("o/r"),
            Some(1),
            Some("abc"),
            Some("q"),
            None,
        );
        for other in [
            fingerprint(
                IssuanceKind::LabelRemove,
                Some("o/r"),
                Some(1),
                Some("abc"),
                Some("q"),
                None,
            ),
            fingerprint(
                IssuanceKind::LabelAdd,
                Some("o/x"),
                Some(1),
                Some("abc"),
                Some("q"),
                None,
            ),
            fingerprint(
                IssuanceKind::LabelAdd,
                Some("o/r"),
                Some(2),
                Some("abc"),
                Some("q"),
                None,
            ),
            fingerprint(
                IssuanceKind::LabelAdd,
                Some("o/r"),
                Some(1),
                Some("abd"),
                Some("q"),
                None,
            ),
            fingerprint(
                IssuanceKind::LabelAdd,
                Some("o/r"),
                Some(1),
                Some("abc"),
                Some("z"),
                None,
            ),
            fingerprint(
                IssuanceKind::RunCancel,
                Some("o/r"),
                Some(1),
                Some("abc"),
                Some("q"),
                Some((9, 1)),
            ),
        ] {
            assert_ne!(base, other);
        }
        // run の attempt が変わると別の対象。
        assert_ne!(
            fingerprint(
                IssuanceKind::RunCancel,
                Some("o/r"),
                None,
                None,
                None,
                Some((9, 1))
            ),
            fingerprint(
                IssuanceKind::RunCancel,
                Some("o/r"),
                None,
                None,
                None,
                Some((9, 2))
            )
        );
    }

    #[test]
    fn grant_validity() {
        let grant = Grant {
            grant_id: "g".into(),
            subject: "ops".into(),
            operation: "pause".into(),
            issued_by: "owner".into(),
            issued_at: at(0),
            expires_at: at(100),
            revoked: false,
            scopes: vec![scope::repo_all("a/b")],
        };
        assert!(grant.covers_all(&[scope::repo_all("a/b")]));
        assert!(!grant.covers_all(&[scope::repo_all("a/c")]));
        assert!(!grant.covers_all(&[scope::instance_all()]));
        assert!(!grant.covers_all(&[]));
        assert!(grant.valid_for("ops", "pause", at(99)));
        assert!(!grant.valid_for("ops", "pause", at(100)));
        assert!(!grant.valid_for("ops", "force_terminate", at(1)));
        assert!(!grant.valid_for("other", "pause", at(1)));
        let revoked = Grant {
            revoked: true,
            ..grant
        };
        assert!(!revoked.valid_for("ops", "pause", at(1)));
    }
}
