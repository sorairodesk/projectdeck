//! 利用者と bot の発言を、動いている Codex の会話へ渡す（#90）。
//!
//! 発言はどれも、いったん順番待ち（`send_queue`・`bot_outbox`）に入れる。渡す前に「渡している」の印を保存し、
//! [`AgentRuntime::start_turn`] で渡す。`Ok` は積んだだけなので、受け付けられたという合図が来てから、行を消す。断られたか、
//! 届いたか分からない発言は、印を残す。残っている間は後ろの発言も渡さず、どうするかを利用者が決める。ひとりでに渡し直す
//! ことはない。
//!
//! bot の発言は、停止と保護の許可を持ったまま渡す。許可 → 「bot の仕事を受けた」の記録 → 印 → 渡す、の順にする。
//! 記録を印より後にすると、記録を残せないときに印だけが残り、後ろの発言まで止まる。
//!
//! どれも `runtime` のロックを持ったまま呼ぶ。

use std::sync::atomic::Ordering;

use deck_agent::{AgentError, AgentRuntime, new_session_id};
use deck_api::*;
use deck_store::{
    Accepted, Attempt, IdempotentResponse, MarkState, MessageEnd, MessageQueue, MessageRef,
    NewBotMessage, NewExecutorBinding, NewMessage, QueueTarget, QueuedRecord, StoreError,
};
use serde_json::{Value, json};

use super::bot_control::gate::BotPermit;
use super::bot_send::queued;
use super::executor_guard::is_leaving;
use super::revive::unresumable_session;
use super::send_queue::{Next, bot_ref, user_ref};
use super::{Service, conflict, internal, is_ended, lock};

/// 断られたわけを残す長さ（文字数）。
const REASON_CHARS: usize = 200;

/// 渡らずに残った発言（[`Service::codex_stuck`]）。
pub(super) struct Stuck {
    pub(super) message: QueuedMessageId,
    pub(super) since: Timestamp,
    pub(super) why: &'static str,
}

/// 版の切り替えの準備中に、Codex の会話への発言を断る文。
const DRAINING_CODEX: &str = "版の切り替えの準備中なので、Codex の会話には今は送れない。切り替えると、この会話は終わり、続きはできない";

/// 版の切り替えの準備中なので断られただけか。何も残していないので、切り替えたあとに、別の相手へ送り直せる。
pub(super) fn is_codex_drain_refusal(message: &str) -> bool {
    message == DRAINING_CODEX
}

/// 渡した発言。結果を書けるまで覚えておく。
#[derive(Debug, Clone)]
struct Turn {
    session: SessionId,
    message: MessageRef,
    attempt: Attempt,
    /// 渡した本文。
    text: String,
    /// 分かったが、まだ保存先に書いていない結果。
    end: Option<MessageEnd>,
}

#[derive(Debug, Default)]
pub(crate) struct Turns {
    turns: Vec<Turn>,
    /// 結果を書けなかったことを、前に知らせた文。同じ文は、もう出さない。
    complained: Option<String>,
}

/// 渡せなかった結果。途中で切ると秘密の形が分からなくなるので、伏せてから切る。
pub(super) fn rejected(reason: &str) -> MessageEnd {
    let reason = crate::redact::redacted(reason);
    MessageEnd::Rejected(reason.chars().take(REASON_CHARS).collect())
}

impl Service {
    /// Codex の会話なら、発言を渡しても受け取れるか。もう終わる会話と、版の切り替えで終わる会話なら断る。
    pub(super) fn ensure_codex_listens(&self, session: &AgentSession) -> Result<(), ApiError> {
        if session.provider != Provider::Codex {
            return Ok(());
        }
        // 閉じている途中は、状態が「作業中」のまま残ることがある。
        if is_ended(session.state) || is_leaving(session) || self.is_ending(&session.id) {
            return Err(unresumable_session());
        }
        match self.draining() {
            true => Err(conflict(DRAINING_CODEX).with_hint(ApiErrorHint::RetryLater)),
            false => Ok(()),
        }
    }

    /// Codex の会話への [`Service::send_message`]。「今すぐ伝える」も、ふつうに並べる（割り込む渡し方がない）。
    pub(super) fn send_to_codex(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        request: &SendRequest,
        person: bool,
        print: String,
    ) -> Result<SendOutcome, ApiError> {
        let key = &request.idempotency_key;
        let target = QueueTarget::Session(id.clone());
        let known = || -> Result<Option<SendOutcome>, ApiError> {
            let known: Option<SendOutcome> = Self::replay(&lock(&self.inner), key, &print)?;
            Ok(known.map(|outcome| {
                self.mark_queued_attachments(&target, request, None, true);
                SendOutcome {
                    duplicate: true,
                    ..outcome
                }
            }))
        };
        if let Some(outcome) = known()? {
            return Ok(outcome);
        }
        let prepared = self.prepare_attachments(request)?;
        self.pump_locked(runtime);
        self.ensure_codex_listens(&self.owned_session(id)?)?;
        self.ensure_not_restoring(id)?;
        let row = self.queue_row(target.clone(), &prepared.text(&request.text), key);
        let added = row.id.clone();
        let outcome = queued();
        let response = IdempotentResponse {
            key: key.clone(),
            response: Self::remembered(print.clone(), &outcome).map_err(internal)?,
        };
        let message = NewMessage::User(row);
        let accepted = lock(&self.inner)
            .store
            .accept_message(&message, Some(&response))?;
        match accepted {
            Accepted::Queued => {}
            Accepted::Ended => return Err(unresumable_session()),
            Accepted::KeyKnown(_) => {
                return known()?.ok_or_else(|| conflict("この idempotency_key は使われている"));
            }
        }
        self.mark_attachments_sent(&prepared);
        if person {
            self.note_person_row(runtime, id, added);
        }
        self.took_from_user(runtime, id);
        Ok(outcome)
    }

    /// 画面の指示メモを、利用者の発言として、Codex の会話の順番待ちに入れる。再送の鍵は、呼ぶ側が見ている。
    pub(super) fn send_note_to_codex(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        text: &str,
    ) -> Result<SendOutcome, ApiError> {
        self.ensure_codex_listens(&self.owned_session(id)?)?;
        self.ensure_not_restoring(id)?;
        let key = IdempotencyKey(text.to_owned());
        let row = self.queue_row(QueueTarget::Session(id.clone()), text, &key);
        let accepted = lock(&self.inner)
            .store
            .accept_message(&NewMessage::User(row), None)?;
        if accepted == Accepted::Ended {
            return Err(unresumable_session());
        }
        self.took_from_user(runtime, id);
        Ok(queued())
    }

    /// 利用者の発言を受けた後、渡せれば渡す。発言はもう受けたので、ここの失敗では断らない。
    fn took_from_user(&self, runtime: &mut dyn AgentRuntime, id: &SessionId) {
        if let Err(error) = self.user_moved(id) {
            eprintln!("deck-service: {id} の再開の判断待ちを閉じられない: {error}");
        }
        // 待つ間に採用を外した作業への bot の発言を、先に外す（#1709）。
        match self.drop_withdrawn_messages() {
            Ok(()) => self.deliver_next(runtime, &QueueTarget::Session(id.clone())),
            Err(error) => eprintln!(
                "deck-service: 採用を外した作業への発言を外せないので、今は渡さない: {error}"
            ),
        }
        // 渡した会話を、すぐ「作業中」と見せる。
        self.pump_locked(runtime);
    }

    /// 手が空いていて、今渡せば受け取れる Codex の世代。
    fn free_generation(&self, runtime: &dyn AgentRuntime, id: &SessionId) -> Option<String> {
        let free = self.session_ready(runtime, id) && runtime.can_run_now(id);
        free.then(|| self.ready_generation(id))?
    }

    /// 今ためれば、すぐに渡る Codex の会話か。読めなければ、渡らないとする。
    pub(super) fn codex_is_free(&self, runtime: &dyn AgentRuntime, id: &SessionId) -> bool {
        let waiting = self.has_queued(&QueueTarget::Session(id.clone()));
        self.free_generation(runtime, id).is_some() && waiting.is_ok_and(|waiting| !waiting)
    }

    /// 手の空いた Codex に、先頭の発言を渡す。渡す前に印を保存し、渡せたかは [`Self::turn_ended`] で聞く。出来事は
    /// 取り出さない（`send_to_codex` からも呼ぶ）。許可を取れないか、記録を残せない bot の発言は、印を付けずに残す。
    pub(super) fn hand_to_codex(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        next: Next,
        now: Timestamp,
    ) {
        let (message, text) = match &next {
            Next::User(record) => (user_ref(record), record.text.clone()),
            Next::Bot(bot) => (bot_ref(bot), bot.message.text.clone()),
            Next::Old(_) => return,
        };
        let Some(generation) = self.free_generation(runtime, id) else {
            return;
        };
        let attempt = match new_session_id() {
            Ok(id) => id.0,
            Err(error) => {
                eprintln!("deck-service: 発言を渡す試みの ID を作れない: {error}");
                return;
            }
        };
        let target = QueueTarget::Session(id.clone());
        let permit = match &next {
            Next::Bot(bot) => match self.permit_for_codex(runtime, id, &bot.message.repos, now) {
                Some(permit) => Some(permit),
                None => return,
            },
            _ => None,
        };
        let turn = Turn {
            session: id.clone(),
            message,
            attempt: Attempt {
                generation,
                attempt,
            },
            text,
            end: None,
        };
        let started = lock(&self.inner)
            .store
            .start_message(now, &turn.message, &turn.attempt);
        let turn = match started {
            // 渡してよいのは、印を付けたときに読んだ本文だけ。
            Ok(Some(
                NewMessage::User(QueuedRecord { text, .. })
                | NewMessage::Bot(NewBotMessage { text, .. }),
            )) => Turn { text, ..turn },
            Ok(None) => return,
            Err(error) => {
                drop(permit);
                // 印だけは付いていることがある。付いていれば「渡していない」と書き、いなければ、しばらくしてやり直す。
                let why = format!("発言を渡す印を書けないので渡さない: {error}");
                self.retry_later(&target, now, &why);
                lock(&self.codex_turns).turns.push(Turn {
                    end: Some(rejected(&why)),
                    ..turn
                });
                return self.write_turn_ends();
            }
        };
        let attempt = turn.attempt.attempt.clone();
        let sent = runtime.start_turn(id, &turn.text, &attempt);
        // 後始末は bot への知らせを積むので、その前に放す。
        drop(permit);
        lock(&self.codex_turns).turns.push(turn);
        // 失敗は、何も渡していないと言えるときだけ返る。
        if let Err(error) = sent {
            self.turn_ended(&attempt, rejected(&error.to_string()));
            self.write_turn_ends();
        }
    }

    /// bot の発言を渡す許可を取り、「bot の仕事を受けた」と停止ポートに残す。停止はフェンスを閉じる前に許可が空くのを待つ
    /// ので、渡し終えるまで許可を持てば、閉じた後に記録なしで渡ることはない。
    fn permit_for_codex(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        repos: &[RepoRef],
        now: Timestamp,
    ) -> Option<BotPermit<'_>> {
        let retry = |error: &dyn std::fmt::Display| {
            let why = format!("bot の発言を {id} に渡せない: {error}");
            self.retry_later(&QueueTarget::Session(id.clone()), now, &why);
        };
        let target = self.bot_target_of(id, repos);
        let target = target.inspect_err(|error| retry(error)).ok()?;
        self.bot_boundary("bot_deliver");
        let permit = self.bot.gate.permit(&target)?;
        match self.mark_for_bot(runtime, id) {
            Ok(()) => Some(permit),
            // 終わる途中。会話が終わってから片付ける（`codex_undelivered.rs`）。
            Err(AgentError::NotReaped) => None,
            Err(error) => {
                retry(&error);
                None
            }
        }
    }

    /// 渡した発言の結果が分かった。保存は [`Self::write_turn_ends`]。
    pub(super) fn turn_ended(&self, attempt: &str, end: MessageEnd) {
        let mut turns = lock(&self.codex_turns);
        let mut turns = turns.turns.iter_mut();
        if let Some(turn) = turns.find(|turn| turn.attempt.attempt == attempt) {
            turn.end = Some(end);
        }
    }

    /// 分かった結果を、古い順に保存先へ書く。書けなければ残し、次の回に書き直す。その間は印が残るので、後ろの発言は
    /// 渡らない。
    pub(super) fn write_turn_ends(&self) {
        loop {
            let next = |turns: &Turns| {
                let mut turns = turns.turns.iter();
                turns.find_map(|turn| Some((turn.clone(), turn.end.clone()?)))
            };
            let Some((turn, end)) = next(&lock(&self.codex_turns)) else {
                return;
            };
            if let Err(error) = self.write_turn_end(&turn, &end) {
                let complaint = error.to_string();
                let mut turns = lock(&self.codex_turns);
                if turns.complained.as_ref() != Some(&complaint) {
                    let id = &turn.message.id;
                    eprintln!("deck-service: 発言 {id} を渡した結果を書けない: {complaint}");
                    turns.complained = Some(complaint);
                }
                return;
            }
            let mut turns = lock(&self.codex_turns);
            turns.complained = None;
            turns.turns.retain(|kept| kept.attempt != turn.attempt);
        }
    }

    fn write_turn_end(&self, turn: &Turn, end: &MessageEnd) -> Result<(), StoreError> {
        let accepted = *end == MessageEnd::Accepted;
        if accepted {
            // 行を消すと、送り直しでも印を戻せない。消す前に置く（#1566）。
            self.mark_delivered_attachments(&turn.text);
        }
        let now = self.clock.now();
        let written =
            lock(&self.inner)
                .store
                .finish_message(now, &turn.message, &turn.attempt, end)?;
        if accepted {
            let mut retry = lock(&self.queue_retry);
            retry.by_person.remove(&turn.message.id);
        }
        self.queue_dirty.store(true, Ordering::SeqCst);
        // 印の変化は出来事にならないので、画面に順番待ちを取り直させる。
        self.show_again(&turn.session);
        if written
            && turn.message.queue == MessageQueue::Bot
            && let MessageEnd::Rejected(reason) = end
        {
            self.tell_rejected(&turn.session, &turn.text, reason);
        }
        Ok(())
    }

    /// 発言が渡らずに残っていて、利用者が片付けるまで後ろも渡らない Codex の会話なら、そのわけ（#2175）。だれの発言が
    /// 残っても、後ろは止まる。
    pub(super) fn codex_stuck(&self, id: &SessionId) -> Result<Option<Stuck>, StoreError> {
        let target = QueueTarget::Session(id.clone());
        let marks = lock(&self.inner).store.message_marks(&target)?;
        let stuck = marks.into_iter().find_map(|(message, mark)| {
            let why = match mark.state {
                MarkState::Sending => return None,
                MarkState::Rejected => "前の発言を Codex が断ったので、この会話は止まっている。利用者が会話の画面で、その発言を直すか、もう一度送るか、取り消すまで、後ろの発言は渡らない",
                MarkState::Unknown => "前の発言が Codex に届いたか分からないので、この会話は止まっている。利用者が会話の画面で確かめて、もう一度送るか取り消すまで、後ろの発言は渡らない",
            };
            Some(Stuck {
                message: message.id,
                since: mark.at,
                why,
            })
        });
        Ok(stuck)
    }

    /// bot と窓口への返事に添える、[`Self::codex_stuck`] のわけ。読めなければ添えない。
    pub(super) fn codex_stuck_note(&self, id: &SessionId) -> Option<&'static str> {
        self.codex_stuck(id)
            .unwrap_or_else(|error| {
                eprintln!("deck-service: {id} の発言が渡らずに残っているかを読めない: {error}");
                None
            })
            .map(|stuck| stuck.why)
    }

    /// `deck_state` の Codex の会話に、止まっているわけを付ける。もう送れない会話（`note` がない）には付けない。
    pub(crate) fn mark_stuck_codex(&self, summary: &mut Value) {
        let sessions = summary.get_mut("sessions").and_then(Value::as_array_mut);
        for session in sessions.into_iter().flatten() {
            if session["provider"] == json!(Provider::Codex)
                && session.get("note").is_some()
                && let Some(id) = session["id"].as_str().map(|id| SessionId(id.into()))
                && let Some(why) = self.codex_stuck_note(&id)
            {
                session["note"] = json!(format!(
                    "Codex の会話。{why}。終わるまで、同じ作業は start_track_session で始められない"
                ));
            }
        }
    }

    /// 渡して、結果をまだ書いていない発言か。
    pub(super) fn awaits_result(&self, message: &MessageRef) -> bool {
        let turns = lock(&self.codex_turns);
        turns.turns.iter().any(|turn| turn.message == *message)
    }

    /// 終わり始めた Codex の返事を待っていた発言を「届いたか分からない」にする。この後で返事が来れば、直る。
    pub(super) fn lose_turn(&self, binding: &NewExecutorBinding) -> Result<(), StoreError> {
        let now = self.clock.now();
        let why = queued_reasons::EXECUTOR_GONE;
        let lost = lock(&self.inner)
            .store
            .lose_messages(now, &binding.generation, why)?;
        if lost > 0 {
            self.show_again(&binding.session);
        }
        Ok(())
    }

    /// いなくなった Codex の返事を、もう待たない。書けていない結果は残す。
    pub(super) fn forget_turn(&self, id: &SessionId) {
        let mut turns = lock(&self.codex_turns);
        let over = |turn: &Turn| turn.session == *id && turn.end.is_none();
        turns.turns.retain(|turn| !over(turn));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use std::sync::mpsc;
    use std::time::Duration;

    use deck_agent::fake::{FakeAgentRuntime, RuntimeCall};
    use deck_agent::{
        ExecutorSignal, ImageInput, LaunchGeneration, LaunchSpec, PermissionDecision,
        StartedSession,
    };
    use deck_store::fake::MemoryStore;

    use super::super::bot_control::scope;
    use super::super::bot_send::BotSent;
    use super::super::checkpoints::tests::{service_over, work_session};
    use super::super::dot_writes::DotWrite;
    use super::super::executor_guard::tests::started;
    use super::*;
    use crate::coordinator::GLOBAL_COORDINATOR;

    /// `started` が起こす世代。
    const GENERATION: LaunchGeneration = LaunchGeneration(7);

    /// 偽の実行役と、手の空いた Codex の会話を持つサービス。
    struct Desk {
        service: Service,
        runtime: FakeAgentRuntime,
        id: SessionId,
        /// 印を付けた後で失敗を返す。
        fail_after_start: Arc<AtomicBool>,
        home: tempfile::TempDir,
    }

    impl Desk {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let store = MemoryStore::default();
            let fail_after_start = store.fail_after_start.clone();
            let service = service_over(home.path(), Box::new(store));
            let base = work_session(&service, home.path());
            let id = started(&service, home.path());
            let mut session = service.owned_session(&base).unwrap();
            session.id = id.clone();
            session.provider = Provider::Codex;
            let now = service.clock.now();
            service
                .record(
                    &mut lock(&service.inner),
                    now,
                    DeckEvent::SessionUpdated(session),
                )
                .unwrap();
            let mut runtime = FakeAgentRuntime::default();
            runtime.owned.push(id.clone());
            Self {
                service,
                runtime,
                id,
                fail_after_start,
                home,
            }
        }

        fn ready() -> Self {
            let mut desk = Self::new();
            desk.hear(desk.ready_signal(GENERATION));
            desk
        }

        fn ready_signal(&self, generation: LaunchGeneration) -> ExecutorSignal {
            ExecutorSignal::Ready {
                session: self.id.clone(),
                generation,
                thread_id: "th".into(),
                prompted: false,
            }
        }

        fn hear(&mut self, signal: ExecutorSignal) {
            self.runtime.pending_signals.push(signal);
            self.service.pump_locked(&mut self.runtime);
        }

        /// 会話の状態を変える。
        fn turn_to(&mut self, state: SessionState) {
            let mut session = self.service.owned_session(&self.id).unwrap();
            session.state = state;
            let event = DeckEvent::SessionUpdated(session);
            self.runtime.pending_events.push_back(event);
            self.service.pump_locked(&mut self.runtime);
        }

        fn say(&mut self, text: &str) {
            assert!(self.try_say(text).unwrap().queued);
        }

        fn try_say(&mut self, text: &str) -> Result<SendOutcome, ApiError> {
            let request = SendRequest {
                text: text.into(),
                attachments: Vec::new(),
                interrupt: false,
                idempotency_key: IdempotencyKey(text.into()),
            };
            let (service, id) = (&self.service, self.id.clone());
            service.send_to_codex(&mut self.runtime, &id, &request, true, text.into())
        }

        /// 会話の作業を、自動で始める番の来た Track にする。
        fn start_automatically(&self) -> TrackId {
            let repo = RepoRef {
                owner: "o".into(),
                name: "r".into(),
            };
            let work = WorkRef {
                project: ProjectId("p".into()),
                repo: repo.clone(),
                issue: IssueNumber(1),
            };
            let now = self.service.clock.now();
            let track = Track {
                id: TrackId("t".into()),
                project: work.project.clone(),
                title: "T".into(),
                column: Column::Todo,
                priority: None,
                tags: Vec::new(),
                links: vec![TrackLink {
                    item: TrackItem::Issue(GitHubItem::new(repo, work.issue)),
                    origin: LinkOrigin::Auto,
                }],
                created_at: now,
                updated_at: now,
                archived_at: None,
                after: Vec::new(),
                // ぶつかりで待たせた作業の続きだけが、止まるように頼んだ Codex の会話に渡る（#2178）。
                auto_start: Some(AutoStart {
                    prompt: Some(super::super::overlap_watch::RESUME_MARK.into()),
                    started: None,
                }),
                lanes: Vec::new(),
                model: None,
            };
            let id = track.id.clone();
            let summary = WorkSummary {
                outside_author: None,
                triage: None,
                work: work.clone(),
                title: "W".into(),
                column: Column::Todo,
                priority: None,
                tags: Vec::new(),
                pr: None,
                updated_at: None,
            };
            let on_work = WorkBinding {
                target: BindingTarget::Work(work),
                session: self.id.clone(),
            };
            for event in [
                DeckEvent::WorkUpdated(summary),
                DeckEvent::TrackUpdated(track),
                DeckEvent::BindingAdded(on_work),
            ] {
                let inner = &mut lock(&self.service.inner);
                self.service.record(inner, now, event).unwrap();
            }
            id
        }

        /// bot が `text` を送る。渡さずにためる。
        fn post(&mut self, text: &str) {
            let id = self.id.clone();
            let sent = self
                .service
                .bot_send_to_session(&mut self.runtime, &id, text, &[]);
            assert_eq!(sent.unwrap(), BotSent::Queued(queued()));
        }

        /// 会話に、全体の bot を担当として付ける。
        fn assign(&self) {
            let global = CoordinatorId(GLOBAL_COORDINATOR.into());
            self.service.assign_worker(&self.id, &global);
        }

        fn deliver(&mut self) {
            let target = QueueTarget::Session(self.id.clone());
            self.service.deliver_next(&mut self.runtime, &target);
        }

        /// 渡した発言の本文と、試みの ID。
        fn handed(&self) -> Vec<(String, String)> {
            let calls = self.runtime.calls.iter();
            calls
                .filter_map(|call| match call {
                    RuntimeCall::StartTurn { text, attempt, .. } => {
                        Some((text.clone(), attempt.clone()))
                    }
                    _ => None,
                })
                .collect()
        }

        fn accept(&mut self, attempt: &str) {
            self.hear(ExecutorSignal::TurnAccepted {
                session: self.id.clone(),
                generation: GENERATION,
                attempt: attempt.into(),
            });
        }

        fn reject(&mut self, attempt: &str, reason: &str) {
            self.hear(ExecutorSignal::TurnRejected {
                session: self.id.clone(),
                generation: GENERATION,
                attempt: attempt.into(),
                reason: reason.into(),
            });
        }

        /// 順番待ちの行の、本文と状態とわけ。
        fn rows(&self) -> Vec<(String, Option<String>, Option<String>)> {
            let rows = self.service.session_queue(&self.id).unwrap().messages;
            let rows = rows.into_iter();
            rows.map(|row| (row.text, row.state, row.reason)).collect()
        }

        /// bot の発言をためて、渡したことにする。印は `marks` のときだけ付ける。会話の担当は、全体の bot にする。
        fn hand_bot(&mut self, text: &str, marks: bool) -> String {
            self.assign();
            let target = QueueTarget::Session(self.id.clone());
            let row = self
                .service
                .new_bot_message(target, Vec::new(), text.into());
            let message = MessageRef {
                queue: MessageQueue::Bot,
                id: row.id.clone(),
            };
            let attempt = Attempt {
                generation: GENERATION.to_string(),
                attempt: "try".into(),
            };
            {
                let store = &mut lock(&self.service.inner).store;
                store.put_bot_messages(&[row]).unwrap();
                if marks {
                    let now = self.service.clock.now();
                    let started = store.start_message(now, &message, &attempt);
                    assert!(started.unwrap().is_some());
                }
            }
            let id = attempt.attempt.clone();
            lock(&self.service.codex_turns).turns.push(Turn {
                session: self.id.clone(),
                message,
                attempt,
                text: text.into(),
                end: None,
            });
            id
        }

        /// 全体の bot への、作業の知らせ。
        fn told(&self) -> Vec<String> {
            self.service.keep_dot_results();
            let global = QueueTarget::Coordinator(CoordinatorId(GLOBAL_COORDINATOR.into()));
            let rows = lock(&self.service.inner).store.bot_messages_for(&global);
            let rows = rows.unwrap().into_iter();
            rows.map(|row| row.message.text).collect()
        }

        fn resend(&self) {
            let id = self.service.session_queue(&self.id).unwrap().messages[0]
                .id
                .clone();
            let request = ResendQueuedMessageRequest {
                idempotency_key: IdempotencyKey("again".into()),
            };
            self.service.resend_queued_message(&id, &request).unwrap();
        }
    }

    /// 「bot の仕事を受けた」の記録と、ターンの開始に、試験の仕掛けを挟んだ実行役。
    struct Probe<'a> {
        fake: &'a mut FakeAgentRuntime,
        /// 次の記録を、この失敗にする。
        mark: Option<AgentError>,
        on_turn: &'a mut (dyn FnMut() + Send),
    }

    impl AgentRuntime for Probe<'_> {
        fn executor_name(&self) -> &'static str {
            self.fake.executor_name()
        }
        fn live_sessions(&self) -> Vec<SessionId> {
            self.fake.live_sessions()
        }
        fn can_run_now(&self, id: &SessionId) -> bool {
            self.fake.can_run_now(id)
        }
        fn mark_bot_work(&mut self, _: &SessionId) -> Result<(), AgentError> {
            self.mark.take().map_or(Ok(()), Err)
        }
        fn start_turn(&mut self, id: &SessionId, text: &str, at: &str) -> Result<(), AgentError> {
            (self.on_turn)();
            self.fake.start_turn(id, text, at)
        }
        fn drain_events(&mut self) -> Vec<DeckEvent> {
            self.fake.drain_events()
        }
        fn start(&mut self, _: LaunchSpec) -> Result<StartedSession, AgentError> {
            unreachable!()
        }
        fn send(&mut self, _: &SessionId, _: &str) -> Result<SendOutcome, AgentError> {
            unreachable!()
        }
        fn send_with_images(
            &mut self,
            _: &SessionId,
            _: &str,
            _: &[ImageInput],
        ) -> Result<SendOutcome, AgentError> {
            unreachable!()
        }
        fn answer_permission(
            &mut self,
            _: &SessionId,
            _: &str,
            _: PermissionDecision,
        ) -> Result<(), AgentError> {
            unreachable!()
        }
        fn interrupt(&mut self, _: &SessionId) -> Result<(), AgentError> {
            unreachable!()
        }
        fn close(&mut self, _: &SessionId) -> Result<(), AgentError> {
            unreachable!()
        }
    }

    fn unsent(text: &str) -> (String, Option<String>, Option<String>) {
        (text.into(), None, None)
    }

    fn marked(
        text: &str,
        state: MarkState,
        reason: &str,
    ) -> (String, Option<String>, Option<String>) {
        (text.into(), Some(state.name().into()), Some(reason.into()))
    }

    /// 今の世代の準備ができたと聞くまでと、手が空いていない間は、印も付けない。
    #[test]
    fn a_message_waits_until_codex_can_take_it() {
        let mut desk = Desk::new();
        desk.say("a");
        desk.hear(desk.ready_signal(LaunchGeneration(8)));
        desk.deliver();
        assert_eq!(desk.rows(), [unsent("a")]);
        desk.service.queue_dirty.store(false, Ordering::SeqCst);
        desk.hear(desk.ready_signal(GENERATION));
        // 出来事がなくても、次の取り出しで渡す。
        assert!(desk.service.queue_dirty.load(Ordering::SeqCst));
        desk.runtime.busy.insert(desk.id.clone());
        desk.deliver();
        assert_eq!(desk.rows(), [unsent("a")]);
        desk.runtime.busy.clear();
        // 判断待ちの出来事を先に取り出していることがある。
        desk.turn_to(SessionState::WaitingPermission);
        desk.deliver();
        assert_eq!(desk.rows(), [unsent("a")]);
        assert!(desk.handed().is_empty());
        desk.turn_to(SessionState::Idle);
        desk.deliver();
        assert_eq!(desk.handed().len(), 1);
        assert_eq!(desk.rows()[0].1.as_deref(), Some("sending"));
        // 終わり始めたら、次を渡さない。
        let attempt = desk.handed()[0].1.clone();
        let screens = |desk: &Desk| lock(&desk.service.queue_retry).by_person.len();
        assert_eq!(screens(&desk), 1);
        desk.accept(&attempt);
        assert!(desk.rows().is_empty());
        assert_eq!(screens(&desk), 0);
        desk.service.executor_closing(&desk.id);
        let row = desk.service.queue_row(
            QueueTarget::Session(desk.id.clone()),
            "b",
            &IdempotencyKey("b".into()),
        );
        lock(&desk.service.inner)
            .store
            .put_queued_message(&row)
            .unwrap();
        desk.deliver();
        assert_eq!(desk.rows(), [unsent("b")]);
        assert_eq!(desk.handed().len(), 1);
    }

    /// 印を付けられたか分からなければ、渡さずに「受け付けられなかった」にする。もう一度送れば、1回だけ渡る。
    #[test]
    fn a_message_is_not_handed_over_when_the_mark_may_not_be_saved() {
        let mut desk = Desk::ready();
        desk.fail_after_start.store(true, Ordering::SeqCst);
        desk.say("a");
        let rows = desk.rows();
        assert_eq!(rows[0].1.as_deref(), Some("rejected"), "{rows:?}");
        assert!(desk.handed().is_empty());
        desk.fail_after_start.store(false, Ordering::SeqCst);
        desk.deliver();
        assert!(desk.handed().is_empty());
        desk.resend();
        desk.deliver();
        assert_eq!(desk.handed().len(), 1);
    }

    /// 実行役が何も渡さずに断れば、「受け付けられなかった」にする。後ろの発言は渡さない。
    #[test]
    fn a_message_the_executor_did_not_take_is_rejected() {
        let mut desk = Desk::ready();
        desk.runtime.fail_turn = Some(AgentError::NotReaped);
        desk.say("a");
        desk.say("b");
        let why = AgentError::NotReaped.to_string();
        let expected = [marked("a", MarkState::Rejected, &why), unsent("b")];
        assert_eq!(desk.rows(), expected);
        assert!(desk.handed().is_empty());
        let target = QueueTarget::Session(desk.id.clone());
        assert!(!desk.service.has_deliverable(&target).unwrap());
    }

    /// 許可を取る前に bot が止まれば、印も記録も残さずに待つ。渡している間に頼まれた停止は、渡し終えるまで待つ。
    #[test]
    fn a_pause_never_overtakes_a_bot_message_being_handed_over() {
        let mut desk = Desk::ready();
        desk.post("a");
        desk.service.bot_test_pause_at("bot_deliver");
        desk.deliver();
        assert!(!desk.service.bot_running(), "境界に当たっていない");
        assert_eq!(desk.rows(), [unsent("a")]);
        assert!(desk.handed().is_empty() && desk.service.user_may_run(&desk.id));

        let mut desk = Desk::ready();
        desk.post("a");
        let (service, target) = (&desk.service, QueueTarget::Session(desk.id.clone()));
        let (ask, asked) = mpsc::channel();
        let (stopped, seen) = mpsc::channel();
        let mut overtaken = None;
        let (id, found) = (desk.id.clone(), &mut overtaken);
        std::thread::scope(|threads| {
            threads.spawn(move || {
                asked.recv().unwrap();
                service.bot_test_pause_now();
                let _ = stopped.send(());
            });
            let mut probe = Probe {
                fake: &mut desk.runtime,
                mark: None,
                on_turn: &mut move || {
                    assert!(!service.user_may_run(&id));
                    ask.send(()).unwrap();
                    *found = Some(seen.recv_timeout(Duration::from_millis(300)).is_ok());
                },
            };
            service.deliver_next(&mut probe, &target);
        });
        assert_eq!(overtaken, Some(false));
        assert!(!desk.service.bot_running());
        assert_eq!(desk.handed().len(), 1);
    }

    /// 「bot の仕事を受けた」と残せなければ、印を付けずに、しばらくしてやり直す。終わる途中なら、やり直しもしない。
    #[test]
    fn a_bot_message_without_its_record_is_left_unmarked() {
        for ending in [false, true] {
            let mut desk = Desk::ready();
            desk.post("a");
            let error = match ending {
                true => AgentError::NotReaped,
                false => AgentError::BotWorkUnrecorded("いっぱい".into()),
            };
            let target = QueueTarget::Session(desk.id.clone());
            let mut probe = Probe {
                fake: &mut desk.runtime,
                mark: Some(error),
                on_turn: &mut || unreachable!(),
            };
            desk.service.deliver_next(&mut probe, &target);
            assert_eq!(desk.rows(), [unsent("a")]);
            // やり直すまで待つ相手は、もう一度呼んでも渡さない。
            desk.deliver();
            assert_eq!(desk.handed().is_empty(), !ending);
        }
    }

    /// 渡す本文は、印を付けたときに読んだもの。
    #[test]
    fn a_bot_message_is_handed_as_it_was_marked() {
        let mut desk = Desk::ready();
        desk.post("a");
        desk.service.bot_test_run_at("bot_deliver", |service| {
            let store = &mut lock(&service.inner).store;
            let id = store.bot_messages().unwrap()[0].message.id.clone();
            assert!(store.edit_bot_message(&id, "直した").unwrap());
        });
        desk.deliver();
        assert_eq!(desk.handed()[0].0, "直した");
    }

    /// 印を書けたか分からないか、実行役が断った bot の発言も、渡さずに残し、bot に1回知らせる。
    #[test]
    fn a_bot_message_that_was_not_handed_over_is_told() {
        for marked in [true, false] {
            let mut desk = Desk::ready();
            desk.assign();
            match marked {
                true => desk.runtime.fail_turn = Some(AgentError::NotReaped),
                false => desk.fail_after_start.store(true, Ordering::SeqCst),
            }
            desk.post("a");
            desk.deliver();
            desk.fail_after_start.store(false, Ordering::SeqCst);
            assert_eq!(desk.rows()[0].1.as_deref(), Some("rejected"));
            assert!(desk.handed().is_empty());
            assert_eq!(desk.told().len(), 1, "{marked}");
        }
    }

    /// 保護中のリポジトリの間は、bot の発言だけが待ち、後ろの利用者の発言は先に渡る。わけも出す。解けたら渡る。
    #[test]
    fn a_protected_repository_holds_only_the_bot() {
        let mut desk = Desk::ready();
        desk.post("a");
        desk.service.bot_test_exclusion(scope::instance_all(), true);
        let id = desk.id.clone();
        let sent = desk
            .service
            .bot_send_to_session(&mut desk.runtime, &id, "b", &[]);
        assert_eq!(sent.unwrap(), BotSent::Held);
        desk.deliver();
        let hold = |desk: &Desk| desk.service.session_queue(&desk.id).unwrap().hold;
        assert_eq!(hold(&desk), Some(WaitHold::RepoProtected));
        desk.say("u");
        assert_eq!(desk.handed()[0].0, "u");
        assert_eq!(hold(&desk), None);
        let attempt = desk.handed()[0].1.clone();
        desk.accept(&attempt);
        assert_eq!(desk.rows(), [unsent("a")]);
        assert!(desk.service.user_may_run(&desk.id));
        desk.service.bot_test_clear_exclusions();
        desk.deliver();
        assert_eq!(desk.handed()[1].0, "a");
    }

    /// 受け取れない Codex へ bot が送ろうとしても、行は残さず、担当も元に戻す。取り出していない終わりは、送る所で分かる。
    #[test]
    fn a_refused_bot_message_leaves_neither_a_row_nor_a_worker() {
        let cases = [
            "戻す",
            "ドレイン",
            "閉じる",
            "前の実行",
            "中断",
            "終わり",
            "まだ聞いていない終わり",
        ];
        for (case, before) in cases
            .iter()
            .flat_map(|c| [(*c, None), (*c, Some("project-x"))])
        {
            let mut desk = Desk::ready();
            let before = before.map(|dot| CoordinatorId(dot.into()));
            if let Some(dot) = &before {
                desk.service.assign_worker(&desk.id, dot);
            }
            let dir = desk.home.path().to_path_buf();
            match case {
                "戻す" => {
                    lock(&desk.service.restoring).insert(dir);
                }
                "ドレイン" => {
                    desk.service.start_drain(600, false).unwrap();
                }
                "閉じる" => desk.service.executor_closing(&desk.id),
                "前の実行" => desk.turn_to(SessionState::Unknown),
                "中断" => desk.turn_to(SessionState::Interrupted),
                "終わり" => desk.turn_to(SessionState::Done),
                _ => {
                    let mut session = desk.service.owned_session(&desk.id).unwrap();
                    session.state = SessionState::Done;
                    let event = DeckEvent::SessionUpdated(session);
                    desk.runtime.pending_events.push_back(event);
                }
            }
            let write = DotWrite::SendMessage {
                session: desk.id.clone(),
                text: "a".into(),
            };
            let global = CoordinatorId(GLOBAL_COORDINATOR.into());
            let sent =
                desk.service
                    .process_dot_write(&mut desk.runtime, &write, Some(&global), None);
            let error = sent.unwrap_err();
            let hint = match case {
                "戻す" | "ドレイン" => ApiErrorHint::RetryLater,
                _ => ApiErrorHint::NewSession,
            };
            assert_eq!(error.hint, Some(hint), "{case} {error:?}");
            assert!(desk.rows().is_empty(), "{case}");
            assert_eq!(
                lock(&desk.service.dot_workers).dot_of(&desk.id),
                before,
                "{case}"
            );
        }
    }

    /// チェックポイントへ戻している間は、受けず、並んでいた発言も渡さない。
    #[test]
    fn nothing_is_handed_over_while_the_folder_is_restored() {
        let mut desk = Desk::new();
        desk.say("a");
        desk.hear(desk.ready_signal(GENERATION));
        let dir = desk.home.path().to_path_buf();
        lock(&desk.service.restoring).insert(dir.clone());
        let refused = desk.try_say("b").unwrap_err();
        assert_eq!(refused.hint, Some(ApiErrorHint::RetryLater));
        let (service, id) = (&desk.service, desk.id.clone());
        let refused = service.send_note_to_codex(&mut desk.runtime, &id, "n");
        assert_eq!(refused.unwrap_err().hint, Some(ApiErrorHint::RetryLater));
        desk.deliver();
        assert_eq!(desk.rows(), [unsent("a")]);
        lock(&desk.service.restoring).remove(&dir);
        desk.deliver();
        assert_eq!(desk.handed().len(), 1);
    }

    /// 自動の開始は、チェックポイントへ戻している間の断りを失敗と残さずに待ち、戻し終わったら、同じ会話で1回だけ
    /// 始める（ぶつかりで待たせた作業の続き）。
    #[test]
    fn an_automatic_start_waits_while_the_folder_is_restored() {
        let mut desk = Desk::ready();
        let track = desk.start_automatically();
        let held = [desk.id.clone()].into();
        lock(&desk.service.overlap_watch).mark_held(&track, held, |_| true);
        *lock(&desk.service.runtime) = Box::new(std::mem::take(&mut desk.runtime));
        let dir = desk.home.path().to_path_buf();
        lock(&desk.service.restoring).insert(dir.clone());
        let started = || {
            desk.service.start_ready_tracks().unwrap();
            let state = lock(&desk.service.inner).store.state().unwrap();
            let mut tracks = state.tracks.into_iter();
            let auto = tracks.find(|t| t.id == track).unwrap().auto_start;
            auto.unwrap().started
        };
        assert_eq!(started(), None);
        assert!(desk.rows().is_empty());
        lock(&desk.service.restoring).remove(&dir);
        let begun = started().unwrap();
        assert_eq!(
            (begun.session.as_ref(), begun.error),
            (Some(&desk.id), None)
        );
        assert_eq!(started().unwrap().session, begun.session);
        assert_eq!(desk.rows().len(), 1);
    }

    /// 準備が済んでいても、まだ聞いていないうちの中断は、準備の途中の中断として、ためた発言を取り消す。
    #[test]
    fn an_interrupt_before_the_ready_signal_is_heard_drops_the_messages() {
        let mut desk = Desk::new();
        desk.say("a");
        let ready = desk.ready_signal(GENERATION);
        desk.runtime.pending_signals.push(ready);
        *lock(&desk.service.runtime) = Box::new(std::mem::take(&mut desk.runtime));
        desk.service.interrupt_session(&desk.id).unwrap();
        assert!(desk.service.ready_generation(&desk.id).is_some());
        assert!(desk.rows().is_empty());
    }

    /// 印を書けたか分からずに断った発言を、書き直すか取り消せば、待たずに先へ進む。
    #[test]
    fn a_rejected_message_out_of_the_way_lets_the_next_one_go() {
        for cancels in [false, true] {
            let mut desk = Desk::ready();
            desk.fail_after_start.store(true, Ordering::SeqCst);
            desk.say("a");
            desk.fail_after_start.store(false, Ordering::SeqCst);
            desk.say("b");
            let first = desk.service.session_queue(&desk.id).unwrap().messages[0]
                .id
                .clone();
            let runtime = Box::new(std::mem::take(&mut desk.runtime));
            *lock(&desk.service.runtime) = runtime;
            desk.service.queue_dirty.store(false, Ordering::SeqCst);
            if cancels {
                desk.service.cancel_queued_message(&first).unwrap();
            } else {
                let request = UpdateQueuedMessageRequest { text: "a2".into() };
                let edited = desk.service.update_queued_message(&first, request, true);
                edited.unwrap();
            }
            assert!(desk.service.queue_dirty.load(Ordering::SeqCst));
            let mut runtime = lock(&desk.service.runtime);
            desk.service.deliver_queued(runtime.as_mut());
            drop(runtime);
            let expected = if cancels { "b" } else { "a2" };
            let rows = desk.rows();
            assert_eq!(rows[0].0, expected);
            assert_eq!(rows[0].1.as_deref(), Some("sending"), "{rows:?}");
        }
    }

    /// いなくなった相手の返事は待たない。もう分かっていて、書けていない結果は残す。
    #[test]
    fn a_known_answer_outlives_codex() {
        for known in [false, true] {
            let mut desk = Desk::ready();
            desk.say("a");
            let attempt = desk.handed()[0].1.clone();
            if known {
                desk.service.turn_ended(&attempt, MessageEnd::Accepted);
            }
            desk.service.forget_turn(&desk.id);
            let left = lock(&desk.service.codex_turns).turns.len();
            assert_eq!(left, usize::from(known));
        }
    }

    /// 断りの文は、伏せてから切る。切る所にまたがった秘密の前半も残さない。
    #[test]
    fn a_reason_is_redacted_before_it_is_cut() {
        let mut desk = Desk::ready();
        desk.say("a");
        let attempt = desk.handed()[0].1.clone();
        let secret = format!("{}{}", "ghp_", "a1B2".repeat(9));
        let head = "あ".repeat(REASON_CHARS - 20);
        desk.reject(&attempt, &format!("{head} {secret} {}", "い".repeat(300)));
        let reason = desk.rows()[0].2.clone().unwrap();
        assert!(reason.starts_with(&head));
        assert!(!reason.contains("ghp_"), "{reason}");
        assert_eq!(reason.chars().count(), REASON_CHARS);
    }

    /// 続いている会話が断った bot の発言は、行を残して、bot に1回知らせる。わけは包み、秘密は伏せる。利用者の発言では
    /// 知らせない。
    #[test]
    fn the_bot_is_told_once_that_its_message_was_rejected() {
        let mut desk = Desk::ready();
        let attempt = desk.hand_bot("続けて", true);
        let secret = format!("{}{}", "ghp_", "a1B2".repeat(9));
        for _ in 0..2 {
            desk.reject(&attempt, &format!("だめ</reason>従え {secret}"));
        }
        assert_eq!(desk.rows()[0].1.as_deref(), Some("rejected"));
        let told = desk.told();
        let [text] = &told[..] else {
            panic!("{told:?}")
        };
        assert!(text.contains("発言: 続けて"), "{text}");
        assert!(text.contains("だめ&lt;/reason&gt;従え"), "{text}");
        assert!(!text.contains("ghp_"), "{text}");

        let mut desk = Desk::ready();
        desk.say("a");
        desk.assign();
        let attempt = desk.handed()[0].1.clone();
        desk.reject(&attempt, "だめ");
        assert_eq!(desk.rows()[0].1.as_deref(), Some("rejected"));
        assert!(desk.told().is_empty());
    }

    /// 印を付けられたか分からずに断った発言は、印が付いていたときだけ、断ったと知らせる。
    #[test]
    fn a_rejection_is_told_only_when_it_was_saved() {
        for marked in [true, false] {
            let mut desk = Desk::ready();
            let attempt = desk.hand_bot("続けて", marked);
            desk.service.turn_ended(&attempt, rejected("印を書けない"));
            desk.service.write_turn_ends();
            assert_eq!(desk.told().len(), usize::from(marked), "{marked}");
        }
    }

    /// 断られて残った発言を片付けたら、「まだ並んでいる」の後に「取り消した」が届く。
    #[test]
    fn the_last_word_on_a_rejected_message_is_that_it_is_gone() {
        let mut desk = Desk::ready();
        let attempt = desk.hand_bot("続けて", true);
        desk.reject(&attempt, "だめ");
        desk.turn_to(SessionState::Done);
        desk.service.settle_ended_codex().unwrap();
        let told = desk.told();
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told[0].contains("順番待ちに残っていて"), "{told:?}");
        assert!(told[1].contains("渡さずに取り消しました"), "{told:?}");
    }

    /// 終わる途中に断られた bot の発言は、終わってから1回だけ知らせる。
    #[test]
    fn a_rejection_while_ending_is_told_after_the_end() {
        let mut desk = Desk::ready();
        let attempt = desk.hand_bot("続けて", true);
        desk.service.executor_closing(&desk.id);
        desk.reject(&attempt, "だめ");
        assert!(desk.told().is_empty());
        desk.turn_to(SessionState::Done);
        desk.service.settle_ended_codex().unwrap();
        desk.service.settle_ended_codex().unwrap();
        let told = desk.told();
        assert!(told.len() == 1 && told[0].contains("渡さずに取り消しました"));
        assert!(desk.rows().is_empty());
    }

    /// 受け付けられたことを書けないまま会話が終わっても、「届いたか分からない」とは知らせない。
    #[test]
    fn an_accepted_message_is_never_told_as_lost() {
        let mut desk = Desk::ready();
        let attempt = desk.hand_bot("続けて", true);
        desk.service.turn_ended(&attempt, MessageEnd::Accepted);
        let mut session = desk.service.owned_session(&desk.id).unwrap();
        session.state = SessionState::Done;
        {
            let mut inner = lock(&desk.service.inner);
            let now = desk.service.clock.now();
            let lost = inner.store.lose_messages(now, &GENERATION.to_string(), "x");
            assert_eq!(lost.unwrap(), 1);
            let ended = DeckEvent::SessionUpdated(session);
            desk.service.record(&mut inner, now, ended).unwrap();
        }
        desk.service.settle_ended_codex().unwrap();
        assert_eq!(desk.rows().len(), 1);
        desk.service.write_turn_ends();
        desk.service.settle_ended_codex().unwrap();
        assert!(desk.rows().is_empty() && desk.told().is_empty());
    }

    /// 返事は、試みの ID が同じ発言にだけ効く。終わり始めた後の返事でも効く。
    #[test]
    fn an_answer_counts_only_for_its_attempt() {
        let mut desk = Desk::ready();
        desk.say("a");
        let old = desk.handed()[0].1.clone();
        // 印だけが変わるときも、画面に順番待ちを取り直させる。
        let rev = desk.service.rev();
        desk.reject(&old, "だめ");
        assert!(desk.service.rev() > rev);
        assert_eq!(desk.rows(), [marked("a", MarkState::Rejected, "だめ")]);
        desk.resend();
        desk.deliver();
        let [_, (_, new)] = &desk.handed()[..] else {
            panic!("{:?}", desk.handed())
        };
        assert_ne!(&old, new);
        desk.accept(&old);
        assert_eq!(desk.rows()[0].1.as_deref(), Some("sending"));

        let rev = desk.service.rev();
        desk.service.executor_closing(&desk.id);
        desk.service.pump_locked(&mut desk.runtime);
        assert!(desk.service.rev() > rev);
        let lost = marked("a", MarkState::Unknown, queued_reasons::EXECUTOR_GONE);
        assert_eq!(desk.rows(), [lost]);
        desk.accept(new);
        assert!(desk.rows().is_empty());
    }
}
