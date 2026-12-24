//! 待っている会話が、待っていても進まないわけを画面に出す（#1699）。
//!
//! 順番待ちの発言（`send_queue.rs`）と、枠切れで止まった会話の続き（`limit_resume.rs`）は、bot の停止・リポジトリの
//! 保護・失敗が続いて止めた Track（#1052）の間は渡さない。渡すかを決めるのはそれぞれの側で、ここはわけを読むだけ。
//!
//! どれも会話の状態を変えずに出入りするので、[`Service::show_waits_again`] が変わったものを見つけて配り直す。
//! 配り直すと版が進み、画面は状態と順番待ちを取り直す。

use std::collections::BTreeMap;

use deck_api::*;
use deck_store::{QueueTarget, StoreError, StoredState};

use super::bot_send::{repos_or_unknown, session_repos};
use super::dot_workers::tracks_of;
use super::{Service, lock};

/// 前に配ったときの、待っている会話とそのわけ。
pub(crate) type ShownWaits = Option<BTreeMap<SessionId, Option<WaitHold>>>;

impl Service {
    /// `session` へ bot と Deck が送れないわけ。`inner` は取らない。
    fn hold_of_session(&self, state: &StoredState, session: &SessionId) -> Option<WaitHold> {
        // bot も止まっていて判断待ちがまだ開いていないことがあるが、先に解くのは同じなので、Track のほうを言う。
        if self.stopped_in(state, session).is_some() {
            return Some(WaitHold::TrackStopped);
        }
        if !self.bot_running() {
            return Some(WaitHold::BotStopped);
        }
        let target = repos_or_unknown(session_repos(state, session));
        (!self.bot.gate.allows(&target)).then_some(WaitHold::RepoProtected)
    }

    /// 枠が戻ったら同じ会話で続けるのを待っている会話と、まだ続けられないわけ。`inner` は取らない。
    pub(super) fn limit_waiting(&self, state: &StoredState) -> Vec<LimitWaiting> {
        state
            .sessions
            .iter()
            .filter(|session| self.limit_waits(&session.id))
            .map(|session| LimitWaiting {
                session: session.id.clone(),
                hold: self.hold_of_session(state, &session.id),
            })
            .collect()
    }

    /// 順番待ちに、相手の手が空いても渡せる発言がなければ、そのわけ。
    pub(super) fn queue_hold(&self, target: &QueueTarget) -> Result<Option<WaitHold>, StoreError> {
        match target {
            // 統括 dot は、利用者の発言でも、止まっている間は動かない。
            QueueTarget::Coordinator(_) if !self.bot_running() => Ok(Some(WaitHold::BotStopped)),
            _ if self.next_waiting(target)?.is_some() => Ok(None),
            QueueTarget::Coordinator(_) => Ok(Some(WaitHold::RepoProtected)),
            QueueTarget::Session(id) => {
                let state = lock(&self.inner).store.state()?;
                // 発言ごとに送り先のリポジトリが違うことがあるので、会話の側に見つからなければ保護とする。
                let hold = self.hold_of_session(&state, id);
                Ok(Some(hold.unwrap_or(WaitHold::RepoProtected)))
            }
        }
    }

    /// 待っている会話か、そのわけが変わっていれば、会話を配り直す。
    pub fn show_waits_again(&self) -> Result<(), StoreError> {
        let state = lock(&self.inner).store.state()?;
        let mut now: BTreeMap<SessionId, Option<WaitHold>> = self
            .limit_waiting(&state)
            .into_iter()
            .map(|waiting| (waiting.session, waiting.hold))
            .collect();
        for target in self.waiting_targets()? {
            let hold = self.queue_hold(&target)?;
            let session = match target {
                QueueTarget::Session(id) => Some(id),
                QueueTarget::Coordinator(dot) => {
                    lock(&self.dots).get(&dot).and_then(|d| d.session())
                }
            };
            if let Some(id) = session.filter(|_| hold.is_some()) {
                now.entry(id).or_insert(hold);
            }
        }
        // 起動して最初の回は、まだだれにも配っていないので、覚えるだけにする。
        let Some(before) = lock(&self.shown_waits).replace(now.clone()) else {
            return Ok(());
        };
        let ids = before.keys().chain(now.keys());
        let mut changed: Vec<&SessionId> = ids.filter(|id| before.get(id) != now.get(id)).collect();
        changed.sort();
        changed.dedup();
        for id in changed {
            self.show_again(id);
        }
        Ok(())
    }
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
            Some(WaitHold::TrackStopped) | None => continue,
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
