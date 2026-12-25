//! 版を確かめて答える確認（Codex の、コマンドの実行やファイルの変更の許可の求め。#90）。
//!
//! 開くときに、会話の経路と期限を添えて保存する。Codex へ送るのは、保存先の `resolve_approval` で確定した中身だけ。
//! Claude の確認には保存先の `approvals` の行がなく、ここは通らない。
//!
//! - **送る係。** 確認1つに1本のスレッド（[`Courier`]）。サービスのロックを持たずに待つので、詰まった Codex が、ほかの会話を
//!   待たせない。結果は [`Report`] が必ず1つ置き、次の取り出し（[`Service::review_approvals`]）で保存する。
//! - **許可は送らない。** 期限と後始末が送るのは断りだけ（[`ApprovalExpiry`] には、許可の形がない）。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::{io, thread};

use deck_agent::{
    AgentRuntime, AnswerDelivery, ApprovalAnswerErrorKind, ApprovalExpiry, ApprovalExpiryOutcome,
    ApprovalRecovery, ExecutorRoute, ExpireApprovalError, ExpireApprovalErrorKind,
    ExpiryDeliveryCause, LaunchGeneration,
};
use deck_api::*;
use deck_store::{
    ApprovalEnd, ApprovalEndState, ApprovalHooks, ApprovalOpening, ApprovalRecord,
    ApprovalResolution, ApprovalWinner, StoreError, StoreWrite,
};

use super::attention_timeout::after;
use super::{Inner, MAX_PAGE, Service, batch, invalid, lock};
use crate::Clock;

/// 係が、結果を言わずに終わった。
const SENDER_LOST: &str = "sender_lost";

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
    /// 断るだけで、結果を記録しない要求。
    refusals: Vec<ApprovalExpiry>,
    /// 期限で閉じたか、読めなかった確認。
    unsure: Vec<(AttentionId, ApprovalExpiry)>,
    /// 書けなかったことを、前に知らせた文。同じ文は、もう出さない。
    complained: Option<String>,
}

/// 送り終わった確認。
struct Ended {
    attention: AttentionId,
    end: ApprovalEnd,
    /// 結果を言わずに終わったときの、送り直す断り。
    lost: Option<ApprovalExpiry>,
}

/// 確定の前に起こしておく係。捨てれば、何もせずに終わる。
struct Courier(SyncSender<Box<dyn FnOnce() + Send>>);

impl Courier {
    fn start() -> io::Result<Self> {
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
}

/// 送り終わりの報告。捨てられるときに、必ず1つ結果を置く。
struct Report {
    ended: Arc<Mutex<Vec<Ended>>>,
    /// 結果を記録する確認。
    attention: Option<AttentionId>,
    expiry: ApprovalExpiry,
    end: Option<ApprovalEnd>,
}

impl Report {
    fn done(mut self, end: ApprovalEnd) {
        self.end = Some(end);
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        let Some(attention) = self.attention.take() else {
            return;
        };
        // 何も言わずに終わった。要求が残っていれば Codex が待ち続けるので、断り直す（もう送っていれば、何も起きない）。
        let lost = self.end.is_none().then(|| self.expiry.clone());
        let end = self.end.take().unwrap_or_else(|| ApprovalEnd {
            state: ApprovalEndState::Unknown,
            reason: Some(SENDER_LOST.into()),
            recovery: recovery_name(ApprovalRecovery::NotNeeded).into(),
        });
        lock(&self.ended).push(Ended {
            attention,
            end,
            lost,
        });
    }
}

/// 期限の確定の中で、保存先に渡すもの。
struct Deadline<'a>(&'a dyn Clock);

impl ApprovalHooks for Deadline<'_> {
    fn now(&mut self) -> Timestamp {
        self.0.now()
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

    fn response(&mut self, _: &AttentionItem) -> Result<String, StoreError> {
        Err(StoreError::Conflict("期限の処理に、返す応答はない".into()))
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
        let refuse = || self.approvals.refuse(expiry_of(&item, route, now));
        match self.save_approval(inner, now, &item) {
            Opening::Opened => {}
            Opening::Later(error) if item.deadline.is_some_and(|deadline| now < deadline) => {
                self.approvals
                    .complain(format!("確認 {id} を開けない: {error}"));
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
            Ok(true) => return Opening::Opened,
            Ok(false) => {}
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
            Err(error) if self.saved(inner, &item.id, |_| true) != Ok(true) => {
                return Opening::Later(error);
            }
            Err(_) => {}
        }
        Opening::Opened
    }

    /// 確認の行があって、`done` か。失敗と返った書き込みが済んでいれば、まだ配っていない分も配る。
    fn saved(
        &self,
        inner: &Inner,
        id: &AttentionId,
        done: impl FnOnce(&ApprovalRecord) -> bool,
    ) -> Result<bool, StoreError> {
        let saved = inner.store.approval(id)?.is_some_and(|row| done(&row));
        if saved {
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
            let hooks = &mut Deadline(self.clock.as_ref());
            match inner.store.resolve_approval(&item.id, None, hooks) {
                Ok(ApprovalResolution::Decided { rev, count, .. }) => {
                    self.show_saved(&inner, &item.id, rev, count);
                }
                // もう閉じているか、期限がまだ来ていない。
                Ok(_) => return,
                Err(error) => {
                    failed(&error);
                    match self.saved(&inner, &item.id, is_sending) {
                        Ok(true) => {}
                        Ok(false) => return,
                        Err(_) => {
                            let unsure = &mut lock(&self.approvals.desk).unsure;
                            return unsure.push((item.id.clone(), expiry));
                        }
                    }
                }
            }
            expiry
        };
        self.approvals
            .send(runtime, courier, Some(item.id.clone()), expiry);
    }

    // ---- 定期の取り出し ----

    /// 送り終わった結果を保存し、開けなかった確認と、確定したか分からない確認を見直し、断るものを断る。
    pub(super) fn review_approvals(&self, runtime: &mut dyn AgentRuntime) {
        self.write_approval_ends();
        let now = self.clock.now();
        let unopened = std::mem::take(&mut lock(&self.approvals.desk).unopened);
        for item in unopened {
            self.open_approval(&mut lock(&self.inner), now, item);
        }
        let unsure = std::mem::take(&mut lock(&self.approvals.desk).unsure);
        for (id, expiry) in unsure {
            let closed = self.saved(&lock(&self.inner), &id, is_sending);
            match closed.map(|closed| closed.then(Courier::start)) {
                Ok(None) => {}
                Ok(Some(Ok(courier))) => self.approvals.send(runtime, courier, Some(id), expiry),
                Ok(Some(Err(_))) | Err(_) => {
                    lock(&self.approvals.desk).unsure.push((id, expiry));
                }
            }
        }
        let refusals = std::mem::take(&mut lock(&self.approvals.desk).refusals);
        for expiry in refusals {
            match Courier::start() {
                Ok(courier) => self.approvals.send(runtime, courier, None, expiry),
                Err(_) => self.approvals.refuse(Some(expiry)),
            }
        }
    }

    /// 送り終わった結果を保存する。書けなければ残し、次の回に書き直す。送り直すことはない。
    fn write_approval_ends(&self) {
        let ended = std::mem::take(&mut *lock(&self.approvals.ended));
        for mut done in ended {
            self.approvals.refuse(done.lost.take());
            let id = &done.attention;
            let mut inner = lock(&self.inner);
            let now = self.clock.now();
            match inner.store.finish_approval(now, id, &done.end) {
                Ok(Some((rev, count))) => self.show_saved(&inner, id, rev, count),
                Ok(None) => {}
                Err(error) => {
                    let why = format!("確認 {id} への答えを渡した結果を書けない: {error}");
                    self.approvals.complain(why);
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
        let sessions: HashSet<_> = sending.filter_map(|item| item.session.clone()).collect();
        if inner.store.forget_approval_sends(now)? == 0 {
            return Ok(());
        }
        // つなぎ直した画面が取り直すように、版を進める。
        let shown = inner.store.state()?.sessions.into_iter();
        let shown = shown.filter(|session| sessions.contains(&session.id));
        let shown = shown.map(DeckEvent::SessionUpdated).collect();
        self.record_all(&mut inner, now, shown)
    }
}

impl Approvals {
    /// 記録せずに断る。
    fn refuse(&self, expiry: Option<ApprovalExpiry>) {
        lock(&self.desk).refusals.extend(expiry);
    }

    fn complain(&self, why: String) {
        let told = &mut lock(&self.desk).complained;
        if told.as_ref() != Some(&why) {
            eprintln!("deck-service: {why}");
            *told = Some(why);
        }
    }

    /// 断りを係に渡す。待たない。`attention` があれば、結果を記録する。
    fn send(
        &self,
        runtime: &mut dyn AgentRuntime,
        courier: Courier,
        attention: Option<AttentionId>,
        expiry: ApprovalExpiry,
    ) {
        let report = Report {
            ended: self.ended.clone(),
            attention,
            expiry,
            end: None,
        };
        let expiry = report.expiry.clone();
        match runtime.approval_sender(expiry.route, &expiry.session, expiry.generation) {
            // 係がもういなければ、`report` がここで捨てられて、結果を置く。
            Ok(sender) => drop(courier.0.send(Box::new(move || {
                report.done(end_of(sender.expire(expiry)));
            }))),
            Err(kind) => {
                let kind = match kind {
                    ApprovalAnswerErrorKind::WrongRoute => ExpireApprovalErrorKind::WrongRoute,
                    _ => ExpireApprovalErrorKind::StaleGeneration,
                };
                report.done(end_of(Err(ExpireApprovalError::not_needed(kind))));
            }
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

/// 断りの結果を、保存する形にする。
fn end_of(sent: Result<ApprovalExpiryOutcome, ExpireApprovalError>) -> ApprovalEnd {
    let (state, reason, recovery) = match sent {
        Ok(outcome) => {
            let state = match outcome.approval_delivery {
                AnswerDelivery::Written => ApprovalEndState::Written,
                AnswerDelivery::NotSent => ApprovalEndState::NotSent,
                AnswerDelivery::Unknown => ApprovalEndState::Unknown,
            };
            let cause = match outcome.cause {
                ExpiryDeliveryCause::None => None,
                ExpiryDeliveryCause::WriterRejected => Some("writer_rejected"),
                ExpiryDeliveryCause::ZeroByteWriteFailure => Some("zero_byte_write_failure"),
                ExpiryDeliveryCause::DeliveryUncertain => Some("delivery_uncertain"),
                ExpiryDeliveryCause::DeclineUnrepresentable => Some("decline_unrepresentable"),
            };
            (state, cause.map(String::from), outcome.recovery)
        }
        Err(error) => {
            use ExpireApprovalErrorKind as K;
            // 送るのは確定1つに1回なので、ふつうは起きない。だれが何を送ったか分からない。
            let state = match error.kind {
                K::AlreadyConsumed => ApprovalEndState::Unknown,
                _ => ApprovalEndState::NotSent,
            };
            let name = match error.kind {
                K::RpcBindingMissing => approval_kinds::RPC_BINDING_MISSING,
                K::StaleGeneration => approval_kinds::STALE_GENERATION,
                K::FingerprintMismatch => approval_kinds::FINGERPRINT_MISMATCH,
                K::WrongRoute => approval_kinds::WRONG_ROUTE,
                K::AlreadyConsumed => approval_kinds::ALREADY_CONSUMED,
                K::AdapterFailure => "adapter_failure",
            };
            (state, Some(format!("entry_error:{name}")), error.recovery)
        }
    };
    ApprovalEnd {
        state,
        reason,
        recovery: recovery_name(recovery).into(),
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
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use deck_agent::fake::FakeAgentRuntime;
    use deck_store::fake::MemoryStore;

    use super::super::checkpoints::tests::{service, service_over};
    use super::super::executor_guard::tests::started;
    use super::*;
    use crate::SystemClock;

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
                let hooks = &mut Deadline(&SystemClock);
                let store = &mut lock(&service.inner).store;
                store.resolve_approval(&item.id, None, hooks).unwrap();
            }
            let expiry = expiry_of(&item, "codex", SystemClock.now()).unwrap();
            let unsure = (item.id.clone(), expiry);
            lock(&service.approvals.desk).unsure.push(unsure);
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
}
