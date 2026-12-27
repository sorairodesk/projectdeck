//! 待っている作業を始める見回り（#484）。前の Track か区画を待つ自動の開始（`track_order.rs`）と、bot の頼みの待ち行列
//! （`start_queue.rs`）を、1つの並びにして順に試す。
//!
//! - 順は、枠切れで止まった会話の続き（`limit_move.rs`）が先頭、あとは優先度・Track を作った時刻・ID
//!   （[`start_order`]）。1回に始めるのは [`START_AT_ONCE`] 件まで。
//! - 1件ごとに、直前に状態を読み直す。断られたら、その作業だけを飛ばして次を試す。ある企画が上限に届いていても、
//!   ほかの企画の作業は始まる。
//! - 待たせたわけは控え（`start_waits.rs`）に残し、変わったときだけ、記録（`start_log.rs`）に1行書いて、看板のカードを
//!   出し直す。
//! - bot の停止中と版の切り替えの準備中は見回らないので、その間の時間は、直前のわけに足される。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{StoreError, StoredState};

use super::bot_control::gate::BotTarget;
use super::claude_account::UsageSeat;
use super::executor_guard::is_guard_refusal;
use super::pressure::PressureHolds;
use super::start_gate::start_order;
use super::start_log::{StartEvent, StartVia};
use super::start_queue::START_AT_ONCE;
use super::start_waits::{MarkedBy, WaitedBy};
use super::{Service, lane_lock, lock, merge_queue, track_order};

/// 企画と、頼みで決めた端末。
pub(super) type Place = (ProjectId, Option<WorkHostChoice>);

/// 1回の見回りの覚え。
#[derive(Debug, Default)]
pub(super) struct Round {
    pub(super) started: usize,
    /// 混んでいるか、つながらなくて断られた企画と端末の組。同じ組の残りは、この回はもう見ない。
    full: Vec<(Place, StartWait)>,
    waits: Vec<(TrackId, ProjectId, StartWait)>,
    /// 最後に読んだ状態と、その版。待っている件数だけ保存の全体を読まないよう、版が進むまで使い回す。
    state: Option<(i64, Arc<StoredState>)>,
    /// 判断待ちの段階で止める企画（#783）。最初に要るときに1度だけ作る。
    pressure: Option<PressureHolds>,
}

impl Round {
    pub(super) fn wait(&mut self, track: &TrackId, project: &ProjectId, reason: StartWait) {
        self.waits.push((track.clone(), project.clone(), reason));
    }

    /// `reason`（断りの文は `message`）で断られた。端末のわけなら、同じ組の残りも待たせる。守っている作業フォルダ（#90）は
    /// その作業だけのことなので、ほかの作業は待たせない。
    pub(super) fn refused(&mut self, place: Place, reason: StartWait, message: &str) {
        if is_guard_refusal(message) {
            return;
        }
        if matches!(
            reason,
            StartWait::Host | StartWait::Unreachable | StartWait::Folder
        ) {
            self.full.push((place, reason));
        }
    }

    pub(super) fn full(&self, place: &Place) -> Option<StartWait> {
        let found = self.full.iter().find(|(full, _)| full == place);
        found.map(|(_, reason)| *reason)
    }
}

enum Turn {
    Auto(TrackId),
    Queued(TrackId),
}

/// 自動の開始を待っているか（始める候補か）。待っていた前の Track も区画もなくなっていれば、待つものがないので始める。
pub(super) fn waits_auto(track: &Track) -> bool {
    track_order::pending_auto(track) && !lane_lock::released(track)
}

/// 待っている作業が、番が来ても始まらないわけ。控えは最後の見回りのもので、bot の停止中と、使っていない企画は見回らないので、
/// 今の様子から作る（#2165）。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StartBlocks(BTreeMap<TrackId, StartBlock>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartBlock {
    /// 今使っていない企画。
    Unused,
    /// 企画の一覧のファイルを読めず、使っているかが分からない。
    Unknown,
    /// 看板だけの企画。
    NoClone,
    /// 画面から足した企画の clone を、用意している途中。
    Preparing,
    /// bot の停止中か、リポジトリの保護中。
    Gate(StartWait),
}

impl StartBlocks {
    pub(super) fn get(&self, track: &TrackId) -> Option<StartBlock> {
        self.0.get(track).copied()
    }

    /// `other` とわけの違う Track。
    fn changed(&self, other: &Self) -> Vec<TrackId> {
        let ids: BTreeSet<&TrackId> = self.0.keys().chain(other.0.keys()).collect();
        let changed = ids.into_iter().filter(|id| self.get(id) != other.get(id));
        changed.cloned().collect()
    }

    /// `now` に替え、わけの変わった Track を返す。
    pub(super) fn replace(&mut self, now: Self) -> Vec<TrackId> {
        let changed = self.changed(&now);
        *self = now;
        changed
    }
}

/// Track ごとに1つのわけに絞る。順番待ちと自動の開始の両方で待っていれば、始める番なのに待っているほうを先に、あとは
/// 見る順（[`StartWait`] の並び）で選ぶ。
fn one_each(
    waits: Vec<(TrackId, ProjectId, StartWait)>,
) -> impl Iterator<Item = (TrackId, ProjectId, StartWait)> {
    let mut chosen: BTreeMap<TrackId, (ProjectId, StartWait)> = BTreeMap::new();
    let rank = |reason: StartWait| (reason.preparing(), reason);
    for (track, project, reason) in waits {
        let kept = chosen.entry(track).or_insert((project, reason));
        kept.1 = std::cmp::min_by_key(kept.1, reason, |reason| rank(*reason));
    }
    let flat = |(track, (project, reason))| (track, project, reason);
    chosen.into_iter().map(flat)
}

/// 待つのをやめたわけ。どこかで取り消されたり、別に始まったりしたあとの、今の様子から決める。
fn why_ended(state: &StoredState, id: &TrackId) -> StartDrop {
    let Some(track) = state.tracks.iter().find(|track| &track.id == id) else {
        return StartDrop::Gone;
    };
    let started = track.auto_start.as_ref();
    let started = started.and_then(|auto| auto.started.as_ref());
    if track.archived_at.is_some() {
        StartDrop::Gone
    } else if track.column == Column::Done {
        StartDrop::Done
    } else if started.is_some_and(|started| started.error.is_some()) {
        StartDrop::Refused
    } else if started.is_some() {
        StartDrop::AlreadyStarted
    } else {
        StartDrop::Cancelled
    }
}

impl Service {
    /// 待っている作業を、始められるだけ始める。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn start_round(&self, runtime: &mut dyn AgentRuntime) -> Result<(), StoreError> {
        // 止まった会話が、送ったばかりの続きで動き出していれば、閉じないように先に知る（`limit_move.rs`）。
        if lock(&self.start_queue).has_moves() {
            self.pump_locked(runtime);
        }
        self.drop_stale_lane_waits()?;
        // 選び直した端末に作業フォルダを用意できなければ、この回の残りはつなぎに行かない（#1823）。
        let _folders = self.devices.folder_round();
        let mut round = Round::default();
        let state = self.round_state(&mut round)?;
        // 許可の取り消しを、書いた直後に落ちて伝え損ねていても、ここで拾う。
        self.note_columns(&state.tracks.iter().collect::<Vec<_>>());
        // 許しのなくなった待ちを止めて聞く。区画がふさがっていても、判断待ちが多くて止めている企画でも見る（#236）。
        let unpermitted = self.settle_start_asks(&state)?;
        let state = self.round_state(&mut round)?;
        let mut turns = Vec::new();
        let find = |id: &TrackId| state.tracks.iter().find(|track| &track.id == id);
        // 同じ Track が両方にあれば、行列のほうを先に見る。自動の開始を待つところへあとから届いた頼みなら、並んでいる間は
        // 自動の開始を試さない（古い指示が先に始まると、新しい頼みが消える）。
        for (id, moves) in lock(&self.start_queue).turns() {
            let order = find(&id).filter(|_| !moves).map(start_order);
            turns.push(((order, false), Turn::Queued(id)));
        }
        for (track, reason) in self.pending_starts(&state) {
            let held = unpermitted.contains(&track.id);
            let reason = match reason {
                Some(StartWait::NotAdopted) => reason,
                _ if held => Some(StartWait::Approval),
                _ => reason,
            };
            match reason {
                Some(reason) => round.wait(&track.id, &track.project, reason),
                None if self.asked_again(&state, track) => {}
                None => {
                    let order = Some(start_order(track));
                    turns.push(((order, true), Turn::Auto(track.id.clone())));
                }
            }
        }
        turns.sort_by(|(a, _), (b, _)| a.cmp(b));
        // 版の切り替えで止めた作業に続きを頼み終えるまで、新しい作業を始めない（#1237）。
        let updating = self.continuations_wait();
        for (_, turn) in turns {
            if updating {
                let (Turn::Auto(id) | Turn::Queued(id)) = &turn;
                if let Some(track) = find(id) {
                    round.wait(id, &track.project, StartWait::Update);
                }
                continue;
            }
            // 1件ごとに時間がかかるので、途中で版の切り替えの準備に入ることがある。残りは次の版が始める。
            if round.started >= START_AT_ONCE || self.draining() {
                // 見なかったものは、前のわけのまま残す。
                let (Turn::Auto(id) | Turn::Queued(id)) = &turn;
                round.waits.retain(|(track, ..)| track != id);
                continue;
            }
            match turn {
                Turn::Auto(id) => self.try_auto_start(runtime, &mut round, &id)?,
                Turn::Queued(id) => self.try_waiting(runtime, &mut round, &id)?,
            }
        }
        self.settle_starts(round.waits)
    }

    /// 見回りの間に使う、今の状態。前に読んでから何も記録されていなければ、読み直さない。
    pub(super) fn round_state(&self, round: &mut Round) -> Result<Arc<StoredState>, StoreError> {
        let inner = lock(&self.inner);
        let rev = self.rev.load(Ordering::SeqCst);
        if let Some((_, state)) = round.state.as_ref().filter(|(read, _)| *read == rev) {
            return Ok(state.clone());
        }
        let state = Arc::new(inner.store.state()?);
        round.state = Some((rev, state.clone()));
        Ok(state)
    }

    /// 判断待ちの段階のために、この回は `track` の作業を始めないか（#783）。
    pub(super) fn held_by_pressure(
        &self,
        round: &mut Round,
        state: &StoredState,
        track: &Track,
    ) -> Result<bool, StoreError> {
        let holds = match round.pressure.take() {
            Some(holds) => holds,
            None => self.pressure_holds(state)?,
        };
        let held = holds.held(track).is_some();
        round.pressure = Some(holds);
        Ok(held)
    }

    /// 書いた Track の列を、許可の印と順番待ちに伝える。見回りの間が空いても（bot の停止中など）、採用の列に入って
    /// 出たことを落とさないように、記録したその場で呼ぶ。`inner` を持ったまま呼んでよい。
    pub(super) fn note_columns(&self, tracks: &[&Track]) {
        let mut waits = lock(&self.start_waits);
        waits.together(|waits| tracks.iter().for_each(|track| waits.note_column(track)));
        drop(waits);
        let mut queue = lock(&self.start_queue);
        tracks.iter().for_each(|track| queue.note_column(track));
    }

    /// `track` の自動の開始が始める Issue。控えがなければ、つないだ最初の Issue。
    pub(super) fn auto_work(&self, state: &StoredState, track: &Track) -> Option<WorkRef> {
        let own = lock(&self.start_waits).own_work(track).cloned();
        own.or_else(|| track_order::work_of(track, state))
    }

    /// `track` の自動の開始と同じ作業の頼みが、あとから届いて並んでいるか。
    fn asked_again(&self, state: &StoredState, track: &Track) -> bool {
        let asked = lock(&self.start_queue).asked_over_auto(&track.id);
        asked.is_some_and(|asked| self.auto_work(state, track).is_none_or(|own| own == asked))
    }

    /// 自動の開始を待つ Track と、まだ始める番でないわけ（始めてよければ `None`）。今使っていない企画と、clone のない
    /// 看板だけの企画の Track は返さない（#419。失敗を記録に残さず、足し直すか clone ができた次の回に始める）。
    pub(super) fn pending_starts<'a>(
        &self,
        state: &'a StoredState,
    ) -> Vec<(&'a Track, Option<StartWait>)> {
        let waits = lock(&self.start_waits);
        let mut pending =
            track_order::pending_starts(state, &|track| waits.approved(track).is_some());
        drop(waits);
        // 除くのは、始める番かを元の状態で決めたあと。先に除くと、その Track を待つ別の企画の Track が始まる。
        let unstartable = self.unstartable_projects(state);
        pending.retain(|(track, _)| !unstartable.contains(&track.project));
        pending
    }

    /// 待っている作業のうち、番が来ても始まらないものと、そのわけ。`inner` を持っていても呼べる。
    pub(super) fn start_blocks(&self, state: &StoredState) -> StartBlocks {
        let unused = self.unused_projects(state);
        let unstartable = self.unstartable_projects(state);
        let turns = self.pending_starts(state).into_iter();
        let turns = turns.filter(|(_, wait)| wait.is_none());
        let turns: HashSet<&TrackId> = turns.map(|(track, _)| &track.id).collect();
        let blocks = state.tracks.iter().filter_map(|track| {
            let queued = lock(&self.start_queue).work_of(&track.id);
            if queued.is_none() && !waits_auto(track) {
                return None;
            }
            let block = if self.is_project_unknown(&track.project) {
                StartBlock::Unknown
            } else if unused.contains(&track.project) {
                StartBlock::Unused
            } else {
                let waits = queued.is_some();
                let work = queued.or_else(|| self.auto_work(state, track));
                let comes = work.as_ref().is_some_and(|w| self.clone_comes(&w.repo));
                match unstartable.contains(&track.project) {
                    // 並んでいるものは、見回りがわけを控えている。
                    true if comes && waits => return None,
                    true if comes => StartBlock::Preparing,
                    true => StartBlock::NoClone,
                    // まだ番でなければ、待っているのは前の Track か区画。
                    false if !waits && !turns.contains(&track.id) => return None,
                    false => StartBlock::Gate(match work {
                        Some(work) => self.gate_wait(&work.repo)?,
                        None if self.bot_running() => return None,
                        None => StartWait::Paused,
                    }),
                }
            };
            Some((track.id.clone(), block))
        });
        StartBlocks(blocks.collect())
    }

    /// 番が来ても始まらないわけか、待っている前の Track の問題が、前に見たときから変わったカードを出し直す。始めない企画の
    /// 待った時間の数えは、ここで終える（足し直せば、見回りが数え直す）。bot の停止中も、見回りのたびに呼ぶ。
    pub(super) fn settle_start_blocks(&self) -> Result<(), StoreError> {
        let state = lock(&self.inner).store.state()?;
        let blocks = self.start_blocks(&state);
        let ends = |track: &&Track| {
            let never = matches!(
                blocks.get(&track.id),
                Some(StartBlock::Unused | StartBlock::NoClone | StartBlock::Preparing)
            );
            never
                && !lock(&self.start_queue).contains(&track.id)
                && lock(&self.start_waits).wait(&track.id).is_some()
        };
        let ended: Vec<&Track> = state.tracks.iter().filter(ends).collect();
        // 控えと始まりの記録は、`runtime` を持って書く。
        let writing = (!ended.is_empty()).then(|| lock(&self.runtime));
        for track in ended {
            let waited = {
                let mut waits = lock(&self.start_waits);
                let waiting = waits.wait(&track.id).is_some();
                waiting.then(|| waits.finish(&track.id, true, self.clock.now()))
            };
            if let Some(waited) = waited {
                let reason = Some(StartDrop::Cancelled);
                self.log_start(
                    &track.project,
                    &track.id,
                    StartEvent::Dropped { reason, waited },
                );
            }
        }
        drop(writing);
        let problems = self.before_problems(&state, &self.hidden_ids(&state));
        let changed = {
            let mut queue = lock(&self.start_queue);
            let mut changed = queue.note_blocks(blocks);
            changed.extend(queue.note_problems(problems));
            changed
        };
        self.show_tracks_again(&changed.iter().collect());
        Ok(())
    }

    /// `repo` の作業を、bot の停止か保護で始められないわけ（#773）。
    pub(crate) fn gate_wait(&self, repo: &RepoRef) -> Option<StartWait> {
        if self.bot.gate.allows(&BotTarget::repo(repo)) {
            return None;
        }
        Some(match self.bot_running() {
            true => StartWait::Protected,
            false => StartWait::Paused,
        })
    }

    /// 同じ企画で、始める順が `track` より先の作業が、上限かホストの空きを待っていれば、そのわけ。あとから頼まれた作業が
    /// 追い越さないように見る。
    pub(super) fn ahead_of(&self, state: &StoredState, track: &Track) -> Option<StartWait> {
        let ahead = self.waiting_ahead(state, track);
        let queue = lock(&self.start_queue);
        ahead.into_iter().find_map(|(id, reason)| match reason {
            StartWait::ProjectCap | StartWait::Host => Some(reason),
            // 枠のある端末が混んでいて置けない作業は、わけは利用枠でも、ホストの空きも待っている（#1823）。
            StartWait::Usage if queue.waits_for_host_too(&id) => Some(StartWait::Host),
            _ => None,
        })
    }

    /// 同じ企画で、始める順が `track` より先の、利用枠の戻りを待つ作業。同じ枠を使う作業だけを待たせるので、どの枠で
    /// 始めるかが決まってから比べる（`claude_account.rs` の `refuse_on_limit`、#1823）。
    pub(super) fn usage_ahead(&self, state: &StoredState, track: &Track) -> Vec<UsageSeat> {
        let ahead = self.waiting_ahead(state, track);
        let queue = lock(&self.start_queue);
        ahead
            .iter()
            .filter(|(_, reason)| *reason == StartWait::Usage)
            .flat_map(|(id, _)| queue.usage_seats(id))
            .collect()
    }

    /// 同じ企画で、始める順が `track` より先の、待っている作業とそのわけ。
    fn waiting_ahead(&self, state: &StoredState, track: &Track) -> Vec<(TrackId, StartWait)> {
        let mine = start_order(track);
        let first = |id: &TrackId| {
            let other = state.tracks.iter().find(|other| &other.id == id);
            other.is_some_and(|other| other.id != track.id && start_order(other) < mine)
        };
        let waits = lock(&self.start_waits);
        waits
            .waits()
            .filter(|(id, wait)| wait.project == track.project && first(id))
            .map(|(id, wait)| (id.clone(), wait.reason))
            .collect()
    }

    /// 待っているわけを控え、変わったものを記録し、カードを出し直す。`inner` を持たずに、`runtime` を持って呼ぶ。
    pub(super) fn note_waits(
        &self,
        state: &StoredState,
        waits: Vec<(TrackId, ProjectId, StartWait)>,
    ) {
        let capped =
            |(.., reason): &(TrackId, ProjectId, StartWait)| *reason == StartWait::ProjectCap;
        let policy = waits.iter().any(capped).then(|| self.start_policy(state));
        let now = self.clock.now();
        let changed = lock(&self.start_waits).together(|kept| {
            let mut changed = Vec::new();
            for (track, project, reason) in waits {
                let asked = kept.wait(&track).map(|wait| wait.reason) == Some(StartWait::Approval);
                let policy = policy.as_ref().filter(|_| reason == StartWait::ProjectCap);
                let cap = policy.and_then(|policy| policy.cap(&project));
                if kept.note(&track, &project, reason, cap, now) {
                    changed.push((track, project, reason, cap, asked));
                }
            }
            changed
        });
        if changed.is_empty() {
            return;
        }
        let running = self.running_works(state);
        for (track, project, reason, cap, _) in &changed {
            let back = lock(&self.start_queue).back_at(track);
            let what = StartEvent::Waited {
                reason: *reason,
                running: cap.map(|_| running.get(project).copied().unwrap_or(0)),
                max_running: *cap,
                back_at: back.filter(|_| *reason == StartWait::Usage),
            };
            self.log_start(project, track, what);
        }
        // 前の Track と区画の待ちは、カードがその場で出している。承認の待ちは、始まりと終わりを出し直す。
        let shown = changed.iter().filter(|(_, _, reason, _, asked)| {
            !reason.preparing() || *reason == StartWait::Approval || *asked
        });
        self.show_tracks_again(&shown.map(|(track, ..)| track).collect());
    }

    /// 中身は変えずに Track を記録し直して版を進め、開いている画面のカードを出し直す。
    fn show_tracks_again(&self, ids: &HashSet<&TrackId>) {
        if ids.is_empty() {
            return;
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let recorded = inner.store.state().and_then(|state| {
            let tracks = state.tracks.into_iter().filter(|t| ids.contains(&t.id));
            let events = tracks.map(DeckEvent::TrackUpdated).collect();
            self.record_all(&mut inner, now, events)
        });
        if let Err(error) = recorded {
            eprintln!("deck-service: 待っている作業のカードを出し直せない: {error}");
        }
    }

    /// `track` を始めた。待っていれば、わけごとの待った時間と一緒に記録する。
    pub(super) fn note_started(&self, track: &Track, via: StartVia, session: &SessionId) {
        self.settle_lane_waits();
        // 頼みが先に始まっても、自動の開始がまだ待っていれば、利用者が付けた印を残す。
        let goes_on = via != StartVia::Auto && {
            let tracks = lock(&self.inner).store.state().map(|state| state.tracks);
            let mut tracks = tracks.unwrap_or_default().into_iter();
            tracks.any(|other| other.id == track.id && waits_auto(&other))
        };
        // 同じ Track の別の Issue の作業がまだ順番を待っていれば、控えはその待ちのもの（#1848）。
        let waited = match lock(&self.start_queue).contains(&track.id) {
            true => {
                if !goes_on {
                    lock(&self.start_waits).drop_mark(&track.id);
                }
                WaitedBy::new()
            }
            false => lock(&self.start_waits).finish(&track.id, goes_on, self.clock.now()),
        };
        let what = StartEvent::Started {
            via: Some(via),
            session: session.clone(),
            waited,
        };
        self.log_start(&track.project, &track.id, what);
    }

    /// `track` を始めずに、待つのをやめた。自動の開始をまだ待っていれば、何もしない。
    pub(super) fn end_wait(&self, state: &StoredState, track: &TrackId, reason: StartDrop) {
        let found = state.tracks.iter().find(|found| &found.id == track);
        // 同じ Track の別の Issue の作業がまだ順番を待っていれば、控えはその待ちのもの（#1848）。
        let queued = lock(&self.start_queue).contains(track);
        // Done に入れてから戻せば、同じ頼みで始まる（1件ずつの許可は、Done で切れる）。
        let kept = |t: &Track| t.archived_at.is_none() && track_order::pending_auto(t);
        let kept = found.is_some_and(kept);
        if queued && !kept {
            let mut waits = lock(&self.start_waits);
            waits.drop_mark(track);
            waits.drop_asked(track);
        }
        if queued || found.is_some_and(waits_auto) {
            return;
        }
        let ended = {
            let mut waits = lock(&self.start_waits);
            let project = waits.wait(track).map(|wait| wait.project.clone());
            let waited = waits.finish(track, kept, self.clock.now());
            if !kept {
                waits.drop_asked(track);
            }
            project.map(|project| (project, waited))
        };
        if let Some((project, waited)) = ended {
            let reason = Some(reason);
            self.log_start(&project, track, StartEvent::Dropped { reason, waited });
        }
    }

    /// 作業が始まったので、待たなくてよくなった区画の待ちを外す。外せなくても、次の見回りで外す。
    pub(super) fn settle_lane_waits(&self) {
        if let Err(error) = self.drop_stale_lane_waits() {
            eprintln!("deck-service: 区画を待つ前の Track を外せない: {error}");
        }
    }

    /// 見回りの終わりに、控えを今の様子に合わせる。
    fn settle_starts(&self, waits: Vec<(TrackId, ProjectId, StartWait)>) -> Result<(), StoreError> {
        let state = lock(&self.inner).store.state()?;
        let queued = lock(&self.start_queue).tracks();
        let find = |id: &TrackId| state.tracks.iter().find(|track| &track.id == id);
        let waiting = |id: &TrackId| queued.contains(id) || find(id).is_some_and(waits_auto);
        let waits = one_each(waits).filter(|(id, ..)| waiting(id)).collect();
        self.note_waits(&state, waits);
        let kept = lock(&self.start_waits).kept();
        for id in kept.iter().filter(|id| !waiting(id)) {
            self.end_wait(&state, id, why_ended(&state, id));
        }
        Ok(())
    }

    /// `track` に書いた自動の開始の設定に、利用者が決めた印を付ける。自動の開始を待たない設定なら印を外す。書いたあとに
    /// 設定が変わっていれば（再送など）、何もしない。`work` を省くと、始める Issue（待っていたもの、なければつないだ最初のもの）に結ぶ。
    /// 指示を直しても、待っていた Issue は変えない（#1848）。
    pub(super) fn mark_start(&self, track: &Track, by: MarkedBy, work: Option<&WorkRef>) {
        let id = &track.id;
        let state = match lock(&self.inner).store.state() {
            Ok(state) => state,
            Err(error) => {
                eprintln!("deck-service: {id} の自動の開始を決めた人を残せない: {error}");
                return;
            }
        };
        let found = state.tracks.iter().find(|found| &found.id == id);
        let Some(found) = found.filter(|found| found.auto_start == track.auto_start) else {
            return;
        };
        if !waits_auto(found) {
            lock(&self.start_waits).unmark(id);
            return;
        }
        let kept = lock(&self.start_waits).kept_work(found).cloned();
        let work = work
            .cloned()
            .or(kept)
            .or_else(|| track_order::work_of(found, &state));
        if by == MarkedBy::UserSet {
            lock(&self.start_queue).auto_set(id, work.as_ref());
        }
        let mut waits = lock(&self.start_waits);
        // 順番だけを直したときは、同じ指示への1件ずつの許可を残す。
        if by == MarkedBy::UserSet && waits.approved(found).is_some() {
            return;
        }
        let prompt = found.auto_start.as_ref();
        let prompt = prompt.and_then(|auto| auto.prompt.as_deref());
        if let Some(work) = work {
            let adopted = merge_queue::adopted_column(found.column);
            waits.mark(id, by, &work, prompt, adopted);
        }
    }
}
