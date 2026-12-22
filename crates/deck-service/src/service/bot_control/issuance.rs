//! 外部発行（PR ラベルの付与など）を挟む台帳の記録と、停止中の照合・所有者の別承認による回収。
//!
//! 照合は GitHub の読取りと台帳の更新だけ。ラベル削除・Actions 取消・Ready 化・再投入はしない。2xx・取消受付・
//! ラベル不在だけでは回収済みとしない（`label_absent`／`label_retained_inert` の全条件が必要）。

use deck_api::{
    ApiError, ApiErrorKind, BotApprovalKind, BotControlCommand, BotControlResponse, BotOperation,
    BotPhase, BotScope, Timestamp,
};
use deck_store::BotTable;
use serde_json::json;

use super::ledger::{
    APPROVAL_TTL_SECS, Approval, ApprovalStatus, AttemptState, IssuanceKind, IssuanceRow,
    IssuanceState, fingerprint,
};
use super::machine::{self, Audit, Ctx};
use super::ops::{BotActor, conflict, forbidden};
use super::ports::LabelObservation;
use super::scope;
use super::state::{BotState, Item, ItemKind, ItemStatus};
use super::writes::{RETRY_SECS, attempt, elapsed};
use crate::service::{Service, api_error, internal, lock};
use deck_sources::SourceError;

/// 台帳に残す対象。
pub(crate) struct IssueTarget<'a> {
    pub kind: IssuanceKind,
    /// 正規の repo ID（`owner/name`）。確定できなければ `None`（範囲は `instance_all`）。
    pub repo: Option<&'a str>,
    pub pr: u32,
    pub head_sha: &'a str,
    /// `LabelAdd` だけが持つ。
    pub label: Option<&'a str>,
    pub entry_id: Option<&'a str>,
}

impl IssueTarget<'_> {
    fn fingerprint(&self) -> String {
        fingerprint(
            self.kind,
            self.repo.map(scope::canonical_repo).as_deref(),
            Some(self.pr),
            Some(self.head_sha),
            self.label,
            None,
        )
    }
}

pub(crate) struct IssueTicket {
    pub operation_id: String,
    #[allow(dead_code)]
    pub generation: u64,
}

pub(crate) enum IssueResult {
    /// 送信が成功した。
    Applied,
    /// 受け付けられたが、処理が終わったかは分からない。
    Accepted,
    /// Issue を作れた（番号）。
    Created(u32),
    /// 反映されないと確定した（コマンドが起動できない・接続できない・認証切れ・GitHub が断った）。
    NotSent { why: String, refused: bool },
    /// 通信失敗など、結果が分からない。
    Indeterminate(String),
}

impl IssueResult {
    /// 書き込みの失敗を分ける。結果が分からないのは [`SourceError::Failed`] だけ。
    pub(crate) fn of(error: &SourceError) -> Self {
        match error {
            SourceError::Failed(_) => IssueResult::Indeterminate(error.to_string()),
            SourceError::Refused(_) => IssueResult::NotSent {
                why: error.to_string(),
                refused: true,
            },
            SourceError::Unavailable(_) | SourceError::Unauthorized(_) => IssueResult::NotSent {
                why: error.to_string(),
                refused: false,
            },
        }
    }
}

/// 1行の照合の結果。
#[derive(Debug)]
pub(super) enum Verdict {
    /// 送信中（結果の記録待ち）。
    Waiting(String),
    /// 確認できない。理由・次に必要な証拠。
    Unresolved(String),
    /// `label_absent` が全条件で成立した。
    Absent(String),
    /// `label_retained_inert` が全条件で成立した。
    Inert(String),
    /// 試行を並べる種類の行で、終わっていない送信が、これから反映されることがないと確かめた。
    Closed {
        evidence: String,
        issue: Option<u32>,
    },
}

impl Service {
    pub(super) fn bot_op_id(&self) -> String {
        format!(
            "op-{}-{}-{}",
            self.bot_boot_generation(),
            self.clock.now().unix_secs(),
            self.bot_next_counter()
        )
    }

    /// 送信の前に、追跡を永続化する。外部発行ロック（`bot.lock`）の内側で、Running・世代・保護範囲を再照合し、
    /// 送信着手の記録がコミットできた場合だけ通信へ渡す。停止が先なら、何も記録せず断る（未送信の予約は失効）。
    pub(crate) fn bot_issue_begin(
        &self,
        target: &IssueTarget<'_>,
    ) -> Result<IssueTicket, ApiError> {
        let _serial = lock(&self.bot.lock);
        if !self.bot_running() {
            return Err(conflict(
                "bot_pause_fenced",
                "bot は停止中なので、外部発行しない",
            ));
        }
        let (state, _) = self.bot_read().map_err(internal)?;
        if state.phase != BotPhase::Running {
            return Err(conflict(
                "bot_pause_fenced",
                "bot は停止中なので、外部発行しない",
            ));
        }
        let repo = target.repo.map(scope::canonical_repo);
        let item_scope = scope::item_scope(repo.as_deref());
        if let Some(held) = machine::write_blocked(&state, &item_scope) {
            return Err(conflict(
                "bot_pause_handoff_scope_held",
                format!(
                    "{} は保護中の範囲 {} と重なる（排他を伴う場合は repo 全体が読取り専用）",
                    scope::label(&item_scope),
                    scope::label(&held.scope)
                ),
            ));
        }
        let print = target.fingerprint();
        let now = self.clock.now();
        // 同じ対象の未解決操作は1行にする。結果の分からない送信は、間隔をあけて同じ行で送り直す。前の試行は開いた
        // まま残るので、停止の側の判定は変わらない。
        let same = self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .find(|row| row.fingerprint == print && row.state.open());
        if let Some(mut row) = same {
            let why = "同じ対象の未解決の外部発行が残っている";
            if lock(&self.bot.inflight).contains(&row.operation_id) {
                return Err(conflict("bot_pause_handoff_unresolved", why));
            }
            row.begin_attempts();
            row.turn(
                AttemptState::Sending,
                AttemptState::Indeterminate,
                "送信に着手したが結果を記録していない",
            );
            if row
                .attempts
                .last()
                .is_some_and(|last| elapsed(last.at, now) < RETRY_SECS)
            {
                return Err(conflict(
                    "bot_pause_handoff_unresolved",
                    format!("{why}。間をあけて送り直す"),
                ));
            }
            row.attempts.retain(|a| a.state != AttemptState::NotSent);
            row.attempts.push(attempt(state.generation, now));
            row.entry_id = target.entry_id.map(str::to_string);
            return self.bot_start(row, Vec::new(), state.generation, now);
        }
        let row = IssuanceRow {
            operation_id: self.bot_op_id(),
            parent_operation_id: None,
            approval_id: None,
            kind: target.kind,
            generation: state.generation,
            stop_generation: None,
            repo,
            pr: Some(target.pr),
            head_sha: Some(target.head_sha.to_string()),
            label: target.label.map(str::to_string),
            entry_id: target.entry_id.map(str::to_string),
            run_id: None,
            run_attempt: None,
            fingerprint: print,
            state: IssuanceState::Sending,
            evidence: None,
            note: None,
            operation: None,
            base: None,
            attempts: vec![],
            gone: false,
            follow_up: false,
            request: None,
            marker: None,
            issue: None,
            end: None,
            created_at: now,
            updated_at: now,
        };
        let ticket = IssueTicket {
            operation_id: row.operation_id.clone(),
            generation: state.generation,
        };
        self.bot_write_docs(
            &[],
            vec![(
                BotTable::Issuance,
                row.operation_id.clone(),
                serde_json::to_string(&row).map_err(internal)?,
            )],
        )?;
        lock(&self.bot.inflight).insert(row.operation_id);
        Ok(ticket)
    }

    /// 同じ対象に前に送り、まだ終えていない行。あれば、呼ぶ側は今の PR を読み、もう反映されていれば送らずに進む。
    pub(crate) fn bot_issue_unknown(
        &self,
        target: &IssueTarget<'_>,
    ) -> Result<Option<IssueTicket>, ApiError> {
        let print = target.fingerprint();
        Ok(self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .find(|row| row.fingerprint == print && row.state.open())
            .map(|row| IssueTicket {
                operation_id: row.operation_id,
                generation: row.generation,
            }))
    }

    /// 送信の結果を台帳に残す。停止中でも書く（排出のために結果が要る）。書けなければ、結果不明のまま残る。
    pub(crate) fn bot_issue_finish(&self, ticket: &IssueTicket, result: IssueResult) {
        let outcome = (|| -> Result<(), ApiError> {
            let _serial = lock(&self.bot.lock);
            let Some(mut row) =
                self.bot_doc::<IssuanceRow>(BotTable::Issuance, &ticket.operation_id)?
            else {
                return Ok(());
            };
            let now = self.clock.now();
            let mut docs = Vec::new();
            if row.tracks_attempts() || !row.attempts.is_empty() {
                // 応答の保存と「済み」を、1回の書き込みで行う（間で落ちて残ることがない）。
                record_attempt(&mut row, &result, now);
                self.bot_link_idea(&mut row, &mut docs, now);
            } else {
                row.state = match &result {
                    IssueResult::Applied | IssueResult::Accepted | IssueResult::Created(_) => {
                        IssuanceState::Sent
                    }
                    IssueResult::NotSent { .. } => IssuanceState::NotSent,
                    IssueResult::Indeterminate(why) => {
                        row.note = Some(why.clone());
                        IssuanceState::Unresolved
                    }
                };
                row.updated_at = now;
            }
            docs.push((
                BotTable::Issuance,
                row.operation_id.clone(),
                serde_json::to_string(&row).map_err(internal)?,
            ));
            self.bot_write_docs(&[], docs)
        })();
        lock(&self.bot.inflight).remove(&ticket.operation_id);
        if let Err(error) = outcome {
            // 結果を記録できないときは、結果不明のまま残る（再起動時に `Sending` が `Unresolved` になる）。
            eprintln!(
                "deck-service: 外部発行台帳に結果を書けない: {}",
                error.message
            );
        }
    }

    /// 通常の entry を保存できた。台帳の追跡を終える（参照で対応づけるだけで、重複・再実行は起こさない）。
    pub(crate) fn bot_issue_settle(&self, ticket: &IssueTicket) {
        let outcome = (|| -> Result<(), ApiError> {
            let _serial = lock(&self.bot.lock);
            let Some(mut row) =
                self.bot_doc::<IssuanceRow>(BotTable::Issuance, &ticket.operation_id)?
            else {
                return Ok(());
            };
            if row.state == IssuanceState::Sent {
                row.state = IssuanceState::Settled;
                row.updated_at = self.clock.now();
                self.bot_write_docs(
                    &[],
                    vec![(
                        BotTable::Issuance,
                        row.operation_id.clone(),
                        serde_json::to_string(&row).map_err(internal)?,
                    )],
                )?;
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            eprintln!(
                "deck-service: 外部発行台帳を確定できない: {}",
                error.message
            );
        }
    }

    pub(super) fn bot_issuance_open_rows(&self) -> Result<Vec<IssuanceRow>, ApiError> {
        Ok(self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .filter(IssuanceRow::blocks_pause)
            .collect())
    }

    /// 台帳の1行を、読取りだけで照合する（取引の外で呼ぶ）。
    pub(super) fn bot_reconcile_row(&self, row: &IssuanceRow) -> Verdict {
        if row.kind == IssuanceKind::Unknown {
            return Verdict::Unresolved(
                "この版の知らない種類の外部発行なので照合できない（書いた版で確かめる）".into(),
            );
        }
        if row.state == IssuanceState::Sending {
            return if lock(&self.bot.inflight).contains(&row.operation_id) {
                Verdict::Waiting("送信中（結果の記録待ち）".into())
            } else {
                Verdict::Unresolved("送信に着手したが結果を記録していない（結果不明）".into())
            };
        }
        if row.tracks_attempts() {
            return self.bot_reconcile_write(row);
        }
        let port = lock(&self.bot.handoff).clone();
        if row.kind == IssuanceKind::MarkReady {
            return self.reconcile_mark_ready(row, &*port);
        }
        let (Some(repo), Some(head)) = (row.repo.as_deref(), row.head_sha.as_deref()) else {
            return match (row.kind, row.run_id, row.repo.as_deref()) {
                (IssuanceKind::RunCancel, Some(_), Some(_)) => {
                    self.reconcile_run_child(row, &*port)
                }
                _ => Verdict::Unresolved("repo・head を確定できず、GitHub を照合できない".into()),
            };
        };
        match row.kind {
            IssuanceKind::LabelRemove => return self.reconcile_label_child(row, &*port),
            IssuanceKind::RunCancel => return self.reconcile_run_child(row, &*port),
            _ => {}
        }
        let (Some(pr), Some(label)) = (row.pr, row.label.as_deref()) else {
            return Verdict::Unresolved("PR・ラベルを確定できない".into());
        };
        let label_state = match port.read_label(repo, pr, label) {
            Ok(state) => state,
            Err(error) => {
                return Verdict::Unresolved(format!("回収未確認（ラベルを読めない）: {error}"));
            }
        };
        let runs = match port.read_runs(repo, head) {
            Ok(runs) => runs,
            Err(error) => {
                return Verdict::Unresolved(format!("回収未確認（run を読めない）: {error}"));
            }
        };
        if runs.iter().any(|r| r.history_expired && !r.write_revoked) {
            return Verdict::Unresolved(
                "履歴期限切れ・終端未確認（当時の終端監査か書込み能力失効の検証が要る）".into(),
            );
        }
        if let Some(run) = runs.iter().find(|r| !r.terminal && !r.write_revoked) {
            return Verdict::Unresolved(format!(
                "派生 run {}@{} の終端または書込み能力の失効が未確認",
                run.run_id, run.attempt
            ));
        }
        match port.late_events_excluded(repo, head) {
            Ok(true) => {}
            Ok(false) => {
                return Verdict::Unresolved("遅着の発行要求・既送イベントの除外が未確認".into());
            }
            Err(error) => return Verdict::Unresolved(format!("回収未確認: {error}")),
        }
        match label_state {
            LabelObservation::Absent => Verdict::Absent(format!(
                "label_absent: ラベル不在・派生 run {} 件が終端/失効・遅着なし",
                runs.len()
            )),
            LabelObservation::Present => match port.inert_proof(repo, pr, label) {
                Ok(proof) if proof.complete() => Verdict::Inert(
                    "label_retained_inert: イベント限定・既発行世代の失効・Deck の永続除外".into(),
                ),
                Ok(_) => Verdict::Unresolved(
                    "ラベルが残っている。回収未確認（label_retained_inert の証拠が不足）".into(),
                ),
                Err(error) => {
                    Verdict::Unresolved(format!("ラベルが残っている。回収未確認: {error}"))
                }
            },
        }
    }

    /// `mark_ready` の行：記録した repo・PR・head と一致する PR が Draft でなく、かつその Ready 化の操作
    /// （`operation_id`）に紐づく終端の証拠（`mark_ready_operation_settled`）が取れたときだけ、確定する。対象が一致しない・別の head で Ready になった・Draft の
    /// まま・読めないときは、記録を閉じずに未確定のままにする。
    fn reconcile_mark_ready(
        &self,
        row: &IssuanceRow,
        port: &dyn super::ports::HandoffPort,
    ) -> Verdict {
        let (Some(repo), Some(pr)) = (row.repo.as_deref(), row.pr) else {
            return Verdict::Unresolved("Ready 化の対象を確定できない".into());
        };
        let observed = port.read_pr_readiness(repo, pr);
        // 元の Ready 化の操作に紐づく終端の証拠は、Draft でないという現在値とは別に、操作 ID で取る。
        // repo・head だけの照会（`late_events_excluded`）は、元の発行を識別しないので使わない。
        let settled = mark_ready_operation_evidence(port, row);
        mark_ready_verdict(repo, pr, row.head_sha.as_deref(), observed, settled)
    }

    fn reconcile_label_child(
        &self,
        row: &IssuanceRow,
        port: &dyn super::ports::HandoffPort,
    ) -> Verdict {
        let (Some(repo), Some(pr), Some(label)) =
            (row.repo.as_deref(), row.pr, row.label.as_deref())
        else {
            return Verdict::Unresolved("ラベル削除の対象を確定できない".into());
        };
        match port.read_label(repo, pr, label) {
            Ok(LabelObservation::Absent) => Verdict::Absent("ラベル削除を読取りで確認した".into()),
            Ok(LabelObservation::Present) => Verdict::Unresolved("ラベルがまだ残っている".into()),
            Err(error) => Verdict::Unresolved(format!("ラベルを読めない: {error}")),
        }
    }

    fn reconcile_run_child(
        &self,
        row: &IssuanceRow,
        port: &dyn super::ports::HandoffPort,
    ) -> Verdict {
        let (Some(repo), Some(run_id), Some(attempt), Some(head)) = (
            row.repo.as_deref(),
            row.run_id,
            row.run_attempt,
            row.head_sha.as_deref(),
        ) else {
            return Verdict::Unresolved("run 取消の対象を確定できない".into());
        };
        match port.read_runs(repo, head) {
            Ok(runs) => match runs
                .iter()
                .find(|r| r.run_id == run_id && r.attempt == attempt)
            {
                Some(run) if run.terminal || run.write_revoked => {
                    Verdict::Absent("run の終端を読取りで確認した".into())
                }
                Some(_) => Verdict::Unresolved("run がまだ終端でない".into()),
                None => {
                    Verdict::Unresolved("run を読み取れない（履歴期限切れ・終端未確認）".into())
                }
            },
            Err(error) => Verdict::Unresolved(format!("run を読めない: {error}")),
        }
    }

    /// 照合の結果を、制御状態（項目・永続除外）と台帳の行に反映する。呼ぶ側が版の比較更新で保存する。
    pub(super) fn bot_apply_ledger(
        &self,
        state: &mut BotState,
        ctx: &Ctx<'_>,
        stop: u64,
        read: IssuanceRow,
        verdict: Verdict,
        docs: &mut Vec<(BotTable, String, String)>,
    ) {
        // 外す操作の行は、いつ送ったものでも停止の確認対象にしない（決定5）。
        if read.withdraws() {
            return;
        }
        // 照合はロックの外で行ったので、その間に送信の結果が入ったかもしれない。今の行で確かめ直し、変わって
        // いれば、照合の結果は使わない。
        let mut row = match self.bot_doc::<IssuanceRow>(BotTable::Issuance, &read.operation_id) {
            Ok(Some(current)) => current,
            _ => read.clone(),
        };
        let reference = row.operation_id.clone();
        let verdict = if row == read {
            verdict
        } else if row.state.open() {
            Verdict::Waiting("照合の間に台帳の行が変わった（次に確かめ直す）".into())
        } else {
            if let Some(id) = ledger_item(state, &reference) {
                machine::resolve_item(state, &id);
            }
            return;
        };
        // 前の停止のあとに送った試行が残っていれば、前の世代の保護に覆わせず、今の停止の確認対象にする。
        let origin = match (row.stop_generation, row.newest_open_generation()) {
            (Some(before), Some(newest)) if newest > before => stop,
            (Some(before), _) => before,
            (None, _) => stop,
        };
        let before = serde_json::to_string(&row).unwrap_or_default();
        if !matches!(verdict, Verdict::Closed { .. }) {
            row.stop_generation = Some(origin);
        }
        let item_scope = row.scope();
        let ensure_item = |state: &mut BotState, detail: String| {
            machine::add_item(
                state,
                Item {
                    id: String::new(),
                    kind: ItemKind::Ledger,
                    scope: item_scope.clone(),
                    origin_generation: origin,
                    status: ItemStatus::Open,
                    code: "bot_pause_handoff_unresolved".into(),
                    detail,
                    reference: reference.clone(),
                    service_boot: None,
                    outside: false,
                    created_at: ctx.now,
                },
            )
        };
        match verdict {
            Verdict::Waiting(detail) | Verdict::Unresolved(detail) => {
                let id = ensure_item(state, detail.clone());
                if let Some(item) = state.items.iter_mut().find(|i| i.id == id) {
                    item.detail = detail;
                    item.origin_generation = origin;
                }
                if row.state == IssuanceState::Sending
                    && !lock(&self.bot.inflight).contains(&row.operation_id)
                {
                    row.turn(
                        AttemptState::Sending,
                        AttemptState::Indeterminate,
                        "送信に着手したが結果を記録していない",
                    );
                    row.state = IssuanceState::Unresolved;
                }
            }
            Verdict::Closed { evidence, issue } => {
                close_row(&mut row, &evidence, issue, ctx.now);
                self.bot_link_idea(&mut row, docs, ctx.now);
                if let Some(id) = ledger_item(state, &reference) {
                    machine::resolve_item(state, &id);
                }
            }
            Verdict::Absent(evidence) => {
                row.state = IssuanceState::RecoveredLabelAbsent;
                row.evidence = Some(evidence);
                if let Some(id) = ledger_item(state, &reference) {
                    machine::resolve_item(state, &id);
                }
                // 永続除外があれば、`label_absent` が全条件で成立したので同じ書き込みで終了する。
                retire_persistent(state, &reference);
            }
            Verdict::Inert(evidence) => {
                row.state = IssuanceState::RetainedInert;
                row.evidence = Some(evidence);
                let existing = state.items.iter().any(|i| {
                    i.kind == ItemKind::PersistentExclusion
                        && i.reference == reference
                        && i.status != ItemStatus::Resolved
                });
                if !existing {
                    machine::add_persistent_exclusion(
                        state,
                        ctx,
                        row.repo.as_deref(),
                        &reference,
                        "有効な永続除外（書込み保留）。ラベルの個別承認での除去と `label_absent` の再照合を案内",
                        "bot_pause_handoff_unresolved",
                        origin,
                    );
                }
                if let Some(id) = ledger_item(state, &reference) {
                    machine::resolve_item(state, &id);
                }
            }
        }
        // 知らない種類の行は、書き直すと元の種類が消えるので触らない。
        if row.kind != IssuanceKind::Unknown
            && serde_json::to_string(&row).unwrap_or_default() != before
        {
            row.updated_at = ctx.now;
            if let Ok(body) = serde_json::to_string(&row) {
                docs.push((BotTable::Issuance, row.operation_id.clone(), body));
            }
        }
    }

    /// 台帳の側で終わった（結果が入った）行の項目を解消する。項目を作ったあとに送信の結果が入ると、行は
    /// 照合の対象から外れるので、ここで解かないと残り続ける。解消した項目の数を返す。
    pub(super) fn bot_resolve_finished_items(
        &self,
        state: &mut BotState,
    ) -> Result<usize, ApiError> {
        let mut done = Vec::new();
        for item in &state.items {
            if item.kind != ItemKind::Ledger || item.status != ItemStatus::Open {
                continue;
            }
            let row = self.bot_doc::<IssuanceRow>(BotTable::Issuance, &item.reference)?;
            if row.is_some_and(|row| {
                matches!(row.state, IssuanceState::Settled | IssuanceState::NotSent)
            }) {
                done.push(item.id.clone());
            }
        }
        for id in &done {
            machine::resolve_item(state, id);
        }
        Ok(done.len())
    }

    /// 停止を取り消す前に、まだ項目になっていない開いた行も未確認の項目にする（停止してすぐ取り消すと、照合が
    /// 1回も動いておらず、保護が作られないため）。
    pub(super) fn bot_hold_open_rows(
        &self,
        state: &mut BotState,
        ctx: &Ctx<'_>,
        docs: &mut Vec<(BotTable, String, String)>,
    ) -> Result<(), ApiError> {
        self.bot_resolve_finished_items(state)?;
        let stop = state.stop_generation.unwrap_or(state.generation);
        for row in self.bot_issuance_open_rows()? {
            if ledger_item(state, &row.operation_id).is_none() {
                let why = "停止の取り消しの時点で、結果を確かめられていない";
                self.bot_apply_ledger(state, ctx, stop, row, Verdict::Waiting(why.into()), docs);
            }
        }
        Ok(())
    }

    /// 承認を作る（所有者のみ。呼ぶ側が認可を確認済み）。
    pub(super) fn bot_new_approval(
        &self,
        state: &BotState,
        owner: &str,
        kind: BotApprovalKind,
        command: &BotControlCommand,
        now: Timestamp,
    ) -> Result<Approval, ApiError> {
        let mut approval = Approval {
            approval_id: self.bot_next_id("approval"),
            kind,
            owner: owner.to_string(),
            issued_at: now,
            expires_at: Timestamp::from_unix_secs(now.unix_secs() + APPROVAL_TTL_SECS)
                .unwrap_or(now),
            issued_generation: state.generation,
            stop_generation: command.stop_generation,
            execution_id: None,
            execution_generation: None,
            operation_id: None,
            fingerprint: None,
            run_id: None,
            run_attempt: None,
            request_id: command.request_id.clone(),
            status: ApprovalStatus::Issued,
            consumed_by: None,
        };
        match kind {
            BotApprovalKind::ForceInterrupt | BotApprovalKind::ForceTerminate => {
                let execution = command
                    .execution_id
                    .clone()
                    .ok_or_else(|| api_error(ApiErrorKind::Invalid, "execution_id が要る"))?;
                let generation = command.execution_generation.ok_or_else(|| {
                    api_error(ApiErrorKind::Invalid, "execution_generation が要る")
                })?;
                if command.stop_generation.is_none()
                    || command.stop_generation != state.stop_generation
                {
                    return Err(conflict("bot_pause_fenced", "停止世代が今の停止と違う"));
                }
                // 承認は execution_id 1個・実行世代・停止世代に固定する（登録のない実行には発行しない）。
                // 実行（`bot_do_force`）と同じ探し方にして、旧世代の置き場に残る登録も対象にする。
                let registered = self
                    .bot_port()
                    .and_then(|port| port.live_generation(&execution, generation))
                    .is_some();
                if !registered {
                    return Err(conflict(
                        "bot_pause_stop_registration_missing",
                        "その実行・世代は監督に登録されていない",
                    ));
                }
                approval.execution_id = Some(execution);
                approval.execution_generation = Some(generation);
            }
            BotApprovalKind::HandoffRemoveLabel | BotApprovalKind::HandoffCancelRun => {
                let op = command
                    .operation_id
                    .clone()
                    .ok_or_else(|| api_error(ApiErrorKind::Invalid, "元の operation_id が要る"))?;
                let row: IssuanceRow = self
                    .bot_doc(BotTable::Issuance, &op)?
                    .ok_or_else(|| api_error(ApiErrorKind::NotFound, "その台帳の項目はない"))?;
                if row.parent_operation_id.is_some() {
                    return Err(api_error(
                        ApiErrorKind::Invalid,
                        "承認は元の操作に対して発行する",
                    ));
                }
                if row.tracks_attempts() || row.kind == IssuanceKind::Unknown {
                    return Err(api_error(
                        ApiErrorKind::Invalid,
                        "この種類の外部発行は、承認つきの回収の対象ではない（読取りの照合だけ）",
                    ));
                }
                approval.stop_generation = row.stop_generation;
                approval.operation_id = Some(op);
                if kind == BotApprovalKind::HandoffCancelRun {
                    let (Some(run), Some(attempt)) = (command.run_id, command.run_attempt) else {
                        return Err(api_error(
                            ApiErrorKind::Invalid,
                            "run_id と run_attempt が要る",
                        ));
                    };
                    approval.run_id = Some(run);
                    approval.run_attempt = Some(attempt);
                    approval.fingerprint = Some(fingerprint(
                        IssuanceKind::RunCancel,
                        row.repo.as_deref(),
                        None,
                        row.head_sha.as_deref(),
                        None,
                        Some((run, attempt)),
                    ));
                } else {
                    approval.fingerprint = Some(fingerprint(
                        IssuanceKind::LabelRemove,
                        row.repo.as_deref(),
                        row.pr,
                        row.head_sha.as_deref(),
                        row.label.as_deref(),
                        None,
                    ));
                }
            }
        }
        Ok(approval)
    }

    /// `resolve_handoff`：承認なしなら読取りの再照合（永続除外の終了を含む）。承認つきなら、所有者の個別承認で
    /// ラベル削除・run 取消を1件だけ行う。
    pub(super) fn bot_do_resolve_handoff(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint_text: &str,
    ) -> Result<BotControlResponse, ApiError> {
        let operation = command
            .operation_id
            .clone()
            .ok_or_else(|| api_error(ApiErrorKind::Invalid, "元の operation_id が要る"))?;
        let parent: IssuanceRow = self
            .bot_doc(BotTable::Issuance, &operation)?
            .ok_or_else(|| api_error(ApiErrorKind::NotFound, "その台帳の項目はない"))?;
        if parent.parent_operation_id.is_some() {
            return Err(api_error(ApiErrorKind::Invalid, "元の操作の ID を指定する"));
        }
        let label = actor.label();
        let Some(approval_id) = command.approval_id.clone() else {
            // 読取りの再照合だけ（承認は消費しない）。
            let verdict = self.bot_reconcile_row(&parent);
            let _serial = lock(&self.bot.lock);
            let (mut state, revision) = self.bot_read().map_err(internal)?;
            self.bot_expect_rev(command, revision)?;
            let ctx = Ctx {
                now: self.clock.now(),
                revision,
                actor: &label,
                origin,
            };
            let stop = state.stop_generation.unwrap_or(state.generation);
            let mut docs = Vec::new();
            self.bot_apply_ledger(&mut state, &ctx, stop, parent, verdict, &mut docs);
            let audits = vec![Audit(json!({
                "event": "handoff_rechecked", "actor": label, "origin": origin, "revision": revision,
                "detail": {"operation_id": operation},
            }))];
            return self.bot_finish(
                revision,
                &state,
                audits,
                docs,
                command,
                fingerprint_text,
                (None, None),
            );
        };

        // 承認つき：回収。ここでも取引の外で、attempt 限定の保証を先に確かめる（保証がなければ消費しない）。
        let approval: Approval = self
            .bot_doc(BotTable::Approvals, &approval_id)?
            .ok_or_else(|| forbidden("その承認はない"))?;
        let port = lock(&self.bot.handoff).clone();
        let (kind, child_kind) = match approval.kind {
            BotApprovalKind::HandoffRemoveLabel => (
                BotApprovalKind::HandoffRemoveLabel,
                IssuanceKind::LabelRemove,
            ),
            BotApprovalKind::HandoffCancelRun => {
                (BotApprovalKind::HandoffCancelRun, IssuanceKind::RunCancel)
            }
            _ => return Err(forbidden("この承認は回収用ではない")),
        };
        if kind == BotApprovalKind::HandoffCancelRun {
            let (Some(repo), Some(run), Some(attempt)) = (
                parent.repo.as_deref(),
                approval.run_id,
                approval.run_attempt,
            ) else {
                return Err(forbidden("承認の run が確定していない"));
            };
            match port.run_cancel_is_attempt_scoped(repo, run, attempt) {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    return Err(conflict(
                        "bot_pause_handoff_unresolved",
                        "取消が承認した attempt だけに作用すると確認できない。承認は消費せず送らない（GitHub 側で対応し、読取り照合を続ける）",
                    ));
                }
            }
        }
        let child_id;
        {
            let _serial = lock(&self.bot.lock);
            let (state, revision) = self.bot_read().map_err(internal)?;
            self.bot_expect_rev(command, revision)?;
            let now = self.clock.now();
            // 承認は消費の取引内で、サーバーが判定する（取消の前に発行した古い承認は新承認が要る）。
            let mut approval: Approval = self
                .bot_doc(BotTable::Approvals, &approval_id)?
                .ok_or_else(|| forbidden("その承認はない"))?;
            let expected_fingerprint = match child_kind {
                IssuanceKind::RunCancel => super::ledger::fingerprint(
                    IssuanceKind::RunCancel,
                    parent.repo.as_deref(),
                    None,
                    parent.head_sha.as_deref(),
                    None,
                    approval.run_id.zip(approval.run_attempt),
                ),
                _ => super::ledger::fingerprint(
                    IssuanceKind::LabelRemove,
                    parent.repo.as_deref(),
                    parent.pr,
                    parent.head_sha.as_deref(),
                    parent.label.as_deref(),
                    None,
                ),
            };
            let valid = approval.status == ApprovalStatus::Issued
                && !approval.expired(now)
                && approval.operation_id.as_deref() == Some(operation.as_str())
                && approval.fingerprint.as_deref() == Some(expected_fingerprint.as_str())
                && approval.stop_generation == parent.stop_generation
                && approval.issued_generation == state.generation
                && parent.state.open_or_inert();
            if !valid {
                return Err(forbidden(
                    "承認が使えない（失効・消費済み・対象/世代/attempt の違い、または取消をまたいだ古い承認）",
                ));
            }
            approval.status = ApprovalStatus::Consumed;
            approval.consumed_by = Some(command.request_id.clone());
            child_id = self.bot_op_id();
            let child = IssuanceRow {
                operation_id: child_id.clone(),
                parent_operation_id: Some(operation.clone()),
                approval_id: Some(approval_id.clone()),
                kind: child_kind,
                generation: state.generation,
                stop_generation: parent.stop_generation,
                repo: parent.repo.clone(),
                pr: parent.pr,
                head_sha: parent.head_sha.clone(),
                label: parent.label.clone(),
                entry_id: None,
                run_id: approval.run_id,
                run_attempt: approval.run_attempt,
                fingerprint: expected_fingerprint,
                state: IssuanceState::Sending,
                evidence: None,
                note: None,
                operation: None,
                base: None,
                attempts: vec![],
                gone: false,
                follow_up: false,
                request: None,
                marker: None,
                issue: None,
                end: None,
                created_at: now,
                updated_at: now,
            };
            // 承認の消費・子の記録・送信着手・要求の記録を、同じローカル取引で確定する。失敗すれば送らない。
            let response = BotControlResponse {
                status: self.bot_status_of(&state, revision),
                issued_id: Some(child_id.clone()),
                issued_token: None,
            };
            let record = serde_json::to_string(&json!({
                "fingerprint": fingerprint_text,
                "response": response,
            }))
            .map_err(internal)?;
            self.bot_write_docs(
                &[Audit(json!({
                    "event": "handoff_recovery_started", "actor": label, "origin": origin, "revision": revision,
                    "detail": {"parent": operation, "child": child_id, "approval_id": approval_id},
                }))],
                vec![
                    (BotTable::Approvals, approval_id.clone(), serde_json::to_string(&approval).map_err(internal)?),
                    (BotTable::Issuance, child_id.clone(), serde_json::to_string(&child).map_err(internal)?),
                    (BotTable::Requests, command.request_id.clone(), record),
                ],
            )?;
            lock(&self.bot.inflight).insert(child_id.clone());
        }
        // 送信（ロックの外）。結果不明なら読取り照合だけを続け、自動で再送しない。
        let sent = match child_kind {
            IssuanceKind::RunCancel => port.cancel_run(
                parent.repo.as_deref().unwrap_or_default(),
                approval.run_id.unwrap_or_default(),
                approval.run_attempt.unwrap_or_default(),
            ),
            _ => port.remove_label(
                parent.repo.as_deref().unwrap_or_default(),
                parent.pr.unwrap_or_default(),
                parent.label.as_deref().unwrap_or_default(),
            ),
        };
        {
            let _serial = lock(&self.bot.lock);
            if let Some(mut child) = self.bot_doc::<IssuanceRow>(BotTable::Issuance, &child_id)? {
                match &sent {
                    Ok(()) => child.state = IssuanceState::Sent,
                    Err(error) => {
                        child.state = IssuanceState::Unresolved;
                        child.note = Some(error.clone());
                    }
                }
                child.updated_at = self.clock.now();
                self.bot_write_docs(
                    &[],
                    vec![(
                        BotTable::Issuance,
                        child_id.clone(),
                        serde_json::to_string(&child).map_err(internal)?,
                    )],
                )?;
            }
            lock(&self.bot.inflight).remove(&child_id);
        }
        // 読取り照合（子と元）。
        self.bot_reconcile_commit(&[child_id.clone(), operation.clone()], &label, origin)?;
        let status = self.bot_status()?;
        Ok(BotControlResponse {
            status,
            issued_id: Some(child_id),
            issued_token: None,
        })
    }

    fn bot_expect_rev(&self, command: &BotControlCommand, revision: i64) -> Result<(), ApiError> {
        if command.expected_revision != revision {
            return Err(conflict(
                "bot_pause_fenced",
                format!(
                    "expected_revision が古い（今は {revision}、要求は {}）",
                    command.expected_revision
                ),
            ));
        }
        Ok(())
    }

    /// 指定した台帳の行を読取りで照合し、結果を制御状態に反映して保存する（停止の進行とは別に使う）。
    pub(super) fn bot_reconcile_commit(
        &self,
        operations: &[String],
        actor: &str,
        origin: &str,
    ) -> Result<(), ApiError> {
        let mut verdicts = Vec::new();
        for id in operations {
            if let Some(row) = self.bot_doc::<IssuanceRow>(BotTable::Issuance, id)? {
                let verdict = self.bot_reconcile_row(&row);
                verdicts.push((row, verdict));
            }
        }
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        let ctx = Ctx {
            now: self.clock.now(),
            revision,
            actor,
            origin,
        };
        let stop = state.stop_generation.unwrap_or(state.generation);
        let mut docs = Vec::new();
        for (row, verdict) in verdicts {
            // 子の行は台帳の更新だけで、停止の確認対象（項目）にはしない（元の行が確認対象を持つ）。
            if row.parent_operation_id.is_some() {
                self.bot_apply_child(&row, verdict, &mut docs);
            } else {
                self.bot_apply_ledger(&mut state, &ctx, stop, row, verdict, &mut docs);
            }
        }
        // 保存済みの状態と同じなら、版を進めない。
        let (stored, _) = self.bot_read().map_err(internal)?;
        if stored != state || !docs.is_empty() {
            let audits = vec![Audit(json!({
                "event": "handoff_reconciled", "actor": actor, "origin": origin, "revision": revision,
                "detail": {"operations": operations},
            }))];
            self.bot_write(revision, &state, &audits, docs)?;
        }
        Ok(())
    }

    fn bot_apply_child(
        &self,
        row: &IssuanceRow,
        verdict: Verdict,
        docs: &mut Vec<(BotTable, String, String)>,
    ) {
        let mut row = row.clone();
        match verdict {
            Verdict::Absent(evidence) | Verdict::Inert(evidence) => {
                row.state = IssuanceState::RecoveredLabelAbsent;
                row.evidence = Some(evidence);
            }
            Verdict::Closed { evidence: note, .. }
            | Verdict::Waiting(note)
            | Verdict::Unresolved(note) => {
                row.note = Some(note);
            }
        }
        row.updated_at = self.clock.now();
        if let Ok(body) = serde_json::to_string(&row) {
            docs.push((BotTable::Issuance, row.operation_id.clone(), body));
        }
    }
}

/// 送信中の試行に結果を書き、行の状態を決め直す。
fn record_attempt(row: &mut IssuanceRow, result: &IssueResult, now: Timestamp) {
    let (to, note, was_refused) = match result {
        IssueResult::Applied | IssueResult::Created(_) => (AttemptState::Applied, None, false),
        IssueResult::Accepted => (AttemptState::Accepted, None, false),
        IssueResult::NotSent { why, refused } => {
            (AttemptState::NotSent, Some(why.clone()), *refused)
        }
        IssueResult::Indeterminate(why) => (AttemptState::Indeterminate, Some(why.clone()), false),
    };
    for attempt in row
        .attempts
        .iter_mut()
        .filter(|a| a.state == AttemptState::Sending)
    {
        attempt.state = to;
        attempt.refused = was_refused;
        attempt.note = note.clone();
    }
    if let IssueResult::Created(number) = result {
        row.issue = Some(*number);
    }
    // 外せたあとは、前の結果不明が遅れて届いても同じ向きにしか動かないので、追わない。
    if to == AttemptState::Applied && row.withdraws() {
        row.close_attempts("外す操作の成功の応答を受けた");
    }
    row.refresh(now);
}

/// 終端を確かめた行を閉じる。
fn close_row(row: &mut IssuanceRow, evidence: &str, issue: Option<u32>, now: Timestamp) {
    row.close_attempts(evidence);
    if let Some(number) = issue {
        row.issue = Some(number);
        if row.end == Some(super::ledger::RequestEnd::Abandoned) {
            let note =
                format!("採用をやめたあとに Issue #{number} が見つかった（Track は作らない）");
            eprintln!("deck-service: {note}");
            row.note = Some(note);
        }
    }
    row.refresh(now);
}

impl IssuanceState {
    fn open_or_inert(self) -> bool {
        self.open() || self == IssuanceState::RetainedInert
    }
}

pub(super) fn ledger_item(state: &BotState, reference: &str) -> Option<String> {
    state
        .items
        .iter()
        .find(|i| {
            i.kind == ItemKind::Ledger && i.reference == reference && i.status == ItemStatus::Open
        })
        .map(|i| i.id.clone())
}

/// `label_absent` が全条件で成立したとき、同じ元操作の永続除外を `active → retired` にする
/// （履歴は監査用に残し、削除しない）。
fn retire_persistent(state: &mut BotState, reference: &str) {
    let ids: Vec<String> = state
        .items
        .iter()
        .filter(|i| {
            i.kind == ItemKind::PersistentExclusion
                && i.reference == reference
                && i.status != ItemStatus::Resolved
        })
        .map(|i| i.id.clone())
        .collect();
    for id in ids {
        machine::resolve_item(state, &id);
    }
}

#[allow(dead_code)]
fn _scope_type(_: BotScope, _: BotOperation) {}

/// Ready 化の操作 ID に紐づく終端の証拠を取る。記録した repo・PR・head・操作 ID がそろわないときは取らない。
fn mark_ready_operation_evidence(
    port: &dyn super::ports::HandoffPort,
    row: &IssuanceRow,
) -> Result<bool, String> {
    let (Some(repo), Some(pr)) = (row.repo.as_deref(), row.pr) else {
        return Err("Ready 化の対象を確定できない".into());
    };
    let Some(head) = row.head_sha.as_deref().filter(|head| !head.is_empty()) else {
        return Err("記録した head がない".into());
    };
    if row.operation_id.is_empty() {
        return Err("Ready 化の操作 ID がない".into());
    }
    port.mark_ready_operation_settled(repo, pr, head, &row.operation_id)
}

/// `mark_ready` の照合の判定（読み取った結果と、台帳に記録した対象の突き合わせ）。
fn mark_ready_verdict(
    repo: &str,
    pr: u32,
    recorded_head: Option<&str>,
    observed: Result<super::ports::PrReadiness, String>,
    late_writes_excluded: Result<bool, String>,
) -> Verdict {
    let observed = match observed {
        Ok(observed) => observed,
        Err(error) => return Verdict::Unresolved(format!("PR の状態を読めない: {error}")),
    };
    let Some(recorded_head) = recorded_head.filter(|head| !head.is_empty()) else {
        return Verdict::Unresolved("記録した head がなく、Ready 化の対象を照合できない".into());
    };
    if !observed.repo.eq_ignore_ascii_case(repo) || observed.pr != pr {
        return Verdict::Unresolved(
            "読み取った repo・PR が記録した対象と一致しない（確証がない）".into(),
        );
    }
    if observed.head_sha != recorded_head {
        return Verdict::Unresolved(format!(
            "PR の head が記録と違う（記録 {recorded_head}、現在 {}）。別の head の状態では、記録した操作の結果と確かめられない",
            observed.head_sha
        ));
    }
    if observed.draft {
        return Verdict::Unresolved(
            "PR がまだ Draft。Ready 化の送信が遅れて届く可能性を除外できない".into(),
        );
    }
    // Draft でないのは現在値にすぎず、遅れて届く送信がないことの証拠ではない（別の経路で Ready になった
    // 場合もある）。発行の終端、または後続の書込みが起きない証拠がそろうまで、未確定のままにする。
    match late_writes_excluded {
        Ok(true) => Verdict::Absent(
            "記録した repo・PR・head の PR が Draft でなく、元の Ready 化の操作に紐づく終端を確認した".into(),
        ),
        Ok(false) => Verdict::Unresolved(
            "PR は Draft でないが、元の Ready 化の操作が今後作用しないことを確認できない（現在値は完了の証拠ではない）".into(),
        ),
        Err(error) => Verdict::Unresolved(format!("元の Ready 化の操作の終端を確認できない: {error}")),
    }
}

#[cfg(test)]
mod mark_ready_tests {
    use super::*;
    use crate::service::bot_control::ports::PrReadiness;

    fn seen(repo: &str, pr: u32, head: &str, draft: bool) -> Result<PrReadiness, String> {
        Ok(PrReadiness {
            repo: repo.into(),
            pr,
            head_sha: head.into(),
            draft,
        })
    }

    fn closed(v: &Verdict) -> bool {
        matches!(v, Verdict::Absent(_))
    }

    #[test]
    fn only_the_recorded_repo_pr_and_head_without_draft_closes_the_row() {
        let ok = mark_ready_verdict(
            "o/r",
            7,
            Some("aaa"),
            seen("O/R", 7, "aaa", false),
            Ok(true),
        );
        assert!(closed(&ok), "{ok:?}");
    }

    #[test]
    fn a_ready_pr_without_proof_of_no_later_write_stays_unresolved() {
        for late in [Ok(false), Err("unwired".to_string())] {
            let v = mark_ready_verdict("o/r", 7, Some("aaa"), seen("o/r", 7, "aaa", false), late);
            assert!(matches!(v, Verdict::Unresolved(_)), "{v:?}");
        }
    }

    #[test]
    fn everything_else_stays_unresolved() {
        for (label, verdict) in [
            // 別 head で Ready になった：記録を閉じない。
            (
                "別head",
                mark_ready_verdict(
                    "o/r",
                    7,
                    Some("aaa"),
                    seen("o/r", 7, "bbb", false),
                    Ok(true),
                ),
            ),
            (
                "Draft のまま",
                mark_ready_verdict("o/r", 7, Some("aaa"), seen("o/r", 7, "aaa", true), Ok(true)),
            ),
            (
                "別の PR",
                mark_ready_verdict(
                    "o/r",
                    7,
                    Some("aaa"),
                    seen("o/r", 8, "aaa", false),
                    Ok(true),
                ),
            ),
            (
                "別の repo",
                mark_ready_verdict(
                    "o/r",
                    7,
                    Some("aaa"),
                    seen("x/y", 7, "aaa", false),
                    Ok(true),
                ),
            ),
            (
                "記録した head なし",
                mark_ready_verdict("o/r", 7, None, seen("o/r", 7, "aaa", false), Ok(true)),
            ),
            (
                "記録した head が空",
                mark_ready_verdict("o/r", 7, Some(""), seen("o/r", 7, "aaa", false), Ok(true)),
            ),
            (
                "読めない",
                mark_ready_verdict("o/r", 7, Some("aaa"), Err("timeout".into()), Ok(true)),
            ),
        ] {
            assert!(
                matches!(verdict, Verdict::Unresolved(_)),
                "{label}: {verdict:?}"
            );
        }
    }

    use crate::service::bot_control::ledger::{IssuanceKind, IssuanceRow, IssuanceState};
    use crate::service::bot_control::ports::{
        HandoffPort, InertProof, LabelObservation, RunObservation,
    };
    use std::sync::Mutex;

    /// 現在値と「repo・head だけ」の照会は何でも通すが、操作 ID の照会だけを記録する口。
    struct Stub {
        asked: Mutex<Vec<(String, u32, String, String)>>,
        settled: Result<bool, String>,
    }

    impl HandoffPort for Stub {
        fn read_label(&self, _: &str, _: u32, _: &str) -> Result<LabelObservation, String> {
            Err("unused".into())
        }
        fn read_runs(&self, _: &str, _: &str) -> Result<Vec<RunObservation>, String> {
            Err("unused".into())
        }
        fn late_events_excluded(&self, _: &str, _: &str) -> Result<bool, String> {
            // 元の発行を識別しない照会が true でも、Ready 化の確定には使わない。
            Ok(true)
        }
        fn mark_ready_operation_settled(
            &self,
            repo: &str,
            pr: u32,
            head: &str,
            operation_id: &str,
        ) -> Result<bool, String> {
            self.asked
                .lock()
                .unwrap()
                .push((repo.into(), pr, head.into(), operation_id.into()));
            self.settled.clone()
        }
        fn inert_proof(&self, _: &str, _: u32, _: &str) -> Result<InertProof, String> {
            Err("unused".into())
        }
        fn remove_label(&self, _: &str, _: u32, _: &str) -> Result<(), String> {
            Err("unused".into())
        }
        fn run_cancel_is_attempt_scoped(&self, _: &str, _: u64, _: u32) -> Result<bool, String> {
            Err("unused".into())
        }
        fn cancel_run(&self, _: &str, _: u64, _: u32) -> Result<(), String> {
            Err("unused".into())
        }
        fn read_pr_readiness(&self, _: &str, _: u32) -> Result<PrReadiness, String> {
            Err("unused".into())
        }
    }

    fn row(operation_id: &str, head: Option<&str>) -> IssuanceRow {
        IssuanceRow {
            operation_id: operation_id.into(),
            parent_operation_id: None,
            approval_id: None,
            kind: IssuanceKind::MarkReady,
            generation: 1,
            stop_generation: None,
            repo: Some("o/r".into()),
            pr: Some(7),
            head_sha: head.map(Into::into),
            label: None,
            entry_id: None,
            run_id: None,
            run_attempt: None,
            fingerprint: String::new(),
            state: IssuanceState::Unresolved,
            evidence: None,
            note: None,
            operation: None,
            base: None,
            attempts: vec![],
            gone: false,
            follow_up: false,
            request: None,
            marker: None,
            issue: None,
            end: None,
            created_at: deck_api::Timestamp::from_unix_secs(0).unwrap(),
            updated_at: deck_api::Timestamp::from_unix_secs(0).unwrap(),
        }
    }

    #[test]
    fn the_evidence_is_asked_by_the_operation_id_of_the_original_issuance() {
        let port = Stub {
            asked: Mutex::default(),
            settled: Ok(true),
        };
        let evidence = mark_ready_operation_evidence(&port, &row("op-ready-1", Some("aaa")));
        assert_eq!(evidence, Ok(true));
        assert_eq!(
            *port.asked.lock().unwrap(),
            vec![("o/r".into(), 7, "aaa".into(), "op-ready-1".into())]
        );
    }

    #[test]
    fn a_missing_operation_or_head_asks_nothing_and_yields_no_evidence() {
        let port = Stub {
            asked: Mutex::default(),
            settled: Ok(true),
        };
        for r in [row("", Some("aaa")), row("op", None), row("op", Some(""))] {
            assert!(mark_ready_operation_evidence(&port, &r).is_err());
        }
        assert!(port.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn an_operation_that_may_still_act_or_is_unreadable_is_not_settled() {
        for settled in [Ok(false), Err("読めない".to_string())] {
            let port = Stub {
                asked: Mutex::default(),
                settled,
            };
            let evidence = mark_ready_operation_evidence(&port, &row("op", Some("aaa")));
            let v = mark_ready_verdict(
                "o/r",
                7,
                Some("aaa"),
                seen("o/r", 7, "aaa", false),
                evidence,
            );
            assert!(matches!(v, Verdict::Unresolved(_)), "{v:?}");
        }
    }
}
