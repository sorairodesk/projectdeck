//! テスト用のメモリ上の保存。deck-service の担当が、SQLite の実装を待たずにテストするために使う。
//! 本物と同じ取り決め（出来事ごとに rev を進める、保存しない出来事を断る）を守る。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deck_api::{
    AgentSession, ApprovalMode, AttentionId, AttentionItem, AttentionStatus, ContentBlock,
    CoordinatorId, DeckEvent, EventEnvelope, GitHubItem, IdempotencyKey, MessagePage,
    MessagePageQuery, ProgressReport, ProjectId, ProjectMod, QueuedMessageId, ReportId, Rev,
    SessionId, SessionObservation, SessionState, ThreadId, ThreadListItem, ThreadPage, ThreadPost,
    ThreadPostId, TimelineEntry, TimelinePage, TimelineQuery, Timestamp, UiNote, UiNoteId,
    delivery_states,
};

use crate::approvals::{Verdict, check_extra, check_resolved, close, judge, openings};
use crate::executors::{already, check_events, check_reservation, thread_taken};
use crate::messages::{Finish, check_edit, check_settled, finish};
use crate::{
    Accepted, AgentConfigStore, ApprovalEnd, ApprovalHooks, ApprovalRecord, ApprovalResolution,
    ApprovalStore, ApprovalWinner, Attempt, AttentionLimitStore, AttentionPressureStore, BoardItem,
    BoardMove, BoardSyncStore, BotControlCommit, BotControlRow, BotControlStore, BotMessage,
    BotMessageState, BotOutboxStore, BotTable, CoordinatorRecord, CoordinatorSessionRecord,
    CoordinatorStore, DeckStore, EventsSince, ExecutorBinding, ExecutorGuard, ExecutorStore,
    HarnessStore, HumanApproval, IdempotentResponse, MarkState, MessageEnd, MessageMark,
    MessageQueue, MessageRef, MessageStore, NewBotMessage, NewMessage, OUTBOX_MAX_ATTEMPTS,
    OpenSlowRun, OutboxEntry, PressureAudit, PressureCommit, QueueRow, QueueTarget, QueuedRecord,
    Resent, Reserved, SERVICE_STOPPED, SendQueueStore, SessionReservation, SlowRunStore,
    SpanDetailRecord, SpanFilter, StoreError, StoreWrite, StoredSettingsResponse, StoredState,
    TimelineScope, TraceStore, TrackRecord, UiPickStore, WorkingRun, attach_span_detail,
    merge_span_detail, span_elapsed_ms, span_replaces,
};

#[derive(Debug, Default, Clone)]
pub struct MemoryStore {
    /// セッションの起動元（`BotTable::SessionOrigins`）の書き込みを失敗させる（保存失敗の試験用、#773）。
    pub fail_session_origin_writes: bool,
    state: StoredState,
    attention: Vec<AttentionItem>,
    messages: Vec<deck_api::ConversationMessage>,
    timeline: Vec<TimelineEntry>,
    events: Vec<EventEnvelope>,
    responses: HashMap<IdempotencyKey, String>,
    coordinators: Vec<CoordinatorRecord>,
    coordinator_sessions: Vec<CoordinatorSessionRecord>,
    thread_posts: Vec<ThreadPost>,
    thread_sessions: HashMap<ThreadId, SessionId>,
    board_items: Vec<BoardItem>,
    outbox: Vec<OutboxEntry>,
    /// 最後に積んだ outbox の `seq`。本物の AUTOINCREMENT と同じく使い回さない。
    last_seq: i64,
    /// 残っている最も古い出来事の `rev`。これより古い出来事は捨てたことにする（`Gap` を確かめるテスト用）。
    pub oldest_kept: Rev,
    project_mods: Vec<ProjectMod>,
    /// 足した順。
    ui_notes: Vec<UiNote>,
    /// 足した順。
    send_queue: Vec<QueueRow>,
    /// 最後に割り当てた、利用者の発言と bot の発言の番号。本物と同じく使い回さない。
    queue_seq: i64,
    bot_outbox: Vec<BotMessage>,
    bot_outbox_seq: i64,
    /// 前の版と同じく、利用者のものかを書かずに発言を足す（#773）。複製とも共有する。
    pub queue_without_origin: Arc<AtomicBool>,
    /// bot の発言の、渡す直前の印を書けない・渡したあとに消せない（保存の失敗の試験用、#773）。複製とも共有する。
    pub fail_bot_outbox_marks: Arc<AtomicBool>,
    pub fail_bot_outbox_removes: Arc<AtomicBool>,
    /// 判断待ちを開く書き込みを失敗させる（保存の失敗の試験用、#773）。複製とも共有する。
    pub fail_attention_opens: Arc<AtomicBool>,
    /// 再送の鍵を含む書き込みだけを失敗させる（鍵を保存する前に落ちたのと同じ形を作る試験用、#804）。複製とも共有する。
    pub fail_keyed_writes: Arc<AtomicBool>,
    /// 発言の印を付けた後で、付けられたか分からないと返す（確定だけは済んだ失敗の試験用、#90）。複製とも共有する。
    pub fail_after_start: Arc<AtomicBool>,
    /// 版を確かめる確認を開いた後と確定した後で、書けたか分からないと返す（#90）。複製とも共有する。
    pub fail_after_approval: Arc<AtomicBool>,
    /// 版を確かめる確認の記録を読めない（#90）。複製とも共有する。
    pub fail_approval_reads: Arc<AtomicBool>,
    /// 立てている間、選べる答えの書き直しが失敗する。
    pub fail_choices: Arc<AtomicBool>,
    /// 記録した出来事を読み返せない（保存はできて、配れない。#90）。複製とも共有する。
    pub fail_event_reads: Arc<AtomicBool>,
    /// 鍵のない順番待ちの行（利用者の発言と bot の発言）の書き込みを失敗させる（保存の失敗の試験用、#1566、#1624）。複製とも共有する。
    pub fail_queue_writes: Arc<AtomicBool>,
    /// 立てている間、発言を読めない（試験用、#1581）。複製とも共有する。
    pub fail_message_reads: Arc<AtomicBool>,
    /// [`DeckStore::messages`] が返した発言の数の合計（読み直していないかの試験用、#1581）。複製とも共有する。
    pub messages_read: Arc<std::sync::atomic::AtomicUsize>,
    agent_config_uses: Vec<(SessionId, deck_api::AgentConfigUse)>,
    launch_stamps: Vec<(SessionId, deck_api::LaunchStamp)>,
    project_harnesses: BTreeMap<ProjectId, deck_api::ProjectHarness>,
    slow_run_thresholds: BTreeMap<ProjectId, deck_api::SlowRunThreshold>,
    slow_runs: Vec<KeptSlowRun>,
    attention_limits: BTreeMap<ProjectId, deck_api::ProjectAttentionLimit>,
    bot_control: Option<BotControlRow>,
    bot_audit: Vec<String>,
    bot_docs: BTreeMap<(u8, String), String>,
    bot_reader_rule: Option<crate::BotReaderRule>,
    pressure: BTreeMap<ProjectId, deck_api::PressureRecord>,
    /// 応答の控えと、書いた時刻。
    settings_responses:
        BTreeMap<(String, String, ProjectId, IdempotencyKey), (StoredSettingsResponse, Timestamp)>,
    pressure_audit: Vec<PressureAudit>,
    /// 立てると、新ポリシーの確定（[`AttentionPressureStore::commit_pressure`]）が何も書かずに失敗する
    /// （確定の障害のテスト用。複製とも共有する）。
    pressure_fault: Arc<AtomicBool>,
    /// 0 でない間、`commit_pressure` の前に別の書き手が世代を1つ進めたことにして、数を1つ減らす
    /// （読んだあとの競合のテスト用。複製とも共有する）。
    pressure_race: Arc<std::sync::atomic::AtomicUsize>,
    /// セッションを初めて記録した時刻。本物と同じく、記録するときに渡した値は使わない。
    started: HashMap<SessionId, Timestamp>,
    /// セッションごとのいちばん新しい再起動のあとの扱い（本物は版ごとに読むが、ここでは最新だけ）。
    restart_handlings: HashMap<SessionId, deck_api::RestartHandling>,
    /// 足した順。同じ（セッション、`span_id`）は置き換える。
    spans: Vec<deck_api::TraceSpan>,
    span_details: Vec<SpanDetailRecord>,
    /// Track を作った人（#319）。初めの記録を残す。
    track_creators: HashMap<deck_api::TrackId, (deck_api::TrackActor, Timestamp)>,
    /// 足した順。
    track_adoptions: Vec<(deck_api::TrackId, deck_api::TrackAdoption)>,
    /// 版を確かめて答える確認（#90）。
    approvals: HashMap<AttentionId, ApprovalRecord>,
    /// 渡そうとした発言の印（#90）。発言を消すときは、一緒に消す。
    marks: HashMap<MessageRef, MessageMark>,
    /// 守りの行（#90）。予約した順。
    executors: Vec<ExecutorBinding>,
}

impl MemoryStore {
    /// [`Self::fail_after_approval`] なら、もう書いた後で失敗を返す。
    fn fails_after_approval(&self) -> Result<(), StoreError> {
        match self.fail_after_approval.load(Ordering::SeqCst) {
            true => Err(StoreError::Io("書けたか分からない（試験）".into())),
            false => Ok(()),
        }
    }

    /// 新ポリシーの確定を失敗させる印。立てている間、`commit_pressure` は何も書かずに失敗する。
    pub fn pressure_fault(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.pressure_fault)
    }

    /// 次の `n` 回の新ポリシーの確定の直前に、別の書き手が世代を進めたことにする（読んだあとの競合）。
    pub fn pressure_race(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.pressure_race)
    }

    /// 出来事を順に当てはめて、`rev` を付けて残す。途中で失敗したら、呼ぶ側が写しを捨てる。
    fn record(&mut self, at: Timestamp, events: Vec<DeckEvent>) -> Result<(), StoreError> {
        for mut event in events {
            let rev = Rev(self.state.rev.0 + 1);
            if let DeckEvent::TimelineAppended(entry) = &mut event {
                entry.rev = rev;
                entry.at = at;
            }
            // 判断待ちの表示の文面はサービスが作るので、本物と同じく保存しない。
            if let DeckEvent::AttentionOpened(item) = &mut event {
                item.display = None;
            }
            // 開始時刻は、本物と同じく最初の版の時刻。
            if let DeckEvent::SessionUpdated(session) = &mut event {
                session.started_at = Some(*self.started.entry(session.id.clone()).or_insert(at));
                // 再起動のあとの扱いも、本物と同じく渡したときだけ変わり、ほかの版は前の扱いを持つ。
                if let Some(handling) = &session.restart_handling
                    && self
                        .restart_handlings
                        .get(&session.id)
                        .is_none_or(|latest| handling.at >= latest.at)
                {
                    self.restart_handlings
                        .insert(session.id.clone(), handling.clone());
                }
                session.restart_handling = self.restart_handlings.get(&session.id).cloned();
                // 更新のための一時停止はサービスが返すときに埋めるので、本物と同じく保存しない。
                session.paused_for_update = None;
            }
            self.apply(&event)?;
            // 紐づけの時刻は、本物と同じく最初に足したときのまま。外したら消す。
            match &event {
                DeckEvent::BindingAdded(binding) => {
                    self.state.bound_at.entry(binding.clone()).or_insert(at);
                }
                DeckEvent::BindingRemoved(binding) => {
                    self.state.bound_at.remove(binding);
                }
                _ => {}
            }
            self.state.rev = rev;
            self.events.push(EventEnvelope {
                rev: self.state.rev,
                at,
                event,
            });
        }
        Ok(())
    }

    /// 書き直してよいかを見て、受け付けられなかった印を外す。
    fn edit_marked(&mut self, queue: MessageQueue, id: &QueuedMessageId) -> Result<(), StoreError> {
        let id = id.clone();
        let message = MessageRef { queue, id };
        if let Some((_, waiting)) = self.message(&message) {
            check_edit(&message.id, self.marks.get(&message))?;
            if !waiting {
                return Ok(());
            }
        }
        self.marks.remove(&message);
        Ok(())
    }

    /// 発言を、印と一緒に消す。
    fn delete_message(&mut self, message: &MessageRef) -> bool {
        self.marks.remove(message);
        let count = |store: &Self| store.send_queue.len() + store.bot_outbox.len();
        let before = count(self);
        match message.queue {
            MessageQueue::User => self.send_queue.retain(|r| r.record.id != message.id),
            MessageQueue::Bot => self.bot_outbox.retain(|m| m.message.id != message.id),
        }
        count(self) != before
    }

    /// 残っている発言と、渡せる形か（bot の発言は、待っているものだけ）。
    fn message(&self, message: &MessageRef) -> Option<(NewMessage, bool)> {
        match message.queue {
            MessageQueue::User => {
                let row = self.send_queue.iter().find(|r| r.record.id == message.id)?;
                Some((NewMessage::User(row.record.clone()), true))
            }
            MessageQueue::Bot => {
                let bot = self
                    .bot_outbox
                    .iter()
                    .find(|m| m.message.id == message.id)?;
                let waiting = bot.state == BotMessageState::Waiting;
                Some((NewMessage::Bot(bot.message.clone()), waiting))
            }
        }
    }

    /// 返事を待っている印のうち、`matches` のものを「分からない」にする。
    fn lose(
        &mut self,
        at: Timestamp,
        reason: &str,
        matches: impl Fn(&MessageMark) -> bool,
    ) -> usize {
        let mut changed = 0;
        for mark in self.marks.values_mut() {
            if mark.state == MarkState::Sending && matches(mark) {
                mark.state = MarkState::Unknown;
                mark.reason = Some(reason.into());
                mark.at = at;
                changed += 1;
            }
        }
        changed
    }

    /// セッションの今の行を変えずに書き直して、`rev` を進める。足した出来事の数を返す。
    fn show_session(&mut self, at: Timestamp, id: &SessionId) -> Result<usize, StoreError> {
        let mut sessions = self.state.sessions.iter();
        let session = sessions.find(|stored| stored.id == *id).cloned();
        let events: Vec<DeckEvent> = session.map(DeckEvent::SessionUpdated).into_iter().collect();
        let count = events.len();
        self.record(at, events)?;
        Ok(count)
    }

    /// 版を確かめる確認の、画面に出す送達を記録に合わせる。
    fn show_delivery(&mut self, id: &AttentionId) {
        let delivery = self.approvals.get(id).and_then(ApprovalRecord::delivery);
        let offer = self
            .attention
            .iter_mut()
            .find(|item| item.id == *id)
            .and_then(|item| item.permission.as_mut()?.approval.as_mut());
        if let Some(offer) = offer {
            offer.delivery = delivery;
        }
    }

    fn apply(&mut self, event: &DeckEvent) -> Result<(), StoreError> {
        let state = &mut self.state;
        match event {
            // 本物と同じく、企画は最初に登録した順のままにする。
            DeckEvent::ProjectUpdated(project) => {
                match state.projects.iter_mut().find(|p| p.id == project.id) {
                    Some(stored) => *stored = project.clone(),
                    None => state.projects.push(project.clone()),
                }
            }
            DeckEvent::WorkUpdated(work) => {
                state.works.retain(|w| w.work != work.work);
                state.works.push(work.clone());
            }
            DeckEvent::SessionUpdated(session) => {
                state.sessions.retain(|s| s.id != session.id);
                state.sessions.push(session.clone());
            }
            DeckEvent::BindingAdded(binding) => {
                if !state.bindings.contains(binding) {
                    state.bindings.push(binding.clone());
                }
            }
            DeckEvent::BindingRemoved(binding) => state.bindings.retain(|b| b != binding),
            DeckEvent::MessageAppended(message) => {
                if self
                    .messages
                    .iter()
                    .any(|m| m.session == message.session && m.seq == message.seq)
                {
                    return Err(StoreError::Conflict(format!(
                        "{} の seq {} はもうある",
                        message.session, message.seq
                    )));
                }
                self.messages.push(message.clone());
            }
            // 取得元の状態は deck-service がメモリで持つので、出来事の記録だけを残す。
            DeckEvent::TurnFinished(_) | DeckEvent::SourceUpdated(_) => {}
            DeckEvent::AttentionOpened(item) => {
                if self.attention.iter().any(|a| a.id == item.id) {
                    return Err(StoreError::Conflict(format!("{} はもうある", item.id)));
                }
                self.attention.push(item.clone());
            }
            DeckEvent::AttentionResolved(resolved) => {
                let at = self
                    .attention
                    .iter()
                    .position(|a| a.id == resolved.id)
                    .ok_or(StoreError::NotFound)?;
                let item = &mut self.attention[at];
                if item.status != AttentionStatus::Open {
                    return Err(StoreError::Conflict(format!(
                        "{} はもう閉じている",
                        item.id
                    )));
                }
                check_resolved(resolved, self.approvals.get(&resolved.id))?;
                item.status = resolved.status;
                item.answer = resolved.answer.clone();
                item.resolved_at = Some(resolved.resolved_at);
                item.resolution = resolved.resolution;
                // 後ろへ移し、閉じた順を `closed_attention` で読めるようにする。開いているものの順は変わらない。
                let item = self.attention.remove(at);
                self.attention.push(item);
            }
            DeckEvent::TimelineAppended(entry) => self.timeline.push(entry.clone()),
            DeckEvent::AgentSettingsUpdated(settings) => {
                state.agent_settings.retain(|s| s.target != settings.target);
                if !settings.is_empty() {
                    state.agent_settings.push(settings.clone());
                }
            }
            DeckEvent::IdeaIssueSettingUpdated(setting) => {
                state
                    .idea_issue_settings
                    .retain(|s| s.project != setting.project);
                if setting.mode != ApprovalMode::Manual {
                    state.idea_issue_settings.push(setting.clone());
                }
            }
            DeckEvent::DotApprovalUpdated(approval) => {
                state
                    .dot_approvals
                    .retain(|a| a.project != approval.project);
                if !approval.manual.is_empty() {
                    state.dot_approvals.push(approval.clone());
                }
            }
            DeckEvent::ReportPosted(report) => {
                if state.reports.iter().any(|r| r.id == report.id) {
                    return Err(StoreError::Conflict(format!("{} はもうある", report.id)));
                }
                state.reports.push(report.clone());
            }
            DeckEvent::ThreadCreated(new_thread) => {
                if state.threads.iter().any(|t| t.id == new_thread.thread) {
                    return Err(StoreError::Conflict(format!(
                        "{} はもうある",
                        new_thread.thread
                    )));
                }
                let p = &new_thread.first_post;
                let item = ThreadListItem {
                    id: new_thread.thread.clone(),
                    project: new_thread.project.clone(),
                    title: new_thread.title.clone(),
                    post_count: 1,
                    created_at: new_thread.created_at,
                    last_post_at: p.posted_at,
                    latest_post_id: p.id.clone(),
                    latest_media: p.media.clone(),
                    anchor: new_thread.full_anchor(),
                    session: None,
                };
                self.thread_posts.push(p.clone());
                state.threads.insert(0, item);
            }
            DeckEvent::ThreadPostAdded(post) => {
                let idx = state
                    .threads
                    .iter()
                    .position(|t| t.id == post.thread)
                    .ok_or(StoreError::NotFound)?;
                {
                    let item = &mut state.threads[idx];
                    item.post_count += 1;
                    if post.posted_at >= item.last_post_at {
                        item.last_post_at = post.posted_at;
                        item.latest_post_id = post.id.clone();
                        item.latest_media = post.media.clone();
                    }
                }
                self.thread_posts.push(post.clone());
                // keep list sorted by last_post_at desc
                let updated = state.threads.remove(idx);
                let insert_at = state
                    .threads
                    .iter()
                    .position(|t| t.last_post_at <= updated.last_post_at)
                    .unwrap_or(state.threads.len());
                state.threads.insert(insert_at, updated);
            }
            DeckEvent::ThreadPostDraftUpdated(post) => {
                let stored = self
                    .thread_posts
                    .iter_mut()
                    .find(|p| p.id == post.id)
                    .ok_or(StoreError::NotFound)?;
                stored.draft = post.draft.clone();
            }
            DeckEvent::ThreadSessionStarted(started) => {
                if !state.threads.iter().any(|t| t.id == started.thread) {
                    return Err(StoreError::NotFound);
                }
                if self.thread_sessions.contains_key(&started.thread) {
                    return Err(StoreError::Conflict(format!(
                        "{} のセッションはもうある",
                        started.thread
                    )));
                }
                self.thread_sessions
                    .insert(started.thread.clone(), started.session.clone());
                if let Some(item) = state.threads.iter_mut().find(|t| t.id == started.thread) {
                    item.session = Some(started.session.clone());
                }
            }
            // 本物と同じく、Track は最初に作った順のままにする。しまった Track も残し、`state()` で外す。
            DeckEvent::TrackUpdated(track) => {
                if track.archived_at.is_none() {
                    let items: Vec<&GitHubItem> =
                        track.links.iter().filter_map(|l| l.item.github()).collect();
                    for (i, item) in items.iter().enumerate() {
                        if items[..i].contains(item) {
                            return Err(StoreError::track_item_taken(item, &track.id.0, &track.id));
                        }
                        if let Some(other) = state.tracks.iter().find(|t| {
                            t.id != track.id
                                && t.archived_at.is_none()
                                && t.links.iter().any(|l| l.item.github() == Some(*item))
                        }) {
                            return Err(StoreError::track_item_taken(item, &other.id.0, &track.id));
                        }
                    }
                }
                match state.tracks.iter_mut().find(|t| t.id == track.id) {
                    Some(stored) => *stored = track.clone(),
                    None => state.tracks.push(track.clone()),
                }
            }
            // 本物と同じく、最初に入れた順のままにする。
            DeckEvent::MergeQueueUpdated(entry) => {
                match state.merge_queue.iter_mut().find(|e| e.id == entry.id) {
                    Some(stored) => *stored = entry.clone(),
                    None => state.merge_queue.push(entry.clone()),
                }
            }
            DeckEvent::PrReviewUpdated(review) => {
                match state.pr_reviews.iter_mut().find(|r| r.id == review.id) {
                    Some(stored) => *stored = review.clone(),
                    None => state.pr_reviews.push(review.clone()),
                }
            }
            DeckEvent::MessageDelta(_) | DeckEvent::Gap(_) => return Err(StoreError::NotPersisted),
        }
        Ok(())
    }
}

impl CoordinatorStore for MemoryStore {
    fn coordinators(&self) -> Result<Vec<CoordinatorRecord>, StoreError> {
        Ok(self.coordinators.clone())
    }

    fn put_coordinator(&mut self, record: &CoordinatorRecord) -> Result<(), StoreError> {
        match self.coordinators.iter_mut().find(|c| c.id == record.id) {
            Some(stored) => {
                *stored = CoordinatorRecord {
                    project: stored.project.clone(),
                    created_at: stored.created_at,
                    ..record.clone()
                }
            }
            None => self.coordinators.push(record.clone()),
        }
        Ok(())
    }

    fn coordinator_sessions(
        &self,
        id: &CoordinatorId,
        limit: u32,
    ) -> Result<Vec<CoordinatorSessionRecord>, StoreError> {
        let mut sessions: Vec<_> = self
            .coordinator_sessions
            .iter()
            .rev()
            .filter(|s| &s.coordinator == id)
            .cloned()
            .collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.started_at));
        sessions.truncate(limit as usize);
        Ok(sessions)
    }

    fn put_coordinator_session(
        &mut self,
        record: &CoordinatorSessionRecord,
    ) -> Result<(), StoreError> {
        if !self.coordinators.iter().any(|c| c.id == record.coordinator) {
            return Err(StoreError::NotFound);
        }
        let stored = self
            .coordinator_sessions
            .iter_mut()
            .find(|s| s.coordinator == record.coordinator && s.session == record.session);
        match stored {
            Some(stored) => {
                stored.ended_at = record.ended_at;
                stored.reason = record.reason;
                stored.handoff_file = record.handoff_file.clone();
            }
            None => self.coordinator_sessions.push(record.clone()),
        }
        Ok(())
    }
}

impl BoardSyncStore for MemoryStore {
    fn board_items(&self) -> Result<Vec<BoardItem>, StoreError> {
        let mut items = self.board_items.clone();
        items.sort_by(|a, b| (&a.board, &a.item).cmp(&(&b.board, &b.item)));
        Ok(items)
    }

    fn put_board_item(&mut self, item: &BoardItem) -> Result<(), StoreError> {
        match self
            .board_items
            .iter_mut()
            .find(|b| b.board == item.board && b.item == item.item)
        {
            Some(stored) => *stored = item.clone(),
            None => self.board_items.push(item.clone()),
        }
        Ok(())
    }

    fn outbox(&self) -> Result<Vec<OutboxEntry>, StoreError> {
        let mut entries = self.outbox.clone();
        entries.sort_by_key(|e| (e.next_at, e.seq));
        Ok(entries)
    }

    fn finish_outbox(&mut self, entry: &OutboxEntry) -> Result<bool, StoreError> {
        let before = self.outbox.len();
        self.outbox.retain(|e| e.seq != entry.seq);
        Ok(self.outbox.len() < before)
    }

    fn retry_outbox(
        &mut self,
        entry: &OutboxEntry,
        next_at: Timestamp,
        error: &str,
    ) -> Result<bool, StoreError> {
        let Some(entry) = self.outbox.iter_mut().find(|e| e.seq == entry.seq) else {
            return Ok(false);
        };
        entry.attempts += 1;
        entry.next_at = next_at;
        entry.last_error = Some(error.to_owned());
        Ok(true)
    }

    fn settle_outbox_label(&mut self, entry: &OutboxEntry) -> Result<bool, StoreError> {
        let Some(entry) = self.outbox.iter_mut().find(|e| e.seq == entry.seq) else {
            return Ok(false);
        };
        entry.label = None;
        entry.attempts = 0;
        entry.last_error = None;
        entry.next_at = entry.next_at.min(entry.enqueued_at);
        Ok(true)
    }
}

impl MemoryStore {
    /// スパンに、届いている細かいことをつないだもの。
    fn with_detail(&self, span: &deck_api::TraceSpan) -> deck_api::TraceSpan {
        let mut span = span.clone();
        if let Some(detail) = self
            .span_details
            .iter()
            .find(|d| d.session == span.session && d.span_id == span.span_id)
        {
            attach_span_detail(&mut span, detail);
        }
        span
    }
}

impl TraceStore for MemoryStore {
    fn put_spans(&mut self, spans: &[deck_api::TraceSpan]) -> Result<(), StoreError> {
        for span in spans {
            match self
                .spans
                .iter_mut()
                .find(|s| s.session == span.session && s.span_id == span.span_id)
            {
                Some(kept) => {
                    if span_replaces(kept, span) {
                        *kept = span.clone();
                    }
                }
                None => self.spans.push(span.clone()),
            }
        }
        Ok(())
    }

    fn session_spans(
        &self,
        session: &SessionId,
        turn: Option<&deck_api::TurnId>,
        turns: u32,
    ) -> Result<Vec<deck_api::TraceSpan>, StoreError> {
        let mut spans: Vec<_> = self
            .spans
            .iter()
            .filter(|s| &s.session == session)
            .map(|s| self.with_detail(s))
            .collect();
        spans.sort_by_key(|s| s.started_ms);
        if let Some(turn) = turn {
            spans.retain(|s| s.turn_id.as_ref() == Some(turn) || s.span_id == turn.0);
            return Ok(spans);
        }
        let mut starts: Vec<i64> = spans
            .iter()
            .filter(|s| s.kind == deck_api::SpanKind::Turn)
            .map(|s| s.started_ms)
            .collect();
        starts.sort_unstable_by(|a, b| b.cmp(a));
        let since = starts
            .get(turns.max(1) as usize - 1)
            .copied()
            .unwrap_or(i64::MIN);
        spans.retain(|s| s.started_ms >= since);
        Ok(spans)
    }

    fn find_spans(&self, filter: &SpanFilter) -> Result<Vec<deck_api::TraceSpan>, StoreError> {
        let mut spans: Vec<_> = self
            .spans
            .iter()
            .filter(|s| s.started_ms >= filter.since_ms)
            .filter(|s| span_elapsed_ms(s, filter.now_ms) >= i64::from(filter.min_ms))
            .filter(|s| filter.kind.is_none_or(|k| s.kind == k))
            .filter(|s| filter.status.is_none_or(|k| s.status == k))
            .filter(|s| {
                filter
                    .sessions
                    .as_ref()
                    .is_none_or(|sessions| sessions.contains(&s.session))
            })
            .map(|s| self.with_detail(s))
            .collect();
        spans.sort_by(|a, b| {
            span_elapsed_ms(b, filter.now_ms)
                .cmp(&span_elapsed_ms(a, filter.now_ms))
                .then(b.started_ms.cmp(&a.started_ms))
        });
        spans.truncate(filter.limit as usize);
        Ok(spans)
    }

    fn prune_spans(&mut self, before_ms: i64) -> Result<usize, StoreError> {
        let before = self.spans.len();
        self.spans.retain(|s| s.started_ms >= before_ms);
        Ok(before - self.spans.len())
    }

    fn put_span_details(&mut self, details: &[SpanDetailRecord]) -> Result<(), StoreError> {
        for record in details {
            match self
                .span_details
                .iter_mut()
                .find(|d| d.session == record.session && d.span_id == record.span_id)
            {
                Some(kept) => merge_span_detail(kept, record),
                None => self.span_details.push(record.clone()),
            }
        }
        Ok(())
    }

    fn prune_span_details(
        &mut self,
        before_ms: i64,
        orphan_before_ms: i64,
    ) -> Result<usize, StoreError> {
        let before = self.span_details.len();
        let spans = &self.spans;
        self.span_details.retain(|d| {
            d.received_ms >= before_ms
                && (d.received_ms >= orphan_before_ms
                    || spans
                        .iter()
                        .any(|s| s.session == d.session && s.span_id == d.span_id))
        });
        Ok(before - self.span_details.len())
    }

    fn interrupt_running_spans(&mut self, error: &str) -> Result<usize, StoreError> {
        let mut last: HashMap<SessionId, i64> = HashMap::new();
        for span in &self.spans {
            let end = span.ended_ms().unwrap_or(span.started_ms);
            let entry = last.entry(span.session.clone()).or_insert(end);
            *entry = (*entry).max(end);
        }
        let mut count = 0;
        for span in self.spans.iter_mut() {
            if span.status != deck_api::SpanStatus::Running {
                continue;
            }
            let end = last.get(&span.session).copied().unwrap_or(span.started_ms);
            span.status = deck_api::SpanStatus::Interrupted;
            span.duration_ms = Some((end - span.started_ms).clamp(0, i64::from(u32::MAX)) as u32);
            span.error.get_or_insert_with(|| error.to_owned());
            count += 1;
        }
        Ok(count)
    }
}

impl UiPickStore for MemoryStore {
    fn project_mods(&self) -> Result<Vec<ProjectMod>, StoreError> {
        let mut mods = self.project_mods.clone();
        mods.sort_by(|a, b| a.project.0.cmp(&b.project.0));
        Ok(mods)
    }

    fn put_project_mod(&mut self, record: &ProjectMod) -> Result<(), StoreError> {
        // 今の種類は UI pick だけなので、企画が同じなら同じ設定。
        self.project_mods.retain(|m| m.project != record.project);
        self.project_mods.push(record.clone());
        Ok(())
    }

    fn ui_note(&self, id: &UiNoteId) -> Result<Option<UiNote>, StoreError> {
        Ok(self.ui_notes.iter().find(|n| &n.id == id).cloned())
    }

    fn ui_notes(&self, project: &ProjectId) -> Result<Vec<UiNote>, StoreError> {
        let mut notes: Vec<_> = self
            .ui_notes
            .iter()
            .rev()
            .filter(|n| &n.project == project)
            .cloned()
            .collect();
        notes.sort_by_key(|n| std::cmp::Reverse(n.created_at));
        Ok(notes)
    }

    fn put_ui_note(&mut self, note: &UiNote) -> Result<(), StoreError> {
        match self.ui_notes.iter_mut().find(|n| n.id == note.id) {
            Some(stored) => *stored = note.clone(),
            None => self.ui_notes.push(note.clone()),
        }
        Ok(())
    }
}

impl SendQueueStore for MemoryStore {
    fn queue_rows(&self, target: &QueueTarget) -> Result<Vec<QueueRow>, StoreError> {
        Ok(self
            .send_queue
            .iter()
            .filter(|r| &r.record.target == target)
            .cloned()
            .collect())
    }

    fn queued_messages(&self, target: &QueueTarget) -> Result<Vec<QueuedRecord>, StoreError> {
        Ok(self
            .send_queue
            .iter()
            .filter(|r| &r.record.target == target)
            .map(|r| r.record.clone())
            .collect())
    }

    fn queue_targets(&self) -> Result<Vec<QueueTarget>, StoreError> {
        let mut targets: Vec<QueueTarget> = Vec::new();
        for QueueRow { record, .. } in &self.send_queue {
            if !targets.contains(&record.target) {
                targets.push(record.target.clone());
            }
        }
        Ok(targets)
    }

    fn queued_message(&self, id: &QueuedMessageId) -> Result<Option<QueuedRecord>, StoreError> {
        Ok(self
            .send_queue
            .iter()
            .find(|r| &r.record.id == id)
            .map(|r| r.record.clone()))
    }

    fn put_queued_message(&mut self, record: &QueuedRecord) -> Result<(), StoreError> {
        if self.fail_queue_writes.load(Ordering::SeqCst) {
            return Err(StoreError::Io("順番待ちの保存に失敗（試験）".into()));
        }
        self.edit_marked(MessageQueue::User, &record.id)?;
        match self
            .send_queue
            .iter_mut()
            .find(|r| r.record.id == record.id)
        {
            Some(stored) => stored.record.text = record.text.clone(),
            None => {
                self.queue_seq += 1;
                self.send_queue.push(QueueRow {
                    seq: self.queue_seq,
                    user: !self.queue_without_origin.load(Ordering::SeqCst),
                    record: record.clone(),
                });
            }
        }
        Ok(())
    }

    fn remove_queued_message(&mut self, id: &QueuedMessageId) -> Result<bool, StoreError> {
        let message = MessageRef {
            queue: MessageQueue::User,
            id: id.clone(),
        };
        check_settled(id, self.marks.get(&message))?;
        Ok(self.delete_message(&message))
    }
}

impl BotOutboxStore for MemoryStore {
    fn bot_messages(&self) -> Result<Vec<BotMessage>, StoreError> {
        Ok(self.bot_outbox.clone())
    }

    fn bot_messages_for(&self, target: &QueueTarget) -> Result<Vec<BotMessage>, StoreError> {
        Ok(self
            .bot_outbox
            .iter()
            .filter(|m| &m.message.target == target)
            .cloned()
            .collect())
    }

    fn put_bot_messages(&mut self, messages: &[NewBotMessage]) -> Result<(), StoreError> {
        if self.fail_queue_writes.load(Ordering::SeqCst) {
            return Err(StoreError::Io("順番待ちの保存に失敗（試験）".into()));
        }
        if messages
            .iter()
            .any(|new| self.bot_outbox.iter().any(|m| m.message.id == new.id))
        {
            return Err(StoreError::Conflict("同じ ID の発言がある".into()));
        }
        for new in messages {
            self.marks.remove(&MessageRef {
                queue: MessageQueue::Bot,
                id: new.id.clone(),
            });
            self.bot_outbox_seq += 1;
            self.bot_outbox.push(BotMessage {
                seq: self.bot_outbox_seq,
                after_seq: self.queue_seq,
                state: BotMessageState::Waiting,
                message: new.clone(),
            });
        }
        Ok(())
    }

    fn mark_bot_messages(
        &mut self,
        ids: &[QueuedMessageId],
        state: BotMessageState,
    ) -> Result<(), StoreError> {
        if state == BotMessageState::Sending && self.fail_bot_outbox_marks.load(Ordering::SeqCst) {
            return Err(StoreError::Io("台本の失敗".into()));
        }
        if !ids
            .iter()
            .all(|id| self.bot_outbox.iter().any(|m| &m.message.id == id))
        {
            return Err(StoreError::NotFound);
        }
        for m in &mut self.bot_outbox {
            if ids.contains(&m.message.id) {
                m.state = state;
            }
        }
        Ok(())
    }

    fn edit_bot_message(&mut self, id: &QueuedMessageId, text: &str) -> Result<bool, StoreError> {
        self.edit_marked(MessageQueue::Bot, id)?;
        let found = self
            .bot_outbox
            .iter_mut()
            .find(|m| &m.message.id == id && m.state == BotMessageState::Waiting);
        let edited = found.is_some();
        if let Some(m) = found {
            m.message.text = text.into();
        }
        Ok(edited)
    }

    fn swap_bot_messages(
        &mut self,
        gone: &[QueuedMessageId],
        new: &[NewBotMessage],
    ) -> Result<(), StoreError> {
        let before = (self.bot_outbox.clone(), self.marks.clone());
        self.remove_bot_messages(gone)?;
        let put = self.put_bot_messages(new);
        if put.is_err() {
            (self.bot_outbox, self.marks) = before;
        }
        put
    }

    fn remove_bot_messages(&mut self, ids: &[QueuedMessageId]) -> Result<(), StoreError> {
        if self.fail_bot_outbox_removes.load(Ordering::SeqCst) {
            return Err(StoreError::Io("台本の失敗".into()));
        }
        let messages: Vec<MessageRef> = ids
            .iter()
            .map(|id| MessageRef {
                queue: MessageQueue::Bot,
                id: id.clone(),
            })
            .collect();
        for message in &messages {
            check_settled(&message.id, self.marks.get(message))?;
        }
        for message in &messages {
            self.delete_message(message);
        }
        Ok(())
    }

    fn settle_bot_messages(&mut self, before: Timestamp) -> Result<(), StoreError> {
        for m in &mut self.bot_outbox {
            if m.state == BotMessageState::Sending {
                m.state = BotMessageState::Unknown;
            }
        }
        self.bot_outbox
            .retain(|m| m.state != BotMessageState::Unknown || m.message.queued_at >= before);
        Ok(())
    }
}

impl AgentConfigStore for MemoryStore {
    fn agent_config_uses(
        &self,
        session: &SessionId,
    ) -> Result<Vec<deck_api::AgentConfigUse>, StoreError> {
        Ok(self
            .agent_config_uses
            .iter()
            .filter(|(id, _)| id == session)
            .map(|(_, used)| used.clone())
            .collect())
    }

    fn add_agent_config_uses(
        &mut self,
        session: &SessionId,
        uses: &[deck_api::AgentConfigUse],
    ) -> Result<(), StoreError> {
        self.agent_config_uses
            .extend(uses.iter().map(|used| (session.clone(), used.clone())));
        Ok(())
    }

    fn launch_stamps(&self, session: &SessionId) -> Result<Vec<deck_api::LaunchStamp>, StoreError> {
        Ok(self
            .launch_stamps
            .iter()
            .filter(|(id, _)| id == session)
            .map(|(_, stamp)| stamp.clone())
            .collect())
    }

    fn add_launch_stamp(
        &mut self,
        session: &SessionId,
        stamp: &deck_api::LaunchStamp,
    ) -> Result<(), StoreError> {
        self.launch_stamps.push((session.clone(), stamp.clone()));
        Ok(())
    }
}

impl AttentionLimitStore for MemoryStore {
    fn set_attention_limit(
        &mut self,
        project: &ProjectId,
        limit: Option<(u32, Option<u32>)>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        match limit {
            Some((hold_limit, daily_target)) => {
                self.attention_limits.insert(
                    project.clone(),
                    deck_api::ProjectAttentionLimit {
                        project: project.clone(),
                        hold_limit,
                        daily_target,
                        updated_at: at,
                    },
                );
            }
            None => {
                self.attention_limits.remove(project);
            }
        }
        Ok(())
    }
}

impl AttentionPressureStore for MemoryStore {
    fn pressure_record(
        &self,
        project: &ProjectId,
    ) -> Result<Option<deck_api::PressureRecord>, StoreError> {
        Ok(self.pressure.get(project).cloned())
    }

    fn settings_idempotency(
        &self,
        principal: &str,
        route: &str,
        project: &ProjectId,
        key: &IdempotencyKey,
    ) -> Result<Option<StoredSettingsResponse>, StoreError> {
        Ok(self
            .settings_responses
            .get(&(
                principal.to_owned(),
                route.to_owned(),
                project.clone(),
                key.clone(),
            ))
            .map(|(saved, _)| saved.clone()))
    }

    fn commit_pressure(&mut self, commit: PressureCommit) -> Result<(), StoreError> {
        if self.pressure_fault.load(Ordering::SeqCst) {
            return Err(StoreError::Io("新ポリシーの確定の障害（テスト）".into()));
        }
        let rival = self
            .pressure_race
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if rival {
            self.pressure
                .entry(commit.project.clone())
                .or_default()
                .generation += 1;
        }
        if let Some(expect) = commit.expect {
            let now = crate::PressureBase {
                generation: self
                    .pressure
                    .get(&commit.project)
                    .map_or(0, |r| r.generation),
                effective_hold_limit: self
                    .attention_limits
                    .get(&commit.project)
                    .map_or(deck_api::DEFAULT_ATTENTION_HOLD_LIMIT, |limit| {
                        limit.hold_limit.max(1)
                    }),
            };
            if now != expect {
                return Err(StoreError::Conflict(format!(
                    "設定が読んだあとに変わった（世代 {}→{}）",
                    expect.generation, now.generation
                )));
            }
        }
        // 同じ主体・経路・企画・キーの控えがすでにあれば、SQLite の主キー違反と同じく、全体を何も変えずに失敗させる。
        if let Some(saved) = &commit.idempotency
            && self.settings_responses.contains_key(&(
                saved.principal.clone(),
                saved.route.clone(),
                saved.project.clone(),
                saved.key.clone(),
            ))
        {
            return Err(StoreError::Io(
                "UNIQUE constraint failed: attention_settings_idempotency.principal, attention_settings_idempotency.route, attention_settings_idempotency.project, attention_settings_idempotency.key"
                    .into(),
            ));
        }
        self.pressure.insert(commit.project.clone(), commit.record);
        match commit.legacy {
            Some(Some((hold_limit, daily_target))) => {
                self.attention_limits.insert(
                    commit.project.clone(),
                    deck_api::ProjectAttentionLimit {
                        project: commit.project.clone(),
                        hold_limit,
                        daily_target,
                        updated_at: commit.at,
                    },
                );
            }
            Some(None) => {
                self.attention_limits.remove(&commit.project);
            }
            None => {}
        }
        if let Some(saved) = commit.idempotency {
            self.settings_responses.insert(
                (saved.principal, saved.route, saved.project, saved.key),
                (
                    StoredSettingsResponse {
                        fingerprint: saved.fingerprint,
                        status: saved.status,
                        headers: saved.headers,
                        body: saved.body,
                    },
                    commit.at,
                ),
            );
        }
        if let Some(IdempotentResponse { key, response }) = commit.older_version_reply {
            self.responses.entry(key).or_insert(response);
        }
        self.pressure_audit.extend(commit.audit);
        Ok(())
    }

    fn pressure_audit(&self, project: &ProjectId) -> Result<Vec<PressureAudit>, StoreError> {
        Ok(self
            .pressure_audit
            .iter()
            .filter(|a| &a.project == project)
            .cloned()
            .collect())
    }

    fn prune_pressure(&mut self, before: Timestamp) -> Result<usize, StoreError> {
        let kept = |store: &Self| store.settings_responses.len() + store.pressure_audit.len();
        let count = kept(self);
        self.settings_responses.retain(|_, (_, at)| *at >= before);
        self.pressure_audit.retain(|audit| audit.at >= before);
        Ok(count - kept(self))
    }
}

/// 遅かった実行の記録1件と、その作業中の並びの最初の版。
#[derive(Debug, Clone)]
struct KeptSlowRun {
    run: deck_api::SlowRun,
    first: Rev,
    closed: bool,
}

impl MemoryStore {
    /// セッションの版を古い順に返す。
    fn versions_of<'a>(
        &'a self,
        session: &'a SessionId,
    ) -> impl DoubleEndedIterator<Item = (Rev, &'a deck_api::AgentSession, Timestamp)> {
        self.events.iter().filter_map(move |e| match &e.event {
            DeckEvent::SessionUpdated(s) if &s.id == session => Some((e.rev, s, e.at)),
            _ => None,
        })
    }
}

impl SlowRunStore for MemoryStore {
    fn slow_run_thresholds(
        &self,
    ) -> Result<Vec<(ProjectId, deck_api::SlowRunThreshold)>, StoreError> {
        Ok(self.slow_run_thresholds.clone().into_iter().collect())
    }

    fn set_slow_run_threshold(
        &mut self,
        project: &ProjectId,
        threshold: Option<deck_api::SlowRunThreshold>,
    ) -> Result<(), StoreError> {
        match threshold {
            Some(threshold) => self.slow_run_thresholds.insert(project.clone(), threshold),
            None => self.slow_run_thresholds.remove(project),
        };
        Ok(())
    }

    fn working_run(&self, session: &SessionId) -> Result<Option<WorkingRun>, StoreError> {
        Ok(self
            .versions_of(session)
            .rev()
            .take_while(|(_, s, _)| s.state == deck_api::SessionState::Working)
            .last()
            .map(|(first, _, since)| WorkingRun { first, since }))
    }

    fn working_run_end(
        &self,
        session: &SessionId,
        first: Rev,
    ) -> Result<Option<(deck_api::AgentSession, Timestamp)>, StoreError> {
        Ok(self
            .versions_of(session)
            .find(|(rev, s, _)| *rev > first && s.state != deck_api::SessionState::Working)
            .map(|(_, s, at)| (s.clone(), at)))
    }

    fn record_slow_run(&mut self, run: &deck_api::SlowRun, first: Rev) -> Result<(), StoreError> {
        let known = self.slow_runs.iter().any(|kept| {
            kept.run.track == run.track
                && kept.run.session == run.session
                && kept.run.running_since == run.running_since
        });
        if !known {
            self.slow_runs.push(KeptSlowRun {
                run: run.clone(),
                first,
                closed: false,
            });
        }
        Ok(())
    }

    fn open_slow_runs(&self) -> Result<Vec<OpenSlowRun>, StoreError> {
        Ok(self
            .slow_runs
            .iter()
            .filter(|kept| !kept.closed)
            .map(|kept| OpenSlowRun {
                track: kept.run.track.clone(),
                session: kept.run.session.clone(),
                running_since: kept.run.running_since,
                first: kept.first,
            })
            .collect())
    }

    fn end_slow_run(
        &mut self,
        run: &OpenSlowRun,
        ended_at: Option<Timestamp>,
    ) -> Result<(), StoreError> {
        for kept in &mut self.slow_runs {
            if kept.run.track == run.track
                && kept.run.session == run.session
                && kept.run.running_since == run.running_since
            {
                kept.run.ended_at = ended_at;
                kept.closed = true;
            }
        }
        Ok(())
    }

    fn slow_runs(
        &self,
        track: Option<&deck_api::TrackId>,
    ) -> Result<Vec<deck_api::SlowRun>, StoreError> {
        let mut runs: Vec<_> = self
            .slow_runs
            .iter()
            .map(|kept| kept.run.clone())
            .filter(|run| track.is_none_or(|track| &run.track == track))
            .collect();
        runs.sort_by(|a, b| {
            (b.running_since, &a.track.0, &a.session.0).cmp(&(
                a.running_since,
                &b.track.0,
                &b.session.0,
            ))
        });
        Ok(runs)
    }
}

impl HarnessStore for MemoryStore {
    fn project_harnesses(&self) -> Result<Vec<deck_api::ProjectHarness>, StoreError> {
        Ok(self.project_harnesses.values().cloned().collect())
    }

    fn set_project_harness(
        &mut self,
        project: &ProjectId,
        harness: Option<&deck_api::HarnessRef>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        match harness {
            Some(harness) => {
                self.project_harnesses.insert(
                    project.clone(),
                    deck_api::ProjectHarness {
                        project: project.clone(),
                        harness: harness.clone(),
                        updated_at: at,
                    },
                );
            }
            None => {
                self.project_harnesses.remove(project);
            }
        }
        Ok(())
    }
}

impl crate::DecisionExplanationStore for MemoryStore {}

impl MemoryStore {
    /// セッションの `after` より後の発言。`seq` の昇順。
    fn messages_after(
        &self,
        session: &SessionId,
        after: Option<u32>,
    ) -> Vec<&deck_api::ConversationMessage> {
        let mut found: Vec<_> = self
            .messages
            .iter()
            .filter(|m| &m.session == session && after.is_none_or(|after| m.seq > after))
            .collect();
        found.sort_by_key(|m| m.seq);
        found
    }
}

impl DeckStore for MemoryStore {
    fn write(&mut self, at: Timestamp, write: StoreWrite) -> Result<Rev, StoreError> {
        self.write_with_records(at, write, &[], None)
    }

    fn write_with_records(
        &mut self,
        at: Timestamp,
        write: StoreWrite,
        records: &[TrackRecord],
        decision_pack: Option<crate::DecisionPackCommit>,
    ) -> Result<Rev, StoreError> {
        // 判断の説明パック（#246）は SQLite だけが対応する。未対応の保存先での正式確定・タグ・登録は断る。
        if decision_pack.is_some()
            || !write.attention_closures.is_empty()
            || !write.attention_enrollments.is_empty()
        {
            return Err(StoreError::Conflict(
                "この保存先は判断の説明パックに対応していない".into(),
            ));
        }
        if let Some(IdempotentResponse { key, .. }) = &write.response
            && self.responses.contains_key(key)
        {
            return Err(StoreError::idempotency_known(key));
        }
        if write.response.is_some() && self.fail_keyed_writes.load(Ordering::SeqCst) {
            return Err(StoreError::Io("再送の鍵の保存に失敗（試験）".into()));
        }
        if self.fail_attention_opens.load(Ordering::SeqCst)
            && write
                .events
                .iter()
                .any(|event| matches!(event, DeckEvent::AttentionOpened(_)))
        {
            return Err(StoreError::Io("判断待ちの保存に失敗（試験）".into()));
        }
        // 途中で失敗したら何も記録しないように、写しに当てはめてから入れ替える。
        let mut next = self.clone();
        let opens = !write.approvals.is_empty();
        for (id, record) in openings(&write.events, &write.approvals)? {
            if next.approvals.insert(id.clone(), record).is_some() {
                return Err(StoreError::Conflict(format!("{id} はもうある")));
            }
        }
        next.record(at, write.events)?;
        for BoardMove {
            board,
            item,
            column,
            label,
        } in write.moves
        {
            let same = |e: &OutboxEntry| e.board == board && e.item == item;
            let label = label.or(next.outbox.iter().find(|e| same(e)).and_then(|e| e.label));
            let (attempts, next_at, last_error) = next
                .outbox
                .iter()
                .find(|e| same(e) && e.attempts < OUTBOX_MAX_ATTEMPTS)
                .map_or((0, at, None), |e| {
                    (e.attempts, e.next_at, e.last_error.clone())
                });
            next.outbox.retain(|e| !same(e));
            next.last_seq += 1;
            next.outbox.push(OutboxEntry {
                seq: next.last_seq,
                board,
                item,
                column,
                label,
                attempts,
                next_at,
                last_error,
                enqueued_at: at,
            });
        }
        for record in &write.queue {
            if next.queued_message(&record.id)?.is_some() {
                return Err(StoreError::Io("同じ ID の発言がある".into()));
            }
            next.put_queued_message(record)?;
        }
        next.put_bot_messages(&write.bot_queue)?;
        if let Some(IdempotentResponse { key, response }) = write.response {
            next.responses.insert(key, response);
        }
        for record in records {
            match record {
                TrackRecord::Created { track, by } => {
                    next.track_creators
                        .entry(track.clone())
                        .or_insert((by.clone(), at));
                }
                TrackRecord::Adopted { track, adoption } => {
                    next.track_adoptions.push((track.clone(), adoption.clone()));
                }
            }
        }
        *self = next;
        if opens {
            self.fails_after_approval()?;
        }
        Ok(self.state.rev)
    }

    fn track_provenance(
        &self,
        track: &deck_api::TrackId,
    ) -> Result<deck_api::TrackProvenance, StoreError> {
        let (created_by, created_at) = match self.track_creators.get(track) {
            Some((by, at)) => (by.clone(), Some(*at)),
            None => (deck_api::TrackActor::Imported, None),
        };
        Ok(deck_api::TrackProvenance {
            track: track.clone(),
            created_by,
            created_at,
            adoptions: self
                .track_adoptions
                .iter()
                .filter(|(t, _)| t == track)
                .map(|(_, a)| a.clone())
                .collect(),
        })
    }

    fn observe(
        &mut self,
        session: &SessionId,
        observation: SessionObservation,
    ) -> Result<(), StoreError> {
        let stored = self
            .state
            .sessions
            .iter_mut()
            .find(|s| &s.id == session)
            .ok_or(StoreError::NotFound)?;
        stored.observed = Some(observation);
        Ok(())
    }

    fn session_rev(&self, session: &SessionId) -> Result<Option<Rev>, StoreError> {
        Ok(self.events.iter().rev().find_map(|e| match &e.event {
            DeckEvent::SessionUpdated(s) if &s.id == session => Some(e.rev),
            _ => None,
        }))
    }

    fn session_moved_at(
        &self,
        session: &SessionId,
        as_of: Rev,
    ) -> Result<Option<Timestamp>, StoreError> {
        crate::base::moved_at(
            self.events
                .iter()
                .rev()
                .filter(|e| e.rev <= as_of)
                .filter_map(|e| match &e.event {
                    DeckEvent::SessionUpdated(s) if &s.id == session => Some(Ok((s.clone(), e.at))),
                    _ => None,
                }),
        )
    }

    fn session_start(&self, session: &SessionId) -> Result<crate::SessionStart, StoreError> {
        let known = self.state.sessions.iter().find(|s| &s.id == session);
        let auto_started = self.state.tracks.iter().any(|track| {
            let auto = track.auto_start.as_ref();
            let started = auto.and_then(|auto| auto.started.as_ref());
            track.archived_at.is_none()
                && started.is_some_and(|started| started.session.as_ref() == Some(session))
        });
        Ok(crate::SessionStart {
            role: known.and_then(|s| s.role),
            auto_started,
        })
    }

    fn state(&self) -> Result<StoredState, StoreError> {
        let mut state = self.state.clone();
        state.tracks.retain(|t| t.archived_at.is_none());
        state.attention_limits = self.attention_limits.values().cloned().collect();
        state.open_attention = self
            .attention
            .iter()
            .filter(|a| a.status == AttentionStatus::Open)
            .cloned()
            .collect();
        Ok(state)
    }

    fn events_since(&self, since: Rev, limit: u32) -> Result<EventsSince, StoreError> {
        if self.fail_event_reads.load(Ordering::SeqCst) {
            return Err(StoreError::Io("出来事の読み返しに失敗（試験）".into()));
        }
        if since > self.state.rev || since.0.saturating_add(1) < self.oldest_kept.0 {
            return Ok(EventsSince::Gap {
                oldest_kept: self.oldest_kept,
            });
        }
        Ok(EventsSince::Events(
            self.events
                .iter()
                .filter(|e| e.rev > since)
                .take(limit as usize)
                .cloned()
                .collect(),
        ))
    }

    fn messages(
        &self,
        session: &SessionId,
        query: &MessagePageQuery,
    ) -> Result<MessagePage, StoreError> {
        if self.fail_message_reads.load(Ordering::SeqCst) {
            return Err(StoreError::Io("発言の読み取りに失敗（試験）".into()));
        }
        let mut all: Vec<_> = self
            .messages
            .iter()
            .filter(|m| &m.session == session)
            .filter(|m| query.before.is_none_or(|before| m.seq < before))
            .filter(|m| query.after.is_none_or(|after| m.seq > after))
            .cloned()
            .collect();
        all.sort_by_key(|m| m.seq);
        let limit = query.limit as usize;
        let (messages, has_more) = if query.after.is_some() {
            // 続きを読む：古いほうから limit 件。
            let has_more = all.len() > limit;
            (all.into_iter().take(limit).collect(), has_more)
        } else {
            // 最新、またはさかのぼる：新しいほうから limit 件を昇順で。
            let skip = all.len().saturating_sub(limit);
            (all[skip..].to_vec(), skip > 0)
        };
        self.messages_read
            .fetch_add(messages.len(), Ordering::SeqCst);
        Ok(MessagePage {
            session: session.clone(),
            messages,
            has_more,
        })
    }

    fn said_gists(
        &self,
        session: &SessionId,
        query: &MessagePageQuery,
    ) -> Result<crate::SaidGistPage, StoreError> {
        let page = self.messages(session, query)?;
        Ok(crate::SaidGistPage {
            gists: page
                .messages
                .iter()
                .map(|m| crate::SaidGist {
                    seq: m.seq,
                    at: m.at,
                    kind: m.said_kind(),
                })
                .collect(),
            has_more: page.has_more,
        })
    }

    fn tool_calls(
        &self,
        session: &SessionId,
        names: &[&str],
        after: Option<u32>,
    ) -> Result<Vec<crate::ToolCall>, StoreError> {
        let main = self
            .messages_after(session, after)
            .into_iter()
            .filter(|m| m.parent_tool_use_id.is_none());
        let calls = main.flat_map(|m| {
            m.blocks.iter().filter_map(move |block| match block {
                ContentBlock::ToolUse(tool) => Some(crate::ToolCall {
                    seq: m.seq,
                    turn_id: m.turn_id.clone(),
                    tool_use_id: tool.tool_use_id.clone(),
                    name: tool.name.clone(),
                    input: tool.input_preview.clone(),
                }),
                _ => None,
            })
        });
        Ok(calls
            .filter(|call| names.contains(&call.name.as_str()))
            .collect())
    }

    fn tool_outputs(
        &self,
        session: &SessionId,
        calls: &[String],
        after: Option<u32>,
    ) -> Result<Vec<crate::ToolOutput>, StoreError> {
        let outputs = self
            .messages_after(session, after)
            .into_iter()
            .flat_map(|m| {
                m.blocks.iter().filter_map(move |block| match block {
                    ContentBlock::ToolResult(result) => Some(crate::ToolOutput {
                        seq: m.seq,
                        tool_use_id: result.tool_use_id.clone(),
                        is_error: result.is_error,
                        text: result.preview.clone(),
                    }),
                    _ => None,
                })
            });
        Ok(outputs
            .filter(|output| calls.contains(&output.tool_use_id))
            .collect())
    }

    fn latest_messages(
        &self,
        sessions: &[SessionId],
    ) -> Result<HashMap<SessionId, (u32, Timestamp)>, StoreError> {
        let mut out = HashMap::new();
        for m in &self.messages {
            if sessions.contains(&m.session) {
                let latest = out.entry(m.session.clone()).or_insert((m.seq, m.at));
                *latest = (*latest).max((m.seq, m.at));
            }
        }
        Ok(out)
    }

    fn finished_turns(
        &self,
        since: deck_api::Timestamp,
        until: deck_api::Timestamp,
    ) -> Result<Vec<(deck_api::Timestamp, deck_api::TurnFinished)>, StoreError> {
        Ok(self
            .events
            .iter()
            .filter(|e| e.at >= since && e.at < until)
            .filter_map(|e| match &e.event {
                DeckEvent::TurnFinished(turn) => Some((e.at, turn.clone())),
                _ => None,
            })
            .collect())
    }

    fn finished_turns_after(
        &self,
        after: Rev,
    ) -> Result<Vec<(Rev, deck_api::TurnFinished)>, StoreError> {
        Ok(self
            .events
            .iter()
            .filter(|e| e.rev > after)
            .filter_map(|e| match &e.event {
                DeckEvent::TurnFinished(turn) => Some((e.rev, turn.clone())),
                _ => None,
            })
            .collect())
    }

    fn track_columns(
        &self,
        since: deck_api::Timestamp,
        until: deck_api::Timestamp,
    ) -> Result<Vec<crate::TrackColumnAt>, StoreError> {
        let column = |at: deck_api::Timestamp, track: &deck_api::Track| crate::TrackColumnAt {
            at,
            track: track.id.clone(),
            project: track.project.clone(),
            column: track.column,
            archived: track.archived_at.is_some(),
        };
        // 期間の前の最後の版（Track ごと）と、期間の中の版を、版の順に並べる。
        let mut before: HashMap<&deck_api::TrackId, (Rev, &deck_api::Track)> = HashMap::new();
        let mut rows = Vec::new();
        for e in &self.events {
            let DeckEvent::TrackUpdated(track) = &e.event else {
                continue;
            };
            if e.at < since {
                before.insert(&track.id, (e.rev, track));
            } else if e.at < until {
                rows.push((e.rev, column(e.at, track)));
            }
        }
        rows.extend(
            before
                .into_values()
                .map(|(rev, track)| (rev, column(since, track))),
        );
        rows.sort_by_key(|(rev, _)| *rev);
        Ok(rows.into_iter().map(|(_, row)| row).collect())
    }

    fn timeline(&self, query: &TimelineQuery) -> Result<TimelinePage, StoreError> {
        let mut entries: Vec<_> = self
            .timeline
            .iter()
            .filter(|e| query.before.is_none_or(|before| e.rev < before))
            .cloned()
            .collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.rev));
        let has_more = entries.len() > query.limit as usize;
        entries.truncate(query.limit as usize);
        Ok(TimelinePage { entries, has_more })
    }

    fn project_timeline(
        &self,
        scope: &TimelineScope,
        query: &TimelineQuery,
    ) -> Result<TimelinePage, StoreError> {
        let mut entries: Vec<_> = self
            .timeline
            .iter()
            .filter(|e| query.before.is_none_or(|before| e.rev < before))
            .filter(|e| {
                e.work.as_ref().is_some_and(|w| w.project == scope.project)
                    || e.session
                        .as_ref()
                        .is_some_and(|s| scope.sessions.contains(s))
            })
            .cloned()
            .collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.rev));
        let has_more = entries.len() > query.limit as usize;
        entries.truncate(query.limit as usize);
        Ok(TimelinePage { entries, has_more })
    }

    fn attention(&self, id: &AttentionId) -> Result<AttentionItem, StoreError> {
        self.attention
            .iter()
            .find(|a| &a.id == id)
            .cloned()
            .ok_or(StoreError::NotFound)
    }

    fn closed_attention(&self, limit: u32) -> Result<Vec<AttentionItem>, StoreError> {
        Ok(self
            .attention
            .iter()
            .rev()
            .filter(|a| a.status != AttentionStatus::Open)
            .take(limit as usize)
            .cloned()
            .collect())
    }

    fn closed_attention_by_policy(
        &self,
        by_policy: bool,
        limit: u32,
    ) -> Result<Vec<AttentionItem>, StoreError> {
        Ok(self
            .attention
            .iter()
            .rev()
            .filter(|a| a.status != AttentionStatus::Open && a.is_by_policy() == by_policy)
            .take(limit as usize)
            .cloned()
            .collect())
    }

    fn report(&self, id: &ReportId) -> Result<ProgressReport, StoreError> {
        self.state
            .reports
            .iter()
            .find(|r| &r.id == id)
            .cloned()
            .ok_or(StoreError::NotFound)
    }

    fn thread(&self, id: &ThreadId) -> Result<ThreadPage, StoreError> {
        let item = self
            .state
            .threads
            .iter()
            .find(|t| &t.id == id)
            .ok_or(StoreError::NotFound)?;
        let posts: Vec<ThreadPost> = self
            .thread_posts
            .iter()
            .filter(|p| &p.thread == id)
            .cloned()
            .collect();
        Ok(ThreadPage {
            id: id.clone(),
            project: item.project.clone(),
            title: item.title.clone(),
            created_at: item.created_at,
            posts,
            anchor: item.anchor.clone(),
            session: self.thread_sessions.get(id).cloned(),
            origin: None,
        })
    }

    fn thread_post(&self, id: &ThreadPostId) -> Result<ThreadPost, StoreError> {
        self.thread_posts
            .iter()
            .find(|p| &p.id == id)
            .cloned()
            .ok_or(StoreError::NotFound)
    }

    fn idempotent_response(&self, key: &IdempotencyKey) -> Result<Option<String>, StoreError> {
        Ok(self.responses.get(key).cloned())
    }
}

fn bot_table_key(table: BotTable) -> u8 {
    BotTable::ALL.iter().position(|t| *t == table).unwrap_or(0) as u8
}

impl MemoryStore {
    fn newest_boot(&self) -> u64 {
        let key = bot_table_key(BotTable::ServiceBoots);
        self.bot_docs
            .keys()
            .filter(|(table, _)| *table == key)
            .filter_map(|(_, id)| id.parse().ok())
            .max()
            .unwrap_or(0)
    }
}

impl BotControlStore for MemoryStore {
    fn bot_control_load(&self) -> Result<Option<BotControlRow>, StoreError> {
        Ok(self.bot_control.clone())
    }

    fn bot_control_commit(&mut self, commit: &BotControlCommit) -> Result<i64, StoreError> {
        let revision = self.bot_control.as_ref().map_or(0, |row| row.revision);
        // 本物と同じく、検査をすべて終えてから書く（途中で失敗したら何も書かない）。
        if commit.control.is_some() && revision != commit.expected_revision {
            return Err(StoreError::Conflict(format!(
                "bot 制御の版が違う（今は {revision}、要求は {}）",
                commit.expected_revision
            )));
        }
        if self.fail_session_origin_writes
            && commit
                .docs
                .iter()
                .any(|(table, _, _)| *table == BotTable::SessionOrigins)
        {
            return Err(StoreError::Io("起動元の保存に失敗（試験）".into()));
        }
        let boots = bot_table_key(BotTable::ServiceBoots);
        for rewrite in &commit.boots {
            if rewrite.newest_only && self.newest_boot() != rewrite.boot {
                return Err(StoreError::Conflict(format!(
                    "起動 {} より新しい起動の記録がある",
                    rewrite.boot
                )));
            }
            if self.bot_docs.get(&(boots, crate::boot_id(rewrite.boot))) != Some(&rewrite.seen) {
                return Err(StoreError::Conflict(format!(
                    "起動 {} の記録が、読んだときと違う",
                    rewrite.boot
                )));
            }
        }
        for (table, id, _) in &commit.docs {
            if *table == BotTable::ServiceBoots {
                return Err(StoreError::Conflict("起動の記録は上書きしない".into()));
            }
            if *table == BotTable::Requests
                && self
                    .bot_docs
                    .contains_key(&(bot_table_key(*table), id.clone()))
            {
                return Err(StoreError::Conflict(format!("要求 {id} はもう記録した")));
            }
        }
        let mut next = revision;
        if let Some(body) = &commit.control {
            next = revision + 1;
            self.bot_control = Some(BotControlRow {
                revision: next,
                body: body.clone(),
            });
        }
        for rewrite in &commit.boots {
            self.bot_docs
                .insert((boots, crate::boot_id(rewrite.boot)), rewrite.body.clone());
        }
        self.bot_audit.extend(commit.audit.iter().cloned());
        for (table, id, body) in &commit.docs {
            self.bot_docs
                .insert((bot_table_key(*table), id.clone()), body.clone());
        }
        for (table, id) in &commit.remove {
            self.bot_docs.remove(&(bot_table_key(*table), id.clone()));
        }
        Ok(next)
    }

    fn bot_boot_open(
        &mut self,
        _at: Timestamp,
        body: &dyn Fn(u64) -> String,
    ) -> Result<u64, StoreError> {
        let boot = self.newest_boot() + 1;
        self.bot_docs.insert(
            (bot_table_key(BotTable::ServiceBoots), crate::boot_id(boot)),
            body(boot),
        );
        Ok(boot)
    }

    fn set_bot_reader_rule(&mut self, rule: crate::BotReaderRule) {
        self.bot_reader_rule = Some(rule);
    }

    /// `min_reader` を持たないので、決まりの答えだけを版にして返す。
    fn refresh_min_reader(&mut self, at: Timestamp) -> Result<u32, StoreError> {
        let bodies = |table| -> Result<Vec<String>, StoreError> {
            Ok(self.bot_docs(table)?.into_iter().map(|(_, b)| b).collect())
        };
        let rows = crate::BotReaderRows {
            control: self.bot_control.as_ref().map(|row| row.body.clone()),
            issuance: bodies(BotTable::Issuance)?,
            test_ideas: bodies(BotTable::TestIdeas)?,
        };
        let needed = self.bot_reader_rule.is_some_and(|rule| rule(&rows, at));
        Ok(if needed { 45 } else { 22 })
    }

    fn bot_doc(&self, table: BotTable, id: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .bot_docs
            .get(&(bot_table_key(table), id.to_string()))
            .cloned())
    }

    fn bot_docs(&self, table: BotTable) -> Result<Vec<(String, String)>, StoreError> {
        let key = bot_table_key(table);
        Ok(self
            .bot_docs
            .iter()
            .filter(|((k, _), _)| *k == key)
            .map(|((_, id), body)| (id.clone(), body.clone()))
            .collect())
    }

    fn bot_audit(&self, limit: usize) -> Result<Vec<String>, StoreError> {
        Ok(self.bot_audit.iter().rev().take(limit).cloned().collect())
    }
}

impl ApprovalStore for MemoryStore {
    fn approval(&self, attention: &AttentionId) -> Result<Option<ApprovalRecord>, StoreError> {
        if self.fail_approval_reads.load(Ordering::SeqCst) {
            return Err(StoreError::Io("確認の記録の読み込みに失敗（試験）".into()));
        }
        Ok(self.approvals.get(attention).cloned())
    }

    fn resolve_approval(
        &mut self,
        attention: &AttentionId,
        human: Option<&HumanApproval>,
        hooks: &mut dyn ApprovalHooks,
    ) -> Result<ApprovalResolution, StoreError> {
        if let Some(response) = human.and_then(|human| self.responses.get(&human.key)) {
            return Ok(ApprovalResolution::KeyKnown(response.clone()));
        }
        let mut item = self.attention(attention)?;
        // 途中で失敗したら何も残さないように、写しに書いてから入れ替える。
        let mut next = self.clone();
        let Some(record) = next.approvals.get_mut(attention) else {
            return Ok(ApprovalResolution::NotVersioned);
        };
        let (by, at) = match judge(&item, record, human, hooks)? {
            Verdict::Stop(resolution) => return Ok(resolution),
            Verdict::Decide(by, at) => (by, at),
        };
        let human = human.filter(|_| by == ApprovalWinner::Human);
        record.choice = human.map(|human| human.seen.choice.name().into());
        record.delivery = Some(delivery_states::PENDING.into());
        let mut events = vec![close(&mut item, human, by, at)];
        let extra = hooks.events(&item, by, at);
        check_extra(&extra)?;
        events.extend(extra);
        let count = events.len();
        next.record(at, events)?;
        if let Some(human) = human {
            if self.fail_keyed_writes.load(Ordering::SeqCst) {
                return Err(StoreError::Io("再送の鍵の保存に失敗（試験）".into()));
            }
            let response = hooks.response(&item)?;
            next.responses.insert(human.key.clone(), response);
        }
        next.show_delivery(attention);
        *self = next;
        self.fails_after_approval()?;
        Ok(ApprovalResolution::Decided {
            by,
            at,
            rev: self.state.rev,
            count,
            item: Box::new(item),
        })
    }

    fn finish_approval(
        &mut self,
        at: Timestamp,
        attention: &AttentionId,
        end: &ApprovalEnd,
    ) -> Result<Option<(Rev, usize)>, StoreError> {
        let mut next = self.clone();
        let Some(record) = next
            .approvals
            .get_mut(attention)
            .filter(|record| record.delivery.as_deref() == Some(delivery_states::PENDING))
        else {
            return Ok(None);
        };
        record.delivery = Some(end.state.name().into());
        record.reason = end.reason.clone();
        record.recovery = Some(end.recovery.clone());
        let session = record.session.clone();
        let count = next.show_session(at, &session)?;
        next.show_delivery(attention);
        *self = next;
        Ok(Some((self.state.rev, count)))
    }

    fn update_approval_choices(
        &mut self,
        at: Timestamp,
        attention: &AttentionId,
        generation: &str,
        choices: &[String],
    ) -> Result<Option<(Rev, usize)>, StoreError> {
        if self.fail_choices.load(Ordering::SeqCst) {
            return Err(StoreError::Io("選べる答えの保存に失敗（試験）".into()));
        }
        let mut next = self.clone();
        let item = next.attention.iter_mut().find(|item| item.id == *attention);
        let open = item.filter(|item| item.status == AttentionStatus::Open);
        let offer = open.and_then(|item| item.permission.as_mut()?.approval.as_mut());
        let record = next.approvals.get_mut(attention);
        let record = record.filter(|r| r.generation == generation && r.choices != choices);
        let (Some(offer), Some(record)) = (offer, record) else {
            return Ok(None);
        };
        offer.choices = choices.into();
        record.choices = choices.into();
        let session = record.session.clone();
        let count = next.show_session(at, &session)?;
        *self = next;
        Ok(Some((self.state.rev, count)))
    }

    fn forget_approval_sends(&mut self, _at: Timestamp) -> Result<usize, StoreError> {
        let left: Vec<AttentionId> = self
            .approvals
            .iter()
            .filter(|(_, record)| record.delivery.as_deref() == Some(delivery_states::PENDING))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &left {
            if let Some(record) = self.approvals.get_mut(id) {
                record.delivery = Some(delivery_states::UNKNOWN.into());
                record.reason = Some(SERVICE_STOPPED.into());
            }
            self.show_delivery(id);
        }
        Ok(left.len())
    }
}

impl MessageStore for MemoryStore {
    fn accept_message(
        &mut self,
        message: &NewMessage,
        key: Option<&IdempotentResponse>,
    ) -> Result<Accepted, StoreError> {
        if let Some(response) = key.and_then(|key| self.responses.get(&key.key)) {
            return Ok(Accepted::KeyKnown(response.clone()));
        }
        let QueueTarget::Session(id) = message.target() else {
            return Err(StoreError::Conflict(
                "セッションへの発言だけを受ける".into(),
            ));
        };
        let mut sessions = self.state.sessions.iter();
        let session = sessions.find(|s| s.id == *id).ok_or(StoreError::NotFound)?;
        if matches!(session.state, SessionState::Done | SessionState::Failed) {
            return Ok(Accepted::Ended);
        }
        let mut write = StoreWrite {
            response: key.cloned(),
            ..StoreWrite::default()
        };
        match message {
            NewMessage::User(record) => write.queue.push(record.clone()),
            NewMessage::Bot(message) => write.bot_queue.push(message.clone()),
        }
        // 出来事がないので、時刻は使われない。
        let at = match message {
            NewMessage::User(record) => record.queued_at,
            NewMessage::Bot(message) => message.queued_at,
        };
        self.write(at, write)?;
        Ok(Accepted::Queued)
    }

    fn message_marks(
        &self,
        target: &QueueTarget,
    ) -> Result<Vec<(MessageRef, MessageMark)>, StoreError> {
        let users = self.send_queue.iter().map(|r| MessageRef {
            queue: MessageQueue::User,
            id: r.record.id.clone(),
        });
        let bots = self.bot_outbox.iter().map(|m| MessageRef {
            queue: MessageQueue::Bot,
            id: m.message.id.clone(),
        });
        Ok(users
            .chain(bots)
            .filter(|message| {
                self.message(message)
                    .is_some_and(|(found, _)| found.target() == target)
            })
            .filter_map(|message| {
                let mark = self.marks.get(&message)?.clone();
                Some((message, mark))
            })
            .collect())
    }

    fn start_message(
        &mut self,
        at: Timestamp,
        message: &MessageRef,
        attempt: &Attempt,
    ) -> Result<Option<NewMessage>, StoreError> {
        let Some((found, true)) = self.message(message) else {
            return Ok(None);
        };
        if !self.message_marks(found.target())?.is_empty() {
            return Ok(None);
        }
        let mark = MessageMark {
            state: MarkState::Sending,
            attempt: attempt.clone(),
            reason: None,
            at,
        };
        self.marks.insert(message.clone(), mark);
        if self.fail_after_start.load(Ordering::SeqCst) {
            return Err(StoreError::Io("印を付けられたか分からない（試験）".into()));
        }
        Ok(Some(found))
    }

    fn finish_message(
        &mut self,
        at: Timestamp,
        message: &MessageRef,
        attempt: &Attempt,
        end: &MessageEnd,
    ) -> Result<bool, StoreError> {
        let mark = self.marks.get(message);
        let mark = mark.filter(|_| self.message(message).is_some());
        match finish(mark, attempt, end) {
            Finish::Nothing => return Ok(false),
            Finish::Remove => {
                self.delete_message(message);
            }
            Finish::Mark(state, reason) => {
                if let Some(mark) = self.marks.get_mut(message) {
                    mark.state = state;
                    mark.reason = Some(reason);
                    mark.at = at;
                }
            }
        }
        Ok(true)
    }

    fn lose_messages(
        &mut self,
        at: Timestamp,
        generation: &str,
        reason: &str,
    ) -> Result<usize, StoreError> {
        Ok(self.lose(at, reason, |mark| mark.attempt.generation == generation))
    }

    fn resend_message(
        &mut self,
        message: &MessageRef,
        key: &IdempotentResponse,
    ) -> Result<Resent, StoreError> {
        if let Some(response) = self.responses.get(&key.key) {
            return Ok(Resent::KeyKnown(response.clone()));
        }
        if self.message(message).is_none() {
            return Err(StoreError::NotFound);
        }
        check_settled(&message.id, self.marks.get(message))?;
        if self.fail_keyed_writes.load(Ordering::SeqCst) {
            return Err(StoreError::Io("再送の鍵の保存に失敗（試験）".into()));
        }
        self.responses.insert(key.key.clone(), key.response.clone());
        Ok(match self.marks.remove(message) {
            Some(_) => Resent::Ready,
            None => Resent::NotMarked,
        })
    }

    fn drop_unmarked(&mut self, messages: &[MessageRef]) -> Result<Vec<MessageRef>, StoreError> {
        let mut dropped = Vec::new();
        for message in messages {
            if !self.marks.contains_key(message) && self.delete_message(message) {
                dropped.push(message.clone());
            }
        }
        Ok(dropped)
    }

    fn forget_message_sends(&mut self, at: Timestamp) -> Result<usize, StoreError> {
        let kept: Vec<MessageRef> = (self.marks.keys())
            .filter(|message| self.message(message).is_some())
            .cloned()
            .collect();
        self.marks.retain(|message, _| kept.contains(message));
        Ok(self.lose(at, SERVICE_STOPPED, |_| true))
    }
}

impl MemoryStore {
    /// 守りの続いている、この世代の行。
    fn live_executor(
        &mut self,
        session: &SessionId,
        generation: &str,
    ) -> Option<&mut ExecutorBinding> {
        self.executors.iter_mut().find(|e| {
            e.binding.session == *session
                && e.guard == ExecutorGuard::Live
                && e.binding.generation == generation
        })
    }
}

impl ExecutorStore for MemoryStore {
    fn reserve_session(
        &mut self,
        at: Timestamp,
        reservation: &SessionReservation,
        key: Option<&IdempotencyKey>,
        response: &mut dyn FnMut(&AgentSession) -> Result<String, StoreError>,
    ) -> Result<Reserved, StoreError> {
        if let Some(response) = key.and_then(|key| self.responses.get(key)) {
            return Ok(Reserved::KeyKnown(response.clone()));
        }
        check_reservation(reservation, self.newest_boot())?;
        let id = &reservation.binding.session;
        let origin = (bot_table_key(BotTable::SessionOrigins), id.0.clone());
        if self.state.sessions.iter().any(|s| s.id == *id) || self.bot_docs.contains_key(&origin) {
            return Err(already(id));
        }
        // 途中で失敗したら何も残さないように、写しに書いてから入れ替える。
        let mut next = self.clone();
        next.record(at, reservation.events.clone())?;
        next.executors.push(ExecutorBinding {
            binding: reservation.binding.clone(),
            guard: ExecutorGuard::Live,
            thread: None,
        });
        if let Some(body) = &reservation.origin {
            if self.fail_session_origin_writes {
                return Err(StoreError::Io("起動元の保存に失敗（試験）".into()));
            }
            next.bot_docs.insert(origin, body.clone());
        }
        match &reservation.first {
            Some(NewMessage::User(record)) => {
                if next.queued_message(&record.id)?.is_some() {
                    return Err(StoreError::Io("同じ ID の発言がある".into()));
                }
                next.put_queued_message(record)?;
            }
            Some(NewMessage::Bot(message)) => {
                if next.bot_outbox.iter().any(|m| m.message.id == message.id) {
                    return Err(StoreError::Io("同じ ID の発言がある".into()));
                }
                next.put_bot_messages(std::slice::from_ref(message))?;
            }
            None => {}
        }
        if let Some(key) = key {
            let mut sessions = next.state.sessions.iter();
            let session = sessions.find(|s| s.id == *id).ok_or(StoreError::NotFound)?;
            let response = response(session)?;
            if self.fail_keyed_writes.load(Ordering::SeqCst) {
                return Err(StoreError::Io("再送の鍵の保存に失敗（試験）".into()));
            }
            next.responses.insert(key.clone(), response);
        }
        *self = next;
        Ok(Reserved::Reserved {
            rev: self.state.rev,
            count: reservation.events.len(),
        })
    }

    fn executor_binding(&self, session: &SessionId) -> Result<Option<ExecutorBinding>, StoreError> {
        let mut all = self.executors.iter();
        Ok(all.find(|e| e.binding.session == *session).cloned())
    }

    fn live_executors(&self) -> Result<Vec<ExecutorBinding>, StoreError> {
        let live = |e: &&ExecutorBinding| e.guard == ExecutorGuard::Live;
        Ok(self.executors.iter().filter(live).cloned().collect())
    }

    fn keep_thread(
        &mut self,
        _at: Timestamp,
        session: &SessionId,
        generation: &str,
        thread: &str,
    ) -> Result<bool, StoreError> {
        let taken = self
            .executors
            .iter()
            .any(|e| e.binding.session != *session && e.thread.as_deref() == Some(thread));
        let Some(found) = self.live_executor(session, generation) else {
            return Ok(false);
        };
        if let Some(kept) = &found.thread {
            return Ok(kept == thread);
        }
        if taken {
            return Err(thread_taken(session));
        }
        found.thread = Some(thread.into());
        Ok(true)
    }

    fn reclaim_executor(
        &mut self,
        at: Timestamp,
        session: &SessionId,
        generation: &str,
        reason: &str,
        events: &[DeckEvent],
    ) -> Result<Option<(Rev, usize)>, StoreError> {
        let mut next = self.clone();
        let Some(found) = next.live_executor(session, generation) else {
            return Ok(None);
        };
        found.guard = ExecutorGuard::Reclaimed;
        check_events(events, session)?;
        next.lose(at, reason, |mark| mark.attempt.generation == generation);
        next.record(at, events.to_vec())?;
        *self = next;
        Ok(Some((self.state.rev, events.len())))
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionKind, AttentionResolved, Gap, MessageDelta, ProjectId, ProjectSummary,
    };

    use super::*;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400).unwrap()
    }

    fn project(name: &str) -> DeckEvent {
        DeckEvent::ProjectUpdated(ProjectSummary {
            id: ProjectId("p".into()),
            name: name.into(),
            column: deck_api::Column::Todo,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        })
    }

    fn attention(id: &str) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Question,
            status: AttentionStatus::Open,
            ask: "?".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    #[test]
    fn commit_advances_rev_per_event_and_replays() {
        let mut store = MemoryStore::default();
        let rev = store
            .commit(at(), vec![project("a"), project("b")])
            .unwrap();
        assert_eq!(rev, Rev(2));
        let state = store.state().unwrap();
        assert_eq!(state.projects.len(), 1);
        assert_eq!(state.projects[0].name, "b");
        let EventsSince::Events(events) = store.events_since(Rev(1), 10).unwrap() else {
            panic!("Gap は出ない");
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].rev, Rev(2));
    }

    #[test]
    fn failed_commit_records_nothing() {
        let mut store = MemoryStore::default();
        let delta = DeckEvent::MessageDelta(MessageDelta {
            session: SessionId("s".into()),
            turn_id: None,
            text: "x".into(),
        });
        assert_eq!(
            store.commit(at(), vec![project("a"), delta]),
            Err(StoreError::NotPersisted)
        );
        assert_eq!(store.state().unwrap().rev, Rev(0));
        assert!(store.state().unwrap().projects.is_empty());
        let gap = DeckEvent::Gap(Gap {
            since: Rev(0),
            reason: String::new(),
        });
        assert_eq!(store.commit(at(), vec![gap]), Err(StoreError::NotPersisted));
    }

    #[test]
    fn resolving_closed_attention_conflicts() {
        let mut store = MemoryStore::default();
        store
            .commit(at(), vec![DeckEvent::AttentionOpened(attention("a1"))])
            .unwrap();
        let resolve = || {
            DeckEvent::AttentionResolved(AttentionResolved {
                id: AttentionId("a1".into()),
                status: AttentionStatus::Dismissed,
                answer: None,
                resolved_at: at(),
                resolution: None,
            })
        };
        store.commit(at(), vec![resolve()]).unwrap();
        assert!(store.state().unwrap().open_attention.is_empty());
        assert!(matches!(
            store.commit(at(), vec![resolve()]),
            Err(StoreError::Conflict(_))
        ));
    }

    #[test]
    fn events_since_reports_gap() {
        let mut store = MemoryStore::default();
        let events: Vec<_> = (0..12).map(|i| project(&i.to_string())).collect();
        store.commit(at(), events).unwrap();
        store.oldest_kept = Rev(10);
        let gap = EventsSince::Gap {
            oldest_kept: Rev(10),
        };
        assert_eq!(store.events_since(Rev(3), 10).unwrap(), gap);
        assert!(
            matches!(store.events_since(Rev(9), 10).unwrap(), EventsSince::Events(e) if e.len() == 3),
            "rev 10 から残っていれば since=9 の続きは送れる"
        );
        assert_eq!(
            store.events_since(Rev(13), 10).unwrap(),
            gap,
            "今の rev より先"
        );
    }

    #[test]
    fn commit_overwrites_timeline_rev_and_at() {
        let mut store = MemoryStore::default();
        let entry = deck_api::TimelineEntry {
            rev: Rev(0),
            at: Timestamp::from_unix_secs(0).unwrap(),
            kind: deck_api::TimelineKind::PrOpened,
            summary: "x".into(),
            work: None,
            session: None,
        };
        store
            .commit(
                at(),
                vec![project("a"), DeckEvent::TimelineAppended(entry.clone())],
            )
            .unwrap();
        let page = store
            .timeline(&TimelineQuery {
                before: None,
                limit: 10,
            })
            .unwrap();
        assert_eq!(page.entries[0].rev, Rev(2));
        assert_eq!(page.entries[0].at, at());
        let EventsSince::Events(events) = store.events_since(Rev(1), 10).unwrap() else {
            panic!("Gap は出ない");
        };
        assert!(matches!(&events[0].event, DeckEvent::TimelineAppended(e) if e.rev == Rev(2)));
    }

    #[test]
    fn observe_updates_time_without_rev() {
        use deck_api::{
            AgentSession, ExternalSession, ExternalSource, Freshness, HostId, ObservationSource,
            Ownership, Provider, SessionState,
        };
        let mut store = MemoryStore::default();
        let id = SessionId("s".into());
        let session = AgentSession {
            id: id.clone(),
            provider: Provider::ClaudeCode,
            role: None,
            ownership: Ownership::External(ExternalSession {
                source: ExternalSource::AgentsCli,
            }),
            state: SessionState::Idle,
            observed: None,
            freshness: Freshness::Unobserved,
            host: HostId("h".into()),
            cwd: None,
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        };
        store
            .commit(at(), vec![DeckEvent::SessionUpdated(session)])
            .unwrap();
        let observation = SessionObservation {
            at: at(),
            source: ObservationSource::AgentsCli,
        };
        store.observe(&id, observation.clone()).unwrap();
        let state = store.state().unwrap();
        assert_eq!(state.rev, Rev(1), "observe は rev を進めない");
        assert_eq!(state.sessions[0].observed, Some(observation.clone()));
        assert_eq!(
            store.observe(&SessionId("none".into()), observation),
            Err(StoreError::NotFound)
        );
    }

    #[test]
    fn duplicate_message_seq_conflicts() {
        let message = deck_api::ConversationMessage {
            attachments: Vec::new(),
            session: SessionId("s".into()),
            seq: 1,
            role: deck_api::MessageRole::User,
            blocks: vec![],
            at: at(),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
        };
        let mut store = MemoryStore::default();
        store
            .commit(at(), vec![DeckEvent::MessageAppended(message.clone())])
            .unwrap();
        assert!(matches!(
            store.commit(at(), vec![DeckEvent::MessageAppended(message)]),
            Err(StoreError::Conflict(_))
        ));
    }
}
