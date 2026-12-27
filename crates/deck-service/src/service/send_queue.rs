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
//!
//! Codex へは、渡す前に印を付け、受け付けの返事が来てから消す（[`super::codex_messages`]、#90）。
//!
//! ロックは `runtime` → `delivery` → 起動の門（#773）→ (`dots`) → `inner` の順に取る。
//!
//! bot の発言は別の表（`bot_outbox`。[`super::bot_send`]）にためる。ここでは2つの表を1つの列として見て
//! （[`next_in`]）、停止中・保護中で渡せないものを飛ばし、後ろの利用者の発言を先に渡す。前の版が足した行は、bot の
//! ものかもしれないとして、bot の発言と同じ確認を通す。

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use deck_agent::{AgentError, AgentRuntime, StartedBy};
use deck_api::*;
use deck_store::{
    BotMessage, BotMessageState, DeckStore, IdempotentResponse, MarkState, MessageMark,
    MessageQueue, MessageRef, QueueRow, QueueTarget, QueuedRecord, Resent, StoreError,
};

use super::attachments::Prepared;
use super::bot_control::gate::BotTarget;
use super::bot_send::is_answer;
use super::{Inner, Service, internal, invalid, is_ended, lock, new_id, not_found};
use crate::coordinator::project_of_dot;

/// 渡せなかった相手に、次に渡そうとするまでの秒数。
const RETRY_SECS: i64 = 30;

/// 届いたか分からない発言の知らせに載せる、発言の頭の文字数。
const HEAD_CHARS: usize = 60;

/// 渡したか分からない bot の発言の記録を残す秒数（30日）。
const UNKNOWN_KEPT_SECS: i64 = 30 * 24 * 60 * 60;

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
    /// Deck の画面を開いている人がためた行。残っている間は、bot の停止中も、その会話を起こして渡す（#1455）。
    /// サービスを起動し直すと忘れる。
    pub(super) by_person: HashSet<QueuedMessageId>,
}

/// まだ渡していない発言として見せる。
fn view(record: QueuedRecord) -> QueuedMessage {
    QueuedMessage {
        id: record.id,
        text: record.text,
        queued_at: record.queued_at,
        state: None,
        reason: None,
    }
}

/// 発言に付いた印（#90）。ふつうは空。
type Marks = HashMap<MessageRef, MessageMark>;

pub(super) fn marks_of<'a>(
    store: &dyn DeckStore,
    targets: impl Iterator<Item = &'a QueueTarget>,
) -> Result<Marks, StoreError> {
    let mut marks = Marks::new();
    for target in targets.collect::<HashSet<_>>() {
        marks.extend(store.message_marks(target)?);
    }
    Ok(marks)
}

pub(super) fn user_ref(record: &QueuedRecord) -> MessageRef {
    MessageRef {
        queue: MessageQueue::User,
        id: record.id.clone(),
    }
}

pub(super) fn bot_ref(bot: &BotMessage) -> MessageRef {
    MessageRef {
        queue: MessageQueue::Bot,
        id: bot.message.id.clone(),
    }
}

/// 渡そうとした発言なら、その状態とわけを添える。
fn with_mark(mut shown: QueuedMessage, mark: Option<&MessageMark>) -> QueuedMessage {
    if let Some(mark) = mark {
        shown.state = Some(mark.state.name().into());
        shown.reason = mark.reason.clone();
    }
    shown
}

/// 自動の片付けで bot の発言を消し、消したものを返す。印のあるもの（渡したかもしれない発言）は残し、どうするかを利用者が
/// 決める（#90）。
pub(super) fn drop_unmarked_bots(
    store: &mut dyn DeckStore,
    mut bots: Vec<BotMessage>,
) -> Result<Vec<BotMessage>, StoreError> {
    if bots.is_empty() {
        return Ok(bots);
    }
    // 消すものがなければ、書き込みを始めない（残した発言があると、配送のたびに呼ばれる）。
    let marks = marks_of(store, bots.iter().map(|bot| &bot.message.target))?;
    let refs = bots.iter().map(bot_ref);
    let refs: Vec<MessageRef> = refs.filter(|id| !marks.contains_key(id)).collect();
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let dropped: HashSet<MessageRef> = store.drop_unmarked(&refs)?.into_iter().collect();
    bots.retain(|bot| dropped.contains(&bot_ref(bot)));
    Ok(bots)
}

/// 次に渡すもの。
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Next {
    /// 利用者の発言。
    User(QueuedRecord),
    /// 前の版が足した行。bot のものかもしれない。
    Old(QueuedRecord),
    /// bot の発言。
    Bot(BotMessage),
}

/// 2つの表を1つの列として見て、今渡せる先頭を選ぶ。
///
/// - bot の発言は、登録したときまでに足された（`after_seq` 以下の）発言が残っていない間だけ渡せる。
/// - 利用者の発言は、それより前に足された bot の発言のうち、今渡せるものがなければ渡せる。
/// - bot の発言どうしは番号の順。`Sending`・`Unknown` は記録なので、渡さず、後ろも妨げない。
/// - 渡せない bot の発言と、渡せない前の版の行（`old_allowed` が偽）は飛ばし、先客に数えない。bot の利用枠が切れて
///   いて渡せないもの（#1603）も同じで、後ろの利用者の発言が先に渡る。
fn next_in(
    rows: &[QueueRow],
    bots: &[BotMessage],
    old_allowed: bool,
    allowed: &dyn Fn(&BotMessage) -> bool,
) -> Option<Next> {
    let row = rows.iter().find(|row| row.user || old_allowed);
    let bot = bots
        .iter()
        .filter(|bot| bot.state == BotMessageState::Waiting)
        .find(|bot| allowed(bot));
    match (row, bot) {
        (Some(row), Some(bot)) if row.seq > bot.after_seq => Some(Next::Bot(bot.clone())),
        (Some(row), _) if row.user => Some(Next::User(row.record.clone())),
        (Some(row), _) => Some(Next::Old(row.record.clone())),
        (None, Some(bot)) => Some(Next::Bot(bot.clone())),
        (None, None) => None,
    }
}

pub(super) fn waiting(bots: Vec<BotMessage>) -> impl Iterator<Item = BotMessage> {
    bots.into_iter()
        .filter(|bot| bot.state == BotMessageState::Waiting)
}

fn bot_view(bot: BotMessage) -> QueuedMessage {
    QueuedMessage {
        id: bot.message.id,
        text: bot.message.text,
        queued_at: bot.message.queued_at,
        state: None,
        reason: None,
    }
}

impl Service {
    /// 送り先に、まだ渡していない発言（渡すのを待っている bot の発言を含む）が残っているか。
    pub(crate) fn has_queued(&self, target: &QueueTarget) -> Result<bool, ApiError> {
        let inner = lock(&self.inner);
        Ok(queued_in(inner.store.as_ref(), target)?)
    }

    /// Codex が受け付けず、利用者が決めるまで残る発言があるか（#90）。
    pub(super) fn has_rejected(&self, target: &QueueTarget) -> Result<bool, StoreError> {
        let marks = lock(&self.inner).store.message_marks(target)?;
        Ok(marks
            .iter()
            .any(|(_, mark)| mark.state == MarkState::Rejected))
    }

    /// 送り先に、今渡せる発言が残っているか。すぐに送れるかはこれで見る（止められた発言だけが残っている、空いた
    /// 相手にはすぐ渡す。#773）。
    pub(crate) fn has_deliverable(&self, target: &QueueTarget) -> Result<bool, ApiError> {
        Ok(self.next_waiting(target)?.is_some())
    }

    /// 次に渡すもの。停止と保護は写しで見るだけなので、渡すときに許可を取り直す。
    pub(super) fn next_waiting(&self, target: &QueueTarget) -> Result<Option<Next>, StoreError> {
        let (rows, bots, codex) = {
            let inner = lock(&self.inner);
            let rows = inner.store.queue_rows(target)?;
            let bots = inner.store.bot_messages_for(target)?;
            let on_codex = |id| {
                let session = self.find_session(&inner, id);
                session.is_ok_and(|session| session.provider == Provider::Codex)
            };
            let waits = !(rows.is_empty() && bots.is_empty());
            let codex = waits && matches!(target, QueueTarget::Session(id) if on_codex(id));
            // 渡そうとした発言がどうなったか決まるまで、後ろのものも渡さない（#90）。
            if codex && !inner.store.message_marks(target)?.is_empty() {
                return Ok(None);
            }
            (rows, bots, codex)
        };
        // 失敗が続いて止めている Track の作業には、bot の発言を解けるまで渡さない（#1052）。
        let stopped = !bots.is_empty()
            && matches!(target, QueueTarget::Session(id) if self.session_stopped(id));
        let limited = matches!(target, QueueTarget::Coordinator(id) if !bots.is_empty() && self.dot_limited(id));
        let mut allowed = Vec::new();
        for bot in &bots {
            if !stopped
                && !limited
                && !self.waits_for_the_project(target, bot)
                && self.bot.gate.allows(&self.bot_row_target(target, bot)?)
            {
                allowed.push(bot.seq);
            }
        }
        // 前の版の行の対象は、送り先から決める。Codex の会話には、前の版の行はない。
        let old = !codex
            && rows.iter().any(|row| !row.user)
            && self.bot.gate.allows(&self.old_row_target(target)?);
        Ok(next_in(&rows, &bots, old, &|bot| {
            allowed.contains(&bot.seq)
        }))
    }

    /// dot 宛てにためた知らせのうち、今渡せるもの（番号の順）と、渡してよいのにまだ順番の来ないものが残るか。
    pub(crate) fn dot_rows_to_send(
        &self,
        target: &QueueTarget,
    ) -> Result<(Vec<BotMessage>, bool), StoreError> {
        let (rows, bots) = {
            let inner = lock(&self.inner);
            (
                inner.store.queue_rows(target)?,
                inner.store.bot_messages_for(target)?,
            )
        };
        let old = self.bot.gate.allows(&self.old_row_target(target)?);
        // 先に足された発言が残っている間は、後ろの知らせを渡さない。
        let first = rows
            .iter()
            .find(|row| row.user || old)
            .map_or(i64::MAX, |row| row.seq);
        let mut ready = Vec::new();
        let mut more = false;
        for bot in waiting(bots) {
            if self.waits_for_the_project(target, &bot)
                || !self.bot.gate.allows(&self.bot_row_target(target, &bot)?)
            {
                continue;
            }
            if bot.after_seq < first {
                ready.push(bot);
            } else {
                more = true;
            }
        }
        Ok((ready, more))
    }

    /// 使っていない企画（設定のファイルから消した企画と、`projects.json` を読めず分からない企画を含む）の dot への知らせか
    /// （#2394）。使う企画に戻るまで渡さない。渡せないものとして飛ばすので、後ろの利用者の発言は先に渡る。利用者の答えは
    /// 待たせない。
    pub(super) fn waits_for_the_project(&self, target: &QueueTarget, bot: &BotMessage) -> bool {
        let QueueTarget::Coordinator(id) = target else {
            return false;
        };
        !is_answer(bot) && project_of_dot(id).is_some_and(|id| self.is_project_idle(&id))
    }

    /// 前の版が足した行の対象。セッションなら送り先の仕事のリポジトリ、dot 宛てなら決まらない（有効な排他が1つ
    /// でもあれば渡さない）。
    pub(crate) fn old_row_target(&self, target: &QueueTarget) -> Result<BotTarget, StoreError> {
        match target {
            QueueTarget::Session(id) => self.bot_target_of(id, &[]),
            QueueTarget::Coordinator(_) => Ok(BotTarget::Unknown),
        }
    }

    /// ためた bot の発言の対象。dot への知らせで対象がないものは、リポジトリに属さない。
    pub(crate) fn bot_row_target(
        &self,
        target: &QueueTarget,
        bot: &BotMessage,
    ) -> Result<BotTarget, StoreError> {
        match target {
            QueueTarget::Session(id) => self.bot_target_of(id, &bot.message.repos),
            QueueTarget::Coordinator(_) => Ok(BotTarget::of(&bot.message.repos)),
        }
    }

    /// 順番待ちの最後に足す行を作る。保存はしない。鍵のある要求では [`Service::once_sending`] に返し、鍵と一緒に
    /// 書く（#804）。
    pub(crate) fn queue_row(
        &self,
        target: QueueTarget,
        text: &str,
        key: &IdempotencyKey,
    ) -> QueuedRecord {
        let now = self.clock.now();
        let random = std::hash::RandomState::new().hash_one(&key.0 as &str);
        QueuedRecord {
            id: QueuedMessageId(new_id("qm", now, random)),
            target,
            text: text.to_owned(),
            queued_at: now,
        }
    }

    /// 順番待ちに足した発言の画像に、保存できたあとで「添えた」印を置く。`kept` は、今足した発言の画像。再送
    /// （`duplicate`）なら、保存と印の間で落ちた分を、発言がまだ残っていれば置き直す。
    pub(crate) fn mark_queued_attachments(
        &self,
        target: &QueueTarget,
        request: &SendRequest,
        kept: Option<Prepared>,
        duplicate: bool,
    ) {
        if let Some(prepared) = &kept {
            self.mark_attachments_sent(prepared);
        }
        if !duplicate || request.attachments.is_empty() {
            return;
        }
        let ids = &request.attachments;
        let carries = |row: &QueuedRecord| ids.iter().all(|id| row.text.contains(&id.0));
        let waiting = lock(&self.inner).store.queued_messages(target);
        if waiting.is_ok_and(|rows| rows.iter().any(carries)) {
            self.mark_attachment_ids(ids);
        }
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
        let messages = list_in(lock(&self.inner).store.as_ref(), target)?;
        let hold = match messages.is_empty() {
            true => None,
            false => self.queue_hold(target)?,
        };
        Ok(QueuedMessageList { messages, hold })
    }

    /// `PUT /v2/queued-messages/{queued}`。`person` は、Deck の画面を開いている人の要求か（#1455）。
    pub fn update_queued_message(
        &self,
        id: &QueuedMessageId,
        request: UpdateQueuedMessageRequest,
        person: bool,
    ) -> Result<QueuedMessage, ApiError> {
        if request.text.trim().is_empty() {
            return Err(invalid("本文が空。取り消すときは取り消しを使う"));
        }
        // 渡す処理と重ならないように、`runtime` のロックを持つ。
        let mut runtime = lock(&self.runtime);
        // 断られた発言は、書き直すと印も外れる。もう一度送るのと同じ確かめをする。
        let rejected = self.mark_of(id)? == Some(MarkState::Rejected);
        if rejected {
            self.pump_locked(runtime.as_mut());
        }
        let mut inner = lock(&self.inner);
        let Some(mut record) = inner.store.queued_message(id)? else {
            let bot = waiting_bot(inner.store.as_ref(), id)?.ok_or_else(|| gone(id))?;
            if rejected {
                self.ensure_mark_may_go(&inner, &bot.message.target)?;
            }
            if !inner.store.edit_bot_message(id, &request.text)? {
                return Err(gone(id));
            }
            if rejected {
                self.mark_lifted(&bot.message.target);
            }
            return Ok(QueuedMessage {
                text: request.text,
                ..bot_view(bot)
            });
        };
        if rejected {
            self.ensure_mark_may_go(&inner, &record.target)?;
        }
        record.text = request.text;
        inner.store.put_queued_message(&record)?;
        drop(inner);
        if rejected {
            self.mark_lifted(&record.target);
        }
        if !person {
            self.drop_person_row(runtime.as_mut(), &record.target, id);
        }
        Ok(view(record))
    }

    /// `DELETE /v2/queued-messages/{queued}`。
    pub fn cancel_queued_message(&self, id: &QueuedMessageId) -> Result<QueuedMessage, ApiError> {
        let mut runtime = lock(&self.runtime);
        let mark = self.mark_of(id)?;
        let mut inner = lock(&self.inner);
        let Some(record) = inner.store.queued_message(id)? else {
            let bot = waiting_bot(inner.store.as_ref(), id)?.ok_or_else(|| gone(id))?;
            inner.store.remove_bot_messages(std::slice::from_ref(id))?;
            if mark.is_some() {
                self.mark_lifted(&bot.message.target);
            }
            return Ok(bot_view(bot));
        };
        inner.store.remove_queued_message(id)?;
        // 届いたか分からない発言は、会話に出ていることがある。添えた画像は残す。
        match mark {
            Some(MarkState::Unknown) => self.mark_delivered_attachments(&record.text),
            _ => self.release_attachments(inner.store.as_ref(), &record.text),
        }
        drop(inner);
        if mark.is_some() {
            self.mark_lifted(&record.target);
        }
        self.drop_person_row(runtime.as_mut(), &record.target, id);
        Ok(view(record))
    }

    /// `POST /v2/queued-messages/{queued}/resend`。受け付けられなかった発言と、届いたか分からない発言の印を外し、順番が
    /// 来れば渡るようにする（#90）。印がなければ、鍵だけを残す。
    pub fn resend_queued_message(
        &self,
        id: &QueuedMessageId,
        request: &ResendQueuedMessageRequest,
    ) -> Result<QueuedMessage, ApiError> {
        let key = &request.idempotency_key;
        let print = format!("resend_queued_message {id}");
        let mut runtime = lock(&self.runtime);
        // 終わったことをまだ取り出していない会話にも、印を外さないように。
        self.pump_locked(runtime.as_mut());
        let mut inner = lock(&self.inner);
        if let Some(response) = Self::replay(&inner, key, &print)? {
            return Ok(response);
        }
        let (message, target, shown) = match inner.store.queued_message(id)? {
            Some(record) => (user_ref(&record), record.target.clone(), view(record)),
            None => {
                let bot = waiting_bot(inner.store.as_ref(), id)?.ok_or_else(|| gone(id))?;
                (bot_ref(&bot), bot.message.target.clone(), bot_view(bot))
            }
        };
        self.ensure_mark_may_go(&inner, &target)?;
        let response = Self::remembered(print, &shown).map_err(internal)?;
        let key = key.clone();
        let resent = inner
            .store
            .resend_message(&message, &IdempotentResponse { key, response })?;
        if resent == Resent::Ready {
            self.mark_lifted(&target);
        }
        Ok(shown)
    }

    /// `target` を止めていた印がなくなった。次の取り出しで先へ進める（#90）。
    fn mark_lifted(&self, target: &QueueTarget) {
        lock(&self.queue_retry).next.remove(target);
        self.queue_dirty.store(true, Ordering::SeqCst);
    }

    /// 発言に付いた印。発言か印がなければ `None`。
    fn mark_of(&self, id: &QueuedMessageId) -> Result<Option<MarkState>, ApiError> {
        let inner = lock(&self.inner);
        let (message, target) = match inner.store.queued_message(id)? {
            Some(record) => (user_ref(&record), record.target),
            None => match waiting_bot(inner.store.as_ref(), id)? {
                Some(bot) => (bot_ref(&bot), bot.message.target),
                None => return Ok(None),
            },
        };
        let marks = marks_of(inner.store.as_ref(), std::iter::once(&target))?;
        Ok(marks.get(&message).map(|mark| mark.state))
    }

    /// 渡す前に終わる Codex の会話への発言は、印を外させない。外すと、届かなかったかもしれないことが消え、bot の発言は
    /// 行ごと片付く。
    fn ensure_mark_may_go(&self, inner: &Inner, target: &QueueTarget) -> Result<(), ApiError> {
        let QueueTarget::Session(id) = target else {
            return Ok(());
        };
        let session = self.find_session(inner, id)?;
        self.ensure_codex_listens(&session)
    }

    /// 送り先にためた発言を、すべて取り消す。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn drop_queue(&self, target: &QueueTarget) -> Result<(), ApiError> {
        self.empty_queue(target, false)
    }

    /// ほかの会話に渡したので、送り先にためた発言をすべて消す。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn clear_queue(&self, target: &QueueTarget) -> Result<(), ApiError> {
        self.empty_queue(target, true)
    }

    /// 送り先にためた発言を、印のあるもの（渡したかもしれない発言。#90）を残して、すべて消す。添えた画像の印は、
    /// `delivered` なら消す前に付け、取り消しなら消したあとに外す。
    fn empty_queue(&self, target: &QueueTarget, delivered: bool) -> Result<(), ApiError> {
        let mut inner = lock(&self.inner);
        // 印を付けるのも `runtime` のロックの中なので、消すまでに変わらない。
        let marks = marks_of(inner.store.as_ref(), std::iter::once(target))?;
        for record in inner.store.queued_messages(target)? {
            let message = user_ref(&record);
            if marks.contains_key(&message) {
                continue;
            }
            if delivered {
                self.mark_delivered_attachments(&record.text);
            }
            // 途中で失敗しても、消した発言の分は済ませておくように、1つずつ消す。
            if inner.store.drop_unmarked(&[message])?.is_empty() {
                continue;
            }
            lock(&self.queue_retry).by_person.remove(&record.id);
            if !delivered {
                self.release_attachments(inner.store.as_ref(), &record.text);
            }
        }
        let bots = waiting(inner.store.bot_messages_for(target)?).collect();
        drop_unmarked_bots(inner.store.as_mut(), bots)?;
        Ok(())
    }

    /// 終わったセッションに、渡すのを待っている bot の発言を消す（もう渡す相手がいない）。PR の知らせは、節目が残って
    /// いれば次の回に知らせ直す（#1706）。利用者の発言と、印のある発言（渡したかもしれない発言。#90）は残す。Codex の会話の
    /// 分は [`Self::settle_ended_codex`] が片付ける。起動時と、配送のたびに見る。止めている途中は呼ばない（閉じただけの
    /// セッションが、終わった記録になっている間があるため）。
    pub(super) fn drop_bot_messages_to_ended(&self) -> Result<(), StoreError> {
        if self.stopping.load(Ordering::SeqCst) {
            return Ok(());
        }
        let (bots, state) = {
            let inner = lock(&self.inner);
            let bots: Vec<BotMessage> = waiting(inner.store.bot_messages()?).collect();
            if bots.is_empty() {
                return Ok(());
            }
            (bots, inner.store.state()?)
        };
        let ended: Vec<BotMessage> = bots
            .into_iter()
            .filter(|bot| match &bot.message.target {
                QueueTarget::Session(id) => {
                    // 次のアカウントの会話に回すのを待っていれば、残った発言もそこへ渡す（`limit_move.rs`）。
                    let mut sessions = state.sessions.iter();
                    let ended = |s: &AgentSession| {
                        &s.id == id && is_ended(s.state) && s.provider != Provider::Codex
                    };
                    sessions.any(ended) && !lock(&self.start_queue).moving(id)
                }
                QueueTarget::Coordinator(_) => false,
            })
            .collect();
        if ended.is_empty() {
            return Ok(());
        }
        let targets = ended.iter().map(|bot| &bot.message.target);
        let marks = marks_of(lock(&self.inner).store.as_ref(), targets)?;
        let ended: Vec<BotMessage> = ended
            .into_iter()
            .filter(|bot| !marks.contains_key(&bot_ref(bot)))
            .collect();
        // 途中で落ちても失わないよう、消す前に、知らせ済みから外す。印のあるものは外さない（外すと、残っている間、同じ
        // 知らせを送り続ける）。
        self.forget_undelivered_notices(&state, ended.iter().map(|bot| &bot.message));
        let dropped = drop_unmarked_bots(lock(&self.inner).store.as_mut(), ended)?;
        if !dropped.is_empty() {
            eprintln!(
                "deck-service: 終わったセッションに渡すのを待っていた bot の発言 {} 件を消した",
                dropped.len()
            );
        }
        Ok(())
    }

    /// 中断した作業の続きを頼む文が、まだ順番を待っていれば消す。利用者が進めたあとに届かないように（#1186）。
    pub(super) fn drop_waiting_resume(&self, session: &SessionId) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        let target = QueueTarget::Session(session.clone());
        let resumes = waiting(inner.store.bot_messages_for(&target)?)
            .filter(|bot| bot.message.text == super::revive::RESUME_TEXT)
            .collect();
        drop_unmarked_bots(inner.store.as_mut(), resumes).map(|_| ())
    }

    /// `session` に渡すのを待っている bot の発言を消し、消した数を返す。利用者の発言と、印のある発言（#90）は残す。
    pub(super) fn drop_waiting_bot_messages(
        &self,
        session: &SessionId,
    ) -> Result<usize, StoreError> {
        let mut inner = lock(&self.inner);
        let target = QueueTarget::Session(session.clone());
        let bots = waiting(inner.store.bot_messages_for(&target)?).collect();
        drop_unmarked_bots(inner.store.as_mut(), bots).map(|dropped| dropped.len())
    }

    /// bot `dot` に渡すのを待っている知らせのうち、`unwanted` のものを消し、消した数を返す。印のあるものは残す（#90）。
    pub(crate) fn drop_dot_notices(
        &self,
        dot: &CoordinatorId,
        unwanted: impl Fn(&BotMessage) -> bool,
    ) -> Result<usize, StoreError> {
        let mut inner = lock(&self.inner);
        let target = QueueTarget::Coordinator(dot.clone());
        let bots = waiting(inner.store.bot_messages_for(&target)?)
            .filter(|bot| unwanted(bot))
            .collect();
        drop_unmarked_bots(inner.store.as_mut(), bots).map(|dropped| dropped.len())
    }

    /// 起動時に、前の実行が渡している途中だった発言を「届いたか分からない」にし、bot の発言の古い記録と、終わった
    /// セッション宛てのものを消す。作業フォルダの守りを見た後に呼ぶ（分かっているわけを先に残すため）。
    pub(super) fn open_bot_outbox(&self) -> Result<(), StoreError> {
        let now = self.clock.now();
        // 待機の起動は写しの上で動くので、前の実行の印に触らない。
        if !self.standby {
            let lost = lock(&self.inner).store.forget_message_sends(now)?;
            if lost > 0 {
                eprintln!(
                    "deck-service: 返事を待っていた発言 {lost} 件は、届いたか分からないので渡し直さない"
                );
            }
        }
        let before = Timestamp::from_unix_secs(now.unix_secs() - UNKNOWN_KEPT_SECS).unwrap_or(now);
        lock(&self.inner).store.settle_bot_messages(before)?;
        let unknown = lock(&self.inner)
            .store
            .bot_messages()?
            .into_iter()
            .filter(|bot| bot.state == BotMessageState::Unknown);
        for bot in unknown {
            eprintln!(
                "deck-service: bot の発言 {} は渡したか分からないので、渡し直さない",
                bot.message.id
            );
        }
        self.drop_bot_messages_to_ended()
    }

    /// ターンが終わった相手に、ためた発言を1つずつ渡す。`runtime` のロックを持ったまま呼ぶ。
    /// 渡す途中の `pump_locked` からは呼ばない（dot のロックを持ったまま呼ばれる経路があるため）。
    pub(crate) fn deliver_queued(&self, runtime: &mut dyn AgentRuntime) {
        // ドレインの間は渡さない（渡すと新しいターンが始まる）。解けたら、切り替えたあとの版が渡す。
        if self.draining() {
            self.forget_room_wait();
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
        // 待つ間に採用を外した作業には、渡さない（#1709）。
        if let Err(error) = self.drop_withdrawn_messages() {
            eprintln!(
                "deck-service: 採用を外した作業への発言を外せないので、今は渡さない: {error}"
            );
            return;
        }
        // 版の切り替えで止めた作業の続きが先。ためた発言があれば、一緒に渡す（#1237）。
        self.continue_paused(runtime);
        if let Err(error) = self.drop_bot_messages_to_ended() {
            eprintln!("deck-service: bot の順番待ちを片付けられない: {error}");
        }
        if let Err(error) = self.settle_ended_codex() {
            eprintln!("deck-service: Codex に渡らなかった bot の発言を片付けられない: {error}");
        }
        let targets = self.waiting_targets();
        match targets {
            Ok(targets) => {
                for target in targets {
                    self.deliver_next(runtime, &target);
                }
            }
            Err(error) => eprintln!("deck-service: 順番待ちを読めない: {error}"),
        }
        // ためた発言が、続きの代わりになる。渡し終えてから見る（#1223）。
        self.resume_limited(runtime);
        self.free_room(runtime);
    }

    /// 渡していない発言のある送り先。
    pub(super) fn waiting_targets(&self) -> Result<Vec<QueueTarget>, StoreError> {
        let inner = lock(&self.inner);
        let mut targets = inner.store.queue_targets()?;
        for bot in waiting(inner.store.bot_messages()?) {
            if !targets.contains(&bot.message.target) {
                targets.push(bot.message.target);
            }
        }
        Ok(targets)
    }

    /// `target` に、今渡せる先頭の発言を1つ渡す。
    pub(super) fn deliver_next(&self, runtime: &mut dyn AgentRuntime, target: &QueueTarget) {
        let now = self.clock.now();
        if lock(&self.queue_retry)
            .next
            .get(target)
            .is_some_and(|at| now < *at)
        {
            return;
        }
        // 統括 dot は、利用者の発言でも、止まっている間は動かさない（#773）。
        if matches!(target, QueueTarget::Coordinator(_)) && !self.bot_running() {
            return;
        }
        // 作業フォルダの worktree をチェックポイントへ戻している間は渡さない（戻し終わったら渡し直す）。
        // 版の切り替えで止めた会話には、続きの知らせと一緒に渡す（`update_pause.rs`）。
        if let QueueTarget::Session(id) = target
            && (self.ensure_not_restoring(id).is_err() || self.awaits_continuation(id))
        {
            return;
        }
        let next = match self.next_waiting(target) {
            Ok(Some(next)) => next,
            Ok(None) => return,
            Err(error) => {
                eprintln!("deck-service: 順番待ちを読めない: {error}");
                return;
            }
        };
        if let QueueTarget::Session(id) = target
            && let Ok(session) = self.owned_session(id)
        {
            if session.provider == Provider::Codex {
                return self.hand_to_codex(runtime, id, next, now);
            }
            // 守られたフォルダのために起こせない会話には、起こす準備も、場所を頼むこともしない（#90）。
            if self.waits_for_folder(runtime, &session) {
                return;
            }
        }
        // 画面の人の発言が列に残っていれば、停止中も起こして、列の順に渡す（#1455）。
        let person = matches!(next, Next::User(_)) && self.person_row_waits(target);
        // 前の実行のものになったセッションにためた発言は、同じ会話を起こし直してから渡す。
        if let QueueTarget::Session(id) = target
            && self
                .find_session(&lock(&self.inner), id)
                .is_ok_and(|s| s.state == SessionState::Unknown)
        {
            // 利用者の発言と分かっているものだけを、手動で起こしたと数える。前の版の行はだれがためたか残って
            // いないので、停止の確認対象に入る側に倒す（#773）。
            let by = match &next {
                Next::User(_) => StartedBy::Manual,
                Next::Old(_) | Next::Bot(_) => StartedBy::Bot,
            };
            if let Err(error) = self.revive_if_unknown(runtime, id, by, person) {
                self.retry_later(
                    target,
                    now,
                    &format!(
                        "順番待ちの発言の送り先 {id} を再開できない: {}",
                        error.message
                    ),
                );
                return;
            }
        }
        // ロックは `dots` → `inner` の順に取る。
        let ready = match target {
            QueueTarget::Session(id) => self.session_ready(runtime, id),
            QueueTarget::Coordinator(id) => lock(&self.dots)
                .get(id)
                .is_some_and(|entry| entry.ready_for_queue()),
        };
        // 前の書き込みが届いたか分からない実行には、もう書かない（#773）。
        let ready = ready
            && !self
                .session_of(target)
                .is_some_and(|session| runtime.write_unknown(&session));
        if !ready {
            // プロセスが止まる前に画面の人がためた発言は、並んだときの印に入っていないことがある（#1455）。
            if let QueueTarget::Session(id) = target
                && person
            {
                runtime.note_person_waits(id, true);
            }
            // 前の実行の会話は、発言なしで起こし直すので、プールからは送るものがないように見える。ここで場所を頼む。
            // プールの中に発言を持つ会話は、プールが自分で場所を空ける（保護中なら空けない）。
            if let QueueTarget::Session(id) = target
                && self
                    .find_session(&lock(&self.inner), id)
                    .is_ok_and(|s| s.state == SessionState::Queued)
                && !runtime.unstarted_sessions().contains(id)
            {
                self.want_room();
            }
            return;
        }
        // 版の切り替えの知らせを添える発言は、枠が空くまで、プールの順番待ちに入れない（#1237）。
        if let QueueTarget::Session(id) = target {
            // 空きを聞くと、会話の記録を読むことがある（`user_run.rs`）。ロックを放してから聞く。
            let noted = lock(&self.dot_workers).paused(id).is_some();
            if noted && !runtime.can_run_now(id) {
                self.want_room();
                return;
            }
        }
        let delivery = self.delivery();
        let _delivery = lock(&delivery);
        match (target, next) {
            (QueueTarget::Session(id), next) => self.hand_next(runtime, id, next, person, now),
            (QueueTarget::Coordinator(id), Next::User(record)) => {
                let sent = self.send_to_dot(runtime, id, &record.text, &[]);
                let handed = match sent {
                    Ok(_) => Handed::Yes,
                    // 失敗の種類は失われているので、書き込みの印で見分ける。渡し直すと2回届き得る。
                    Err(_)
                        if self
                            .session_of(target)
                            .is_some_and(|session| runtime.write_unknown(&session)) =>
                    {
                        Handed::Unknown
                    }
                    Err(error) => Handed::Failed(error.message),
                };
                self.finish_record(target, &record, handed, now);
            }
            (QueueTarget::Coordinator(id), Next::Old(record)) => {
                let handed = self.send_old_to_dot(runtime, id, &record.text);
                self.finish_record(target, &record, handed, now);
            }
            // ためた知らせは、メモリの知らせと一緒に1通にまとめて渡す。
            (QueueTarget::Coordinator(id), Next::Bot(_)) => self.send_dot_results(runtime, id),
        }
    }

    /// ためた発言を、動ける会話に渡して、列から消す。[`QueueRetry::delivery`] を持ったまま呼ぶ。`person` は、画面の人の
    /// 発言が列に残っているか。
    fn hand_next(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        next: Next,
        person: bool,
        now: Timestamp,
    ) {
        let target = &QueueTarget::Session(id.clone());
        match next {
            Next::User(record) => {
                let own = lock(&self.queue_retry).by_person.contains(&record.id);
                let sent = self.send_noting_by(runtime, id, &record.text, |runtime, text| {
                    match (own, person) {
                        (true, _) => runtime.send_by_person(id, text, false),
                        // 後ろの画面の人の発言が取り消されたら、この発言だけでは停止中に起こさない。
                        (false, true) => runtime.send_before_person(id, text),
                        (false, false) => runtime.send(id, text),
                    }
                });
                let sent = sent.map(|_| ());
                // 許可の知らせなら、出来事を取り出す前に、渡したことを覚える（#841）。
                if matches!(sent, Ok(()) | Err(AgentError::DeliveryUnknown)) {
                    self.held_notice_handed(&record.id);
                }
                self.pump_locked(runtime);
                self.finish_record(target, &record, Handed::of(sent), now);
            }
            Next::Old(record) => {
                let handed = self.hand_to_session(runtime, id, &[], &record.text, None);
                self.finish_record(target, &record, handed, now);
            }
            Next::Bot(bot) => {
                let own = &bot.message;
                let handed =
                    self.hand_to_session(runtime, id, &own.repos, &own.text, Some(&own.id));
                self.finish_bot_messages(target, std::slice::from_ref(&own.id), handed, now);
            }
        }
    }

    /// 続きを頼む会話の先頭の発言を、知らせと一緒に渡す（#1237）。
    pub(super) fn hand_with_continuation(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        next: Next,
        person: bool,
    ) {
        let delivery = self.delivery();
        let _delivery = lock(&delivery);
        self.hand_next(runtime, id, next, person, self.clock.now());
    }

    /// 許可を取り、動ける相手に bot のものかもしれない発言を渡す。`mark` は、渡す直前に「渡している」と書く行。
    fn hand_to_session(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        repos: &[RepoRef],
        text: &str,
        mark: Option<&QueuedMessageId>,
    ) -> Handed {
        let target = match self.bot_target_of(id, repos) {
            Ok(target) => target,
            Err(error) => return Handed::Failed(error.to_string()),
        };
        self.bot_boundary("bot_deliver");
        let Some(permit) = self.bot.gate.permit(&target) else {
            return Handed::No;
        };
        // `ProcessPool` の順番待ちには入れない。空くまで、この表で待つ。
        if !runtime.can_run_now(id) {
            // 止めてある会話は、枠が空くまで起こせない。プールに並ばないので、ここで場所を頼む。前のプロセスが
            // 消えるのを待っている会話は、場所を空けても起こせないので頼まない。
            if runtime.parked_sessions().contains(id) && !runtime.unreaped().contains(id) {
                self.want_room();
            }
            return Handed::No;
        }
        if let Some(mark) = mark
            && let Err(error) = lock(&self.inner)
                .store
                .mark_bot_messages(std::slice::from_ref(mark), BotMessageState::Sending)
        {
            return Handed::Failed(format!("渡す印を書けないので渡さない: {error}"));
        }
        let sent = self.bot_deliver(&permit, runtime, id, text);
        drop(permit);
        self.pump_locked(runtime);
        Handed::of(sent.map(|_| ()))
    }

    /// `send_queue` の行の後始末。
    fn finish_record(
        &self,
        target: &QueueTarget,
        record: &QueuedRecord,
        handed: Handed,
        now: Timestamp,
    ) {
        match handed {
            Handed::Yes => {}
            // 届いていれば、渡し直すと同じ発言が2回になる。
            Handed::Unknown => {
                eprintln!(
                    "deck-service: 順番待ちの発言 {} が届いたか分からない（渡し直さない）",
                    record.id
                );
                self.tell_unconfirmed(target, &record.text, now);
            }
            Handed::No => return,
            Handed::Failed(error) => {
                self.retry_later(
                    target,
                    now,
                    &format!("順番待ちの発言 {} を渡せない: {error}", record.id),
                );
                return;
            }
        }
        {
            let mut retry = lock(&self.queue_retry);
            retry.next.remove(target);
            retry.by_person.remove(&record.id);
        }
        // 行を消すと、送り直しでも印を戻せない。消す前に置く（#1566）。
        self.mark_delivered_attachments(&record.text);
        if let Err(error) = lock(&self.inner).store.remove_queued_message(&record.id) {
            // 消せなければ、次にもう一度渡してしまう。止める手段がないので記録だけ残す。
            eprintln!(
                "deck-service: 渡した発言 {} を順番待ちから消せない: {error}",
                record.id
            );
        }
    }

    /// 送り先の、発言を渡したセッション。
    fn session_of(&self, target: &QueueTarget) -> Option<SessionId> {
        match target {
            QueueTarget::Session(id) => Some(id.clone()),
            QueueTarget::Coordinator(id) => lock(&self.dots).get(id)?.session(),
        }
    }

    /// 順番待ちから消す利用者の発言が届いたか分からないことを、全体の流れに1行出す。
    fn tell_unconfirmed(&self, target: &QueueTarget, text: &str, now: Timestamp) {
        let session = self.session_of(target);
        // 途中で切ると秘密の形が分からなくなるので、伏せてから切る。
        let head: String = crate::redact::redacted(text)
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(HEAD_CHARS)
            .collect();
        let event = deck_agent::unconfirmed_delivery(session.as_ref(), Some(&head), now);
        if let Err(error) = self.record(&mut lock(&self.inner), now, event) {
            eprintln!("deck-service: 届いたか分からない発言の知らせを記録できない: {error}");
        }
    }

    /// `bot_outbox` の行の後始末。消せなくても「渡している」の印が残るので、渡し直さない。
    pub(crate) fn finish_bot_messages(
        &self,
        target: &QueueTarget,
        ids: &[QueuedMessageId],
        handed: Handed,
        now: Timestamp,
    ) {
        let written = match &handed {
            Handed::Yes => lock(&self.inner).store.remove_bot_messages(ids),
            Handed::Unknown => {
                eprintln!("deck-service: bot の発言 {ids:?} が届いたか分からない（渡し直さない）");
                lock(&self.inner)
                    .store
                    .mark_bot_messages(ids, BotMessageState::Unknown)
            }
            Handed::No | Handed::Failed(_) => lock(&self.inner)
                .store
                .mark_bot_messages(ids, BotMessageState::Waiting),
        };
        if let Err(error) = written {
            eprintln!("deck-service: bot の発言 {ids:?} の状態を書けない: {error}");
        }
        match handed {
            Handed::Yes | Handed::Unknown => {
                lock(&self.queue_retry).next.remove(target);
            }
            Handed::No => {}
            Handed::Failed(error) => {
                self.retry_later(
                    target,
                    now,
                    &format!("bot の発言 {ids:?} を渡せない: {error}"),
                );
            }
        }
    }

    pub(super) fn retry_later(&self, target: &QueueTarget, now: Timestamp, why: &str) {
        eprintln!("deck-service: {why}（{RETRY_SECS}秒後にやり直す）");
        if let Some(at) = Timestamp::from_unix_secs(now.unix_secs() + RETRY_SECS) {
            lock(&self.queue_retry).next.insert(target.clone(), at);
        }
    }

    /// ターンが終わっていて、この実行のプロセス（止めたものを含む）が持っているセッション。
    /// 持っていないセッション（終わったもの、前の実行のもの）は、保存先を読む前に外す。
    pub(super) fn session_ready(&self, runtime: &dyn AgentRuntime, id: &SessionId) -> bool {
        if !(runtime.live_sessions().contains(id) || runtime.parked_sessions().contains(id)) {
            return false;
        }
        let Ok(session) = self.find_session(&lock(&self.inner), id) else {
            return false;
        };
        // 前の書き込みが届いたか分からない実行には、もう書かない（#773）。
        !session_busy(session.state) && !is_ended(session.state) && !runtime.write_unknown(id)
    }
}

/// 渡そうとした結果。
pub(crate) enum Handed {
    Yes,
    /// 渡していない。止まっているか、保護中か、枠が空いていない。そのまま残し、次の回に見る。
    No,
    /// 届いたか分からない。
    Unknown,
    /// 渡していない。しばらくしてからやり直す。
    Failed(String),
}

impl Handed {
    pub(crate) fn of(sent: Result<(), AgentError>) -> Self {
        match sent {
            Ok(()) => Self::Yes,
            Err(AgentError::Fenced(_)) => Self::No,
            Err(AgentError::DeliveryUnknown) => Self::Unknown,
            Err(error) => Self::Failed(error.to_string()),
        }
    }
}

/// 送り先に、まだ渡していない発言（渡すのを待っている bot の発言を含む）が残っているか。
pub(super) fn queued_in(
    store: &dyn deck_store::DeckStore,
    target: &QueueTarget,
) -> Result<bool, StoreError> {
    Ok(!store.queued_messages(target)?.is_empty()
        || waiting(store.bot_messages_for(target)?).next().is_some())
}

/// 送り先にためた発言を、渡す順（`next_in`）に並べる。bot の発言は、その `after_seq` までの利用者の発言のあと。渡そうと
/// した発言には、その状態を添える（#90）。
pub(super) fn list_in(
    store: &dyn deck_store::DeckStore,
    target: &QueueTarget,
) -> Result<Vec<QueuedMessage>, StoreError> {
    let marks = marks_of(store, std::iter::once(target))?;
    let mut listed: Vec<((i64, i64), QueuedMessage)> = store
        .queue_rows(target)?
        .into_iter()
        .map(|row| {
            let mark = marks.get(&user_ref(&row.record));
            ((row.seq, 0), with_mark(view(row.record), mark))
        })
        .collect();
    listed.extend(waiting(store.bot_messages_for(target)?).map(|bot| {
        let mark = marks.get(&bot_ref(&bot));
        ((bot.after_seq, bot.seq), with_mark(bot_view(bot), mark))
    }));
    listed.sort_by_key(|(order, _)| *order);
    Ok(listed.into_iter().map(|(_, message)| message).collect())
}

fn waiting_bot(
    store: &dyn deck_store::DeckStore,
    id: &QueuedMessageId,
) -> Result<Option<BotMessage>, StoreError> {
    Ok(waiting(store.bot_messages()?).find(|bot| &bot.message.id == id))
}

fn gone(id: &QueuedMessageId) -> ApiError {
    let mut error = not_found(id);
    error.message = format!("{id} はもう渡したか、取り消した");
    error
}

#[cfg(test)]
mod tests {
    use deck_store::NewBotMessage;

    use super::*;

    fn target() -> QueueTarget {
        QueueTarget::Session(SessionId("s".into()))
    }

    fn row(seq: i64, user: bool) -> QueueRow {
        QueueRow {
            seq,
            user,
            record: QueuedRecord {
                id: QueuedMessageId(format!("u{seq}")),
                target: target(),
                text: String::new(),
                queued_at: Timestamp::from_unix_secs(1).unwrap(),
            },
        }
    }

    fn bot(seq: i64, after_seq: i64, state: BotMessageState) -> BotMessage {
        BotMessage {
            seq,
            after_seq,
            state,
            message: NewBotMessage {
                id: QueuedMessageId(format!("b{seq}")),
                target: target(),
                repos: Vec::new(),
                text: String::new(),
                queued_at: Timestamp::from_unix_secs(1).unwrap(),
            },
        }
    }

    /// 渡せるものがなくなるまで、渡す順に取り出す。
    fn order(
        mut rows: Vec<QueueRow>,
        mut bots: Vec<BotMessage>,
        old: bool,
        deny: &[i64],
    ) -> String {
        let mut out = Vec::new();
        while let Some(next) = next_in(&rows, &bots, old, &|b| !deny.contains(&b.seq)) {
            let id = match next {
                Next::User(record) | Next::Old(record) => record.id,
                Next::Bot(bot) => bot.message.id,
            };
            rows.retain(|r| r.record.id != id);
            bots.retain(|b| b.message.id != id);
            out.push(id.0);
        }
        out.join(" ")
    }

    #[test]
    fn the_two_tables_are_delivered_as_one_line_in_the_order_they_were_added() {
        use BotMessageState::{Sending, Unknown, Waiting};
        // 利用者1、bot1（1の後）、利用者2、bot2・bot3（2の後）。
        let rows = || vec![row(1, true), row(2, true)];
        let bots = || vec![bot(1, 1, Waiting), bot(2, 2, Waiting), bot(3, 2, Waiting)];
        assert_eq!(order(rows(), bots(), true, &[]), "u1 b1 u2 b2 b3");
        // 止められた bot の発言は飛ばし、後ろを先に渡す。
        assert_eq!(order(rows(), bots(), true, &[1, 2]), "u1 u2 b3");
        assert_eq!(order(rows(), bots(), true, &[1, 2, 3]), "u1 u2");
        // 表が一度空になったあとに足した bot の発言は、そのあとの利用者の発言より先に渡る。
        assert_eq!(
            order(vec![row(6, true)], vec![bot(4, 5, Waiting)], true, &[]),
            "b4 u6"
        );
        // 渡している途中と、分からないものは、渡さず、後ろも妨げない。
        assert_eq!(
            order(
                rows(),
                vec![bot(1, 0, Unknown), bot(2, 0, Sending), bot(3, 1, Waiting)],
                true,
                &[]
            ),
            "u1 b3 u2"
        );
        // 前の版の行は、渡せなければ飛ばし、先客に数えない。
        let mixed = || vec![row(1, false), row(2, true), row(3, false)];
        assert_eq!(
            order(mixed(), vec![bot(1, 1, Waiting)], true, &[]),
            "u1 b1 u2 u3"
        );
        assert_eq!(
            order(mixed(), vec![bot(1, 1, Waiting)], false, &[]),
            "b1 u2"
        );
    }

    /// 渡せない Codex の会話にためた発言は、渡そうともしない。渡そうとしてあきらめると、30秒ごとに同じ失敗を記録する。
    #[test]
    fn messages_kept_for_codex_are_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let id = super::super::checkpoints::tests::work_session(&service, folder.path());
        let mut session = service.owned_session(&id).unwrap();
        session.provider = Provider::Codex;
        let now = service.clock.now();
        let target = QueueTarget::Session(id);
        let waiting = QueuedRecord {
            target: target.clone(),
            ..row(1, true).record
        };
        {
            let mut inner = lock(&service.inner);
            let event = DeckEvent::SessionUpdated(session);
            service.record(&mut inner, now, event).unwrap();
            inner.store.put_queued_message(&waiting).unwrap();
        }
        service.deliver_queued(lock(&service.runtime).as_mut());
        assert!(lock(&service.queue_retry).next.is_empty());
        let left = lock(&service.inner).store.queued_messages(&target);
        assert_eq!(left.unwrap(), [waiting]);
    }

    fn png() -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(8, 8)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    /// 画像を1枚添えた、`id` への発言。画像の ID も返す。
    fn with_image(service: &Service, id: &str, target: &QueueTarget) -> (QueuedRecord, String) {
        let query = AttachmentUploadQuery {
            idempotency_key: IdempotencyKey(format!("up-{id}")),
        };
        let image = service.upload_attachment(query, "image/png", &png());
        let image = image.unwrap().id;
        let request = SendRequest {
            text: "見て".into(),
            attachments: vec![image.clone()],
            interrupt: false,
            idempotency_key: IdempotencyKey(format!("send-{id}")),
        };
        let record = QueuedRecord {
            id: QueuedMessageId(id.into()),
            target: target.clone(),
            text: service
                .prepare_attachments(&request)
                .unwrap()
                .text(&request.text),
            queued_at: service.clock.now(),
        };
        (record, image.0)
    }

    /// 自動の片付けは、渡したかもしれない発言（#90）を残す。返す数・画像の印・画面の人の印は、消えた分だけ変わる。
    #[test]
    fn cleanups_leave_a_message_that_may_have_been_handed() {
        use super::super::checkpoints::tests;
        type Cleanup = fn(&Service, &SessionId) -> Option<usize>;
        // 利用者の発言も消すものには、消した発言の画像に「添えた」印が残るかを書く。
        let cleanups: [(Cleanup, Option<bool>); 5] = [
            (
                |s, id| {
                    s.drop_queue(&QueueTarget::Session(id.clone()))
                        .map(|()| None)
                        .unwrap()
                },
                Some(false),
            ),
            (
                |s, id| {
                    s.clear_queue(&QueueTarget::Session(id.clone()))
                        .map(|()| None)
                        .unwrap()
                },
                Some(true),
            ),
            (
                |s, _| s.drop_bot_messages_to_ended().map(|()| None).unwrap(),
                None,
            ),
            (
                |s, id| s.drop_waiting_resume(id).map(|()| None).unwrap(),
                None,
            ),
            (
                |s, id| s.drop_waiting_bot_messages(id).map(Some).unwrap(),
                None,
            ),
        ];
        for (at, (cleanup, users)) in cleanups.into_iter().enumerate() {
            for marked in ["u1", "u2", "b1", "b2", ""] {
                for end in [None, Some(false), Some(true)] {
                    let what = format!("{at} {marked} {end:?}");
                    let home = tempfile::tempdir().unwrap();
                    let service = tests::service(home.path());
                    let id = tests::work_session(&service, home.path());
                    let target = QueueTarget::Session(id.clone());
                    let mut session = service.owned_session(&id).unwrap();
                    session.state = SessionState::Done;
                    let rows = ["u1", "u2"].map(|name| with_image(&service, name, &target));
                    let bots = ["b1", "b2"].map(|name| NewBotMessage {
                        id: QueuedMessageId(name.into()),
                        text: super::super::revive::RESUME_TEXT.into(),
                        target: target.clone(),
                        ..bot(1, 1, BotMessageState::Waiting).message
                    });
                    let now = service.clock.now();
                    let mut inner = lock(&service.inner);
                    let event = DeckEvent::SessionUpdated(session);
                    service.record(&mut inner, now, event).unwrap();
                    for (row, image) in &rows {
                        inner.store.put_queued_message(row).unwrap();
                        lock(&service.queue_retry).by_person.insert(row.id.clone());
                        // 渡したものは印を付けるか、取り消したものは印を外すかを見る。
                        if users == Some(false) {
                            service.attachments.mark_sent(image).unwrap();
                        }
                    }
                    inner.store.put_bot_messages(&bots).unwrap();
                    if !marked.is_empty() {
                        let queue = match marked.starts_with('u') {
                            true => MessageQueue::User,
                            false => MessageQueue::Bot,
                        };
                        let id = QueuedMessageId(marked.into());
                        let message = MessageRef { queue, id };
                        let attempt = deck_store::Attempt {
                            generation: "g".into(),
                            attempt: "a".into(),
                        };
                        let store = &mut inner.store;
                        let started = store.start_message(now, &message, &attempt).unwrap();
                        assert!(started.is_some());
                        let why = String::new();
                        let end = end.map(|refused| match refused {
                            true => deck_store::MessageEnd::Rejected(why),
                            false => deck_store::MessageEnd::Unknown(why),
                        });
                        if let Some(end) = end {
                            let ended = store.finish_message(now, &message, &attempt, &end);
                            assert!(ended.unwrap());
                        }
                    }
                    drop(inner);

                    let count = cleanup(&service, &id);
                    let listed = list_in(lock(&service.inner).store.as_ref(), &target).unwrap();
                    let left: Vec<String> = listed.into_iter().map(|m| m.id.0).collect();
                    let stays =
                        |name: &&str| *name == marked || (name.starts_with('u') && users.is_none());
                    let expected: Vec<&str> =
                        ["u1", "u2", "b1", "b2"].into_iter().filter(stays).collect();
                    assert_eq!(left, expected, "{what}");
                    let bots_left = left.iter().filter(|name| name.starts_with('b')).count();
                    assert!(count.is_none_or(|count| count == 2 - bots_left), "{what}");
                    for (row, image) in &rows {
                        let kept = left.contains(&row.id.0);
                        let person = lock(&service.queue_retry).by_person.contains(&row.id);
                        assert_eq!(person, kept, "{what}");
                        let sent = match (users, kept) {
                            (None, _) => false,
                            (Some(delivered), false) => delivered,
                            (Some(delivered), true) => !delivered,
                        };
                        assert_eq!(service.attachments.is_sent(image), sent, "{what}");
                    }
                }
            }
        }
    }
}
