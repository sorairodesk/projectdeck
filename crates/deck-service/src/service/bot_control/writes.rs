//! マージキューの定期の処理が GitHub に書くときの入口（#773）。どの書き込みも、送る前に台帳へ着手を残す。
//!
//! - [`Service::bot_tracked_write`]：ふつうの書き込み。`Running` で、保護中でないときだけ送る。
//! - [`Service::bot_withdraw_begin`]：外す操作（[`Withdraw`]、決定5）。停止中と保護中にも送れるのは、これだけ。
//! - [`Service::bot_create_issue`]：Issue の作成。GitHub に届き得る送信を、1つの要求につき1回にする。
//!
//! 台帳の行は「対象」で、送信1回が「試行」（[`Attempt`]）。結果の分からない試行が残る行は開いたままにし、
//! 停止済みにしない。閉じるのは、これから反映されることがないと確かめたとき（終端）だけで、時間がたったこと、
//! 望んだ状態を見たこと、PR が閉じたこと、送り直しが成功したことは終端の証拠にしない。所有者は、今の状態を確かめて
//! 閉じられる（[`super::close`]）。
//!
//! 所有者への説明に要ること：
//!
//! - 外す操作が遅れて届くと、利用者が付け直したラベルや自動マージが外れることがある。引き渡しの直前に送った
//!   ものが、引き渡しのあとに届くこともある。利用者がもう1度付ければ戻る。
//! - ラベルの付け外しには終端がない。1回でも時間切れになると、次の停止は停止済みにならず、停止を取り消した
//!   あと、所有者が確かめて閉じるまで、そのリポジトリへの bot の書き込みは止まったままになる。
//! - 結果の分からない自動マージの有効化は、あとから無効にしても遅れて届き得る。確実に止めるには、PR を Draft
//!   に戻すか、必須のチェックで止める。

use std::collections::HashSet;

use deck_api::{
    ApiError, ApiErrorKind, BotControlStatus, BotLateAutoMergeView, BotPhase, BotScope,
    BotWithdrawnView, IdeaIssue, PrState, RepoRef, Timestamp,
};
use deck_sources::{MergeQueueGitHub, SourceError, WEB_FLOW};
use deck_store::BotTable;
use serde_json::json;

use super::ideas::{IdeaRow, IdeaState};
use super::issuance::{Verdict, ledger_item};
use super::ledger::{
    AUTO_MERGE_OFF, AUTO_MERGE_ON, Attempt, AttemptState, HELD_LABEL_OFF, HELD_LABEL_ON,
    IDEA_COLUMN, ISSUE_COMMENT, ISSUE_LABEL, IssuanceKind, IssuanceRow, IssuanceState,
    OWNER_CLOSED, QUEUE_LABEL_OFF, UPDATE_BRANCH, fingerprint,
};
use super::machine::{self, Audit, Ctx};
use super::ops::{conflict, fenced, sha256_hex};
use super::state::{BotState, ExclusionSource};
use super::{IssueResult, IssueTicket, scope};
use crate::service::merge_queue::NotWithdrawn;
use crate::service::{Service, internal, lock};

/// 結果の分からない同じ操作を、送り直すまでの間隔。
pub(crate) const RETRY_SECS: i64 = 300;
/// `Running` の間に、終わったかを照合し直す間隔。
const RECHECK_SECS: i64 = 300;
/// `Running` の間に、結果の分からない Issue の作成を探し直す間隔の上限。
const FIND_REQUEST_MAX_SECS: i64 = 6 * 3600;
/// 間隔を延ばし始めるまでの時間。遅れて現れる Issue は、たいていこの間に見つかる。
const FIND_REQUEST_FAST_SECS: i64 = 24 * 3600;
/// 停止の途中（`Pausing`）で照合し直す間隔。
const RECHECK_PAUSING_SECS: i64 = 15;
/// 停止の途中で、古い Issue の作成もこの間隔で探す時間。過ぎたら [`RECHECK_SECS`] に延ばす。
const PAUSING_FAST_SECS: i64 = 300;
/// 断られ続ける Issue の作成をやり直す間隔の、最初と上限。
const CREATE_RETRY_SECS: i64 = 30;
const CREATE_RETRY_MAX_SECS: i64 = 3600;
/// Issue を目印で探すときの、送った時刻からの余裕。
pub(super) const SEARCH_MARGIN_SECS: i64 = 3600;

/// 終わったと確かめる方法のない書き込みの説明の終わり。
const OWNER_CAN_CLOSE: &str = "所有者が今の状態を確かめて閉じるか、停止を取り消す（取り消しても、\
     閉じるまでは、このリポジトリへの bot の書き込みは止まったままになる）";

/// `Running` のときだけ送る操作。
#[derive(Debug, Clone, Copy)]
pub(crate) enum WriteOp<'a> {
    /// 依存の更新の大きさのラベル。
    DepLabel { add: bool, name: &'a str },
    /// 衝突のラベル。
    ConflictLabel { add: bool },
    /// 引き戻した PR の印（`merge:held`）。
    HeldLabel { add: bool },
    /// 自動マージを有効にする。
    AutoMergeOn,
    /// merge 先を取り込む。
    UpdateBranch,
}

impl WriteOp<'_> {
    fn name(&self) -> String {
        let sign = |add: bool| if add { '+' } else { '-' };
        match self {
            WriteOp::DepLabel { add, name } => format!("dep-label:{}{name}", sign(*add)),
            WriteOp::ConflictLabel { add } => format!("conflict-label:{}", sign(*add)),
            WriteOp::HeldLabel { add: true } => HELD_LABEL_ON.into(),
            WriteOp::HeldLabel { add: false } => HELD_LABEL_OFF.into(),
            WriteOp::AutoMergeOn => AUTO_MERGE_ON.into(),
            WriteOp::UpdateBranch => UPDATE_BRANCH.into(),
        }
    }

    /// head が変わったら別の要求になる操作（送るときに、期待する head を付ける）。
    fn bound_to_head(&self) -> bool {
        matches!(self, WriteOp::AutoMergeOn | WriteOp::UpdateBranch)
    }
}

/// 停止中と保護中にも送れる、外す操作。この2つしか表せない（ラベルの名前は、送る側が設定から取る）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum Withdraw<'a> {
    AutoMergeOff,
    /// 件 `entry` の、キューのラベル。`base` は今の merge 先（件と違えば、merge 先が変わった件）。
    QueueLabelOff {
        entry: &'a str,
        base: &'a str,
    },
}

impl Withdraw<'_> {
    fn name(&self) -> &'static str {
        match self {
            Withdraw::AutoMergeOff => AUTO_MERGE_OFF,
            Withdraw::QueueLabelOff { .. } => QUEUE_LABEL_OFF,
        }
    }
}

/// 書き込みのあとに残る続き。送る前に台帳の行へ書き（[`WriteTarget::follow_up`]）、続きを終えたら消す
/// （[`Service::bot_follow_up_done`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FollowUp {
    /// 引き戻しのために外した。印を付けて引き戻しを終えるか、理由がなければ入れ直す。
    Withdraw,
    /// 印を外した。自動マージが有効になるのを見届ける。
    Release,
    /// 衝突の解けた PR に、印を付け外しするために付けた。外す。
    LetGo,
}

impl FollowUp {
    fn covers(self, row: &IssuanceRow) -> bool {
        row.follow_up
            && match self {
                FollowUp::Withdraw => row.withdraws(),
                FollowUp::Release => row.is_op(HELD_LABEL_OFF),
                FollowUp::LetGo => row.is_op(HELD_LABEL_ON),
            }
    }
}

/// 書き込む PR。
#[derive(Debug, Clone, Copy)]
pub(crate) struct WriteTarget<'a> {
    pub repo: &'a RepoRef,
    pub pr: u32,
    pub head: &'a str,
    pub base: &'a str,
    /// 書くと決めたとき（定期の処理のその回の初め）の世代。停止をまたいだ許可は使えない。
    pub permit: u64,
    /// この操作のあとに続きがある（[`FollowUp`]）。
    pub follow_up: bool,
}

/// 作る Issue の要求。
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewIssue<'a> {
    pub repo: &'a RepoRef,
    /// 要求の番号（許した答えの判断待ちの ID）。同じ答えをもう1度処理しても、同じ要求になる。
    pub request: &'a str,
    /// 要求のもとになった、テストの案の行（[`super::ideas`]）。採用の処理が続いていて、番号がまだ決まって
    /// いないときだけ作る。
    pub idea: Option<&'a str>,
    pub permit: u64,
    /// 自動でやり直す要求。断られ続けるほど、間をあける。
    pub paced: bool,
}

/// Issue を作れなかった。
pub(crate) enum NotCreated {
    /// 停止・保護などで、着手を断った。何も送っていない。
    Held(ApiError),
    Failed(SourceError),
}

/// 書き込みの結果。`Applied` でなければ、呼ぶ側はこの件の残りの操作をやめ、やり終えた印を付けない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tracked {
    /// 成功の応答を受け、処理も終わっている。
    Applied,
    /// 受け付けられたが、処理が終わったかは分からない。
    Accepted,
    /// フェンス・保護・送り直しの間隔で断った。送っていない。
    Held,
    /// 断られ、反映されないと確定した。次の回にやり直す。
    NotSent(String),
    /// 接続できないか認証が切れていて、届いていない。次の回にやり直す。
    Unreached(String),
    /// 送ったが結果が分からない。
    Indeterminate(String),
}

/// 着手の前に確かめること。
enum Gate {
    Running { permit: u64 },
    Withdraw,
}

/// Issue の作成の着手。
enum CreateStart {
    /// 送る。本文に入れる目印。
    Send(IssueTicket, String),
    /// 番号がもう決まっている。
    Known(u32),
}

/// 着手する書き込み。
struct Plan<'a> {
    operation: String,
    repo: &'a RepoRef,
    pr: u32,
    head: &'a str,
    /// 指紋に head を入れるか。
    bound_to_head: bool,
    base: &'a str,
    entry: Option<&'a str>,
    follow_up: bool,
    gate: Gate,
}

pub(super) fn repo_id(repo: &RepoRef) -> String {
    scope::canonical_repo(&format!("{}/{}", repo.owner, repo.name))
}

/// `repo_id` から読み取りに使う形へ戻す。
pub(super) fn repo_ref(id: Option<&str>) -> Option<RepoRef> {
    let (owner, name) = id?.split_once('/')?;
    Some(RepoRef {
        owner: owner.into(),
        name: name.into(),
    })
}

pub(super) fn attempt(generation: u64, now: Timestamp) -> Attempt {
    Attempt {
        generation,
        state: AttemptState::Sending,
        at: now,
        head: None,
        refused: false,
        note: None,
    }
}

pub(super) fn elapsed(since: Timestamp, now: Timestamp) -> i64 {
    now.unix_secs() - since.unix_secs()
}

impl Service {
    // ---- 着手 ----

    /// `Running` の書き込みを許すか（`bot.lock` の中で呼ぶ）。許すなら、今の世代を返す。
    pub(super) fn bot_write_gate(
        &self,
        item_scope: &BotScope,
        permit: u64,
    ) -> Result<u64, ApiError> {
        let (state, _) = self.bot_read().map_err(internal)?;
        if !self.bot_running() || state.phase != BotPhase::Running {
            return Err(fenced());
        }
        if state.generation != permit {
            return Err(conflict(
                "bot_pause_fenced",
                "書くと決めたあとに停止をまたいだので、決め直す",
            ));
        }
        if let Some(held) = machine::write_blocked(&state, item_scope) {
            return Err(conflict(
                "bot_pause_handoff_scope_held",
                format!("保護中の範囲 {} と重なる", scope::label(&held.scope)),
            ));
        }
        Ok(state.generation)
    }

    /// 外す操作を許すか。停止中・停止と再開の途中・保護中でも許す。停止の状態を復元していないときと、作業を
    /// 別の持ち主に引き渡している範囲では断る。
    fn bot_withdraw_gate(&self, item_scope: &BotScope) -> Result<u64, ApiError> {
        if !self.bot_restored() {
            return Err(fenced());
        }
        let (state, _) = self.bot_read().map_err(internal)?;
        let handed = state.exclusions.iter().any(|e| {
            e.active
                && e.source == ExclusionSource::Handoff
                && scope::conflicts(&e.scope, item_scope)
        });
        if handed {
            return Err(conflict(
                "bot_pause_handoff_scope_held",
                "作業を別の持ち主に引き渡しているので、外す操作も送らない",
            ));
        }
        Ok(state.generation)
    }

    /// 停止中に、`repo` の外す操作を送れるか（送れないなら、GitHub を読まずに済ませる）。
    pub(crate) fn bot_may_withdraw(&self, repo: &RepoRef) -> bool {
        self.bot_withdraw_gate(&scope::repo_all(&repo_id(repo)))
            .is_ok()
    }

    pub(super) fn bot_save_row(&self, row: &IssuanceRow) -> Result<(), ApiError> {
        self.bot_write_docs(
            &[],
            vec![(
                BotTable::Issuance,
                row.operation_id.clone(),
                serde_json::to_string(row).map_err(internal)?,
            )],
        )
    }

    /// 結果を書けないまま残った「送信中」を、結果不明にする（送っている最中のものは変えない）。
    pub(super) fn bot_settle_lost_sending(&self, row: &mut IssuanceRow) {
        if !lock(&self.bot.inflight).contains(&row.operation_id) {
            row.turn(
                AttemptState::Sending,
                AttemptState::Indeterminate,
                "送信に着手したが結果を記録していない",
            );
        }
    }

    /// 送る前に、試行を台帳へ保存する。同じ操作の行がまだ開いているか、送られないまま終わっていれば、同じ行に
    /// 試行を足す（送り直し）。結果の分からない試行があるときは、前の試行から [`RETRY_SECS`] あける。
    fn bot_attempt_begin(&self, plan: &Plan<'_>) -> Result<IssueTicket, ApiError> {
        let _serial = lock(&self.bot.lock);
        let repo = repo_id(plan.repo);
        let item_scope = scope::item_scope(Some(&repo));
        let generation = match plan.gate {
            Gate::Running { permit } => self.bot_write_gate(&item_scope, permit)?,
            Gate::Withdraw => self.bot_withdraw_gate(&item_scope)?,
        };
        let now = self.clock.now();
        let mut print = fingerprint(
            IssuanceKind::Maintenance,
            Some(&repo),
            Some(plan.pr),
            plan.bound_to_head.then_some(plan.head),
            Some(&plan.operation),
            None,
        );
        if let Some(entry) = plan.entry {
            // 件と新しい merge 先の組ごとに、別の行にする。
            print.push_str(&format!("|{entry}|{}", plan.base));
        }
        let rows = self.bot_docs::<IssuanceRow>(BotTable::Issuance)?;
        let mut same = rows
            .into_iter()
            .filter(|row| row.kind == IssuanceKind::Maintenance && row.fingerprint == print)
            .filter(|row| row.state.open() || row.never_sent());
        let row = match same.next() {
            Some(mut row) => {
                self.bot_settle_lost_sending(&mut row);
                if row.has_attempt(AttemptState::Sending) {
                    return Err(conflict("bot_pause_handoff_unresolved", "同じ操作を送信中"));
                }
                let open = row.attempts.iter().any(|a| a.state.open());
                if open && row.is_op(UPDATE_BRANCH) {
                    return Err(conflict(
                        "bot_pause_handoff_unresolved",
                        "同じ head への取り込みは、結果が分からない間は送り直さない",
                    ));
                }
                if open
                    && row
                        .attempts
                        .last()
                        .is_some_and(|last| elapsed(last.at, now) < RETRY_SECS)
                {
                    return Err(conflict(
                        "bot_pause_handoff_unresolved",
                        "同じ操作の結果が分からない。間をあけて送り直す",
                    ));
                }
                // 届いていない試行は、何の証拠にもならないので残さない（断られ続けても行が太らない）。
                row.attempts.retain(|a| a.state != AttemptState::NotSent);
                row.attempts.push(Attempt {
                    head: (row.head_sha.as_deref() != Some(plan.head))
                        .then(|| plan.head.to_string()),
                    ..attempt(generation, now)
                });
                row.follow_up |= plan.follow_up;
                row
            }
            None => IssuanceRow {
                kind: IssuanceKind::Maintenance,
                follow_up: plan.follow_up,
                pr: Some(plan.pr),
                head_sha: Some(plan.head.to_string()),
                operation: Some(plan.operation.clone()),
                base: Some(plan.base.to_string()),
                entry_id: plan.entry.map(str::to_string),
                ..self.bot_new_row(repo, print, generation, now)
            },
        };
        self.bot_start(row, Vec::new(), generation, now)
    }

    /// 着手した試行（最後の1つ）を `docs` と一緒に保存し、送信中の覚えに入れる。
    pub(super) fn bot_start(
        &self,
        mut row: IssuanceRow,
        mut docs: Vec<(BotTable, String, String)>,
        generation: u64,
        now: Timestamp,
    ) -> Result<IssueTicket, ApiError> {
        row.refresh(now);
        docs.push((
            BotTable::Issuance,
            row.operation_id.clone(),
            serde_json::to_string(&row).map_err(internal)?,
        ));
        self.bot_write_docs(&[], docs)?;
        lock(&self.bot.inflight).insert(row.operation_id.clone());
        Ok(IssueTicket {
            operation_id: row.operation_id,
            generation,
        })
    }

    /// 試行を1つ持つ新しい行。種類ごとの欄は呼ぶ側が入れる。
    pub(super) fn bot_new_row(
        &self,
        repo: String,
        print: String,
        generation: u64,
        now: Timestamp,
    ) -> IssuanceRow {
        IssuanceRow {
            operation_id: self.bot_op_id(),
            parent_operation_id: None,
            approval_id: None,
            kind: IssuanceKind::Unknown,
            generation,
            stop_generation: None,
            repo: Some(repo),
            pr: None,
            head_sha: None,
            label: None,
            entry_id: None,
            run_id: None,
            run_attempt: None,
            fingerprint: print,
            state: IssuanceState::Sending,
            evidence: None,
            note: None,
            operation: None,
            base: None,
            attempts: vec![attempt(generation, now)],
            gone: false,
            follow_up: false,
            request: None,
            marker: None,
            issue: None,
            end: None,
            seen: None,
            created_at: now,
            updated_at: now,
        }
    }

    // ---- 送信 ----

    /// 定期の処理の書き込みを、台帳を通して送る。
    pub(crate) fn bot_tracked_write(
        &self,
        op: WriteOp<'_>,
        target: &WriteTarget<'_>,
        send: impl FnOnce() -> Result<(), SourceError>,
    ) -> Tracked {
        let plan = Plan {
            operation: op.name(),
            repo: target.repo,
            pr: target.pr,
            head: target.head,
            bound_to_head: op.bound_to_head(),
            base: target.base,
            entry: None,
            follow_up: target.follow_up,
            gate: Gate::Running {
                permit: target.permit,
            },
        };
        // 追いつかせは 202 で、受け付けただけの応答しか返らない。
        let done = match op {
            WriteOp::UpdateBranch => IssueResult::Accepted,
            _ => IssueResult::Applied,
        };
        self.bot_send(&plan, done, send)
    }

    /// 外す操作を、台帳を通して送る。`send` は、その操作だけを送る（呼ぶのはマージキューの
    /// `bot_withdraw_write` だけ）。
    pub(crate) fn bot_withdraw_begin(
        &self,
        what: Withdraw<'_>,
        target: &WriteTarget<'_>,
        send: impl FnOnce() -> Result<(), SourceError>,
    ) -> Tracked {
        let (entry, base) = match what {
            Withdraw::AutoMergeOff => (None, target.base),
            Withdraw::QueueLabelOff { entry, base } => (Some(entry), base),
        };
        let plan = Plan {
            operation: what.name().into(),
            repo: target.repo,
            pr: target.pr,
            head: target.head,
            bound_to_head: false,
            base,
            entry,
            follow_up: target.follow_up,
            gate: Gate::Withdraw,
        };
        self.bot_send(&plan, IssueResult::Applied, send)
    }

    fn bot_send(
        &self,
        plan: &Plan<'_>,
        done: IssueResult,
        send: impl FnOnce() -> Result<(), SourceError>,
    ) -> Tracked {
        self.bot_boundary(&format!("write:{}", plan.operation));
        let ticket = match self.bot_attempt_begin(plan) {
            Ok(ticket) => ticket,
            Err(error) => return held(&error),
        };
        self.bot_boundary(&format!("sending:{}", plan.operation));
        let result = match send() {
            Ok(()) => done,
            Err(error) => IssueResult::of(&error),
        };
        self.bot_boundary(&format!("sent:{}", plan.operation));
        let tracked = match &result {
            IssueResult::Applied | IssueResult::Created(_) => Tracked::Applied,
            IssueResult::Accepted => Tracked::Accepted,
            IssueResult::NotSent { why, refused: true } => Tracked::NotSent(why.clone()),
            IssueResult::NotSent { why, .. } => Tracked::Unreached(why.clone()),
            IssueResult::Indeterminate(why) => Tracked::Indeterminate(why.clone()),
        };
        self.bot_issue_finish(&ticket, result);
        tracked
    }

    // ---- 台帳から分かること ----

    fn bot_maintenance_rows(
        &self,
        repo: &RepoRef,
        pr: u32,
        operation: &str,
    ) -> Result<Vec<IssuanceRow>, ApiError> {
        let repo = repo_id(repo);
        Ok(self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .filter(|row| {
                row.is_op(operation) && row.pr == Some(pr) && row.repo.as_deref() == Some(&repo)
            })
            .collect())
    }

    /// `head` への追いつかせの結果が、まだ分からないか（分からない間は、同じ head には送らない）。台帳を
    /// 読めないときも、送らない側にする。
    pub(crate) fn bot_update_pending(&self, repo: &RepoRef, pr: u32, head: &str) -> bool {
        self.bot_maintenance_rows(repo, pr, UPDATE_BRANCH)
            .map_or(true, |rows| {
                rows.iter()
                    .any(|row| row.state.open() && row.head_sha.as_deref() == Some(head))
            })
    }

    /// 結果の分からない自動マージの有効化が残り、遅れて入り得るか。
    pub(crate) fn bot_auto_merge_may_arrive(&self, repo: &RepoRef, pr: u32) -> bool {
        self.bot_maintenance_rows(repo, pr, AUTO_MERGE_ON)
            .map_or(true, |rows| rows.iter().any(|row| row.state.open()))
    }

    /// `repo` で、`which` の続きが残っている PR。
    pub(crate) fn bot_follow_ups(
        &self,
        repo: &RepoRef,
        which: FollowUp,
    ) -> Result<HashSet<u32>, ApiError> {
        let repo = repo_id(repo);
        Ok(self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .iter()
            .filter(|row| which.covers(row) && row.repo.as_deref() == Some(&repo))
            .filter_map(|row| row.pr)
            .collect())
    }

    /// `pr` の `which` の続きを終えた。書けなければログに残す（続きは何度行っても同じになる）。
    pub(crate) fn bot_follow_up_done(&self, repo: &RepoRef, pr: u32, which: FollowUp) {
        let done = || -> Result<(), ApiError> {
            let _serial = lock(&self.bot.lock);
            let repo = repo_id(repo);
            for mut row in self.bot_docs::<IssuanceRow>(BotTable::Issuance)? {
                if which.covers(&row) && row.pr == Some(pr) && row.repo.as_deref() == Some(&repo) {
                    row.follow_up = false;
                    self.bot_save_row(&row)?;
                }
            }
            Ok(())
        };
        if let Err(error) = done() {
            eprintln!(
                "deck-service: 続きを終えたのを台帳に書けない（もう1度行う）: {}",
                error.message
            );
        }
    }

    /// 件 `entry` のキューのラベルを、head `head` で外したことがあるか。
    pub(crate) fn bot_label_taken_off(
        &self,
        repo: &RepoRef,
        pr: u32,
        entry: &str,
        head: &str,
    ) -> Result<bool, ApiError> {
        Ok(self
            .bot_maintenance_rows(repo, pr, QUEUE_LABEL_OFF)?
            .iter()
            .any(|row| row.entry_id.as_deref() == Some(entry) && row.taken_off_at(head)))
    }

    /// 件 `entry` のキューのラベルを、同じ新しい merge 先 `base` について、もう外してあるか。
    pub(crate) fn bot_label_withdrawn(
        &self,
        repo: &RepoRef,
        pr: u32,
        entry: &str,
        base: &str,
    ) -> Result<bool, ApiError> {
        Ok(self
            .bot_maintenance_rows(repo, pr, QUEUE_LABEL_OFF)?
            .iter()
            .filter(|row| {
                row.entry_id.as_deref() == Some(entry) && row.base.as_deref() == Some(base)
            })
            .any(|row| row.gone || row.has_attempt(AttemptState::Applied)))
    }

    /// 外れているのを見た。送ったことのある行を「外れているのを見た」で閉じる。送っていなければ `false`。
    pub(crate) fn bot_withdraw_seen_gone(
        &self,
        what: Withdraw<'_>,
        repo: &RepoRef,
        pr: u32,
    ) -> Result<bool, ApiError> {
        self.bot_withdraw_close(what, repo, pr, true)
    }

    /// 自動マージを外す理由がなくなった。結果の分からない「外す」の行を閉じ、停止中に送り直さないようにする。
    pub(crate) fn bot_withdraw_drop(&self, repo: &RepoRef, pr: u32) -> Result<(), ApiError> {
        self.bot_withdraw_close(Withdraw::AutoMergeOff, repo, pr, false)
            .map(|_| ())
    }

    fn bot_withdraw_close(
        &self,
        what: Withdraw<'_>,
        repo: &RepoRef,
        pr: u32,
        gone: bool,
    ) -> Result<bool, ApiError> {
        let _serial = lock(&self.bot.lock);
        let mut sent = false;
        for mut row in self.bot_maintenance_rows(repo, pr, what.name())? {
            let same = match what {
                Withdraw::AutoMergeOff => true,
                Withdraw::QueueLabelOff { entry, base } => {
                    row.entry_id.as_deref() == Some(entry) && row.base.as_deref() == Some(base)
                }
            };
            if !same || row.never_sent() {
                continue;
            }
            sent = true;
            self.bot_settle_lost_sending(&mut row);
            if !row.state.open() || row.has_attempt(AttemptState::Sending) {
                continue;
            }
            row.gone |= gone;
            row.close_attempts(match gone {
                true => "外れているのを見た",
                false => "外す理由がなくなったので、送り直さない",
            });
            row.refresh(self.clock.now());
            self.bot_save_row(&row)?;
        }
        Ok(sent)
    }

    /// 結果の分からない「自動マージを外す」が残る PR（番号と、最後に送った時刻）。
    pub(crate) fn bot_open_auto_merge_off(
        &self,
        repo: &RepoRef,
    ) -> Result<Vec<(u32, Timestamp)>, ApiError> {
        let repo = repo_id(repo);
        Ok(self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .iter()
            .filter(|row| {
                row.is_op(AUTO_MERGE_OFF)
                    && row.state.open()
                    && row.repo.as_deref() == Some(repo.as_str())
            })
            .filter_map(|row| Some((row.pr?, row.attempts.last()?.at)))
            .collect())
    }

    // ---- Issue の作成 ----

    fn bot_request_print(repo: &RepoRef, request: &str) -> String {
        format!(
            "{:?}|{}|{request}",
            IssuanceKind::IssueCreate,
            repo_id(repo)
        )
    }

    /// 要求の台帳の行。
    pub(crate) fn bot_issue_request(
        &self,
        repo: &RepoRef,
        request: &str,
    ) -> Result<Option<IssuanceRow>, ApiError> {
        let print = Self::bot_request_print(repo, request);
        Ok(self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .find(|row| row.fingerprint == print))
    }

    /// 要求の Issue を作る。`send` は、本文に入れる目印（この要求だけのもの）を受け取る。
    ///
    /// GitHub に届き得る送信は、1つの要求につき1回だけにする。届いていないと確定した試行しかなければ、同じ行で
    /// やり直す（停止・再開・停止の取り消しをまたいでも同じ）。もう番号が決まっていれば、送らずにそれを返す。
    pub(crate) fn bot_create_issue(
        &self,
        new: &NewIssue<'_>,
        send: impl FnOnce(&str) -> Result<IdeaIssue, SourceError>,
    ) -> Result<u32, Tracked> {
        self.bot_try_create(new, send).map_err(|error| match error {
            NotCreated::Held(error) => held(&error),
            NotCreated::Failed(error) => match IssueResult::of(&error) {
                IssueResult::Indeterminate(why) => Tracked::Indeterminate(why),
                _ => Tracked::NotSent(error.to_string()),
            },
        })
    }

    /// [`Self::bot_create_issue`] の中身。
    pub(super) fn bot_try_create(
        &self,
        new: &NewIssue<'_>,
        send: impl FnOnce(&str) -> Result<IdeaIssue, SourceError>,
    ) -> Result<u32, NotCreated> {
        self.bot_boundary("write:issue-create");
        let (ticket, marker) = match self.bot_create_begin(new).map_err(NotCreated::Held)? {
            CreateStart::Send(ticket, marker) => (ticket, marker),
            CreateStart::Known(number) => return Ok(number),
        };
        self.bot_boundary("sending:issue-create");
        let sent = send(&marker);
        self.bot_boundary("answered:issue-create");
        match sent {
            Ok(issue) => {
                self.bot_issue_finish(&ticket, IssueResult::Created(issue.number.0));
                self.bot_boundary("sent:issue-create");
                Ok(issue.number.0)
            }
            Err(error) => {
                self.bot_issue_finish(&ticket, IssueResult::of(&error));
                Err(NotCreated::Failed(error))
            }
        }
    }

    /// 要求の行に試行を足す。番号が決まっていれば足さない。
    fn bot_create_begin(&self, new: &NewIssue<'_>) -> Result<CreateStart, ApiError> {
        let _serial = lock(&self.bot.lock);
        let repo = repo_id(new.repo);
        let generation = self.bot_write_gate(&scope::item_scope(Some(&repo)), new.permit)?;
        let now = self.clock.now();
        let idea = match new.idea {
            None => None,
            Some(id) => match self.bot_doc::<IdeaRow>(BotTable::TestIdeas, id)? {
                Some(IdeaRow {
                    issue: Some(number),
                    ..
                }) => return Ok(CreateStart::Known(number)),
                Some(idea) if idea.state == IdeaState::Adopting => Some(idea),
                _ => {
                    return Err(conflict(
                        "bot_pause_handoff_unresolved",
                        "採用をやめたか終えたので、Issue を作らない",
                    ));
                }
            },
        };
        let row = match self.bot_issue_request(new.repo, new.request)? {
            Some(IssuanceRow {
                issue: Some(number),
                ..
            }) => return Ok(CreateStart::Known(number)),
            Some(row) if row.end.is_some() || !row.never_sent() => {
                return Err(conflict(
                    "bot_pause_handoff_unresolved",
                    "この要求は終わっているか、送った結果が分からないので、作り直さない",
                ));
            }
            Some(mut row) => {
                let wait = create_wait(&row.attempts);
                if new.paced
                    && row
                        .attempts
                        .last()
                        .is_some_and(|last| elapsed(last.at, now) < wait)
                {
                    return Err(conflict(
                        "bot_pause_handoff_unresolved",
                        "断られ続けているので、間をあけてやり直す",
                    ));
                }
                row.attempts.push(attempt(generation, now));
                row
            }
            None => {
                let print = Self::bot_request_print(new.repo, new.request);
                let digest = sha256_hex(&print);
                let marker = request_marker(&digest);
                IssuanceRow {
                    kind: IssuanceKind::IssueCreate,
                    request: Some(new.request.to_string()),
                    marker: Some(marker),
                    ..self.bot_new_row(repo, print, generation, now)
                }
            }
        };
        let marker = row.marker.clone().unwrap_or_default();
        // 答えを処理した記録は、新しい行と同じ書き込みで残す（同じ答えから2つ目を始めない）。
        let mut docs = Vec::new();
        if let Some(mut idea) = idea
            && !idea.requests.iter().any(|r| r == new.request)
        {
            idea.requests.push(new.request.to_string());
            idea.updated_at = now;
            docs.push(idea.doc()?);
        }
        Ok(CreateStart::Send(
            self.bot_start(row, docs, generation, now)?,
            marker,
        ))
    }

    /// 試験用：要求の終わり方（[`super::ideas::end_request`]）を、案の行なしで記録する。
    #[cfg(test)]
    pub(crate) fn bot_issue_request_end(
        &self,
        repo: &RepoRef,
        request: &str,
        end: super::ledger::RequestEnd,
    ) -> Result<(), ApiError> {
        let _serial = lock(&self.bot.lock);
        let Some(mut row) = self.bot_issue_request(repo, request)? else {
            return Ok(());
        };
        if super::ideas::end_request(&mut row, end, self.clock.now()) {
            self.bot_save_row(&row)?;
        }
        Ok(())
    }

    // ---- 照合 ----

    /// [`Self::bot_reconcile_row`] を、同じ行について `every` 秒に1回までにする。間は前の説明を返す。
    pub(super) fn bot_recheck_row(&self, row: &IssuanceRow, every: i64) -> Verdict {
        if !row.tracks_attempts() || row.state == IssuanceState::Sending {
            return self.bot_reconcile_row(row);
        }
        let now = self.clock.now();
        if let Some((at, why)) = lock(&self.bot.checked).get(&row.operation_id)
            && elapsed(*at, now) < every
        {
            return Verdict::Unresolved(why.clone());
        }
        let verdict = self.bot_reconcile_row(row);
        let mut checked = lock(&self.bot.checked);
        match &verdict {
            Verdict::Unresolved(why) => {
                checked.insert(row.operation_id.clone(), (now, why.clone()));
            }
            _ => {
                checked.remove(&row.operation_id);
            }
        }
        verdict
    }

    /// 試行を並べる種類の行を照合する（読み取りだけ。ロックの外で呼ぶ）。
    pub(super) fn bot_reconcile_write(&self, row: &IssuanceRow) -> Verdict {
        let Some(repo) = repo_ref(row.repo.as_deref()) else {
            return Verdict::Unresolved("リポジトリを確定できない".into());
        };
        if row.kind == IssuanceKind::IssueCreate {
            return self.bot_find_request(row, &repo);
        }
        if row.is_op(ISSUE_COMMENT) {
            return self.bot_reconcile_comment(row, &repo);
        }
        let operation = row.operation.as_deref().unwrap_or("");
        let number = row.pr.unwrap_or_default();
        if operation == IDEA_COLUMN || operation.starts_with(ISSUE_LABEL) {
            return Verdict::Unresolved(format!(
                "Issue #{number} の {operation}: 送った結果が分からない。あとから反映されることがないと\
                 確かめる方法がない。{OWNER_CAN_CLOSE}"
            ));
        }
        let what = format!("PR #{number} の {operation}");
        if !matches!(operation, UPDATE_BRANCH | AUTO_MERGE_ON) {
            return Verdict::Unresolved(format!(
                "{what}: 送った結果が分からない。ラベルの付け外しは merge や close のあとも効くので、\
                 終わったと確かめる方法がない。{OWNER_CAN_CLOSE}"
            ));
        }
        let Some(queue) = self.merge_queue.get() else {
            return Verdict::Unresolved(format!("{what}: 照合に使う GitHub の口がない"));
        };
        let pr = match queue.github.pr(&repo, number) {
            Ok(pr) => pr,
            Err(error) => return Verdict::Unresolved(format!("{what}: PR を読めない: {error}")),
        };
        if pr.state == PrState::Merged {
            // merge された PR は開き直せず、更新も自動マージの切り替えも断られる。
            return Verdict::Closed {
                evidence: "PR が merge された".into(),
                issue: None,
            };
        }
        if operation == AUTO_MERGE_ON {
            return Verdict::Unresolved(late_auto_merge(number));
        }
        match self.bot_find_update_commit(row, &*queue.github, &repo, number) {
            Ok(Some(sha)) => Verdict::Closed {
                evidence: format!("この取り込みの結果のコミット {sha} を見つけた"),
                issue: None,
            },
            Ok(None) => Verdict::Unresolved(format!(
                "{what}: 結果のコミットがまだ見つからない（head が送ったときの {} に戻らない限り反映されない）",
                row.head_sha.as_deref().unwrap_or("-")
            )),
            Err(error) => Verdict::Unresolved(format!("{what}: 結果を照合できない: {error}")),
        }
    }

    /// `update-branch` の結果のコミットを探す。同じ PR と head への送信が1つだけで、条件に合うコミットが
    /// ちょうど1つのときだけ、その要求の結果とみなす。
    fn bot_find_update_commit(
        &self,
        row: &IssuanceRow,
        github: &dyn MergeQueueGitHub,
        repo: &RepoRef,
        number: u32,
    ) -> Result<Option<String>, String> {
        let (Some(head), Some(base)) = (row.head_sha.as_deref(), row.base.as_deref()) else {
            return Err("送ったときの head・merge 先が分からない".into());
        };
        let rows = self
            .bot_maintenance_rows(repo, number, UPDATE_BRANCH)
            .map_err(|e| e.message)?;
        let sent: Vec<&Attempt> = rows
            .iter()
            .filter(|other| other.head_sha.as_deref() == Some(head))
            .flat_map(|other| &other.attempts)
            // 所有者が閉じた分は数えない。どちらも head を指定して送ったので、両方が通ることはない。
            .filter(|a| a.state != AttemptState::NotSent && a.note.as_deref() != Some(OWNER_CLOSED))
            .collect();
        let [only] = sent.as_slice() else {
            return Err(
                "同じ head への取り込みを2回以上送っていて、どれの結果か決められない".into(),
            );
        };
        let text = |e: SourceError| e.to_string();
        let mut found = Vec::new();
        let mut owner: Option<String> = None;
        for commit in github.pr_commits(repo, number).map_err(text)? {
            let [first, second] = commit.parents.as_slice() else {
                continue;
            };
            // コミットの時刻は秒までなので、送ったのと同じ秒も認める。
            if first != head
                || commit.committer.as_deref() != Some(WEB_FLOW)
                || commit.committed_at < only.at
            {
                continue;
            }
            let viewer = match &owner {
                Some(owner) => owner,
                None => owner.insert(github.viewer(repo).map_err(text)?),
            };
            let ours = commit
                .author
                .as_deref()
                .is_some_and(|author| author.eq_ignore_ascii_case(viewer));
            if ours && github.contains(repo, second, base).map_err(text)? {
                found.push(commit.sha);
            }
        }
        match found.as_slice() {
            [_] => Ok(found.pop()),
            [] => Ok(None),
            _ => Err("条件に合うコミットが2つ以上ある".into()),
        }
    }

    /// 要求の目印のある Issue を探す。1つの目印は1回しか送らないので、見つかれば反映済み。
    fn bot_find_request(&self, row: &IssuanceRow, repo: &RepoRef) -> Verdict {
        match self.bot_look_for_issue(row, repo) {
            Ok(Some(number)) => Verdict::Closed {
                evidence: format!("この要求の目印のある Issue #{number} を見つけた"),
                issue: Some(number),
            },
            Ok(None) => Verdict::Unresolved(
                "Issue の作成の結果が分からない（目印のある Issue がまだ見つからない）。自動では作り直さない"
                    .into(),
            ),
            Err(error) => Verdict::Unresolved(format!("作った Issue を探せない: {error}")),
        }
    }

    /// 要求の目印のある Issue の番号。
    pub(super) fn bot_look_for_issue(
        &self,
        row: &IssuanceRow,
        repo: &RepoRef,
    ) -> Result<Option<u32>, String> {
        let marker = row.marker.as_deref().ok_or("Issue を探す目印がない")?;
        let since = Timestamp::from_unix_secs(row.created_at.unix_secs() - SEARCH_MARGIN_SECS)
            .ok_or("Issue を探す起点の時刻が範囲外")?;
        let found = self.issues.find_issue(repo, marker, since);
        found
            .map(|issue| issue.map(|issue| issue.number.0))
            .map_err(|e| e.to_string())
    }

    /// `Running` の間の、台帳の後片付け。終わったと確かめられた行を閉じ、送信の結果が入って終わった項目を
    /// 解く（守っていた範囲も解ける）。保護中のリポジトリの行も見る。確かめられない行は、そのままにする。
    pub(crate) fn bot_settle_ledger(&self) -> Result<(), ApiError> {
        if !self.bot_running() {
            return Ok(());
        }
        let now = self.clock.now();
        let mut closed = Vec::new();
        for row in self.bot_issuance_open_rows()? {
            // ラベルには終端がないので、読んでも閉じられない。
            let checkable = row.searched() || row.is_op(UPDATE_BRANCH) || row.is_op(AUTO_MERGE_ON);
            let every = recheck_wait(&row, now);
            let recent = lock(&self.bot.checked)
                .get(&row.operation_id)
                .is_some_and(|(at, _)| elapsed(*at, now) < every);
            if !checkable || recent || row.state == IssuanceState::Sending {
                continue;
            }
            let verdict = self.bot_recheck_row(&row, every);
            if matches!(verdict, Verdict::Closed { .. }) {
                closed.push((row, verdict));
            }
        }
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        if state.phase != BotPhase::Running {
            return Ok(());
        }
        let ctx = Ctx {
            now,
            revision,
            actor: "service",
            origin: "service",
        };
        let before = state.clone();
        let mut docs = Vec::new();
        for (row, verdict) in closed {
            // 読んでいる間に行が変わっていたら、次の回に見直す（`Running` では新しい項目を作らない）。
            let current = self.bot_doc::<IssuanceRow>(BotTable::Issuance, &row.operation_id)?;
            if current.is_some_and(|current| current.same_write(&row)) {
                let generation = state.generation;
                self.bot_apply_ledger(&mut state, &ctx, generation, row, verdict, &mut docs);
            }
        }
        self.bot_resolve_finished_items(&mut state)?;
        if state == before {
            return if docs.is_empty() {
                Ok(())
            } else {
                self.bot_write_docs(&[], docs)
            };
        }
        let released: Vec<&str> = before
            .items
            .iter()
            .filter(|item| ledger_item(&before, &item.reference).is_some())
            .filter(|item| ledger_item(&state, &item.reference).is_none())
            .map(|item| item.reference.as_str())
            .collect();
        let audits = vec![Audit(json!({
            "event": "ledger_settled", "actor": "service", "origin": "service", "revision": revision,
            "detail": {"operations": released},
        }))];
        self.bot_write(revision, &state, &audits, docs).map(|_| ())
    }

    /// 試験用：台帳の行の全部（作った順）。
    #[cfg(test)]
    pub(crate) fn bot_test_rows(&self) -> Vec<IssuanceRow> {
        let mut rows = self.bot_docs::<IssuanceRow>(BotTable::Issuance).unwrap();
        rows.sort_by_key(|row| row.created_at);
        rows
    }

    /// 試験用：台帳の行を直接置く。
    #[cfg(test)]
    pub(crate) fn bot_test_put_row(&self, id: &str, body: String) {
        self.bot_write_docs(&[], vec![(BotTable::Issuance, id.into(), body)])
            .unwrap();
    }
}

/// Issue の要求の目印。1つの目印は1回しか送らない。
pub(super) fn request_marker(digest: &str) -> String {
    format!("<!-- deck-issue-request:{} -->", &digest[..32])
}

fn late_auto_merge(number: u32) -> String {
    format!(
        "PR #{number}: 自動マージの有効化の結果が分からず、遅れて自動マージが入り得る。無効にしても、merge \
         されるか、所有者が確かめて閉じるまで、この状態は消えない。確実に止めるには、GitHub で PR を Draft に戻すか、必須のチェックで止める"
    )
}

/// 断られた着手。フェンスと保護は決まった動きなので黙り、保存の失敗などはログに残す。
fn held(error: &ApiError) -> Tracked {
    if error.kind != ApiErrorKind::Conflict {
        eprintln!(
            "deck-service: 外部発行台帳に着手を書けないので送らない: {}",
            error.message
        );
    }
    Tracked::Held
}

/// Issue の作成をやり直すまでの間隔。GitHub に続けて断られるほど延ばす。
fn create_wait(attempts: &[Attempt]) -> i64 {
    let refused = attempts.iter().rev().take_while(|a| a.refused).count();
    match refused {
        0 => 0,
        n => (CREATE_RETRY_SECS << (n - 1).min(10)).min(CREATE_RETRY_MAX_SECS),
    }
}

/// `Running` の間に、開いた行を照合し直すまでの間隔。Issue の作成とコメントは、行を作ったあとのものを全部読んで探すので、
/// 日がたつほど重い。送ってから1日を過ぎたら、過ぎた時間に合わせて延ばす（停止の途中は [`pausing_wait`]）。
fn recheck_wait(row: &IssuanceRow, now: Timestamp) -> i64 {
    if !row.searched() {
        return RECHECK_SECS;
    }
    let sent = row.last_sent();
    ((elapsed(sent, now) - FIND_REQUEST_FAST_SECS) / 6).clamp(RECHECK_SECS, FIND_REQUEST_MAX_SECS)
}

/// `since` からの停止の途中に、開いた行を照合し直すまでの間隔。1日を過ぎた Issue の作成は、停止の最初の
/// [`PAUSING_FAST_SECS`] のあとは延ばす。
pub(super) fn pausing_wait(row: &IssuanceRow, since: Option<Timestamp>, now: Timestamp) -> i64 {
    let sent = row.last_sent();
    let old = row.searched() && elapsed(sent, now) > FIND_REQUEST_FAST_SECS;
    let long = since.is_some_and(|since| elapsed(since, now) > PAUSING_FAST_SECS);
    match old && long {
        true => RECHECK_SECS,
        false => RECHECK_PAUSING_SECS,
    }
}

/// 状態の表示に、停止中に外したものと、遅れて自動マージが入り得る PR を足す。結果の分からない操作のうち、まだ外せて
/// いないもの（`left`）に出る分は、外したものには出さない。
pub(super) fn show(
    status: &mut BotControlStatus,
    state: &BotState,
    rows: &[IssuanceRow],
    left: &[NotWithdrawn],
) {
    let still_on = |row: &IssuanceRow| {
        left.iter().any(|left| {
            let same_op = match row.is_op(AUTO_MERGE_OFF) {
                true => left.auto_merge,
                false => left.label,
            };
            same_op && left.view.pr == row.pr && row.repo.as_ref() == Some(&left.view.repo)
        })
    };
    for row in rows {
        let (Some(repo), Some(pr)) = (row.repo.clone(), row.pr) else {
            continue;
        };
        if row.is_op(AUTO_MERGE_ON) && row.state.open() {
            status.late_auto_merge.push(BotLateAutoMergeView {
                repo,
                pr,
                detail: late_auto_merge(pr),
            });
        } else if row.withdraws()
            && let Some(last) = row.attempts.iter().rfind(|a| {
                state.stop_generation == Some(a.generation) && a.state != AttemptState::NotSent
            })
            && !(last.state.open() && still_on(row))
        {
            let what = if row.is_op(AUTO_MERGE_OFF) {
                "自動マージ"
            } else {
                "キューのラベル"
            };
            let late = rows.iter().any(|other| {
                other.is_op(AUTO_MERGE_ON)
                    && other.state.open()
                    && other.pr == row.pr
                    && other.repo == row.repo
            });
            let detail = match last.state {
                AttemptState::Applied if late && row.is_op(AUTO_MERGE_OFF) => {
                    format!("{what}を外す操作をした。前の有効化が遅れて入り得る")
                }
                AttemptState::Applied => format!("{what}を外した"),
                AttemptState::Closed if row.gone => {
                    format!("{what}を外す操作をし、外れているのを見た")
                }
                AttemptState::Closed => format!(
                    "{what}を外す操作をした（結果は分からない。外す理由がなくなったので送り直さない）"
                ),
                _ => format!("{what}を外す操作をした（結果は分からない）"),
            };
            status.withdrawn.push(BotWithdrawnView {
                repo,
                pr,
                detail,
                at: last.at,
            });
        }
    }
    let same =
        |a: &BotLateAutoMergeView, b: &BotLateAutoMergeView| (&a.repo, a.pr) == (&b.repo, b.pr);
    status
        .late_auto_merge
        .sort_by(|a, b| (&a.repo, a.pr).cmp(&(&b.repo, b.pr)));
    status.late_auto_merge.dedup_by(|a, b| same(a, b));
    status
        .withdrawn
        .sort_by(|a, b| (a.at, &a.repo, a.pr).cmp(&(b.at, &b.repo, b.pr)));
}
