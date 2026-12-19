//! テスト用のメモリ上の保存。deck-service の担当が、SQLite の実装を待たずにテストするために使う。
//! 本物と同じ取り決め（出来事ごとに rev を進める、保存しない出来事を断る）を守る。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deck_api::{
    ApprovalMode, AttentionId, AttentionItem, AttentionStatus, CoordinatorId, DeckEvent,
    EventEnvelope, GitHubItem, IdempotencyKey, MessagePage, MessagePageQuery, ProgressReport,
    ProjectId, ProjectMod, QueuedMessageId, ReportId, Rev, SessionId, SessionObservation, ThreadId,
    ThreadListItem, ThreadPage, ThreadPost, ThreadPostId, TimelineEntry, TimelinePage,
    TimelineQuery, Timestamp, UiNote, UiNoteId,
};

use crate::{
    AgentConfigStore, AttentionLimitStore, AttentionPressureStore, BoardItem, BoardMove,
    BoardSyncStore, CoordinatorRecord, CoordinatorSessionRecord, CoordinatorStore, DeckStore,
    EventsSince, HarnessStore, IdempotentResponse, OUTBOX_MAX_ATTEMPTS, OutboxEntry, PressureAudit,
    PressureCommit, QueueTarget, QueuedRecord, SendQueueStore, SpanDetailRecord, SpanFilter,
    StoreError, StoreWrite, StoredSettingsResponse, StoredState, TimelineScope, TraceStore,
    TrackRecord, UiPickStore, attach_span_detail, merge_span_detail, span_elapsed_ms,
    span_replaces,
};

#[derive(Debug, Default, Clone)]
pub struct MemoryStore {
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
    send_queue: Vec<QueuedRecord>,
    agent_config_uses: Vec<(SessionId, deck_api::AgentConfigUse)>,
    launch_stamps: Vec<(SessionId, deck_api::LaunchStamp)>,
    project_harnesses: BTreeMap<ProjectId, deck_api::ProjectHarness>,
    attention_limits: BTreeMap<ProjectId, deck_api::ProjectAttentionLimit>,
    pressure: BTreeMap<ProjectId, deck_api::PressureRecord>,
    settings_responses:
        BTreeMap<(String, String, ProjectId, IdempotencyKey), StoredSettingsResponse>,
    pressure_audit: Vec<PressureAudit>,
    reservations: Vec<crate::Reservation>,
    emergencies: Vec<crate::EmergencyEvidence>,
    /// 立てると、新ポリシーの確定（[`AttentionPressureStore::commit_pressure`]）が何も書かずに失敗する
    /// （確定の障害のテスト用。複製とも共有する）。
    pressure_fault: Arc<AtomicBool>,
    /// 0 でない間、`commit_pressure` の前に別の書き手が世代を1つ進めたことにして、数を1つ減らす
    /// （読んだあとの競合のテスト用。複製とも共有する）。
    pressure_race: Arc<std::sync::atomic::AtomicUsize>,
    /// 立てると、新ポリシーの測定の読み出し（[`AttentionPressureStore::active_reservations`]）が失敗する
    /// （測定の障害のテスト用。複製とも共有する）。
    measure_fault: Arc<AtomicBool>,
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
}

impl MemoryStore {
    /// 新ポリシーの確定を失敗させる印。立てている間、`commit_pressure` は何も書かずに失敗する。
    pub fn pressure_fault(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.pressure_fault)
    }

    /// 次の `n` 回の新ポリシーの確定の直前に、別の書き手が世代を進めたことにする（読んだあとの競合）。
    pub fn pressure_race(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.pressure_race)
    }

    /// 新ポリシーの測定の読み出しを失敗させる印。立てている間、`active_reservations` は失敗する。
    pub fn measure_fault(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.measure_fault)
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
    fn queued_messages(&self, target: &QueueTarget) -> Result<Vec<QueuedRecord>, StoreError> {
        Ok(self
            .send_queue
            .iter()
            .filter(|r| &r.target == target)
            .cloned()
            .collect())
    }

    fn queue_targets(&self) -> Result<Vec<QueueTarget>, StoreError> {
        let mut targets: Vec<QueueTarget> = Vec::new();
        for record in &self.send_queue {
            if !targets.contains(&record.target) {
                targets.push(record.target.clone());
            }
        }
        Ok(targets)
    }

    fn queued_message(&self, id: &QueuedMessageId) -> Result<Option<QueuedRecord>, StoreError> {
        Ok(self.send_queue.iter().find(|r| &r.id == id).cloned())
    }

    fn put_queued_message(&mut self, record: &QueuedRecord) -> Result<(), StoreError> {
        match self.send_queue.iter_mut().find(|r| r.id == record.id) {
            Some(stored) => stored.text = record.text.clone(),
            None => self.send_queue.push(record.clone()),
        }
        Ok(())
    }

    fn remove_queued_message(&mut self, id: &QueuedMessageId) -> Result<bool, StoreError> {
        let before = self.send_queue.len();
        self.send_queue.retain(|r| &r.id != id);
        Ok(self.send_queue.len() != before)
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
            .cloned())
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
                StoredSettingsResponse {
                    fingerprint: saved.fingerprint,
                    status: saved.status,
                    headers: saved.headers,
                    body: saved.body,
                },
            );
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

    fn reserve_admission(
        &mut self,
        new: crate::Reservation,
        max_active: u64,
        _now: Timestamp,
    ) -> Result<crate::ReserveOutcome, StoreError> {
        use crate::{ReservationState, ReserveOutcome};
        // 期限にかかわらず、解放が確定するまで計上する。同じ要求の行は上書きしない。
        let counted = |r: &crate::Reservation| {
            matches!(
                r.state,
                ReservationState::Reserved | ReservationState::Quarantined
            )
        };
        if let Some(row) = self
            .reservations
            .iter()
            .find(|r| r.project == new.project && r.request_id == new.request_id)
        {
            return Ok(match row.state {
                ReservationState::Reserved => ReserveOutcome::Existing,
                ReservationState::Quarantined => ReserveOutcome::Quarantined,
                ReservationState::Released(_) => ReserveOutcome::AlreadyReleased,
            });
        }
        if new.binding.is_some()
            && self
                .reservations
                .iter()
                .any(|r| r.project == new.project && r.binding == new.binding)
        {
            return Err(StoreError::Conflict(
                "結び付けは別の要求の予約が既に持っている（結び付けは企画内で一意）".into(),
            ));
        }
        let active = self
            .reservations
            .iter()
            .filter(|r| r.project == new.project && counted(r))
            .count() as u64;
        if active >= max_active {
            return Ok(ReserveOutcome::Full);
        }
        self.reservations.push(new);
        Ok(ReserveOutcome::Reserved)
    }

    fn active_reservations(
        &self,
        project: &ProjectId,
        _now: Timestamp,
    ) -> Result<Vec<crate::Reservation>, StoreError> {
        if self.measure_fault.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::Io("測定の読み出しに失敗した（試験用）".into()));
        }
        Ok(self
            .reservations
            .iter()
            .filter(|r| {
                &r.project == project
                    && matches!(
                        r.state,
                        crate::ReservationState::Reserved | crate::ReservationState::Quarantined
                    )
            })
            .cloned()
            .collect())
    }

    fn release_reservations(
        &mut self,
        project: &ProjectId,
        evidence: &[crate::ReleaseEvidence],
        _at: Timestamp,
    ) -> Result<usize, StoreError> {
        release_in(&mut self.reservations, project, evidence, true)
    }

    fn quarantine_unbound_reservations(
        &mut self,
        project: &ProjectId,
    ) -> Result<Vec<String>, StoreError> {
        let mut ids = Vec::new();
        for r in self.reservations.iter_mut().filter(|r| {
            &r.project == project
                && r.binding.is_none()
                && r.state == crate::ReservationState::Reserved
        }) {
            r.state = crate::ReservationState::Quarantined;
            ids.push(r.request_id.clone());
        }
        ids.sort();
        Ok(ids)
    }

    fn expire_reservations(
        &mut self,
        project: &ProjectId,
        now: Timestamp,
    ) -> Result<Vec<String>, StoreError> {
        let mut ids = Vec::new();
        for r in self.reservations.iter_mut().filter(|r| {
            &r.project == project
                && r.state == crate::ReservationState::Reserved
                && r.expires_at <= now
        }) {
            r.state = crate::ReservationState::Quarantined;
            ids.push(r.request_id.clone());
        }
        ids.sort();
        Ok(ids)
    }

    fn commit_emergency(
        &mut self,
        at: Timestamp,
        events: Vec<DeckEvent>,
        write: crate::EmergencyWrite,
    ) -> Result<Rev, StoreError> {
        use crate::EmergencyState;
        let e = &write.evidence;
        if self.emergencies.iter().any(|old| {
            old.project == e.project
                && old.target == e.target
                && old.decision_kind == e.decision_kind
                && old.premise == e.premise
                && old.state == EmergencyState::Presented
        }) {
            return Err(StoreError::Conflict(
                "同じ緊急の判断が既に提示されている".into(),
            ));
        }
        // 判断が失敗したら（写しに当てはめて入れ替えるので）証跡も監査も残さない。
        let rev = self.write(
            at,
            StoreWrite {
                events,
                moves: Vec::new(),
                response: None,
                releases: Vec::new(),
            },
        )?;
        self.emergencies.retain(|old| {
            !(old.project == e.project
                && old.target == e.target
                && old.decision_kind == e.decision_kind
                && old.premise == e.premise)
        });
        self.emergencies.push(write.evidence);
        self.pressure_audit.extend(write.audit);
        Ok(rev)
    }

    fn append_pressure_audit(&mut self, audit: Vec<PressureAudit>) -> Result<(), StoreError> {
        self.pressure_audit.extend(audit);
        Ok(())
    }

    fn emergency_evidence(
        &self,
        project: &ProjectId,
    ) -> Result<Vec<crate::EmergencyEvidence>, StoreError> {
        Ok(self
            .emergencies
            .iter()
            .filter(|e| &e.project == project)
            .cloned()
            .collect())
    }

    fn close_emergency(&mut self, attention: &deck_api::AttentionId) -> Result<(), StoreError> {
        for e in self
            .emergencies
            .iter_mut()
            .filter(|e| &e.attention == attention)
        {
            e.state = crate::EmergencyState::Closed;
        }
        Ok(())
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

impl DeckStore for MemoryStore {
    fn write(&mut self, at: Timestamp, write: StoreWrite) -> Result<Rev, StoreError> {
        self.write_with_records(at, write, &[])
    }

    fn write_with_records(
        &mut self,
        at: Timestamp,
        write: StoreWrite,
        records: &[TrackRecord],
    ) -> Result<Rev, StoreError> {
        if let Some(IdempotentResponse { key, .. }) = &write.response
            && self.responses.contains_key(key)
        {
            return Err(StoreError::idempotency_known(key));
        }
        // 途中で失敗したら何も記録しないように、写しに当てはめてから入れ替える。
        let mut next = self.clone();
        let opened: Vec<AttentionId> = write
            .events
            .iter()
            .filter_map(|event| match event {
                DeckEvent::AttentionOpened(item) => Some(item.id.clone()),
                _ => None,
            })
            .collect();
        for mut event in write.events {
            let rev = Rev(next.state.rev.0 + 1);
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
                session.started_at = Some(*next.started.entry(session.id.clone()).or_insert(at));
                // 再起動のあとの扱いも、本物と同じく渡したときだけ変わり、ほかの版は前の扱いを持つ。
                if let Some(handling) = &session.restart_handling
                    && next
                        .restart_handlings
                        .get(&session.id)
                        .is_none_or(|latest| handling.at >= latest.at)
                {
                    next.restart_handlings
                        .insert(session.id.clone(), handling.clone());
                }
                session.restart_handling = next.restart_handlings.get(&session.id).cloned();
            }
            next.apply(&event)?;
            // 紐づけの時刻は、本物と同じく最初に足したときのまま。外したら消す。
            match &event {
                DeckEvent::BindingAdded(binding) => {
                    next.state.bound_at.entry(binding.clone()).or_insert(at);
                }
                DeckEvent::BindingRemoved(binding) => {
                    next.state.bound_at.remove(binding);
                }
                _ => {}
            }
            next.state.rev = rev;
            next.events.push(EventEnvelope {
                rev: next.state.rev,
                at,
                event,
            });
        }
        // 判断の作成と同じ書き込みで、生成側が渡した企画・要求 ID・判断の ID が全部一致する予約だけを解放する
        // （本物と同じ。`next` に当てるので、失敗すれば判断も解放も残らない）。
        crate::reject_duplicate_release_decisions(&write.releases)?;
        for release in &write.releases {
            if !opened.contains(&release.decision) {
                return Err(StoreError::Conflict(
                    "解放を求める判断が、この書き込みで作る判断にない".into(),
                ));
            }
            let proof = crate::ReleaseEvidence::Decision {
                request_id: release.request_id.clone(),
                decision: release.decision.clone(),
            };
            release_in(&mut next.reservations, &release.project, &[proof], false)?;
        }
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

    fn latest_message_seqs(
        &self,
        sessions: &[SessionId],
    ) -> Result<HashMap<SessionId, u32>, StoreError> {
        let mut out = HashMap::new();
        for m in &self.messages {
            if sessions.contains(&m.session) {
                let seq = out.entry(m.session.clone()).or_insert(m.seq);
                *seq = (*seq).max(m.seq);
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

/// 証跡を予約（企画・要求 ID・結び付けが全部一致するもの）と照合して解放する。全件を先に照合し、1件でも
/// 結べなければ何も解放しない。`release_quarantined` が偽なら、隔離中の予約は外さない。
fn release_in(
    reservations: &mut [crate::Reservation],
    project: &ProjectId,
    evidence: &[crate::ReleaseEvidence],
    release_quarantined: bool,
) -> Result<usize, StoreError> {
    let mut targets = Vec::new();
    for proof in evidence {
        let (Some(binding), Some(reason)) = (proof.binding(), proof.reason()) else {
            return Err(StoreError::Conflict(
                "予約の解放には、結び付いた起動・判断の ID か取消の証跡が要る".into(),
            ));
        };
        let Some(index) = reservations
            .iter()
            .position(|r| &r.project == project && r.request_id == proof.request_id())
        else {
            return Err(StoreError::Conflict(
                "証跡が結び付く予約がない（企画・要求 ID が一致しない）".into(),
            ));
        };
        if reservations[index].binding.as_deref() != Some(binding.as_str()) {
            return Err(StoreError::Conflict(
                "証跡が予約の結び付けと一致しない（別の予約の証跡、または結べない予約）".into(),
            ));
        }
        targets.push((index, reason));
    }
    let mut released = 0;
    for (index, reason) in targets {
        let r = &mut reservations[index];
        let open = r.state == crate::ReservationState::Reserved
            || (release_quarantined && r.state == crate::ReservationState::Quarantined);
        if open {
            r.state = crate::ReservationState::Released(reason);
            released += 1;
        }
    }
    Ok(released)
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
            by_policy: None,
            reversal: None,
            display: None,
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
