//! 作業フォルダの守り（#90）。
//!
//! Codex のように、Deck が落ちた後もプロセスが残り得るものは、起こす前に、使う作業フォルダを保存先に残す
//! （`deck_store::ExecutorStore`）。前の起動が残したものがもういないと確かめるまで、そのフォルダを新しく使わせない。
//! 確かめるだけで、残りを止めることはしない（止めるのはユニットの停止、`bot_control/boots.rs`）。
//!
//! 今の起動が起こした Codex（[`Held`]）は、動いている間は守らない。今の Claude どうしと同じく、同じフォルダで別の会話を
//! 始められる。終わり始めたら、消えたと確かめるまで守る。守りがなければ、どの操作も、OS もファイルも見ない。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use deck_agent::{AgentRuntime, ExecutorSignal, FencedWhy, both_paths, overlaps};
use deck_api::*;
use deck_store::{MessageEnd, NewExecutorBinding, StoreError, StoredState};

use super::bot_control::LeftBehind;
use super::codex_messages::rejected;
use super::{Inner, Service, batch, conflict, is_ended, lock, restart_record};
use crate::GuardedDirs;
use crate::workspace::{Sweep, Workspaces};

/// 守っている作業フォルダを使おうとしたときの断り。
pub(super) const GUARDED: &str = "この作業フォルダを使っていた前の Codex が、まだ終わったと確かめられないので始められない。確かめられたら始められる（PC を再起動すると確かめられる）";

/// 守りの断りか。待てば始められるので、順番待ちはやめない（`start_gate.rs`）。終わる途中の Codex のフォルダも入る。
pub(super) fn is_guard_refusal(message: &str) -> bool {
    message == GUARDED || is_reclaiming(message)
}

fn is_reclaiming(message: &str) -> bool {
    message == FencedWhy::Reclaiming.to_string()
}

/// 前の実行が残した、もう続きを送れない会話か。Codex の会話は起こし直せない。
pub(super) fn cannot_resume(session: &AgentSession) -> bool {
    session.state == SessionState::Unknown && session.provider == Provider::Codex
}

/// もう発言を受けない Codex の会話か。Codex の `Interrupted` は、終わる途中だけ（ターンの中断では `Idle` に戻る）。
pub(super) fn is_leaving(session: &AgentSession) -> bool {
    session.provider == Provider::Codex
        && matches!(
            session.state,
            SessionState::Unknown | SessionState::Interrupted
        )
}

/// 作業フォルダに書けない会話か。Codex は、ファイルを読むだけの囲いで動く（`executor_start.rs`）。
pub(super) fn reads_only(session: &AgentSession) -> bool {
    session.provider == Provider::Codex
}

/// `guarded` のどれかと重なれば、先に当たったものの文で断る。
pub(crate) fn refuse_guarded(guarded: &[GuardedDirs], dir: &Path) -> Result<(), String> {
    match guarded.iter().find(|guard| overlaps(&guard.dirs, dir)) {
        Some(guard) => Err(guard.refusal.clone()),
        None => Ok(()),
    }
}

/// 今の起動が起こした Codex。守りを解くまで覚えておく。
#[derive(Debug, Clone)]
pub(super) struct Held {
    pub(super) binding: NewExecutorBinding,
    phase: Phase,
    /// 準備ができた。発言は、ここから渡す。
    ready: bool,
    /// 終わり始めたときに、返事を待っていた発言を「届いたか分からない」にした。
    lost: bool,
    /// 会話の中で知らせる、始められなかった理由か、途中で終わったわけ。書けたら空にする。
    told: Option<String>,
    /// 書けなかったことを、前に知らせた文。同じ文は、もう出さない。
    complained: Option<String>,
}

/// 前にしか進まない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    /// 終わるように頼んだか、`Interrupted` を見た。`Done`・`Failed` を待つ。
    Ending,
    /// 起こすのに失敗したが、子が残っている。この子の終わりは出来事にならないので、`AgentRuntime::unreaped` で見る。
    Left,
    /// いないと分かった。この状態で終わりにして、守りを解くだけ。
    Gone(SessionState),
}

impl Held {
    pub(super) fn starting(binding: NewExecutorBinding) -> Self {
        Self {
            binding,
            phase: Phase::Running,
            ready: false,
            lost: false,
            told: None,
            complained: None,
        }
    }
}

impl Service {
    /// 前の起動が残した守りを入れ、もう残っていないと分かるものは解く。公開の前、起動の記録を書いた後に呼ぶ。
    pub(super) fn open_executor_guards(&self) -> Result<(), StoreError> {
        let live = lock(&self.inner).store.live_executors()?;
        *lock(&self.executor_guards) = live.into_iter().map(|row| row.binding).collect();
        self.review_executor_guards();
        Ok(())
    }

    /// 前の起動の残りを確かめ直し、もう残っていないと分かったものの守りを解く。確かめられなければ守ったままにして、
    /// 次の回に見直す。待機の起動は写しの上で動くので、確かめず、書かない。
    pub fn review_executor_guards(&self) {
        let guards = lock(&self.executor_guards).clone();
        if guards.is_empty() || self.standby {
            return;
        }
        let prior = match self.bot_judge_prior_boots() {
            Ok(prior) => prior,
            Err(error) => {
                eprintln!("deck-service: 前の Codex が残っているかを確かめられない: {error}");
                return;
            }
        };
        for guard in guards {
            use restart_record::reason::{
                EXECUTOR_ELSEWHERE, EXECUTOR_ENDING, EXECUTOR_ENDING_GUARDED, EXECUTOR_GONE,
            };
            let (lost, why) = match prior.left_behind(guard.service_boot) {
                LeftBehind::Maybe => continue,
                LeftBehind::Nothing => (queued_reasons::EXECUTOR_GONE, EXECUTOR_GONE),
                LeftBehind::Elsewhere => (queued_reasons::EXECUTOR_ELSEWHERE, EXECUTOR_ELSEWHERE),
            };
            let end = |session: &mut AgentSession, now| {
                let told = session.restart_handling.as_ref();
                let ending = session.state == SessionState::Interrupted
                    || told.is_some_and(|told| told.reason == EXECUTOR_ENDING_GUARDED);
                let why = if ending { EXECUTOR_ENDING } else { why };
                fail_on_restart(session, now, why);
            };
            // 守りが解けてから取り込み待ちの印が付くまでの間に、同じ作業を始めさせない（`codex_wait.rs`）。
            let _runtime = lock(&self.runtime);
            match self.reclaim_guarded(&guard, lost, None, end) {
                Ok(()) => {
                    self.note_codex_ended(&guard.session);
                    lock(&self.executor_guards).retain(|kept| *kept != guard);
                }
                Err(error) => eprintln!(
                    "deck-service: {} の作業フォルダの守りを解けない: {error}",
                    guard.session
                ),
            }
        }
    }

    /// サービスを止めると終わる Codex の会話と、その状態。閉じる前に読む。もう終わる途中のもの（利用者が閉じた、
    /// 自分で落ちた）は、再起動で終わるのではないので入れない。
    pub(super) fn live_codex(&self) -> Vec<(SessionId, SessionState)> {
        let Ok(state) = lock(&self.inner).store.state() else {
            return Vec::new();
        };
        let live = |s: &AgentSession| {
            s.provider == Provider::Codex && !is_ended(s.state) && !self.is_ending(&s.id)
        };
        let sessions = state.sessions.into_iter().filter(live);
        sessions.map(|s| (s.id, s.state)).collect()
    }

    /// サービスを止めて終わった Codex の会話に、わけを残す。`before` は [`Self::live_codex`]。
    ///
    /// ターンの途中で切ったものは、落ちたときと同じ終わりにする。作業が止まったことを、見張りが bot に知らせる。
    pub(super) fn explain_stopped_codex(&self, before: &[(SessionId, SessionState)]) {
        let now = self.clock.now();
        let why = restart_record::reason::EXECUTOR_GONE;
        let mut inner = lock(&self.inner);
        let Ok(state) = inner.store.state() else {
            return;
        };
        for mut session in state.sessions {
            let id = session.id.clone();
            let was = before.iter().find(|(before, _)| *before == id);
            match was.filter(|_| is_ended(session.state)) {
                None => continue,
                Some((_, SessionState::Idle | SessionState::Queued)) => {
                    restart_record::handled(&mut session, now, RestartAction::Left, why);
                }
                Some(_) => fail_on_restart(&mut session, now, why),
            }
            if let Err(error) = self.record(&mut inner, now, DeckEvent::SessionUpdated(session)) {
                eprintln!("deck-service: {id} が終わったわけを残せない: {error}");
            }
        }
    }

    /// 守りの終わりとセッションの終わりを、1つにまとめて記録する。`lost` は、返事を待っていた発言に残すわけ
    /// （[`queued_reasons`]）。
    fn reclaim_guarded(
        &self,
        guard: &NewExecutorBinding,
        lost: &str,
        told: Option<&str>,
        end: impl FnOnce(&mut AgentSession, Timestamp),
    ) -> Result<(), StoreError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let mut events = Vec::new();
        if let Some(text) = told {
            events.push(system_message(&inner, now, &guard.session, text)?);
        }
        let sessions = inner.store.state()?.sessions;
        let found = sessions.into_iter().find(|s| s.id == guard.session);
        // もう終わっていれば、終わり方は変えない。
        if let Some(mut session) = found.filter(|session| !is_ended(session.state)) {
            end(&mut session, now);
            events.push(DeckEvent::SessionUpdated(session));
        }
        let events = batch(&inner, now, events)?;
        let written =
            inner
                .store
                .reclaim_executor(now, &guard.session, &guard.generation, lost, &events)?;
        // 書けているので、配れなくても守りは解く。
        if let Some((rev, count)) = written
            && let Err(error) = self.publish(&inner, rev, count)
        {
            eprintln!(
                "deck-service: {} が終わったことを配れない: {error}",
                guard.session
            );
        }
        Ok(())
    }

    /// 予約の前に覚える。
    pub(super) fn hold_executor(&self, held: Held) {
        lock(&self.executors).push(held);
    }

    /// 予約しなかった。
    pub(super) fn forget_executor(&self, id: &SessionId) {
        lock(&self.executors).retain(|held| held.binding.session != *id);
    }

    /// 始められなかった。`left` は、子が残っているか。`told` は、会話の中で知らせる理由。
    pub(super) fn executor_failed(&self, id: &SessionId, left: bool, told: Option<String>) {
        self.change_executor(id, |held| {
            held.told = told;
            held.phase = match left {
                true => Phase::Left,
                false => Phase::Gone(SessionState::Failed),
            };
        });
    }

    /// 動いている Codex の会話と、その `CODEX_HOME`。
    pub(super) fn running_executors(&self) -> Vec<(SessionId, PathBuf)> {
        let executors = lock(&self.executors);
        let running = executors.iter().filter(|held| held.phase == Phase::Running);
        running
            .map(|held| {
                let home = PathBuf::from(&held.binding.codex_home);
                (held.binding.session.clone(), home)
            })
            .collect()
    }

    /// Deck が終わらせる。`why` は、会話の中で知らせる。
    pub(super) fn executor_ends_because(&self, id: &SessionId, why: String) {
        self.change_executor(id, |held| {
            held.told = Some(why);
            if held.phase == Phase::Running {
                held.phase = Phase::Ending;
            }
        });
    }

    /// 終わるように頼んだ。
    pub(super) fn executor_closing(&self, id: &SessionId) {
        self.change_executor(id, |held| {
            if held.phase == Phase::Running {
                held.phase = Phase::Ending;
            }
        });
    }

    fn change_executor(&self, id: &SessionId, change: impl FnOnce(&mut Held)) {
        let mut executors = lock(&self.executors);
        if let Some(held) = executors.iter_mut().find(|h| h.binding.session == *id) {
            change(held);
        }
    }

    /// `track` の `work` を、今の起動の、まだ終わっていない Codex の会話が持っているか。別の Issue の会話は数えない。
    /// 終わる途中のものも数えない。消えるまでは、作業フォルダの守りが待たせる。
    pub(super) fn codex_at_work(
        &self,
        state: &StoredState,
        track: &TrackId,
        work: &WorkRef,
    ) -> bool {
        let holds = |session: &AgentSession| {
            let own = state.bindings.iter().filter(|b| b.session == session.id);
            let targets: Vec<_> = own.map(|b| &b.target).collect();
            let on_work = |t: &&BindingTarget| matches!(t, BindingTarget::Work(w) if w == work);
            let works = |t: &&BindingTarget| matches!(t, BindingTarget::Work(_));
            let on_track =
                |t: &&BindingTarget| matches!(t, BindingTarget::Track(id) if id == track);
            targets.iter().any(on_work)
                || (targets.iter().any(on_track) && !targets.iter().any(works))
        };
        state.sessions.iter().any(|s| {
            s.provider == Provider::Codex
                && s.role == Some(SessionRole::Work)
                && !is_ended(s.state)
                && s.state != SessionState::Unknown
                && holds(s)
                && !self.is_ending(&s.id)
        })
    }

    /// `id` が、まだ準備している Codex か。
    pub(super) fn codex_prepares(&self, id: &SessionId) -> bool {
        let executors = lock(&self.executors);
        let mut held = executors.iter().filter(|held| held.binding.session == *id);
        held.any(|held| held.phase == Phase::Running && !held.ready)
    }

    /// 準備ができて、終わり始めていない Codex の世代。
    pub(super) fn ready_generation(&self, id: &SessionId) -> Option<String> {
        let executors = lock(&self.executors);
        let held = executors.iter().find(|held| held.binding.session == *id)?;
        let ready = held.phase == Phase::Running && held.ready;
        ready.then(|| held.binding.generation.clone())
    }

    /// 今の起動が起こした、この世代の Codex の経路。
    pub(super) fn held_route(&self, id: &SessionId, generation: &str) -> Option<String> {
        let executors = lock(&self.executors);
        let mut held = executors.iter().map(|held| &held.binding);
        held.find(|binding| binding.session == *id && binding.generation == generation)
            .map(|binding| binding.route.clone())
    }

    /// `id` が、終わる途中の Codex か。
    pub(super) fn is_ending(&self, id: &SessionId) -> bool {
        let executors = lock(&self.executors);
        let mut held = executors.iter().filter(|held| held.binding.session == *id);
        held.any(|held| held.phase != Phase::Running)
    }

    /// 前の起動の守りのある Codex と、終わる途中の Codex。
    pub(super) fn unreleased_codex(&self) -> Vec<SessionId> {
        let guards = lock(&self.executor_guards).clone();
        let mut ids: Vec<_> = guards.into_iter().map(|guard| guard.session).collect();
        ids.extend(self.ending_codex());
        ids
    }

    /// 今の起動の、終わる途中の Codex。
    pub(super) fn ending_codex(&self) -> Vec<SessionId> {
        let executors = lock(&self.executors);
        let leaving = executors.iter().filter(|held| held.phase != Phase::Running);
        leaving.map(|held| held.binding.session.clone()).collect()
    }

    /// 終わる途中の Codex があるか。
    pub(super) fn executor_is_ending(&self) -> bool {
        lock(&self.executors)
            .iter()
            .any(|held| held.phase != Phase::Running)
    }

    /// 取り出した出来事で、段階を進める。出来事を保存する前に呼ぶ。保存が先だと、「中断した会話」に見える間に、
    /// worktree の片付けがそのフォルダに触れる。
    pub(super) fn follow_executors(&self, events: &mut [DeckEvent]) {
        if lock(&self.executors).is_empty() {
            return;
        }
        for event in events {
            let DeckEvent::SessionUpdated(session) = event else {
                continue;
            };
            match session.state {
                SessionState::Interrupted => self.executor_closing(&session.id),
                // 消えたと証明した後に出る。起こすのに失敗した子だけは、残っていても出ることがある。
                SessionState::Done | SessionState::Failed => {
                    self.change_executor(&session.id, |held| match held.phase {
                        // 始められなかったものは、行儀よく終わっても「完了」にしない。
                        Phase::Left | Phase::Gone(SessionState::Failed) => {
                            session.state = SessionState::Failed;
                        }
                        _ => held.phase = Phase::Gone(session.state),
                    });
                }
                _ => {}
            }
        }
    }

    /// 準備と、渡した発言の結果を残す。古い世代のものは使わない。
    pub(super) fn hear_executors(&self, signals: Vec<ExecutorSignal>) {
        for signal in signals {
            match signal {
                ExecutorSignal::Ready {
                    session,
                    generation,
                    thread_id,
                    ..
                } => {
                    let now = self.clock.now();
                    let kept = lock(&self.inner).store.keep_thread(
                        now,
                        &session,
                        &generation.to_string(),
                        &thread_id,
                    );
                    if let Err(error) = kept {
                        eprintln!("deck-service: {session} の会話の ID を残せない: {error}");
                    }
                    self.change_executor(&session, |held| {
                        held.ready |= held.binding.generation == generation.to_string();
                    });
                    // 「手が空いた」が先に取り出されていれば、もう出来事は来ない。
                    self.queue_dirty.store(true, Ordering::SeqCst);
                }
                ExecutorSignal::Refused {
                    session,
                    generation,
                    reason,
                } => self.change_executor(&session, |held| {
                    if held.binding.generation == generation.to_string() {
                        held.told = Some(not_ready(&reason));
                    }
                }),
                ExecutorSignal::Broken {
                    session,
                    generation,
                    reason,
                } => self.change_executor(&session, |held| {
                    if held.binding.generation == generation.to_string() {
                        held.told = Some(format!(
                            "{reason}ので、この会話は終わりました。続きはできません。"
                        ));
                    }
                }),
                ExecutorSignal::TurnAccepted { attempt, .. } => {
                    self.turn_ended(&attempt, MessageEnd::Accepted);
                }
                ExecutorSignal::TurnRejected {
                    attempt, reason, ..
                } => self.turn_ended(&attempt, rejected(&reason)),
                ExecutorSignal::ApprovalChoices {
                    attention,
                    generation,
                    choices,
                } => self.hear_choices(attention, generation, &choices),
            }
        }
        // 前に書けなかった分も、毎回書き直す。
        self.write_turn_ends();
    }

    /// 終わり始めた Codex の返事を待っていた発言を「届いたか分からない」にし、いないと分かったものの守りを解き、まだ
    /// 書けていない理由を会話に残す。書けなければ、次の回にやり直す。
    pub(super) fn review_executors(&self, runtime: &dyn AgentRuntime) {
        let moving = |held: &Held| held.told.is_some() || held.phase != Phase::Running;
        let list = lock(&self.executors).clone();
        for mut held in list.into_iter().filter(moving) {
            let id = held.binding.session.clone();
            if held.phase == Phase::Left && !runtime.unreaped().contains(&id) {
                held.phase = Phase::Gone(SessionState::Failed);
            }
            let ends = held.phase != Phase::Running;
            let lost = match ends && !held.lost {
                true => self.lose_turn(&held.binding),
                false => Ok(()),
            };
            held.lost |= ends && lost.is_ok();
            let written = lost.and_then(|()| match held.phase {
                Phase::Gone(state) => {
                    let end = |session: &mut AgentSession, _| {
                        session.state = state;
                        session.observed = None;
                    };
                    let lost = queued_reasons::EXECUTOR_GONE;
                    self.reclaim_guarded(&held.binding, lost, held.told.as_deref(), end)
                }
                _ => self.tell_executor(&held),
            });
            match written {
                Ok(()) if matches!(held.phase, Phase::Gone(_)) => {
                    self.note_codex_ended(&id);
                    self.forget_executor(&id);
                    self.forget_turn(&id);
                    continue;
                }
                Ok(()) => held.told = None,
                Err(error) => {
                    let complaint = error.to_string();
                    if held.complained.as_ref() != Some(&complaint) {
                        eprintln!("deck-service: {id} の終わりを書けない: {complaint}");
                        held.complained = Some(complaint);
                    }
                }
            }
            self.change_executor(&id, |now| *now = held);
        }
    }

    fn tell_executor(&self, held: &Held) -> Result<(), StoreError> {
        let Some(text) = &held.told else {
            return Ok(());
        };
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let event = system_message(&inner, now, &held.binding.session, text)?;
        self.record(&mut inner, now, event)
    }

    /// まだ終わったと確かめられない Codex の会話。前の起動の残りを先に置く。
    ///
    /// いないと分かって、記録を書くだけのものは入れない。入れると、会話が終わったと配った直後に取り直した画面に、
    /// 「終わらせている途中」が残る。
    pub(super) fn codex_guards(&self) -> Vec<CodexGuard> {
        let of = |binding: &NewExecutorBinding, ending| CodexGuard {
            session: binding.session.clone(),
            ending,
        };
        let prior = lock(&self.executor_guards).clone();
        let executors = lock(&self.executors);
        let ending = executors
            .iter()
            .filter(|held| matches!(held.phase, Phase::Ending | Phase::Left));
        let prior = prior.iter().map(|guard| of(guard, false));
        prior
            .chain(ending.map(|held| of(&held.binding, true)))
            .collect()
    }

    /// 守っている作業フォルダ。前の起動の残りを先に置く。
    pub(super) fn guarded_dirs(&self) -> Vec<GuardedDirs> {
        let guards = lock(&self.executor_guards).clone();
        let ending = lock(&self.executors).clone();
        let ending = ending
            .into_iter()
            .filter(|held| held.phase != Phase::Running);
        let of = |binding: &NewExecutorBinding, refusal: String| {
            let dirs = [Some(&binding.workdir), binding.worktree.as_ref()];
            let dirs = dirs.into_iter().flatten();
            GuardedDirs {
                dirs: dirs.flat_map(|dir| both_paths(Path::new(dir))).collect(),
                refusal,
            }
        };
        let prior = guards.iter().map(|guard| of(guard, GUARDED.into()));
        let ending = ending.map(|held| of(&held.binding, FencedWhy::Reclaiming.to_string()));
        prior.chain(ending).collect()
    }

    /// `dir` を、残っているかもしれない Codex が使っているか。
    pub fn is_guarded(&self, dir: &Path) -> bool {
        refuse_guarded(&self.guarded_dirs(), dir).is_err()
    }

    /// 守っているか、ファイルを書き換えている途中（チェックポイントへ戻す、Codex の変更を取り込む）の作業フォルダか。
    pub(super) fn is_off_limits(&self, dir: &Path) -> bool {
        self.is_guarded(dir)
            || self
                .ensure_dir_not_restoring(&dir.to_string_lossy())
                .is_err()
    }

    /// PR が終わった worktree を片付ける（[`Workspaces::clean_merged`]）。使わせない作業フォルダには触らない。
    pub fn clean_merged_worktrees(&self, workspaces: &Workspaces) -> Result<Sweep, String> {
        let state = self.snapshot().map_err(|error| error.message)?;
        // セッションの様子は、片付ける worktree ごとに読み直す。
        let sessions = || {
            self.snapshot()
                // 端末を開いている worktree には触らない。
                .map(|state| self.hold_for_terminals(state.sessions))
                .map_err(|error| error.message)
        };
        // Codex の取り込み待ちの作業フォルダは、外さず、`target/` も消さない。
        let keeps = |dir: &Path| self.is_off_limits(dir) || self.holds_for_import(dir);
        Ok(workspaces.clean_merged(&state.works, sessions, keeps))
    }

    /// `dir` を使い始めてよいか。残っているかもしれない Codex が使っていれば断る。
    pub(super) fn ensure_reclaimed(&self, dir: &Path) -> Result<(), ApiError> {
        refuse_guarded(&self.guarded_dirs(), dir).map_err(guard_refusal)
    }

    /// この会話を起こし直そうとすると、作業フォルダの守りで断られるか。別の端末のフォルダは守りの外。
    pub(super) fn held_by_guard(&self, session: &AgentSession) -> bool {
        let guarded = |cwd: &String| self.is_guarded(Path::new(cwd));
        session.cwd.as_ref().is_some_and(guarded) && !self.is_remote(&session.id)
    }

    /// 起こさないと発言を渡せないのに、作業フォルダの守りで起こせない会話か。止めてある会話と、枠を待つ会話も入る。
    /// こういう会話のために場所を頼むと、ほかの会話の裏の作業を無駄に止める。
    pub(super) fn waits_for_folder(
        &self,
        runtime: &dyn AgentRuntime,
        session: &AgentSession,
    ) -> bool {
        runtime.pause_view(&session.id).is_none() && self.held_by_guard(session)
    }

    /// 守りの行がある（消えたとまだ確かめていない）セッションか。
    pub(super) fn guards_session(&self, id: &SessionId) -> bool {
        lock(&self.executor_guards).iter().any(|g| g.session == *id)
            || lock(&self.executors)
                .iter()
                .any(|h| h.binding.session == *id)
    }
}

/// 守りの断り `message` を、API の誤りにする。
pub(super) fn guard_refusal(message: String) -> ApiError {
    let reclaiming = is_reclaiming(&message);
    let refused = conflict(message).with_hint(ApiErrorHint::RetryLater);
    match reclaiming {
        true => refused.with_approval_kind(approval_kinds::RECLAIMING),
        false => refused,
    }
}

/// 準備ができなかったことの、会話の中の知らせ。
fn not_ready(reason: &str) -> String {
    format!("Codex を始められなかった: {reason}")
}

/// 会話の最後に足す、Deck からの知らせ。
fn system_message(
    inner: &Inner,
    at: Timestamp,
    session: &SessionId,
    text: &str,
) -> Result<DeckEvent, StoreError> {
    let last = MessagePageQuery {
        before: None,
        after: None,
        limit: 1,
        detail: Detail::Summary,
    };
    let last = inner.store.messages(session, &last)?;
    let last = last.messages.last().map_or(0, |message| message.seq);
    Ok(DeckEvent::MessageAppended(ConversationMessage {
        session: session.clone(),
        seq: last + 1,
        role: MessageRole::System,
        blocks: vec![ContentBlock::Text(TextBlock {
            text: crate::redact::redacted(text),
        })],
        at,
        turn_id: None,
        uuid: None,
        parent_uuid: None,
        parent_tool_use_id: None,
        attachments: Vec::new(),
    }))
}

/// 再起動で終わったものにする。
fn fail_on_restart(session: &mut AgentSession, now: Timestamp, why: &str) {
    restart_record::handled(session, now, RestartAction::Left, why);
    session.state = SessionState::Failed;
    session.observed = None;
}

/// 前の実行が残した Codex のセッションを、起動のときにどう変えるか。変えなければ `None`。`guarded` は守りがあるか。
///
/// 起こし直せないので、続きを待たせない。守っている間は前の実行のもの（`Unknown`）として見せ、確かめられたら終わりに
/// する。守りのない `Unknown` は、残っているか分からないので触らない。終わる途中だったものは、わけを分ける（終わらせた
/// 利用者に、再起動のせいで失敗したと見せない）。
pub(super) fn left_codex(
    mut session: AgentSession,
    guarded: bool,
    now: Timestamp,
) -> Option<AgentSession> {
    if is_ended(session.state) {
        return None;
    }
    use restart_record::reason;
    let ending = session.state == SessionState::Interrupted;
    if !guarded {
        let lost = session.state == SessionState::Unknown;
        let why = if ending {
            reason::EXECUTOR_ENDING
        } else {
            reason::EXECUTOR_GONE
        };
        fail_on_restart(&mut session, now, why);
        return (!lost).then_some(session);
    }
    let guarded = [reason::EXECUTOR_GUARDED, reason::EXECUTOR_ENDING_GUARDED];
    let told = session.restart_handling.as_ref();
    let told = told.is_some_and(|told| guarded.contains(&told.reason.as_str()));
    if session.state == SessionState::Unknown && told {
        return None;
    }
    let why = guarded[usize::from(ending)];
    restart_record::handled(&mut session, now, RestartAction::Left, why);
    session.state = SessionState::Unknown;
    session.observed = None;
    Some(session)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use deck_agent::LaunchGeneration;

    /// `dir` を、前の Codex が残っているかもしれないことにする。
    pub(in crate::service) fn guard(service: &Service, dir: &Path) {
        lock(&service.executor_guards).push(binding(dir, None));
    }

    fn binding(workdir: &Path, worktree: Option<&Path>) -> NewExecutorBinding {
        NewExecutorBinding {
            session: SessionId("c".into()),
            route: "codex".into(),
            host_id: "h".into(),
            service_boot: 1,
            generation: "g".into(),
            workdir: workdir.display().to_string(),
            worktree: worktree.map(|dir| dir.display().to_string()),
            codex_home: "/c".into(),
            codex_home_hash: "x".into(),
            profile: "p".into(),
            profile_version: "1".into(),
            permission_limit: "{}".into(),
        }
    }

    /// 書いてあるパスでも実体のパスでも、同じ・中・外側なら重なる。名前の途中までが同じだけなら重ならない。
    #[test]
    fn folders_overlap_by_name_or_by_what_they_point_to() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let real = root.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        assert!(!service.is_guarded(&real));
        for guarded in [&real, &link] {
            guard(&service, guarded);
            for dir in [
                real.clone(),
                link.clone(),
                real.join("sub"),
                link.join("sub"),
                link.join("まだない/中"),
                root.clone(),
            ] {
                assert!(service.is_guarded(&dir), "{guarded:?} {dir:?}");
                let error = service.ensure_reclaimed(&dir).unwrap_err();
                assert!(is_guard_refusal(&error.message));
            }
            for dir in [root.join("rea"), root.join("real2"), root.join("other")] {
                assert!(!service.is_guarded(&dir), "{guarded:?} {dir:?}");
            }
            lock(&service.executor_guards).clear();
        }
        // 記録した worktree は、作業フォルダと別の所でも守る。
        lock(&service.executor_guards).push(binding(&real.join("sub"), Some(&root.join("tree"))));
        assert!(service.is_guarded(&root.join("tree/x")));
        assert!(!service.is_guarded(&root.join("other")));
    }

    /// 画面には、残っているかもしれない間だけ出す。いないと分かったら、記録を書けるまでフォルダを守っていても出さない。
    #[test]
    fn an_executor_known_to_be_gone_is_not_shown() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let id = SessionId("c".into());
        let shown = || -> Vec<bool> { service.codex_guards().iter().map(|g| g.ending).collect() };
        service.hold_executor(Held::starting(binding(home.path(), None)));
        assert!(shown().is_empty());
        service.executor_closing(&id);
        assert_eq!(shown(), [true]);
        service.executor_failed(&id, true, None);
        assert_eq!(shown(), [true]);
        service.executor_failed(&id, false, None);
        assert!(shown().is_empty());
        assert!(service.is_guarded(home.path()));
    }

    /// 終わる途中の Codex のフォルダも、待てば始められる断りにする。
    #[test]
    fn a_folder_of_an_ending_codex_waits_like_a_guard() {
        let refused =
            super::super::agent_error(deck_agent::AgentError::Fenced(FencedWhy::Reclaiming));
        assert!(is_guard_refusal(&refused.message));
        let wait = super::super::start_gate::wait_of_refusal(&refused.message);
        assert_eq!(wait, Some(StartWait::Folder));
    }

    /// 作業フォルダを用意する部品には、守っているフォルダを渡す。そこで断られたら、待てば始められる断りにする。
    #[test]
    fn the_folder_is_refused_before_it_is_made() {
        let home = tempfile::tempdir().unwrap();
        let mut service = super::super::checkpoints::tests::service(home.path());
        service.workspaces = std::sync::Arc::new(|_, _, hint| {
            refuse_guarded(hint.guarded, Path::new("/w/tree"))?;
            Err("用意しない".into())
        });
        let project = ProjectId("p".into());
        let known = DeckEvent::ProjectUpdated(ProjectSummary {
            active: true,
            icon_version: None,
            id: project.clone(),
            name: "企画".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        });
        let now = service.clock.now();
        service
            .record(&mut lock(&service.inner), now, known)
            .unwrap();
        let start = |key: &str| {
            let request = serde_json::json!({
                "role": "chat", "target": BindingTarget::Project(project.clone()),
                "idempotency_key": key,
            });
            let request = serde_json::from_value(request).unwrap();
            service.start_session(request, false).unwrap_err()
        };
        assert!(start("k1").message.contains("用意しない"));
        guard(&service, Path::new("/w"));
        let refused = start("k2");
        assert_eq!(refused.message, GUARDED);
        assert_eq!(refused.hint, Some(ApiErrorHint::RetryLater));
    }

    /// 渡す前に見たあとで守りに入っても、PR の知らせは「まだ渡していない」と返し、鍵も残さない。
    #[test]
    fn a_notice_refused_by_a_guard_is_not_sent() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let id = super::super::checkpoints::tests::work_session(&service, folder.path());
        lock(&service.runtime).close(&id).unwrap();
        let mut left = service.owned_session(&id).unwrap();
        left.state = SessionState::Unknown;
        let now = service.clock.now();
        service
            .record(
                &mut lock(&service.inner),
                now,
                DeckEvent::SessionUpdated(left),
            )
            .unwrap();
        let request = SendRequest {
            text: "知らせ".into(),
            attachments: Vec::new(),
            interrupt: false,
            idempotency_key: IdempotencyKey("n".into()),
        };
        guard(&service, folder.path());
        assert!(!service.send_pr_notice(&id, &request, &[]).unwrap());
        lock(&service.executor_guards).clear();
        assert!(service.send_pr_notice(&id, &request, &[]).unwrap());
    }

    /// 渡す前に見たあとで版の切り替えの準備に入っても、Codex への PR の知らせは「まだ渡していない」と返し、鍵も残さない。
    /// もう終わる会話なら、別の相手に回せるように、失敗を返す。
    #[test]
    fn a_notice_refused_by_a_drain_is_not_sent() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let id = super::super::checkpoints::tests::work_session(&service, folder.path());
        let turn_to = |state| {
            let mut session = service.owned_session(&id).unwrap();
            session.provider = Provider::Codex;
            session.state = state;
            let event = DeckEvent::SessionUpdated(session);
            let now = service.clock.now();
            service
                .record(&mut lock(&service.inner), now, event)
                .unwrap();
        };
        let request = SendRequest {
            text: "知らせ".into(),
            attachments: Vec::new(),
            interrupt: false,
            idempotency_key: IdempotencyKey("n".into()),
        };
        turn_to(SessionState::Working);
        service.start_drain(600, false).unwrap();
        assert!(!service.send_pr_notice(&id, &request, &[]).unwrap());
        let target = deck_store::QueueTarget::Session(id.clone());
        assert!(!service.has_queued(&target).unwrap());
        service.stop_drain().unwrap();
        for _ in 0..2 {
            assert!(service.send_pr_notice(&id, &request, &[]).unwrap());
        }
        let rows = service.session_queue(&id).unwrap().messages;
        assert_eq!(rows.len(), 1);
        turn_to(SessionState::Interrupted);
        let other = SendRequest {
            idempotency_key: IdempotencyKey("other".into()),
            ..request
        };
        assert!(service.send_pr_notice(&id, &other, &[]).is_err());
    }

    /// 送る相手を選ぶ所をすり抜けても、渡す直前で止まる。
    #[test]
    fn nothing_reaches_codex_even_past_the_earlier_checks() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let id = super::super::checkpoints::tests::work_session(&service, folder.path());
        let mut session = service.owned_session(&id).unwrap();
        session.provider = Provider::Codex;
        session.state = SessionState::Working;
        let now = service.clock.now();
        let codex = DeckEvent::SessionUpdated(session);
        service
            .record(&mut lock(&service.inner), now, codex)
            .unwrap();
        let mut runtime = lock(&service.runtime);
        let refused = Err(deck_agent::AgentError::NotOwned(id.clone()));
        let sent = service.send_noting(runtime.as_mut(), &id, "x", &[]);
        assert_eq!(sent, refused);
        let target = service.bot_target_of(&id, &[]).unwrap();
        let permit = service.bot.gate.permit(&target).unwrap();
        let sent = service.bot_deliver(&permit, runtime.as_mut(), &id, "x");
        assert_eq!(sent, refused);
        // 渡さない会話に「bot の仕事」の印を付けない。
        assert!(service.user_may_run(&id));
        // 切り替えで終わるので、ドレイン中は、ためない。
        service.start_drain(600, false).unwrap();
        let target = deck_store::QueueTarget::Session(id.clone());
        let held = service.hold_while_draining(target.clone(), "x");
        assert_eq!(held.unwrap_err().hint, Some(ApiErrorHint::RetryLater));
        assert!(!service.has_queued(&target).unwrap());
    }

    /// 今の起動が `folder` で起こした Codex。
    pub(in crate::service) fn started(service: &Service, folder: &Path) -> SessionId {
        let id = SessionId("codex".into());
        let mut binding = binding(folder, None);
        binding.session = id.clone();
        binding.generation = LaunchGeneration(7).to_string();
        service.hold_executor(Held::starting(binding));
        id
    }

    fn held(service: &Service) -> Option<(Phase, Option<String>)> {
        let executors = lock(&service.executors);
        executors
            .first()
            .map(|held| (held.phase, held.told.clone()))
    }

    /// 前の世代の「始められなかった」と「途中で終わった」のわけを、今の会話に書かない。
    #[test]
    fn a_reason_from_another_generation_is_not_told() {
        for broken in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let service = super::super::checkpoints::tests::service(home.path());
            let session = started(&service, home.path());
            let signal = |generation| {
                let (session, generation) = (session.clone(), LaunchGeneration(generation));
                let reason = "だめ".into();
                match broken {
                    true => ExecutorSignal::Broken {
                        session,
                        generation,
                        reason,
                    },
                    false => ExecutorSignal::Refused {
                        session,
                        generation,
                        reason,
                    },
                }
            };
            service.hear_executors(vec![signal(8)]);
            assert_eq!(held(&service), Some((Phase::Running, None)));
            service.hear_executors(vec![signal(7)]);
            let told = held(&service).unwrap().1;
            assert!(told.unwrap().contains("だめ"));
        }
    }

    /// 予約を書けたか分からないときは、確かめるまでフォルダを守る。行がなければ、守りを忘れる。
    #[test]
    fn an_unknown_reservation_is_guarded_until_it_is_read() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let id = started(&service, folder.path());
        // 動いている間は守らない。
        assert!(!service.is_guarded(folder.path()));
        service.executor_failed(&id, false, None);
        assert!(service.is_guarded(folder.path()) && service.executor_is_ending());
        // 終わらせるように頼んでも、先へ進んだ段階は戻らない。
        service.executor_closing(&id);
        let gone = Phase::Gone(SessionState::Failed);
        assert_eq!(held(&service), Some((gone, None)));
        service.review_executors(lock(&service.runtime).as_ref());
        assert_eq!(held(&service), None);
        assert!(!service.is_guarded(folder.path()));
    }

    /// 起こすのに失敗した子が残っていれば、先に終わりの出来事が来ても、守りを続ける。
    #[test]
    fn a_failure_event_does_not_free_a_folder_with_a_process_left() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let work = super::super::checkpoints::tests::work_session(&service, folder.path());
        let id = started(&service, folder.path());
        service.executor_failed(&id, true, None);
        let mut failed = service.owned_session(&work).unwrap();
        failed.id = id;
        failed.state = SessionState::Failed;
        service.follow_executors(&mut [DeckEvent::SessionUpdated(failed)]);
        assert_eq!(held(&service), Some((Phase::Left, None)));
    }

    /// 前の起動の残りと、終わる途中のものの両方に当たれば、長く待つ方のわけを返す。
    #[test]
    fn a_guard_of_the_previous_start_is_told_first() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let id = started(&service, folder.path());
        service.executor_closing(&id);
        let refusal = |service: &Service| {
            let refused = service.ensure_dir_free(&folder.path().to_string_lossy());
            refused.unwrap_err().message
        };
        assert_eq!(refusal(&service), FencedWhy::Reclaiming.to_string());
        guard(&service, folder.path());
        assert_eq!(refusal(&service), GUARDED);
    }

    /// 作業を持つのは、同じ Track か作業の、終わる途中でない Codex だけ。別の Issue の会話は数えない。
    #[test]
    fn an_ending_codex_no_longer_holds_its_work() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let base = super::super::checkpoints::tests::work_session(&service, folder.path());
        let id = started(&service, folder.path());
        let mut codex = service.owned_session(&base).unwrap();
        codex.id = id.clone();
        codex.provider = Provider::Codex;
        codex.state = SessionState::Working;
        let work = |issue| WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(issue),
        };
        let track = TrackId("t".into());
        let bound = |targets: &[BindingTarget]| StoredState {
            sessions: vec![codex.clone()],
            bindings: targets
                .iter()
                .map(|target| WorkBinding {
                    session: id.clone(),
                    target: target.clone(),
                })
                .collect(),
            ..StoredState::default()
        };
        let on_track = BindingTarget::Track(track.clone());
        let cases = [
            (vec![on_track.clone()], true),
            (vec![BindingTarget::Work(work(1))], true),
            (vec![on_track.clone(), BindingTarget::Work(work(2))], false),
            (vec![BindingTarget::Track(TrackId("u".into()))], false),
        ];
        for (targets, holds) in &cases {
            let held = service.codex_at_work(&bound(targets), &track, &work(1));
            assert_eq!(held, *holds, "{targets:?}");
        }
        service.executor_closing(&id);
        assert!(!service.codex_at_work(&bound(&[on_track]), &track, &work(1)));
    }

    /// 別の端末の会話のフォルダは、パスが同じでも守りの外。
    #[test]
    fn a_folder_on_another_device_is_not_held() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let mut service = super::super::checkpoints::tests::service(home.path());
        let id = super::super::checkpoints::tests::work_session(&service, folder.path());
        let session = service.owned_session(&id).unwrap();
        assert!(!service.held_by_guard(&session));
        guard(&service, folder.path());
        assert!(service.held_by_guard(&session));
        service.devices = crate::Devices::in_memory(vec![crate::DeviceSettings {
            id: session.host.clone(),
            name: "ノート".into(),
            kind: DeviceKind::Mac,
            remote: None,
            mounts: Vec::new(),
        }]);
        assert!(!service.held_by_guard(&session));
    }
}
