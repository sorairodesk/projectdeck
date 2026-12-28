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
    /// 定期の処理の書き込み（[`IssuanceRow::operation`] が操作の名前）。1行の中に試行を並べる。
    Maintenance,
    /// Issue の作成。1つの要求につき1行で、1行の中に試行を並べる。
    IssueCreate,
    /// あとの版が足した、この版の知らない種類。照合できないので、開いていれば停止済みにしない。書き直すと元の
    /// 種類が消えるので、この種類の行は書かない。
    #[serde(other)]
    Unknown,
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

/// 試行（送信1回）の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AttemptState {
    /// 送信に着手した（結果は未記録）。
    Sending,
    /// 受け付けられたが、処理が終わったかは分からない（`update-branch` の 202）。
    Accepted,
    /// 成功の応答を受け、処理も終わっている。
    Applied,
    /// 反映されないと確定した。
    NotSent,
    /// 送ったが結果が分からない。
    Indeterminate,
    /// 結果は分からなかったが、これから反映されることがないと確かめた（終端）。
    Closed,
}

impl AttemptState {
    /// まだ反映され得るか。
    pub(crate) fn open(self) -> bool {
        matches!(
            self,
            AttemptState::Sending | AttemptState::Accepted | AttemptState::Indeterminate
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Attempt {
    /// この送信を許した世代（行を作った世代とは限らない）。
    pub generation: u64,
    pub state: AttemptState,
    /// 送信に着手した時刻。
    pub at: Timestamp,
    /// 送ったときの head。行の `head_sha`（1回目の head）と同じなら書かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// GitHub が断った（`NotSent` のうち、送り先が答えたもの）。やり直しの間隔を延ばすのに使う。
    #[serde(default)]
    pub refused: bool,
    #[serde(default)]
    pub note: Option<String>,
}

/// `IssueCreate` の要求の終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RequestEnd {
    /// 作った Issue を Track につないだ。
    Tracked,
    /// 送られていないまま要らなくなった（別の Issue を採用した、採用をやめた）。
    Unneeded,
    /// 採用をやめた。結果の分からない送信が残るので、行は開いたまま残る。
    Abandoned,
}

/// 所有者に見せた GitHub の今の状態（[`super::close`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seen {
    pub at: Timestamp,
    /// 読めた状態。読めなかったときは、その理由。
    pub text: String,
    /// 読めなかった。閉じる根拠にならない。
    #[serde(default)]
    pub failed: bool,
}

/// 所有者が確かめて閉じた試行の `note`。
pub(crate) const OWNER_CLOSED: &str = "所有者が確かめて閉じた";

/// 停止済みを妨げない、外す操作の名前（決定5）。
pub(crate) const AUTO_MERGE_OFF: &str = "auto-merge:off";
pub(crate) const QUEUE_LABEL_OFF: &str = "queue-label:-";
pub(crate) const AUTO_MERGE_ON: &str = "auto-merge:on";
pub(crate) const UPDATE_BRANCH: &str = "update-branch";
/// 引き戻した PR の印（`merge:held`）の付け外し。
pub(crate) const HELD_LABEL_ON: &str = "held-label:+";
pub(crate) const HELD_LABEL_OFF: &str = "held-label:-";
/// 統括 bot の道具の書き込み（[`super::tools`]）。`ISSUE_LABEL` のあとにラベルの名前が続く。行の `pr` は、書いた
/// Issue の番号。
pub(crate) const ISSUE_COMMENT: &str = "issue-comment";
pub(crate) const ISSUE_LABEL: &str = "issue-label:+";
pub(crate) const IDEA_COLUMN: &str = "idea-column";
/// 統括 bot の道具が作る Issue の要求の番号の始まり。このあとに Idea の ID が続く。
pub(crate) const TOOL_REQUEST: &str = "bot-idea:";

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
    /// PR の番号。統括 bot の道具の書き込みでは Issue の番号。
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
    /// `Maintenance` の操作の名前（`auto-merge:off` など）。
    #[serde(default)]
    pub operation: Option<String>,
    /// PR の merge 先。`queue-label:-` では、外したときの新しい merge 先。
    #[serde(default)]
    pub base: Option<String>,
    /// `Maintenance`・`IssueCreate` の送信（古い順）。`state` はここから決める（[`Self::refresh`]）。`LabelAdd`・
    /// `MarkReady` では、送り直すときに初めて並べる（[`Self::begin_attempts`]）。
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    /// 外す操作のあと、外れているのを見た。
    #[serde(default)]
    pub gone: bool,
    /// この操作のあとに続きがあり、まだ終えていない（[`super::FollowUp`]）。停止や再起動をまたいでも忘れない
    /// よう、送る前に書く。
    #[serde(default)]
    pub follow_up: bool,
    /// `IssueCreate` の要求の番号（許した答えの判断待ちの ID）と、本文に入れた、この要求だけの目印。
    #[serde(default)]
    pub request: Option<String>,
    #[serde(default)]
    pub marker: Option<String>,
    /// 作った（見つかった）Issue の番号。
    #[serde(default)]
    pub issue: Option<u32>,
    #[serde(default)]
    pub end: Option<RequestEnd>,
    /// 結果の分からない行について、所有者に最後に見せた GitHub の状態。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<Seen>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl IssuanceRow {
    /// `other` と、見せた状態（`seen`）のほかは同じか。照合の間に書き込みの結果が入ったかを見るのに使う。
    pub(crate) fn same_write(&self, other: &IssuanceRow) -> bool {
        let bare = |row: &IssuanceRow| IssuanceRow {
            seen: None,
            ..row.clone()
        };
        bare(self) == bare(other)
    }

    /// 最後に送った時刻。
    pub(crate) fn last_sent(&self) -> Timestamp {
        self.attempts.last().map_or(self.created_at, |a| a.at)
    }

    /// 1行の中に試行を並べる種類か。
    pub(crate) fn tracks_attempts(&self) -> bool {
        matches!(
            self.kind,
            IssuanceKind::Maintenance | IssuanceKind::IssueCreate
        )
    }

    pub(crate) fn is_op(&self, operation: &str) -> bool {
        self.kind == IssuanceKind::Maintenance && self.operation.as_deref() == Some(operation)
    }

    /// 統括 bot の道具が頼んだ Issue の作成か。続きは Idea の側が持つので、行に終わり方（`end`）を書かない。
    pub(crate) fn by_tool(&self) -> bool {
        self.kind == IssuanceKind::IssueCreate
            && self
                .request
                .as_deref()
                .is_some_and(|r| r.starts_with(TOOL_REQUEST))
    }

    /// 届いたかを、GitHub の一覧から目印で探す行か。日がたつほど読むのが重い。
    pub(crate) fn searched(&self) -> bool {
        self.kind == IssuanceKind::IssueCreate || self.is_op(ISSUE_COMMENT)
    }

    /// 外す操作（決定5）の行か。遅れて反映されても PR が merge されにくくなるだけなので、停止済みを妨げず、
    /// 停止の取り消しの保護も作らず、切り戻しの拒否にも数えない。
    pub(crate) fn withdraws(&self) -> bool {
        self.is_op(AUTO_MERGE_OFF) || self.is_op(QUEUE_LABEL_OFF)
    }

    /// 停止の確認対象か。
    pub(crate) fn blocks_pause(&self) -> bool {
        self.state.open() && !self.withdraws()
    }

    pub(crate) fn has_attempt(&self, state: AttemptState) -> bool {
        self.attempts.iter().any(|a| a.state == state)
    }

    /// 送信が1回も届いていない（全部 `NotSent`）。
    pub(crate) fn never_sent(&self) -> bool {
        self.attempts
            .iter()
            .all(|a| a.state == AttemptState::NotSent)
    }

    /// 所有者が確かめて閉じた送信の数。
    pub(crate) fn closed_by_owner(&self) -> usize {
        let closed = |a: &&Attempt| a.note.as_deref() == Some(OWNER_CLOSED);
        self.attempts.iter().filter(closed).count()
    }

    /// 終わっていない試行のうち、一番新しいものの世代。
    pub(crate) fn newest_open_generation(&self) -> Option<u64> {
        self.attempts
            .iter()
            .filter(|a| a.state.open())
            .map(|a| a.generation)
            .max()
    }

    /// 1回しか送っていない行に、その送信を試行として足す。成功を受けたまま終えていない行も、開いたままにする。
    pub(crate) fn begin_attempts(&mut self) {
        if self.attempts.is_empty() {
            self.attempts.push(Attempt {
                generation: self.generation,
                state: match self.state {
                    IssuanceState::Sent => AttemptState::Accepted,
                    _ => AttemptState::Indeterminate,
                },
                at: self.created_at,
                head: None,
                refused: false,
                note: self.note.clone(),
            });
        }
    }

    /// head `head` で、外れたと分かっているか（外すのに成功したか、送ったあと外れているのを見た）。
    pub(crate) fn taken_off_at(&self, head: &str) -> bool {
        let at =
            |attempt: &Attempt| attempt.head.as_deref().or(self.head_sha.as_deref()) == Some(head);
        self.attempts
            .iter()
            .any(|a| at(a) && a.state == AttemptState::Applied)
            || (self.gone && self.attempts.last().is_some_and(at))
    }

    /// 試行から行の状態を決め直す。
    pub(crate) fn refresh(&mut self, now: Timestamp) {
        self.state = if self.has_attempt(AttemptState::Sending) {
            IssuanceState::Sending
        } else if self.attempts.iter().any(|a| a.state.open()) {
            IssuanceState::Unresolved
        } else if self.never_sent() && self.end.is_none() {
            IssuanceState::NotSent
        } else {
            IssuanceState::Settled
        };
        self.updated_at = now;
    }

    /// `from` の試行を全部 `to` にする。
    pub(crate) fn turn(&mut self, from: AttemptState, to: AttemptState, note: &str) {
        for attempt in self.attempts.iter_mut().filter(|a| a.state == from) {
            attempt.state = to;
            attempt.note = Some(note.to_string());
        }
    }

    /// 開いた試行を、終端を確かめたものにする。
    pub(crate) fn close_attempts(&mut self, evidence: &str) {
        for attempt in self.attempts.iter_mut().filter(|a| a.state.open()) {
            attempt.state = AttemptState::Closed;
        }
        self.evidence = Some(evidence.to_string());
    }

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
