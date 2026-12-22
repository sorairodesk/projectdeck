//! 送る欄の順番待ち。
//!
//! 相手（作業のセッションか統括 dot）が作業中・順番待ち・判断待ちのときに送った発言は、CLI に
//! 渡さず保存先（[`deck_store::SendQueueStore`]）にためる。ためた発言が残っている相手に送った発言も、
//! 追い越さないように後ろに並べる。定期の取り出し（[`Service::pump_runtime`]）でセッションの状態が
//! 変わったときと、dot の定期整理のあとで、ターンが終わった相手に古い順に1つずつ渡す。渡したら
//! 保存先から消す。
//!
//! 渡す前なら、書き直しと取り消しができる。どちらも `runtime` のロックを取るので、渡す処理と
//! 重ならない（書き直したものを渡すか、渡したあとで `not_found` になるかのどちらか）。
//!
//! 渡すと、発言の出来事を配信したあとで保存先から消す。出来事を見てすぐ取り直した画面に渡し終えた発言を
//! 返さないように、一覧の取得は、渡し始めから消し終わりまで持つ [`QueueRetry::delivery`] を待つ。
//! `runtime` のロックは起動の処理（`git fetch` など）のあいだも持たれるので、一覧の取得には使わない。
//! ロックは `runtime` → `delivery` → `inner` の順に取る。

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use deck_agent::{AgentRuntime, StartedBy};
use deck_api::*;
use deck_store::{QueueTarget, QueuedRecord};

use super::{Service, invalid, is_ended, lock, new_id, not_found};

/// 渡せなかった相手に、次に渡そうとするまでの秒数。
const RETRY_SECS: i64 = 30;

/// 送り先がターンを処理しているか、権限の確認・回答・起こす順番を待っている。
pub(super) fn session_busy(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Queued
            | SessionState::Working
            | SessionState::WaitingPermission
            | SessionState::WaitingInput
    )
}

/// 順番待ちを渡す側の状態。
#[derive(Default)]
pub(crate) struct QueueRetry {
    /// 渡せなかった相手と、次に渡そうとする時刻。
    next: HashMap<QueueTarget, Timestamp>,
    /// 発言を渡してから、保存先から消すまで持つ。
    delivery: Arc<Mutex<()>>,
}

fn view(record: QueuedRecord) -> QueuedMessage {
    QueuedMessage {
        id: record.id,
        text: record.text,
        queued_at: record.queued_at,
    }
}

impl Service {
    /// 送り先に、まだ渡していない発言が残っているか。
    pub(crate) fn has_queued(&self, target: &QueueTarget) -> Result<bool, ApiError> {
        Ok(!lock(&self.inner).store.queued_messages(target)?.is_empty())
    }

    /// 発言を順番待ちの最後に足す。
    pub(crate) fn enqueue_message(
        &self,
        target: QueueTarget,
        text: &str,
        key: &IdempotencyKey,
    ) -> Result<SendOutcome, ApiError> {
        let now = self.clock.now();
        let random = std::hash::RandomState::new().hash_one(&key.0 as &str);
        let record = QueuedRecord {
            id: QueuedMessageId(new_id("qm", now, random)),
            target,
            text: text.to_owned(),
            queued_at: now,
        };
        lock(&self.inner).store.put_queued_message(&record)?;
        Ok(SendOutcome {
            turn_id: None,
            queued: true,
            duplicate: false,
        })
    }

    /// `GET /v2/sessions/{session}/queue`。
    pub fn session_queue(&self, id: &SessionId) -> Result<QueuedMessageList, ApiError> {
        self.find_session(&lock(&self.inner), id)?;
        self.queue_of(&QueueTarget::Session(id.clone()))
    }

    /// `GET /v2/coordinators/{coordinator}/queue`。
    pub fn coordinator_queue(&self, id: &CoordinatorId) -> Result<QueuedMessageList, ApiError> {
        self.coordinator_scope(id)?;
        self.queue_of(&QueueTarget::Coordinator(id.clone()))
    }

    fn delivery(&self) -> Arc<Mutex<()>> {
        lock(&self.queue_retry).delivery.clone()
    }

    fn queue_of(&self, target: &QueueTarget) -> Result<QueuedMessageList, ApiError> {
        let delivery = self.delivery();
        let _delivery = lock(&delivery);
        let records = lock(&self.inner).store.queued_messages(target)?;
        Ok(QueuedMessageList {
            messages: records.into_iter().map(view).collect(),
        })
    }

    /// `PUT /v2/queued-messages/{queued}`。
    pub fn update_queued_message(
        &self,
        id: &QueuedMessageId,
        request: UpdateQueuedMessageRequest,
    ) -> Result<QueuedMessage, ApiError> {
        if request.text.trim().is_empty() {
            return Err(invalid("本文が空。取り消すときは取り消しを使う"));
        }
        // 渡す処理と重ならないように、`runtime` のロックを持つ。
        let _runtime = lock(&self.runtime);
        let mut inner = lock(&self.inner);
        let mut record = inner.store.queued_message(id)?.ok_or_else(|| gone(id))?;
        record.text = request.text;
        inner.store.put_queued_message(&record)?;
        Ok(view(record))
    }

    /// `DELETE /v2/queued-messages/{queued}`。
    pub fn cancel_queued_message(&self, id: &QueuedMessageId) -> Result<QueuedMessage, ApiError> {
        let _runtime = lock(&self.runtime);
        let mut inner = lock(&self.inner);
        let record = inner.store.queued_message(id)?.ok_or_else(|| gone(id))?;
        inner.store.remove_queued_message(id)?;
        self.release_attachments(&record.text);
        Ok(view(record))
    }

    /// 送り先にためた発言を、すべて消す。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn drop_queue(&self, target: &QueueTarget) -> Result<(), ApiError> {
        let mut inner = lock(&self.inner);
        for record in inner.store.queued_messages(target)? {
            inner.store.remove_queued_message(&record.id)?;
            self.release_attachments(&record.text);
        }
        Ok(())
    }

    /// ターンが終わった相手に、ためた発言を1つずつ渡す。`runtime` のロックを持ったまま呼ぶ。
    /// 渡す途中の `pump_locked` からは呼ばない（dot のロックを持ったまま呼ばれる経路があるため）。
    pub(crate) fn deliver_queued(&self, runtime: &mut dyn AgentRuntime) {
        // ドレインの間は渡さない（渡すと新しいターンが始まる）。解けたら、切り替えたあとの版が渡す。
        if self.draining() {
            return;
        }
        // 渡すと出来事を取り出すので、その中から入り直さない。
        if self.delivering.swap(true, Ordering::SeqCst) {
            return;
        }
        // 途中で panic しても、次から渡せるように戻す。
        struct Release<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _release = Release(&self.delivering);
        let targets = lock(&self.inner).store.queue_targets();
        match targets {
            Ok(targets) => {
                for target in targets {
                    self.deliver_next(runtime, &target);
                }
            }
            Err(error) => eprintln!("deck-service: 順番待ちを読めない: {error}"),
        }
    }

    fn deliver_next(&self, runtime: &mut dyn AgentRuntime, target: &QueueTarget) {
        let now = self.clock.now();
        if lock(&self.queue_retry)
            .next
            .get(target)
            .is_some_and(|at| now < *at)
        {
            return;
        }
        // 作業フォルダの worktree をチェックポイントへ戻している間は渡さない（戻し終わったら渡し直す）。
        if let QueueTarget::Session(id) = target
            && self.ensure_not_restoring(id).is_err()
        {
            return;
        }
        // 前の実行のものになったセッションにためた発言は、同じ会話を起こし直してから渡す。
        if let QueueTarget::Session(id) = target
            && self
                .find_session(&lock(&self.inner), id)
                .is_ok_and(|s| s.state == SessionState::Unknown)
            // だれがためた発言かは残っていないので、停止の確認対象に入る側に倒す（#773）。
            && let Err(error) = self.revive_if_unknown(runtime, id, StartedBy::Bot)
        {
            eprintln!(
                "deck-service: 順番待ちの発言の送り先 {id} を再開できない（{RETRY_SECS}秒後にやり直す）: {}",
                error.message
            );
            if let Some(at) = Timestamp::from_unix_secs(now.unix_secs() + RETRY_SECS) {
                lock(&self.queue_retry).next.insert(target.clone(), at);
            }
            return;
        }
        // ロックは `dots` → `inner` の順に取る。
        let ready = match target {
            QueueTarget::Session(id) => self.session_ready(runtime, id),
            QueueTarget::Coordinator(id) => lock(&self.dots)
                .get(id)
                .is_some_and(|entry| entry.ready_for_queue()),
        };
        if !ready {
            return;
        }
        let next = {
            let inner = lock(&self.inner);
            match inner.store.queued_messages(target) {
                Ok(records) => records.into_iter().next(),
                Err(error) => {
                    eprintln!("deck-service: 順番待ちを読めない: {error}");
                    None
                }
            }
        };
        let Some(record) = next else {
            return;
        };
        let delivery = self.delivery();
        let _delivery = lock(&delivery);
        let sent = match target {
            QueueTarget::Session(id) => {
                let sent = runtime.send(id, &record.text).map(|_| ());
                self.pump_locked(runtime);
                sent.map_err(|error| error.to_string())
            }
            QueueTarget::Coordinator(id) => self
                .send_to_dot(runtime, id, &record.text, &[])
                .map(|_| ())
                .map_err(|error| error.message),
        };
        match sent {
            Ok(()) => {
                lock(&self.queue_retry).next.remove(target);
                if let Err(error) = lock(&self.inner).store.remove_queued_message(&record.id) {
                    // 消せなければ、次にもう一度渡してしまう。止める手段がないので記録だけ残す。
                    eprintln!(
                        "deck-service: 渡した発言 {} を順番待ちから消せない: {error}",
                        record.id
                    );
                }
            }
            Err(error) => {
                eprintln!(
                    "deck-service: 順番待ちの発言 {} を渡せない（{RETRY_SECS}秒後にやり直す）: {error}",
                    record.id
                );
                if let Some(at) = Timestamp::from_unix_secs(now.unix_secs() + RETRY_SECS) {
                    lock(&self.queue_retry).next.insert(target.clone(), at);
                }
            }
        }
    }

    /// ターンが終わっていて、この実行のプロセス（止めたものを含む）が持っているセッション。
    /// 持っていないセッション（終わったもの、前の実行のもの）は、保存先を読む前に外す。
    fn session_ready(&self, runtime: &dyn AgentRuntime, id: &SessionId) -> bool {
        if !(runtime.live_sessions().contains(id) || runtime.parked_sessions().contains(id)) {
            return false;
        }
        let Ok(session) = self.find_session(&lock(&self.inner), id) else {
            return false;
        };
        !session_busy(session.state) && !is_ended(session.state)
    }
}

fn gone(id: &QueuedMessageId) -> ApiError {
    let mut error = not_found(id);
    error.message = format!("{id} はもう渡したか、取り消した");
    error
}
