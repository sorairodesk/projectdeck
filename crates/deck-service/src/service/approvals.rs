//! 版を確かめて答える確認（Codex の、コマンドの実行やファイルの変更の許可の求め。#90）。
//!
//! 開くときに、会話の経路と期限を添えて保存する。Codex へ送るのは、保存先の `resolve_approval` で確定した中身だけ。
//! Claude の確認には保存先の `approvals` の行がなく、ここは通らない。
//!
//! - **送る係。** 確認1つに1本のスレッド（[`Courier`]）。サービスのロックを持たずに待つので、詰まった Codex が、ほかの会話を
//!   待たせない。結果は [`Report`] が必ず1つ置き、次の取り出し（[`Service::review_approvals`]）で保存する。
//! - **許可になるのは、確定した人の答えだけ**（[`Service::answer_approval`]）。期限と後始末が送るのは断りだけ
//!   （[`ApprovalExpiry`] には、許可の形がない）。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::{io, thread};

use deck_agent::{
    AgentRuntime, AnswerCause, AnswerDelivery, ApprovalAnswer, ApprovalAnswerError,
    ApprovalAnswerErrorKind, ApprovalAnswerOutcome, ApprovalExpiry, ApprovalExpiryOutcome,
    ApprovalRecovery, ApprovalSender, ApprovalValidationError, ExecutorRoute, ExpireApprovalError,
    ExpireApprovalErrorKind, ExpiryDeliveryCause, LaunchGeneration,
};
use deck_api::*;
use deck_store::{
    ApprovalEnd, ApprovalEndState, ApprovalHooks, ApprovalMismatch, ApprovalOpening,
    ApprovalRecord, ApprovalResolution, ApprovalWinner, HumanApproval, StoreError, StoreWrite,
};

use super::attention_timeout::after;
use super::decision_packs::DecidedBy;
use super::{
    Inner, MAX_PAGE, Service, api_error, batch, check_answer, conflict, internal, invalid, lock,
};
use crate::Clock;

/// 係が、結果を言わずに終わった。
const SENDER_LOST: &str = "sender_lost";
const CLOSED: &str = "この判断待ちはもう閉じている";

/// 保存先に書けるまで、または Codex に断るまでの覚え。
#[derive(Default)]
pub(super) struct Approvals {
    /// 係が置いた結果。係と分け合う。いちばん内側のロック。
    ended: Arc<Mutex<Vec<Ended>>>,
    /// `runtime` を持つ側だけが使う。いちばん内側のロック。
    desk: Mutex<Desk>,
}

#[derive(Default)]
struct Desk {
    /// 保存できず、まだカードを出せていない確認。
    unopened: Vec<AttentionItem>,
    /// 断るだけで、結果を記録しない要求と、係が何も言わずに終わったら断り直すか。
    refusals: Vec<(ApprovalExpiry, bool)>,
    /// 答えか期限で閉じたか、読めなかった確認。
    unsure: Vec<(AttentionId, ApprovalExpiry)>,
    /// 書けていない、選べる答えの変化。
    unwritten: Vec<NewChoices>,
    /// 書けなかったわけの、前に知らせたもの。同じわけは、もう出さない。
    complained: Option<String>,
}

/// 選べる答えの変化。
struct NewChoices {
    attention: AttentionId,
    generation: String,
    choices: Vec<String>,
}

/// 送り終わった確認。
struct Ended {
    /// 結果を記録する確認。
    attention: Option<AttentionId>,
    end: ApprovalEnd,
    /// 結果を言わずに終わったときの、送り直す断り。
    lost: Option<ApprovalExpiry>,
}

/// 確定の前に起こしておく係。捨てれば、何もせずに終わる。
struct Courier(SyncSender<Box<dyn FnOnce() + Send>>);

impl Courier {
    fn start() -> io::Result<Self> {
        #[cfg(test)]
        if tests::NO_COURIER.get() {
            return Err(io::Error::other("係を起こせない（試験）"));
        }
        let (send, jobs) = sync_channel::<Box<dyn FnOnce() + Send>>(1);
        thread::Builder::new()
            .name("approval".into())
            .spawn(move || {
                if let Ok(job) = jobs.recv() {
                    job();
                }
            })?;
        Ok(Self(send))
    }

    /// `answer` を送る。なければ断る。待たない。
    fn send(self, sender: Box<dyn ApprovalSender>, report: Report, answer: Option<ApprovalAnswer>) {
        // 係がもういなければ、`report` がここで捨てられて、結果を置く。
        drop(self.0.send(Box::new(move || {
            let end = match answer {
                Some(answer) => end_of_answer(sender.answer(answer)),
                None => end_of(sender.expire(report.expiry.clone())),
            };
            report.done(end);
        })));
    }
}

/// 送り終わりの報告。捨てられるときに、必ず1つ結果を置く。
struct Report {
    ended: Arc<Mutex<Vec<Ended>>>,
    /// 結果を記録する確認。
    attention: Option<AttentionId>,
    expiry: ApprovalExpiry,
    /// 人の答えの代わりに断る。断りがどう終わっても、その答えは渡していない。
    withheld: bool,
    /// 何も言わずに終わったら、断り直す。
    again: bool,
    end: Option<ApprovalEnd>,
}

impl Report {
    fn done(mut self, end: ApprovalEnd) {
        self.end = Some(end);
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        // 何も言わずに終わった。要求が残っていれば Codex が待ち続けるので、断り直す（もう送っていれば、何も起きない）。
        let lost = (self.end.is_none() && self.again).then(|| self.expiry.clone());
        let attention = self.attention.take();
        if attention.is_none() && lost.is_none() {
            return;
        }
        let mut end = self.end.take().unwrap_or_else(|| ApprovalEnd {
            state: ApprovalEndState::Unknown,
            reason: Some(SENDER_LOST.into()),
            recovery: recovery_name(ApprovalRecovery::NotNeeded).into(),
        });
        if self.withheld {
            end.state = ApprovalEndState::NotSent;
            end.reason = Some(delivery_reasons::STORE_ERROR.into());
        }
        lock(&self.ended).push(Ended {
            attention,
            end,
            lost,
        });
    }
}

/// 確定の中で、保存先に渡すもの。
struct Settling<'a> {
    clock: &'a dyn Clock,
    /// 人の答えなら、再送の鍵と一緒に残す要求の指紋。
    print: Option<String>,
}

impl ApprovalHooks for Settling<'_> {
    fn now(&mut self) -> Timestamp {
        self.clock.now()
    }

    fn events(&mut self, item: &AttentionItem, _: ApprovalWinner, at: Timestamp) -> Vec<DeckEvent> {
        vec![DeckEvent::TimelineAppended(TimelineEntry {
            rev: Rev(0),
            at,
            kind: TimelineKind::AttentionAnswered,
            summary: format!("回答した: {}", item.ask),
            work: item.work.clone(),
            session: item.session.clone(),
        })]
    }

    fn response(&mut self, item: &AttentionItem) -> Result<String, StoreError> {
        let print = self.print.take();
        let print =
            print.ok_or_else(|| StoreError::Conflict("期限の処理に、返す応答はない".into()))?;
        Service::remembered(print, item).map_err(|error| StoreError::Io(error.to_string()))
    }
}

/// 確認を開けたか。
enum Opening {
    Opened,
    /// 保存できない。次の回にやり直す。
    Later(StoreError),
    /// 待っても開けない。
    Never(String),
}

impl Service {
    /// 見ていた版を確かめない道から答えるのを断る。窓口・おやすみモード・期限の答えが通る。
    pub(super) fn refuse_unchecked_answer(&self, id: &AttentionId) -> Result<(), ApiError> {
        match lock(&self.inner).store.approval(id)? {
            None => Ok(()),
            Some(_) => Err(invalid("この確認には、ここからは答えられない")
                .with_approval_kind(approval_kinds::RESPONSE_NOT_ALLOWED)),
        }
    }

    // ---- 開く・取り下げ ----

    /// 版を確かめる確認の出来事を引き受けたら `true`。引き受けないものは、呼ぶ側が記録する。
    pub(super) fn hear_approval(
        &self,
        inner: &mut Inner,
        now: Timestamp,
        event: &DeckEvent,
    ) -> bool {
        match event {
            DeckEvent::AttentionOpened(item) if is_versioned(item) => {
                self.open_approval(inner, now, bounded(item.clone(), now));
                true
            }
            DeckEvent::AttentionResolved(resolved) => {
                let unopened = {
                    let kept = &mut lock(&self.approvals.desk).unopened;
                    let before = kept.len();
                    kept.retain(|item| item.id != resolved.id);
                    kept.len() < before
                };
                match inner.store.approval(&resolved.id) {
                    // 答えか期限が先に確定していれば、送る前に取り下げが来ることがある。
                    Ok(Some(_)) => inner
                        .store
                        .attention(&resolved.id)
                        .is_ok_and(|item| item.status != AttentionStatus::Open),
                    Ok(None) => unopened,
                    Err(_) => false,
                }
            }
            _ => false,
        }
    }

    /// 確認を開く。保存できなければ覚えておき、期限が来るか、待っても開けなければ、カードを出さずに Codex に断る。
    fn open_approval(&self, inner: &mut Inner, now: Timestamp, item: AttentionItem) {
        let id = item.id.clone();
        let route = ExecutorRoute::CodexAppServer.name();
        let refuse = || self.approvals.refuse(expiry_of(&item, route, now), true);
        match self.save_approval(inner, now, &item) {
            Opening::Opened => {}
            Opening::Later(error) if item.deadline.is_some_and(|deadline| now < deadline) => {
                self.approvals
                    .complain(&format!("確認 {id} を開けない"), &error);
                lock(&self.approvals.desk).unopened.push(item);
            }
            Opening::Later(error) => {
                eprintln!("deck-service: 確認 {id} を開けないまま期限が来たので断る: {error}");
                refuse();
            }
            Opening::Never(why) => {
                eprintln!("deck-service: 確認 {id} を開けないので断る: {why}");
                refuse();
            }
        }
    }

    fn save_approval(&self, inner: &mut Inner, now: Timestamp, item: &AttentionItem) -> Opening {
        // 失敗と返っても、保存は済んでいることがある。
        match self.saved(inner, &item.id, |_| true) {
            Ok(Some(_)) => return Opening::Opened,
            Ok(None) => {}
            Err(error) => return Opening::Later(error),
        }
        // 経路は、予約のときに保存した値を使う（相手の言うことではない）。
        let offer = item.permission.as_ref().and_then(|p| p.approval.as_ref());
        let route = item.session.as_ref().zip(offer);
        let route = route.and_then(|(session, offer)| self.held_route(session, &offer.generation));
        let Some(route) = route else {
            return Opening::Never("今の Codex の確認ではない".into());
        };
        let write = || {
            let events = vec![DeckEvent::AttentionOpened(item.clone())];
            let events = batch(inner, now, events)?;
            let count = events.len();
            let write = StoreWrite {
                approvals: vec![ApprovalOpening {
                    attention: item.id.clone(),
                    route,
                }],
                ..self.decision_write(inner, events, None, None, &HashMap::new())?
            };
            Ok((inner.store.write(now, write)?, count))
        };
        match write() {
            // 保存できていれば、配れなくても開いている。
            Ok((rev, count)) => self.show_saved(inner, &item.id, rev, count),
            Err(StoreError::Conflict(why)) => return Opening::Never(why),
            Err(error) => match self.saved(inner, &item.id, |_| true) {
                Ok(Some(_)) => {}
                _ => return Opening::Later(error),
            },
        }
        Opening::Opened
    }

    /// 確認の行。`done` でなければ `None`。失敗と返った書き込みが済んでいれば、まだ配っていない分も配る。
    fn saved(
        &self,
        inner: &Inner,
        id: &AttentionId,
        done: impl FnOnce(&ApprovalRecord) -> bool,
    ) -> Result<Option<ApprovalRecord>, StoreError> {
        let saved = inner.store.approval(id)?.filter(done);
        if saved.is_some() {
            let rev = inner.store.state()?.rev;
            let unseen = usize::try_from(rev.0 - self.rev().0).unwrap_or(0);
            self.show_saved(inner, id, rev, unseen);
        }
        Ok(saved)
    }

    fn show_saved(&self, inner: &Inner, id: &AttentionId, rev: Rev, count: usize) {
        if let Err(error) = self.publish(inner, rev, count) {
            eprintln!("deck-service: 確認 {id} の変化を配れない: {error}");
        }
    }

    /// 選べる答えが変わった。まだ保存できていない確認なら、覚えている方を直す。
    pub(super) fn hear_choices(
        &self,
        attention: AttentionId,
        generation: LaunchGeneration,
        choices: &[ApprovalChoice],
    ) {
        let new = NewChoices {
            attention,
            generation: generation.to_string(),
            choices: choices.iter().map(|c| c.name().to_string()).collect(),
        };
        {
            let desk = &mut *lock(&self.approvals.desk);
            // 前の変化は、もう古い。
            desk.unwritten.retain(|old| old.attention != new.attention);
            let kept = desk.unopened.iter_mut().find(|a| a.id == new.attention);
            let offer = kept.and_then(|item| item.permission.as_mut()?.approval.as_mut());
            if let Some(offer) = offer {
                offer.choices.clone_from(&new.choices);
            }
        }
        self.write_choices(new);
    }

    /// 開いている確認の、選べる答えを書き直す。書けなければ残し、次の回に書き直す（変化は1回しか知らされない）。
    fn write_choices(&self, new: NewChoices) {
        let NewChoices {
            attention: id,
            generation,
            choices,
        } = &new;
        let mut inner = lock(&self.inner);
        let now = self.clock.now();
        let written = inner
            .store
            .update_approval_choices(now, id, generation, choices);
        match written {
            Ok(Some((rev, count))) => self.show_saved(&inner, id, rev, count),
            // もう閉じたか、前の世代か、変わっていない。
            Ok(None) => {}
            Err(error) => {
                let what = format!("確認 {id} の、選べる答えの変化を書けない");
                self.approvals.complain(&what, &error);
                lock(&self.approvals.desk).unwritten.push(new);
            }
        }
    }

    // ---- 人の答え ----

    /// 利用者の答え。確定してから係に渡し、送り終わりを待たずに返す。確定しなければ、Codex には何も送らない。
    pub(super) fn answer_approval(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &AttentionId,
        row: ApprovalRecord,
        request: AnswerRequest,
    ) -> Result<AttentionItem, ApiError> {
        let print = Self::fingerprint(AttentionRoute::AnswerAttention, &id.0, &request);
        // 再送は、閉じているかより先に見分ける。送り直さずに、今の送達を返す。
        let known: Option<serde_json::Value> =
            Self::replay(&lock(&self.inner), &request.idempotency_key, &print).map_err(
                |error| match error.kind {
                    // 409 は「もう閉じた」と読まれ、端末が答えを捨てる。
                    ApiErrorKind::Conflict => invalid(error.message),
                    _ => error,
                },
            )?;
        if known.is_none() {
            self.decide_approval(runtime, id, row, request, print)
                .map_err(|refused| self.check_closed(runtime, id, refused))?;
        }
        let mut item = lock(&self.inner).store.attention(id)?;
        crate::attention::decorate(&mut item);
        self.mark_explained(std::slice::from_mut(&mut item))?;
        Ok(item)
    }

    fn decide_approval(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &AttentionId,
        row: ApprovalRecord,
        request: AnswerRequest,
        print: String,
    ) -> Result<(), ApiError> {
        let item = lock(&self.inner).store.attention(id).map_err(internal)?;
        if item.status != AttentionStatus::Open {
            return Err(closed(item.status, item.resolution));
        }
        let Some(seen) = request.approval else {
            return Err(not_allowed(
                "この確認は、見ていた内容を添えて答える。アプリを新しくするか、Web の画面で答える。答えなければ、10分で断る",
            ));
        };
        check_answer(&item, &request.answer).map_err(|error| not_allowed(error.message))?;
        if seen.generation != row.generation {
            return Err(mismatched(ApprovalMismatch::Generation));
        }
        if seen.fingerprint != row.fingerprint {
            return Err(mismatched(ApprovalMismatch::Fingerprint));
        }
        let now = self.clock.now();
        let expiry = expiry_of(&item, &row.route, now);
        let expiry = expiry.ok_or_else(|| internal("確認に、会話か期限がない"))?;
        let sender = runtime
            .approval_sender(expiry.route, &expiry.session, expiry.generation)
            .map_err(|kind| match kind {
                ApprovalAnswerErrorKind::WrongRoute => mismatched(ApprovalMismatch::Route),
                _ => later(approval_kinds::STALE_GENERATION),
            })?;
        // 確定した後では、係を起こせないと、答えが届かない。
        let courier = Courier::start().map_err(|error| {
            eprintln!("deck-service: 確認 {id} への答えを送るスレッドを起こせない: {error}");
            later(approval_kinds::VALIDATION_UNAVAILABLE)
        })?;
        let human = HumanApproval {
            route: row.route,
            seen,
            answer: request.answer,
            key: request.idempotency_key,
        };
        let mut answer = answer_of(&human, &expiry, now);
        // この後に「止める」を受けていれば、証票が合わず、許可は出ない。
        let stamp = sender
            .validate(&answer)
            .map_err(|why| self.refused_by_check(runtime, &item, why))?;
        answer.stamp = Some(stamp);
        let by = self.confirm_approval(id, &human, &expiry, print)?;
        let won = by == ApprovalWinner::Human;
        let report = self.approvals.report(Some(id.clone()), expiry);
        courier.send(sender, report, won.then_some(answer));
        match won {
            true => Ok(()),
            false => Err(closed(
                AttentionStatus::Answered,
                Some(AttentionResolution::Expired),
            )),
        }
    }

    /// 答えを確定する。期限のほうが先なら、期限で閉じる。
    fn confirm_approval(
        &self,
        id: &AttentionId,
        human: &HumanApproval,
        expiry: &ApprovalExpiry,
        print: String,
    ) -> Result<ApprovalWinner, ApiError> {
        // 印は、ここで閉じる間だけ。断った後の取り込みまで持つと、Codex の取り下げが、利用者の決めた判断になる。
        let _deciding = self.deciding(id, DecidedBy::User);
        let mut inner = lock(&self.inner);
        let hooks = &mut Settling {
            clock: self.clock.as_ref(),
            print: Some(print),
        };
        let failed = match inner.store.resolve_approval(id, Some(human), hooks) {
            Ok(ApprovalResolution::Decided { by, rev, count, .. }) => {
                self.show_saved(&inner, id, rev, count);
                return Ok(by);
            }
            Ok(ApprovalResolution::Closed { status, resolution }) => {
                return Err(closed(status, resolution));
            }
            Ok(ApprovalResolution::Mismatch(what)) => return Err(mismatched(what)),
            Ok(ApprovalResolution::NotOffered) => return Err(not_offered()),
            Ok(ApprovalResolution::KeyKnown(_)) => {
                return Err(invalid("この idempotency_key は別の要求で使われている"));
            }
            Ok(ApprovalResolution::NotVersioned | ApprovalResolution::TooEarly) => {
                return Err(later(approval_kinds::VALIDATION_UNAVAILABLE));
            }
            Err(error) => internal(error),
        };
        // 失敗と返っても、確定していることがある。放っておくと、だれも送らない。
        match self.saved(&inner, id, is_sending) {
            Ok(Some(row)) if row.choice.is_some() => Ok(ApprovalWinner::Human),
            Ok(Some(_)) => Ok(ApprovalWinner::Deadline),
            Ok(None) => Err(failed),
            Err(_) => {
                self.approvals.doubt(id.clone(), expiry.clone());
                Err(failed)
            }
        }
    }

    /// 保存する前の検査で断られた。待っても通らないものは、ここで閉じる。
    fn refused_by_check(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
        why: ApprovalValidationError,
    ) -> ApiError {
        use ApprovalValidationError as V;
        let gone = match why {
            V::WrongRoute => return mismatched(ApprovalMismatch::Route),
            V::FingerprintMismatch => return mismatched(ApprovalMismatch::Fingerprint),
            V::ResponseNotAllowed => return not_offered(),
            V::StaleGeneration => return later(approval_kinds::STALE_GENERATION),
            V::Unavailable => return later(approval_kinds::VALIDATION_UNAVAILABLE),
            V::DeadlineElapsed => {
                self.expire_approval(runtime, item);
                return later(approval_kinds::VALIDATION_UNAVAILABLE);
            }
            V::RpcBindingMissing => approval_kinds::RPC_BINDING_MISSING,
            V::AlreadyConsumed => approval_kinds::ALREADY_CONSUMED,
        };
        // Codex は、もう待っていない。取り下げの記録を待たずに閉じる。
        let now = self.clock.now();
        let withdrawn = DeckEvent::AttentionResolved(AttentionResolved {
            id: item.id.clone(),
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: now,
            resolution: None,
        });
        let mut inner = lock(&self.inner);
        if let Err(error) = self.record(&mut inner, now, withdrawn) {
            eprintln!(
                "deck-service: 終わった確認 {} を閉じられない: {error}",
                item.id
            );
        }
        match inner.store.attention(&item.id) {
            Ok(item) if item.status != AttentionStatus::Open => {
                conflict(CLOSED).with_approval_kind(gone)
            }
            _ => later(gone),
        }
    }

    /// 断る前に、もう閉じていないかを読み直す。閉じていれば、もう一度答えても通らない。
    fn check_closed(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &AttentionId,
        refused: ApiError,
    ) -> ApiError {
        // 409 は、閉じたと確かめてある。保存先の失敗は、同じ鍵でやり直せば、今の形が返る。
        if matches!(
            refused.kind,
            ApiErrorKind::Conflict | ApiErrorKind::Internal
        ) {
            return refused;
        }
        self.pump_locked(runtime);
        match lock(&self.inner).store.attention(id) {
            Ok(item) if item.status != AttentionStatus::Open => {
                closed(item.status, item.resolution)
            }
            _ => refused,
        }
    }

    // ---- 期限 ----

    /// 期限が来た確認を、断って閉じたと確定してから、Codex に断りを送る。確定できなければ開いたままで、次の整理でやり直す。
    pub(super) fn expire_approval(&self, runtime: &mut dyn AgentRuntime, item: &AttentionItem) {
        let failed = |why: &dyn std::fmt::Display| {
            eprintln!(
                "deck-service: 期限を過ぎた確認 {} を閉じられない: {why}",
                item.id
            );
        };
        // 確定した後では、係を起こせないと、Codex が待ち続ける。
        let courier = match Courier::start() {
            Ok(courier) => courier,
            Err(error) => return failed(&error),
        };
        let expiry = {
            let mut inner = lock(&self.inner);
            let row = match inner.store.approval(&item.id) {
                Ok(Some(row)) => row,
                Ok(None) => return,
                Err(error) => return failed(&error),
            };
            let Some(expiry) = expiry_of(item, &row.route, self.clock.now()) else {
                return failed(&"会話か期限がない");
            };
            let hooks = &mut Settling {
                clock: self.clock.as_ref(),
                print: None,
            };
            match inner.store.resolve_approval(&item.id, None, hooks) {
                Ok(ApprovalResolution::Decided { rev, count, .. }) => {
                    self.show_saved(&inner, &item.id, rev, count);
                }
                // もう閉じているか、期限がまだ来ていない。
                Ok(_) => return,
                Err(error) => {
                    failed(&error);
                    match self.saved(&inner, &item.id, is_sending) {
                        Ok(Some(_)) => {}
                        Ok(None) => return,
                        Err(_) => {
                            return self.approvals.doubt(item.id.clone(), expiry);
                        }
                    }
                }
            }
            expiry
        };
        let report = self.approvals.report(Some(item.id.clone()), expiry);
        self.approvals.refuse_by(runtime, courier, report);
    }

    // ---- 定期の取り出し ----

    /// 送り終わった結果を保存し、開けなかった確認と、確定したか分からない確認を見直し、断るものを断る。
    pub(super) fn review_approvals(&self, runtime: &mut dyn AgentRuntime) {
        self.write_approval_ends();
        let unwritten = std::mem::take(&mut lock(&self.approvals.desk).unwritten);
        for new in unwritten {
            self.write_choices(new);
        }
        let now = self.clock.now();
        let unopened = std::mem::take(&mut lock(&self.approvals.desk).unopened);
        for item in unopened {
            self.open_approval(&mut lock(&self.inner), now, item);
        }
        let unsure = std::mem::take(&mut lock(&self.approvals.desk).unsure);
        for (id, expiry) in unsure {
            let closed = {
                // まだ配っていない分に、利用者の答えがあることがある。
                let _deciding = self.deciding(&id, DecidedBy::User);
                self.saved(&lock(&self.inner), &id, is_sending)
            };
            match closed.map(|row| row.map(|row| (row.choice, Courier::start()))) {
                Ok(None) => {}
                Ok(Some((choice, Ok(courier)))) => {
                    let mut report = self.approvals.report(Some(id), expiry);
                    report.withheld = choice.is_some();
                    self.approvals.refuse_by(runtime, courier, report);
                }
                Ok(Some((_, Err(_)))) | Err(_) => {
                    self.approvals.doubt(id, expiry);
                }
            }
        }
        let refusals = std::mem::take(&mut lock(&self.approvals.desk).refusals);
        for (expiry, again) in refusals {
            match Courier::start() {
                Ok(courier) => {
                    let mut report = self.approvals.report(None, expiry);
                    report.again = again;
                    self.approvals.refuse_by(runtime, courier, report);
                }
                Err(_) => self.approvals.refuse(Some(expiry), again),
            }
        }
        // 書けない物がなくなったら、次に同じわけで書けなかったときに、また知らせる。
        let all_written = lock(&self.approvals.ended).is_empty();
        let desk = &mut lock(&self.approvals.desk);
        if all_written && desk.unopened.is_empty() && desk.unwritten.is_empty() {
            desk.complained = None;
        }
    }

    /// 送り終わった結果を保存する。書けなければ残し、次の回に書き直す。送り直すことはない。
    fn write_approval_ends(&self) {
        let ended = std::mem::take(&mut *lock(&self.approvals.ended));
        for mut done in ended {
            // 断り直すのは1回だけ。
            self.approvals.refuse(done.lost.take(), false);
            let Some(id) = &done.attention else {
                continue;
            };
            let mut inner = lock(&self.inner);
            let now = self.clock.now();
            match inner.store.finish_approval(now, id, &done.end) {
                Ok(Some((rev, count))) => {
                    self.show_saved(&inner, id, rev, count);
                    if let Some(line) = undelivered(&inner, id, now)
                        && let Err(error) = self.record(&mut inner, now, line)
                    {
                        eprintln!(
                            "deck-service: 確認 {id} の答えが届かなかったと残せない: {error}"
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    let what = format!("確認 {id} への答えを渡した結果を書けない");
                    self.approvals.complain(&what, &error);
                    lock(&self.approvals.ended).push(done);
                }
            }
        }
    }

    // ---- 起動 ----

    /// 前の起動で送っている途中だったものを「分からない」にする。送り直さない。待機の起動は書かない。
    pub(super) fn forget_approval_sends(&self) -> Result<(), StoreError> {
        if self.standby {
            return Ok(());
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        // 画面に取り直させるためだけに読む。読めなくても、起動は止めない。
        let closed = inner.store.closed_attention(MAX_PAGE).unwrap_or_default();
        let sending = closed.iter().filter(|item| {
            let offer = item.permission.as_ref().and_then(|p| p.approval.as_ref());
            let delivery = offer.and_then(|offer| offer.delivery.as_ref());
            delivery.is_some_and(|delivery| delivery.state == delivery_states::PENDING)
        });
        let sending: Vec<_> = sending.collect();
        let sessions: HashSet<_> = sending.iter().filter_map(|a| a.session.clone()).collect();
        if inner.store.forget_approval_sends(now)? == 0 {
            return Ok(());
        }
        // つなぎ直した画面が取り直すように、版を進める。
        let shown = inner.store.state()?.sessions.into_iter();
        let shown = shown.filter(|session| sessions.contains(&session.id));
        let shown = shown.map(DeckEvent::SessionUpdated);
        let lines = sending
            .iter()
            .filter_map(|item| undelivered(&inner, &item.id, now));
        let events = shown.chain(lines).collect();
        self.record_all(&mut inner, now, events)
    }
}

impl Approvals {
    /// 記録せずに断る。`again` なら、係が何も言わずに終わったときに断り直す。
    fn refuse(&self, expiry: Option<ApprovalExpiry>, again: bool) {
        let expiry = expiry.map(|expiry| (expiry, again));
        lock(&self.desk).refusals.extend(expiry);
    }

    /// 閉じたか読めなかった確認を覚える。同じ確認を2つ覚えると、見直しが断りを2回送る。
    fn doubt(&self, id: AttentionId, expiry: ApprovalExpiry) {
        let unsure = &mut lock(&self.desk).unsure;
        unsure.retain(|(known, _)| *known != id);
        unsure.push((id, expiry));
    }

    /// 書けない確認が2件以上あっても、見直しのたびに出さないように、わけだけを比べる。出したら `true`。
    fn complain(&self, what: &str, error: &StoreError) -> bool {
        let why = error.to_string();
        let told = &mut lock(&self.desk).complained;
        let new = told.as_ref() != Some(&why);
        if new {
            eprintln!("deck-service: {what}: {why}");
            *told = Some(why);
        }
        new
    }

    /// `attention` があれば、結果を記録する。
    fn report(&self, attention: Option<AttentionId>, expiry: ApprovalExpiry) -> Report {
        // 前に閉じたか読めなかった確認でも、送るのはこの1回。見直しがもう1回送ると、結果が2つになる。
        let sent = |id: &AttentionId| attention.as_ref() == Some(id);
        lock(&self.desk).unsure.retain(|(id, _)| !sent(id));
        Report {
            ended: self.ended.clone(),
            attention,
            expiry,
            withheld: false,
            again: true,
            end: None,
        }
    }

    /// 断りを係に渡す。待たない。
    fn refuse_by(&self, runtime: &mut dyn AgentRuntime, courier: Courier, report: Report) {
        let expiry = &report.expiry;
        match runtime.approval_sender(expiry.route, &expiry.session, expiry.generation) {
            Ok(sender) => courier.send(sender, report, None),
            Err(kind) => report.done(refused_end(same_kind(kind), ApprovalRecovery::NotNeeded)),
        }
    }
}

pub(super) fn is_versioned(item: &AttentionItem) -> bool {
    let permission = item.permission.as_ref();
    permission.is_some_and(|permission| permission.approval.is_some())
}

/// 確定していて、まだ送り終わりを書いていない。
fn is_sending(row: &ApprovalRecord) -> bool {
    row.delivery.as_deref() == Some(delivery_states::PENDING)
}

/// 保存する形にする。期限は、開いてから10分で頭打ちにする。秘密は、保存する前に伏せる（行う中身は Codex が持っていて、
/// 許可のときに Deck から渡すことはない）。
fn bounded(mut item: AttentionItem, now: Timestamp) -> AttentionItem {
    let limit = after(now, PERMISSION_WAIT_SECS);
    item.deadline = [item.deadline, limit].into_iter().flatten().min();
    crate::redact::redact_attention(&mut item);
    item
}

/// `item` への断り。読めない経路と世代は、どの送り口とも合わない値にする（送る前に断られる）。
fn expiry_of(item: &AttentionItem, route: &str, now: Timestamp) -> Option<ApprovalExpiry> {
    let permission = item.permission.as_ref()?;
    let offer = permission.approval.as_ref()?;
    let generation = LaunchGeneration::parse(&offer.generation);
    Some(ApprovalExpiry {
        route: ExecutorRoute::parse(route).unwrap_or(ExecutorRoute::ClaudeCode),
        session: item.session.clone()?,
        generation: generation.unwrap_or(LaunchGeneration(0)),
        request_id: permission.request_id.clone(),
        fingerprint: offer.fingerprint.clone(),
        deadline: item.deadline?,
        expired_at: now,
    })
}

/// `human` を送る形。証票は、検査してから入れる。
fn answer_of(human: &HumanApproval, expiry: &ApprovalExpiry, now: Timestamp) -> ApprovalAnswer {
    ApprovalAnswer {
        route: expiry.route,
        session: expiry.session.clone(),
        generation: expiry.generation,
        request_id: expiry.request_id.clone(),
        fingerprint: human.seen.fingerprint.clone(),
        decided_by: "user".into(),
        decided_at: now,
        choice: human.seen.choice,
        deadline: expiry.deadline,
        stamp: None,
    }
}

/// 届かなかった人の答えを知らせる、全体の流れの1行。届いた答えと、期限で閉じたものは `None`。応答はもう返しているので、
/// 画面を閉じた利用者にも残す。コマンドや相手の文は入れない。
fn undelivered(inner: &Inner, id: &AttentionId, now: Timestamp) -> Option<DeckEvent> {
    let row = inner.store.approval(id).ok()??;
    let allowed = row.choice.as_deref()? == ApprovalChoice::AllowOnce.name();
    let summary = match (row.delivery.as_deref()?, allowed) {
        (delivery_states::NOT_SENT, _)
            if row.reason.as_deref() == Some(delivery_reasons::CANCEL_UNREPRESENTABLE) =>
        {
            return None;
        }
        (delivery_states::NOT_SENT, true) => {
            "Codex の確認に「許可」と答えたが、渡せなかった。この答えでは、何も実行していない"
        }
        (delivery_states::NOT_SENT, false) => {
            "Codex の確認に「拒否」と答えたが、伝えられなかった。許可は送っていない"
        }
        (delivery_states::UNKNOWN, true) => {
            "Codex の確認に「許可」と答えたが、渡ったか分からない。操作が途中まで行われた可能性がある"
        }
        (delivery_states::UNKNOWN, false) => {
            "Codex の確認に「拒否」と答えたが、伝わったか分からない。許可は送っていない"
        }
        _ => return None,
    };
    Some(DeckEvent::TimelineAppended(TimelineEntry {
        rev: Rev(0),
        at: now,
        kind: TimelineKind::MessageSummary,
        summary: summary.into(),
        work: None,
        session: Some(row.session),
    }))
}

// ---- 断り ----

/// もう閉じている。どう閉じたかで、名前を変える。
fn closed(status: AttentionStatus, resolution: Option<AttentionResolution>) -> ApiError {
    let kind = match (status, resolution) {
        (_, Some(AttentionResolution::Expired)) => approval_kinds::DEADLINE_ELAPSED,
        (_, Some(AttentionResolution::Superseded)) => approval_kinds::STALE_GENERATION,
        (AttentionStatus::Answered, None) => approval_kinds::ALREADY_CONSUMED,
        _ => approval_kinds::RPC_BINDING_MISSING,
    };
    conflict(CLOSED).with_approval_kind(kind)
}

/// 今は受けられないが、開いたまま。
fn later(kind: &str) -> ApiError {
    let why = "今は Codex に答えを渡せない。少し待ってから、もう一度答える";
    api_error(ApiErrorKind::NotFetched, why)
        .with_hint(ApiErrorHint::RetryLater)
        .with_approval_kind(kind)
}

fn not_allowed(why: impl Into<String>) -> ApiError {
    invalid(why).with_approval_kind(approval_kinds::RESPONSE_NOT_ALLOWED)
}

fn not_offered() -> ApiError {
    not_allowed("この確認では選べない答え")
}

fn mismatched(what: ApprovalMismatch) -> ApiError {
    let (why, kind) = match what {
        ApprovalMismatch::Route => ("この確認には答えられない", approval_kinds::WRONG_ROUTE),
        ApprovalMismatch::Generation => (
            "見ていた確認を出した Codex は、もう動いていない",
            approval_kinds::STALE_GENERATION,
        ),
        ApprovalMismatch::Fingerprint => (
            "見ていた内容が、今の確認と違う。読み直してから答える",
            approval_kinds::FINGERPRINT_MISMATCH,
        ),
    };
    invalid(why).with_approval_kind(kind)
}

// ---- 送った結果 ----

/// 人の答えの結果を、保存する形にする。
fn end_of_answer(sent: Result<ApprovalAnswerOutcome, ApprovalAnswerError>) -> ApprovalEnd {
    let outcome = match sent {
        Ok(outcome) => outcome,
        Err(error) => return refused_end(same_kind(error.kind), error.recovery),
    };
    let cause = match outcome.cause {
        AnswerCause::None => None,
        AnswerCause::DeadlineAtAssembly => Some(delivery_reasons::DEADLINE_AT_ASSEMBLY),
        AnswerCause::DeadlineAtWriter => Some(delivery_reasons::DEADLINE_AT_WRITER),
        AnswerCause::WriterRejected => Some("writer_rejected"),
        AnswerCause::CancelUnrepresentable => Some(delivery_reasons::CANCEL_UNREPRESENTABLE),
        AnswerCause::DeliveryUncertain => Some("delivery_uncertain"),
        AnswerCause::ScopeRevokedAtAssembly => Some("scope_revoked_at_assembly"),
    };
    ended(outcome.delivery, cause, outcome.recovery)
}

/// 断りの結果を、保存する形にする。
fn end_of(sent: Result<ApprovalExpiryOutcome, ExpireApprovalError>) -> ApprovalEnd {
    let outcome = match sent {
        Ok(outcome) => outcome,
        Err(error) => return refused_end(error.kind, error.recovery),
    };
    let cause = match outcome.cause {
        ExpiryDeliveryCause::None => None,
        ExpiryDeliveryCause::WriterRejected => Some("writer_rejected"),
        ExpiryDeliveryCause::ZeroByteWriteFailure => Some("zero_byte_write_failure"),
        ExpiryDeliveryCause::DeliveryUncertain => Some("delivery_uncertain"),
        ExpiryDeliveryCause::DeclineUnrepresentable => {
            Some(delivery_reasons::DECLINE_UNREPRESENTABLE)
        }
    };
    ended(outcome.approval_delivery, cause, outcome.recovery)
}

fn ended(delivery: AnswerDelivery, cause: Option<&str>, recovery: ApprovalRecovery) -> ApprovalEnd {
    ApprovalEnd {
        state: match delivery {
            AnswerDelivery::Written => ApprovalEndState::Written,
            AnswerDelivery::NotSent => ApprovalEndState::NotSent,
            AnswerDelivery::Unknown => ApprovalEndState::Unknown,
        },
        reason: cause.map(String::from),
        recovery: recovery_name(recovery).into(),
    }
}

/// 送る前に断られた。
fn refused_end(kind: ExpireApprovalErrorKind, recovery: ApprovalRecovery) -> ApprovalEnd {
    use ExpireApprovalErrorKind as K;
    let name = match kind {
        K::RpcBindingMissing => approval_kinds::RPC_BINDING_MISSING,
        K::StaleGeneration => approval_kinds::STALE_GENERATION,
        K::FingerprintMismatch => approval_kinds::FINGERPRINT_MISMATCH,
        K::WrongRoute => approval_kinds::WRONG_ROUTE,
        K::AlreadyConsumed => approval_kinds::ALREADY_CONSUMED,
        K::AdapterFailure => "adapter_failure",
    };
    // 送るのは確定1つに1回なので、ふつうは起きない。だれが何を送ったか分からない。
    let delivery = match kind {
        K::AlreadyConsumed => AnswerDelivery::Unknown,
        _ => AnswerDelivery::NotSent,
    };
    ended(delivery, Some(&format!("entry_error:{name}")), recovery)
}

/// 人の答えと期限の断りは、入口で同じ理由で断られる。
fn same_kind(kind: ApprovalAnswerErrorKind) -> ExpireApprovalErrorKind {
    use ApprovalAnswerErrorKind as A;
    use ExpireApprovalErrorKind as K;
    match kind {
        A::RpcBindingMissing => K::RpcBindingMissing,
        A::StaleGeneration => K::StaleGeneration,
        A::FingerprintMismatch => K::FingerprintMismatch,
        A::WrongRoute => K::WrongRoute,
        A::AlreadyConsumed => K::AlreadyConsumed,
        A::AdapterFailure => K::AdapterFailure,
    }
}

fn recovery_name(recovery: ApprovalRecovery) -> &'static str {
    match recovery {
        ApprovalRecovery::NotNeeded => "not_needed",
        ApprovalRecovery::InterruptRequested => "interrupt_requested",
        ApprovalRecovery::Reaping => "reaping",
        ApprovalRecovery::AlreadyGone => "already_gone",
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use deck_agent::fake::FakeAgentRuntime;
    use deck_store::fake::MemoryStore;

    use super::super::checkpoints::tests::{service, service_over};
    use super::super::executor_guard::tests::started;
    use super::*;
    use crate::SystemClock;

    thread_local! {
        /// 立てている間、このスレッドからは係を起こせない。
        pub(super) static NO_COURIER: Cell<bool> = const { Cell::new(false) };
    }

    /// `session` の `generation` が、`deadline` までに答えてほしいという確認。
    fn asked(session: &SessionId, generation: u128, deadline: Option<Timestamp>) -> AttentionItem {
        serde_json::from_value(serde_json::json!({
            "id": format!("permission:{session}:r"),
            "kind": "permission",
            "status": "open",
            "ask": "commandExecution を許可してよいですか",
            "options": [],
            "multi_select": false,
            "session": session,
            "permission": {
                "request_id": "r",
                "tool_name": "commandExecution",
                "input_preview": "ls",
                "approval": {
                    "generation": LaunchGeneration(generation).to_string(),
                    "fingerprint": "f",
                    "choices": ["allow_once", "deny", "cancel"],
                },
            },
            "created_at": SystemClock.now(),
            "deadline": deadline,
            "on_timeout": "cancel",
        }))
        .unwrap()
    }

    /// 受け取った断りを覚える runtime。
    fn listening() -> (FakeAgentRuntime, Arc<Mutex<Vec<ApprovalExpiry>>>) {
        let refused: Arc<Mutex<Vec<ApprovalExpiry>>> = Arc::default();
        let mut runtime = FakeAgentRuntime::default();
        runtime.refused_approvals = Some(refused.clone());
        (runtime, refused)
    }

    fn open(service: &Service, item: &AttentionItem) {
        service.record_events(&[DeckEvent::AttentionOpened(item.clone())]);
    }

    fn status(service: &Service, item: &AttentionItem) -> Option<AttentionStatus> {
        let found = lock(&service.inner).store.attention(&item.id);
        found.ok().map(|item| item.status)
    }

    /// 係が送り終え、結果が残るまで待つ。
    fn settled(service: &Service, runtime: &mut FakeAgentRuntime, id: &AttentionId) -> String {
        for _ in 0..5_000 {
            service.review_approvals(runtime);
            let row = lock(&service.inner).store.approval(id).unwrap().unwrap();
            if !is_sending(&row) {
                return row.delivery.unwrap();
            }
            thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("送り終わらない");
    }

    /// `n` 件の断りが届くまで待つ。
    fn refused(refused: &Mutex<Vec<ApprovalExpiry>>, n: usize) -> Vec<ApprovalExpiry> {
        for _ in 0..5_000 {
            if lock(refused).len() >= n {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(1));
        }
        let got = lock(refused).clone();
        assert_eq!(got.len(), n, "{got:?}");
        got
    }

    /// 期限は、いつも入れて、開いてから10分より遅くしない。
    #[test]
    fn a_card_never_waits_longer_than_ten_minutes() {
        for (given, kept) in [
            (Some(60), 60..=60),
            (Some(700), 600..=660),
            (None, 600..=660),
        ] {
            let home = tempfile::tempdir().unwrap();
            let service = service(home.path());
            let id = started(&service, home.path());
            let from = SystemClock.now();
            let item = asked(&id, 7, given.and_then(|secs| after(from, secs)));
            open(&service, &item);
            let stored = lock(&service.inner).store.attention(&item.id).unwrap();
            assert!(kept.contains(&from.secs_until(stored.deadline.unwrap())));
            let record = lock(&service.inner).store.approval(&item.id).unwrap();
            assert_eq!(record.unwrap().route, "codex");
        }
    }

    /// 今の世代のものと確かめられない確認と、保存先が受け付けない確認は、開かずに、待たせずに断る。
    #[test]
    fn a_card_that_can_never_open_is_refused_at_once() {
        let home = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let id = started(&service, home.path());
        let other = SessionId("other".into());
        let mut answered = asked(&id, 7, None);
        answered.resolved_at = Some(SystemClock.now());
        let (mut runtime, heard) = listening();
        for (n, item) in [asked(&id, 8, None), asked(&other, 7, None), answered]
            .into_iter()
            .enumerate()
        {
            open(&service, &item);
            assert_eq!(status(&service, &item), None);
            service.review_approvals(&mut runtime);
            let last = refused(&heard, n + 1).pop().unwrap();
            assert_eq!(Some(last.session), item.session);
            assert_eq!(last.route, ExecutorRoute::CodexAppServer);
        }
        service.review_approvals(&mut runtime);
        assert_eq!(lock(&service.approvals.desk).refusals.len(), 0);
    }

    const LESS: [ApprovalChoice; 1] = [ApprovalChoice::Deny];

    /// 今、選べる答え。
    fn offered(service: &Service, item: &AttentionItem) -> Vec<String> {
        let row = lock(&service.inner).store.approval(&item.id).unwrap();
        row.unwrap().choices
    }

    /// 選べる答えの変化は、開いている今の世代の確認にだけ効く。書けなければ、次の回に書き直す。
    #[test]
    fn the_choices_of_an_open_card_follow_codex() {
        let home = tempfile::tempdir().unwrap();
        let store = MemoryStore::default();
        let broken = store.fail_choices.clone();
        let service = service_over(home.path(), Box::new(store));
        let id = started(&service, home.path());
        let item = asked(&id, 7, None);
        open(&service, &item);
        let all = offered(&service, &item);
        // `rev` を進めるのは、会話の行。
        let session = serde_json::from_value(serde_json::json!({
            "id": id, "provider": "codex", "ownership": { "kind": "owned", "data": { "pid": 1 } },
            "state": "working", "freshness": "fresh", "host": "h",
        }));
        service.record_events(&[DeckEvent::SessionUpdated(session.unwrap())]);
        let hear = |generation, choices: &[ApprovalChoice]| {
            service.hear_choices(item.id.clone(), LaunchGeneration(generation), choices);
        };
        let rev = service.rev();
        hear(8, &LESS);
        assert_eq!(
            (offered(&service, &item), service.rev()),
            (all.clone(), rev)
        );
        hear(7, &LESS);
        assert_eq!(offered(&service, &item), ["deny"]);
        assert!(service.rev() > rev, "画面が取り直せない");
        let rev = service.rev();
        hear(7, &LESS);
        assert_eq!(service.rev(), rev);

        // 書けなければ、書けるまで残す。
        broken.store(true, Ordering::SeqCst);
        hear(7, &[ApprovalChoice::AllowOnce, ApprovalChoice::Deny]);
        let mut runtime = FakeAgentRuntime::default();
        service.review_approvals(&mut runtime);
        assert_eq!(offered(&service, &item), ["deny"]);
        broken.store(false, Ordering::SeqCst);
        service.review_approvals(&mut runtime);
        assert_eq!(offered(&service, &item), ["allow_once", "deny"]);
        // 書けなかった前の変化で、後の変化を消さない。
        broken.store(true, Ordering::SeqCst);
        hear(7, &[ApprovalChoice::Cancel]);
        broken.store(false, Ordering::SeqCst);
        hear(7, &[ApprovalChoice::Deny, ApprovalChoice::Cancel]);
        service.review_approvals(&mut runtime);
        let last = ["deny", "cancel"];
        assert_eq!(offered(&service, &item), last);

        // 閉じた後の変化は、使わない。
        let closed = AttentionResolved {
            id: item.id.clone(),
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: SystemClock.now(),
            resolution: None,
        };
        service.record_events(&[DeckEvent::AttentionResolved(closed)]);
        let rev = service.rev();
        hear(7, &LESS);
        assert_eq!(offered(&service, &item), last);
        assert_eq!(service.rev(), rev);
    }

    /// まだ保存できていない確認は、変わった後の選べる答えで開く。
    #[test]
    fn a_card_opens_with_the_choices_it_has_by_then() {
        let home = tempfile::tempdir().unwrap();
        let store = MemoryStore::default();
        let broken = store.fail_attention_opens.clone();
        let service = service_over(home.path(), Box::new(store));
        let id = started(&service, home.path());
        let item = asked(&id, 7, None);
        broken.store(true, Ordering::SeqCst);
        open(&service, &item);
        assert_eq!(status(&service, &item), None);
        service.hear_choices(item.id.clone(), LaunchGeneration(7), &LESS);
        broken.store(false, Ordering::SeqCst);
        service.review_approvals(&mut FakeAgentRuntime::default());
        assert_eq!(status(&service, &item), Some(AttentionStatus::Open));
        assert_eq!(offered(&service, &item), ["deny"]);
    }

    /// カードを出せなかった確認でも、断る係が何も言わずに終わったら、1回だけ断り直す。
    #[test]
    fn a_refusal_that_was_lost_is_sent_once_more() {
        let home = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let id = started(&service, home.path());
        let expiry = expiry_of(
            &asked(&id, 7, Some(SystemClock.now())),
            ExecutorRoute::CodexAppServer.name(),
            SystemClock.now(),
        );
        let expiry = expiry.unwrap();
        let (mut runtime, heard) = listening();
        for again in [true, false] {
            let mut report = service.approvals.report(None, expiry.clone());
            report.again = again;
            drop(report);
            service.write_approval_ends();
            // 断り直す分は、もう断り直さない。
            let left: Vec<bool> = {
                let desk = lock(&service.approvals.desk);
                desk.refusals.iter().map(|(_, again)| *again).collect()
            };
            assert_eq!(left, if again { vec![false] } else { vec![] });
            service.review_approvals(&mut runtime);
            refused(&heard, 1);
        }
    }

    /// 書けない確認が2件あっても、同じわけは繰り返さない。
    #[test]
    fn the_same_failure_is_not_said_again_for_another_card() {
        let approvals = Approvals::default();
        let error = StoreError::Io("いっぱい".into());
        assert!(approvals.complain("a", &error));
        assert!(!approvals.complain("b", &error));
        assert!(!approvals.complain("a", &error));
        assert!(approvals.complain("a", &StoreError::Io("別".into())));
    }

    /// 書けない物が残っていなければ、次の失敗は、同じわけでもまた知らせる。
    #[test]
    fn the_same_failure_is_said_again_after_it_was_over() {
        let home = tempfile::tempdir().unwrap();
        let (service, fail) = failing(home.path(), |store| &store.fail_approval_reads);
        let id = started(&service, home.path());
        let mut runtime = FakeAgentRuntime::default();
        let said = || lock(&service.approvals.desk).complained.is_some();
        for _ in 0..2 {
            fail.store(true, Ordering::SeqCst);
            open(&service, &asked(&id, 7, None));
            service.review_approvals(&mut runtime);
            assert!(said());
            fail.store(false, Ordering::SeqCst);
            service.review_approvals(&mut runtime);
            assert!(!said());
        }
    }

    /// 保存先と、そこで起こす失敗。
    fn failing(
        home: &Path,
        flag: fn(&MemoryStore) -> &Arc<AtomicBool>,
    ) -> (Service, Arc<AtomicBool>) {
        let store = MemoryStore::default();
        let fail = flag(&store).clone();
        (service_over(home, Box::new(store)), fail)
    }

    /// 保存できていれば、配れなくても、失敗と返っても、カードは開いている。断らない。期限が来れば断れる。
    #[test]
    fn a_saved_card_stays_open_when_only_showing_it_failed() {
        for flag in [
            (|store| &store.fail_event_reads) as fn(&MemoryStore) -> &Arc<AtomicBool>,
            |store| &store.fail_after_approval,
        ] {
            let home = tempfile::tempdir().unwrap();
            let (service, fail) = failing(home.path(), flag);
            let id = started(&service, home.path());
            let item = asked(&id, 7, Some(SystemClock.now()));
            let (mut runtime, heard) = listening();
            fail.store(true, Ordering::SeqCst);
            open(&service, &item);
            fail.store(false, Ordering::SeqCst);
            {
                let desk = lock(&service.approvals.desk);
                assert!(desk.unopened.is_empty() && desk.refusals.is_empty());
            }
            for _ in 0..2 {
                service.review_approvals(&mut runtime);
            }
            assert_eq!(status(&service, &item), Some(AttentionStatus::Open));
            assert!(refused(&heard, 0).is_empty());
            service.expire_attention(&mut runtime);
            assert_eq!(settled(&service, &mut runtime, &item.id), "written");
            refused(&heard, 1);
        }
    }

    /// 期限で閉じたのに失敗と返ったら、閉じた知らせを配り、断りも送る。
    #[test]
    fn a_deadline_that_was_saved_is_carried_out_even_when_it_failed() {
        let home = tempfile::tempdir().unwrap();
        let (service, fail) = failing(home.path(), |store| &store.fail_after_approval);
        let id = started(&service, home.path());
        let item = asked(&id, 7, Some(SystemClock.now()));
        let (mut runtime, heard) = listening();
        open(&service, &item);
        let mut live = service.live.subscribe();
        fail.store(true, Ordering::SeqCst);
        service.expire_attention(&mut runtime);
        fail.store(false, Ordering::SeqCst);
        assert_eq!(settled(&service, &mut runtime, &item.id), "written");
        refused(&heard, 1);
        let closed = std::iter::from_fn(|| live.try_recv().ok());
        let closed = closed.filter(|e| matches!(e.event, DeckEvent::AttentionResolved(_)));
        assert_eq!(closed.count(), 1);
    }

    /// 期限で閉じたか読めない間は待ち、読めたら断る。閉じていなければ、次の整理に任せる。
    #[test]
    fn an_unreadable_deadline_is_settled_later() {
        for closed in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let (service, fail) = failing(home.path(), |store| &store.fail_approval_reads);
            let id = started(&service, home.path());
            let item = asked(&id, 7, Some(SystemClock.now()));
            let (mut runtime, heard) = listening();
            open(&service, &item);
            if closed {
                let hooks = &mut Settling {
                    clock: &SystemClock,
                    print: None,
                };
                let store = &mut lock(&service.inner).store;
                store.resolve_approval(&item.id, None, hooks).unwrap();
            }
            let expiry = expiry_of(&item, "codex", SystemClock.now()).unwrap();
            // 2回続けて読めなくても、断りは1回。
            service.approvals.doubt(item.id.clone(), expiry.clone());
            service.approvals.doubt(item.id.clone(), expiry);
            fail.store(true, Ordering::SeqCst);
            service.review_approvals(&mut runtime);
            assert_eq!(lock(&service.approvals.desk).unsure.len(), 1);
            fail.store(false, Ordering::SeqCst);
            service.review_approvals(&mut runtime);
            assert!(lock(&service.approvals.desk).unsure.is_empty());
            refused(&heard, usize::from(closed));
            if closed {
                assert_eq!(settled(&service, &mut runtime, &item.id), "written");
            } else {
                assert_eq!(status(&service, &item), Some(AttentionStatus::Open));
            }
        }
    }

    /// もう閉じた確認への取り下げは引き受けて、記録しない（記録しようとすると、失敗としてログに残る）。
    #[test]
    fn a_withdrawal_of_a_closed_card_is_passed_over() {
        let home = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let id = started(&service, home.path());
        let item = asked(&id, 7, Some(SystemClock.now()));
        let (mut runtime, _) = listening();
        open(&service, &item);
        let withdrawn = DeckEvent::AttentionResolved(AttentionResolved {
            id: item.id.clone(),
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: SystemClock.now(),
            resolution: None,
        });
        let heard = |service: &Service| {
            service.hear_approval(&mut lock(&service.inner), SystemClock.now(), &withdrawn)
        };
        assert!(!heard(&service), "開いている間は、記録する");
        service.expire_attention(&mut runtime);
        assert!(heard(&service));
    }

    // ---- 利用者の答え ----

    fn allowed(item: &AttentionItem) -> AnswerRequest {
        let answer = AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        });
        item.answer_request(answer, IdempotencyKey("k".into()))
            .unwrap()
    }

    fn answer(
        service: &Service,
        runtime: &mut FakeAgentRuntime,
        item: &AttentionItem,
    ) -> Result<AttentionItem, ApiError> {
        let row = lock(&service.inner).store.approval(&item.id).unwrap();
        service.answer_approval(runtime, &item.id, row.unwrap(), allowed(item))
    }

    fn packs(home: &Path) -> usize {
        let text = std::fs::read_to_string(home.join("decision-packs.jsonl"));
        let text = text.unwrap_or_default();
        let by_user = text
            .lines()
            .filter(|line| line.contains(r#""decided_by":"user""#));
        by_user.count()
    }

    /// 係を起こせないか、確定を保存できなければ、何も残さず、何も送らない。同じ鍵でやり直せる。
    #[test]
    fn an_answer_that_could_not_be_settled_leaves_nothing() {
        for no_courier in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let (service, full) = failing(home.path(), |store| &store.fail_keyed_writes);
            let id = started(&service, home.path());
            let item = asked(&id, 7, None);
            let (mut runtime, heard) = listening();
            open(&service, &item);
            NO_COURIER.set(no_courier);
            full.store(!no_courier, Ordering::SeqCst);
            let error = answer(&service, &mut runtime, &item).unwrap_err();
            NO_COURIER.set(false);
            full.store(false, Ordering::SeqCst);
            match no_courier {
                true => {
                    assert_eq!(error.kind, ApiErrorKind::NotFetched);
                    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater));
                    let kind = error.approval_kind.as_deref();
                    assert_eq!(kind, Some(approval_kinds::VALIDATION_UNAVAILABLE));
                }
                false => assert_eq!(error.kind, ApiErrorKind::Internal),
            }
            assert_eq!(status(&service, &item), Some(AttentionStatus::Open));
            service.review_approvals(&mut runtime);
            assert!(lock(&runtime.answered_approvals).is_empty());
            assert_eq!(packs(home.path()), 0);
            answer(&service, &mut runtime, &item).unwrap();
            assert_eq!(settled(&service, &mut runtime, &item.id), "written");
            assert_eq!(lock(&runtime.answered_approvals).len(), 1);
            assert_eq!(packs(home.path()), 1);
            refused(&heard, 0);
        }
    }

    /// 確定していれば、失敗と返っても、配れなくても、1回だけ送る。
    #[test]
    fn a_settled_answer_is_sent_even_when_something_else_failed() {
        for flag in [
            (|store| &store.fail_after_approval) as fn(&MemoryStore) -> &Arc<AtomicBool>,
            |store| &store.fail_event_reads,
        ] {
            let home = tempfile::tempdir().unwrap();
            let (service, fail) = failing(home.path(), flag);
            let id = started(&service, home.path());
            let item = asked(&id, 7, None);
            let (mut runtime, heard) = listening();
            open(&service, &item);
            fail.store(true, Ordering::SeqCst);
            let closed = answer(&service, &mut runtime, &item).unwrap();
            fail.store(false, Ordering::SeqCst);
            assert_eq!(closed.status, AttentionStatus::Answered);
            assert_eq!(settled(&service, &mut runtime, &item.id), "written");
            let sent = lock(&runtime.answered_approvals).clone();
            let [sent] = &sent[..] else {
                panic!("{sent:?}")
            };
            assert_eq!(sent.choice, ApprovalChoice::AllowOnce);
            assert_eq!(Some(sent.deadline), closed.deadline);
            assert!(sent.stamp.is_some());
            refused(&heard, 0);
        }
    }

    /// 前の答えを保存できたか読めないまま、答え直しが確定したら、見直しは何も送らない。
    #[test]
    fn an_answer_given_again_is_sent_only_once() {
        let home = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let id = started(&service, home.path());
        let item = asked(&id, 7, None);
        let (mut runtime, heard) = listening();
        open(&service, &item);
        let item = lock(&service.inner).store.attention(&item.id).unwrap();
        let expiry = expiry_of(&item, "codex", SystemClock.now()).unwrap();
        let unsure = (item.id.clone(), expiry);
        lock(&service.approvals.desk).unsure.push(unsure);
        answer(&service, &mut runtime, &item).unwrap();
        assert_eq!(settled(&service, &mut runtime, &item.id), "written");
        assert_eq!(lock(&runtime.answered_approvals).len(), 1);
        refused(&heard, 0);
    }

    /// 期限で閉じたのに失敗と返っても、許可は送らずに断る。
    #[test]
    fn an_allow_that_lost_to_the_deadline_is_refused_even_when_saving_failed() {
        let home = tempfile::tempdir().unwrap();
        let (service, fail) = failing(home.path(), |store| &store.fail_after_approval);
        let id = started(&service, home.path());
        let item = asked(&id, 7, Some(SystemClock.now()));
        let (mut runtime, heard) = listening();
        open(&service, &item);
        fail.store(true, Ordering::SeqCst);
        let error = answer(&service, &mut runtime, &item).unwrap_err();
        fail.store(false, Ordering::SeqCst);
        let kind = error.approval_kind.as_deref();
        assert_eq!(kind, Some(approval_kinds::DEADLINE_ELAPSED));
        assert_eq!(settled(&service, &mut runtime, &item.id), "written");
        refused(&heard, 1);
        assert!(lock(&runtime.answered_approvals).is_empty());
        assert_eq!(packs(home.path()), 0);
    }

    /// 確定したかを読めなければ、許可は送らず、読めたときに断って、渡していないと残す。
    #[test]
    fn an_unreadable_answer_is_refused_later() {
        let home = tempfile::tempdir().unwrap();
        let store = MemoryStore::default();
        let fails = [
            store.fail_after_approval.clone(),
            store.fail_approval_reads.clone(),
        ];
        let set = |on| {
            fails
                .iter()
                .for_each(|fail| fail.store(on, Ordering::SeqCst))
        };
        let service = service_over(home.path(), Box::new(store));
        let id = started(&service, home.path());
        let item = asked(&id, 7, None);
        let (mut runtime, heard) = listening();
        open(&service, &item);
        let item = lock(&service.inner).store.attention(&item.id).unwrap();
        let expiry = expiry_of(&item, "codex", SystemClock.now()).unwrap();
        let AnswerRequest {
            answer,
            idempotency_key,
            approval,
        } = allowed(&item);
        let human = HumanApproval {
            route: "codex".into(),
            seen: approval.unwrap(),
            answer,
            key: idempotency_key,
        };
        set(true);
        let confirmed = service.confirm_approval(&item.id, &human, &expiry, "p".into());
        assert_eq!(confirmed.unwrap_err().kind, ApiErrorKind::Internal);
        service.review_approvals(&mut runtime);
        set(false);
        assert_eq!(settled(&service, &mut runtime, &item.id), "not_sent");
        refused(&heard, 1);
        assert!(lock(&runtime.answered_approvals).is_empty());
        let row = lock(&service.inner).store.approval(&item.id).unwrap();
        assert_eq!(row.unwrap().reason.as_deref(), Some("store_error"));
        assert_eq!(packs(home.path()), 1);
        let told = undelivered(&lock(&service.inner), &item.id, SystemClock.now());
        assert!(told.is_some());
        // 閉じたと分かっても、保存先の失敗のまま返す。同じ鍵の再送で、今の形が返る。
        let failed = service.check_closed(&mut runtime, &item.id, internal("x"));
        assert_eq!(failed.kind, ApiErrorKind::Internal);
    }

    /// 送った結果は、決まった名前で残す。
    #[test]
    fn every_result_of_an_answer_has_a_name() {
        use AnswerCause as C;
        use AnswerDelivery as D;
        use ApprovalEndState as S;
        let recovery = ApprovalRecovery::Reaping;
        for (delivery, cause, state, name) in [
            (D::Written, C::None, S::Written, None),
            (
                D::NotSent,
                C::DeadlineAtAssembly,
                S::NotSent,
                Some("deadline_at_assembly"),
            ),
            (
                D::NotSent,
                C::DeadlineAtWriter,
                S::NotSent,
                Some("deadline_at_writer"),
            ),
            (
                D::NotSent,
                C::WriterRejected,
                S::NotSent,
                Some("writer_rejected"),
            ),
            (
                D::NotSent,
                C::CancelUnrepresentable,
                S::NotSent,
                Some("cancel_unrepresentable"),
            ),
            (
                D::NotSent,
                C::ScopeRevokedAtAssembly,
                S::NotSent,
                Some("scope_revoked_at_assembly"),
            ),
            (
                D::Unknown,
                C::DeliveryUncertain,
                S::Unknown,
                Some("delivery_uncertain"),
            ),
        ] {
            let outcome = ApprovalAnswerOutcome {
                delivery,
                cause,
                recovery,
            };
            let end = end_of_answer(Ok(outcome));
            assert_eq!((end.state, end.reason.as_deref()), (state, name));
            assert_eq!(end.recovery, "reaping");
        }
        for (kind, state, name) in [
            (
                ApprovalAnswerErrorKind::AlreadyConsumed,
                S::Unknown,
                "entry_error:already_consumed",
            ),
            (
                ApprovalAnswerErrorKind::AdapterFailure,
                S::NotSent,
                "entry_error:adapter_failure",
            ),
        ] {
            let end = end_of_answer(Err(ApprovalAnswerError { kind, recovery }));
            assert_eq!((end.state, end.reason.as_deref()), (state, Some(name)));
        }
    }
}
