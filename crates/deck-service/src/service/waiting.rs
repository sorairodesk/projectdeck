//! 待っている会話が、待っていても進まないわけを画面に出す（#1699）。
//!
//! 順番待ちの発言（`send_queue.rs`）と、枠切れで止まった会話の続き（`limit_resume.rs`）は、bot の停止・リポジトリの
//! 保護・失敗が続いて止めた Track（#1052）の間は渡さない。渡すかを決めるのはそれぞれの側で、ここはわけを読むだけ。
//!
//! bot の利用枠が切れている間は、bot への知らせを渡さない（#1603）。切れているかは [`Service::dot_limited`] が決める。
//!
//! どれも会話の状態を変えずに出入りするので、[`Service::show_waits_again`] が変わったものを見つけて配り直す。
//! 配り直すと版が進み、画面は状態と順番待ちを取り直す。

use std::collections::{BTreeMap, BTreeSet};

use deck_api::*;
use deck_store::{BotMessage, BotMessageState, QueueTarget, StoreError, StoredState};

use super::bot_control::gate::BotTarget;
use super::bot_send::{repos_or_unknown, session_repos};
use super::claude_account::limits::LimitPhase;
use super::codex_view::ShownGuards;
use super::dot_workers::tracks_of;
use super::executor_guard::is_leaving;
use super::{Service, lock, merge_queue};
use crate::coordinator::project_of_dot;

/// 前の見回りで見たこと。
#[derive(Debug, Default)]
pub(crate) struct ShownWaits {
    /// 前に配ったときの、待っている会話とそのわけ。
    waits: Option<BTreeMap<SessionId, Option<WaitHold>>>,
    /// 「枠が戻ったら自動で続ける」が切。状態の一覧は `inner` を持ったまま作り、設定を持つ側はそれを取るので、
    /// 見回りで読んでおく。
    limit_off: bool,
    /// 残っているかもしれない Codex と、そのせいで起こせない会話（#90）。
    pub(super) guards: ShownGuards,
}

impl Service {
    /// 送り先が `target` の会話へ、bot と Deck が送れないわけ。`stopped` は、失敗が続いて止めた Track の会話か。
    fn hold_for(&self, stopped: bool, target: &BotTarget) -> Option<WaitHold> {
        // 止めた Track の判断待ちの答えは、bot が動いている間しか読まない。両方のときは、先に bot の再開が要る。
        match (stopped, self.bot_running()) {
            (true, false) => Some(WaitHold::TrackAndBotStopped),
            (true, true) => Some(WaitHold::TrackStopped),
            (false, false) => Some(WaitHold::BotStopped),
            (false, true) => (!self.bot.gate.allows(target)).then_some(WaitHold::RepoProtected),
        }
    }

    fn hold_of_session(&self, state: &StoredState, id: &SessionId) -> Option<WaitHold> {
        let target = repos_or_unknown(session_repos(state, id));
        self.hold_for(self.stopped_in(state, id).is_some(), &target)
    }

    /// 枠が戻ったら同じ会話で続けるのを待っている会話と、まだ続けられないわけ。続けないと分かっているもの（全体の設定が切、
    /// 採用を外した Track）は入れない。`inner` は取らない。
    pub(super) fn limit_waiting(&self, state: &StoredState) -> Vec<LimitWaiting> {
        if lock(&self.shown_waits).limit_off {
            return Vec::new();
        }
        let mut waiting = Vec::new();
        for session in &state.sessions {
            let id = &session.id;
            if !self.limit_waits(id) {
                continue;
            }
            // bot 自身の会話への知らせは、リポジトリに属さない（`limit_resume.rs`）。
            let hold = if session.role == Some(SessionRole::Coordinator) {
                self.hold_for(false, &BotTarget::NoRepo)
            } else if goes_on(state, id) {
                self.hold_of_session(state, id)
            } else {
                continue;
            };
            waiting.push(LimitWaiting {
                session: id.clone(),
                hold,
            });
        }
        waiting
    }

    /// bot の会話のログインの枠が、そのモデルで切れていると分かっているか。戻る時刻を過ぎれば、戻ったかがまだ分からなくても
    /// `false`。まだ会話がなければ、次に起こすモデルと PC の枠を見る。
    pub(crate) fn dot_limited(&self, id: &CoordinatorId) -> bool {
        // どの枠も切れていなければ、bot のモデルと PC を調べない（調べるには状態の全体を読む）。
        self.any_limit_waiting() && self.dot_limit_reached(id).unwrap_or_else(|error| {
            eprintln!(
                "deck-service: {id} の利用枠が切れているか分からないので、知らせを待たせない: {}",
                error.message
            );
            false
        })
    }

    fn dot_limit_reached(&self, id: &CoordinatorId) -> Result<bool, ApiError> {
        let Some((session, next)) = self.dot_next_run(id)? else {
            let Some(project) = project_of_dot(id) else {
                return Ok(false);
            };
            // 会話がなくても、bot は既定のログインで起こす。
            return Ok(self.bot_limit(&project)?.is_some());
        };
        let mut session = self.find_session(&lock(&self.inner), &session)?;
        // 設定を替えても、止まった会話の記録は前のモデルと PC のまま残る。
        if let Some((model, host)) = next {
            session.model = Some(model);
            session.host = host;
        }
        let phase = self.limit_phase(&session)?.1;
        Ok(matches!(phase, LimitPhase::Open { .. }))
    }

    /// 順番待ちに、相手の手が空いても渡せる発言がなければ、そのわけ。空なら `None`。
    pub(super) fn queue_hold(&self, target: &QueueTarget) -> Result<Option<WaitHold>, StoreError> {
        let (state, bots, empty, marked) = {
            let store = &lock(&self.inner).store;
            let mut bots = store.bot_messages_for(target)?;
            bots.retain(|bot| bot.state == BotMessageState::Waiting);
            let empty = store.queue_rows(target)?.is_empty() && bots.is_empty();
            let marked = !store.message_marks(target)?.is_empty();
            (store.state()?, bots, empty, marked)
        };
        if empty {
            return Ok(None);
        }
        // Codex で、渡そうとした発言が残っているか、終わる途中なら（#90）、わけは行か会話の状態が言う。
        if let QueueTarget::Session(id) = target
            && let Some(session) = state.sessions.iter().find(|s| s.id == *id)
            && session.provider == Provider::Codex
            && (marked || is_leaving(session))
        {
            return Ok(None);
        }
        let stopped = !self.bot_running();
        match target {
            // 統括 dot は、利用者の発言でも、止まっている間は動かない。
            QueueTarget::Coordinator(_) if stopped => Ok(Some(WaitHold::BotStopped)),
            _ if self.next_waiting(target)?.is_some() => {
                // 前の実行の会話は、利用者の発言でも、起こし直すのは bot を再開してから。
                let gone = |id| {
                    let found = state.sessions.iter().find(|s| &s.id == id);
                    found.is_some_and(|s| s.state == SessionState::Unknown)
                };
                let asleep = matches!(target, QueueTarget::Session(id) if gone(id));
                Ok((stopped && asleep).then_some(WaitHold::BotStopped))
            }
            QueueTarget::Coordinator(id) => {
                // 使っていない企画の知らせは、企画の戻りを待つ。一緒に利用者の答えも待っていれば、答えのわけを言う。
                let idle = |bot: &BotMessage| self.waits_for_the_project(target, bot);
                if !bots.is_empty() && bots.iter().all(idle) {
                    return Ok(Some(WaitHold::ProjectIdle));
                }
                // 全部が保護で止まっていれば、利用者が解ける保護のほうを言う。
                let mut open = false;
                for bot in bots.iter().filter(|bot| !idle(bot)) {
                    open |= self.bot.gate.allows(&self.bot_row_target(target, bot)?);
                }
                Ok(Some(match open && self.dot_limited(id) {
                    true => WaitHold::UsageLimit,
                    false => WaitHold::RepoProtected,
                }))
            }
            QueueTarget::Session(id) => {
                // 発言ごとに送り先のリポジトリが違うことがあるので、会話の側に見つからなければ保護とする。
                let hold = self.hold_of_session(&state, id);
                Ok(Some(hold.unwrap_or(WaitHold::RepoProtected)))
            }
        }
    }

    /// 待っている会話か、そのわけが変わっていれば、会話を配り直す。残っているかもしれない Codex と、そのせいで起こせない
    /// 会話も同じ。更新のために止めている会話は、bot の停止と再開で配り直す。
    pub fn show_waits_again(&self) -> Result<(), StoreError> {
        self.show_paused_again();
        let state = lock(&self.inner).store.state()?;
        let limited = state.sessions.iter().any(|s| self.limit_waits(&s.id));
        // 読めなければ、前に読んだまま。
        let off = match limited {
            true => self.limit_resumes().ok().map(|list| !list.enabled),
            false => Some(false),
        };
        if let Some(off) = off {
            lock(&self.shown_waits).limit_off = off;
        }
        let mut now: BTreeMap<SessionId, Option<WaitHold>> = self
            .limit_waiting(&state)
            .into_iter()
            .map(|waiting| (waiting.session, waiting.hold))
            .collect();
        let mut waiting: BTreeSet<SessionId> = now.keys().cloned().collect();
        for target in self.waiting_targets()? {
            let hold = self.queue_hold(&target)?;
            let session = match target {
                QueueTarget::Session(id) => Some(id),
                QueueTarget::Coordinator(dot) => {
                    lock(&self.dots).get(&dot).and_then(|d| d.session())
                }
            };
            let Some(id) = session else { continue };
            waiting.insert(id.clone());
            // 枠が戻るのを待つ会話でも、順番待ちのわけが付いたり外れたりすれば配り直す。
            if let Some(slot) = now.get_mut(&id) {
                *slot = slot.or(hold);
            } else if hold.is_some() {
                now.insert(id, hold);
            }
        }
        // 守りのせいで起こせない会話は、この見回りでしか作らないので、最初の回でも配る。
        let mut changed = self.guards_changed(&state, &waiting);
        // 起動して最初の回は、待つわけはまだだれにも配っていないので、覚えるだけにする。
        if let Some(before) = lock(&self.shown_waits).waits.replace(now.clone()) {
            let ids = before.keys().chain(now.keys());
            changed.extend(ids.filter(|id| before.get(id) != now.get(id)).cloned());
        }
        changed.sort();
        changed.dedup();
        for id in &changed {
            self.show_again(id);
        }
        Ok(())
    }
}

/// 枠が戻ったときに続ける作業か。終わっていない Track があり、どれも利用者が採用している。
fn goes_on(state: &StoredState, session: &SessionId) -> bool {
    let ids = tracks_of(state, session);
    let mut open = state
        .tracks
        .iter()
        .filter(|t| ids.contains(&t.id) && t.archived_at.is_none() && t.column != Column::Done)
        .peekable();
    open.peek().is_some() && open.all(|t| merge_queue::adopted_column(t.column))
}

/// 枠が戻っても続けられない Track のカードで、戻り待ちの札にそのわけを足す。止めた Track の札は `track_attempts.rs` が
/// 上書きする。
pub(super) fn fill_cards(state: &StoredState, waits: &[LimitWaiting], cards: &mut [TrackCard]) {
    for waiting in waits {
        let label = match waiting.hold {
            Some(WaitHold::BotStopped) => "Claude の利用枠の戻り待ち（bot を再開したら続ける）",
            Some(WaitHold::RepoProtected) => {
                "Claude の利用枠の戻り待ち（リポジトリの保護を解いたら続ける）"
            }
            // 枠が戻れば渡るものは、戻り待ちの札のままでよい。
            Some(
                WaitHold::TrackStopped
                | WaitHold::TrackAndBotStopped
                | WaitHold::UsageLimit
                | WaitHold::ProjectIdle,
            )
            | None => continue,
        };
        let tracks = tracks_of(state, &waiting.session);
        for card in cards.iter_mut().filter(|c| tracks.contains(&c.track.id)) {
            let badge = card.display.order.as_mut().and_then(|o| o.badge.as_mut());
            if let Some(badge) = badge {
                badge.label = label.into();
            }
        }
    }
}
