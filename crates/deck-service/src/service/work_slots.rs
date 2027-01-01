//! 作業の枠：どの作業用のセッションが、ホストの枠を使っているか（#807）。
//!
//! 枠を使うのは、動いているものだけ。
//!
//! - ターンの途中、権限か入力の待ち、起こす順番待ち。
//! - ターンが終わっていても、裏の作業（`run_in_background` のコマンド、裏に回ったサブエージェント）が
//!   動いているもの。ただし最後のターンから [`BACKGROUND_SLOT_SECS`] 秒を過ぎたら数えない。置き忘れの
//!   開発サーバーで、枠が埋まったままにならないようにするため。
//!
//! PR の CI やレビューを待つ会話、merge の済んだ会話、プロセスを止めた会話は待機中なので数えない。続きを
//! 送れば枠を使う。続きは、枠が埋まっていても断らない（始めた作業を先に終わらせるため）。
//!
//! 作業の終わった会話（PR が merge 済みか、Track が Done・しまってある）は、待機になったらプロセスだけを
//! 止めてメモリを返す（[`Service::park_finished_sessions`]）。会話も作業フォルダもそのまま残り、送れば
//! 同じ会話を再開する。裏の作業が動いているプロセスは止めない（`deck_agent::ProcessPool`）。

use std::collections::{HashMap, HashSet};

use deck_agent::AgentRuntime;
use deck_api::{
    AgentSession, DeckEvent, Ownership, SessionId, SessionRole, SessionState, Timestamp,
};
use deck_store::StoredState;

use super::{Service, dot_workers, lock, settle};

/// 裏の作業を枠に数える長さ。最後のターンの終わりから数える（30分）。
const BACKGROUND_SLOT_SECS: i64 = 30 * 60;

/// 1回に止める、作業の終わったプロセスの数。止めるときは終わりを待つので、ほかの操作を長く待たせない。
const PARK_AT_ONCE: usize = 2;

/// 裏の作業が動いているセッションと、数え始めた時刻（最後のターンの終わり）。
#[derive(Debug, Default)]
pub(crate) struct BackgroundWork {
    running: HashMap<SessionId, Timestamp>,
    /// 前に見たとき、プロセスを止めてあった会話。起きたことに気づくため。
    parked: HashSet<SessionId>,
}

impl BackgroundWork {
    fn note(&mut self, running: Vec<SessionId>, events: &[DeckEvent], now: Timestamp) {
        self.running.retain(|id, _| running.contains(id));
        for id in running {
            self.running.entry(id).or_insert(now);
        }
        for event in events {
            if let DeckEvent::TurnFinished(done) = event
                && let Some(since) = self.running.get_mut(&done.session)
            {
                *since = now;
            }
        }
    }

    /// プロセスを止めてあった会話のうち、起きたもの。
    fn woken(&mut self, parked: HashSet<SessionId>, live: &[SessionId]) -> Vec<SessionId> {
        let before = std::mem::replace(&mut self.parked, parked);
        before
            .into_iter()
            .filter(|id| !self.parked.contains(id) && live.contains(id))
            .collect()
    }

    /// 枠に数えるもの。
    fn counted(&self, now: Timestamp) -> HashSet<SessionId> {
        self.running
            .iter()
            .filter(|(_, since)| since.secs_until(now) < BACKGROUND_SLOT_SECS)
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// `session` がホストの枠を使っているか。`background` は枠に数える裏の作業を持つセッション。
pub(super) fn takes_slot(session: &AgentSession, background: &HashSet<SessionId>) -> bool {
    if session.role != Some(SessionRole::Work) || !matches!(session.ownership, Ownership::Owned(_))
    {
        return false;
    }
    match session.state {
        SessionState::Queued
        | SessionState::Working
        | SessionState::WaitingPermission
        | SessionState::WaitingInput => true,
        SessionState::Idle | SessionState::Interrupted => background.contains(&session.id),
        SessionState::Done | SessionState::Failed | SessionState::Unknown => false,
    }
}

impl Service {
    /// 裏の作業の動きと、止めた会話が起きたことを覚える。出来事を取り出すたびに呼ぶ。
    pub(super) fn note_background(&self, runtime: &dyn AgentRuntime, events: &[DeckEvent]) {
        let running = runtime.background_sessions();
        let parked: HashSet<SessionId> = runtime.parked_sessions().into_iter().collect();
        let live = runtime.live_sessions();
        let woken = {
            let mut background = lock(&self.background);
            background.note(running, events, self.clock.now());
            background.woken(parked, &live)
        };
        // 止めた会話に続きを送って起こしたものは、始めたばかりの作業に数える。送る道がいくつもあるので、
        // 送る側ではなくここで見る。
        for id in woken {
            if let Ok(session) = self.owned_session(&id) {
                self.note_work_start(session.role.unwrap_or(SessionRole::Chat), &session);
            }
        }
    }

    /// 枠に数える裏の作業を持つセッション。
    pub(super) fn background_in_slots(&self) -> HashSet<SessionId> {
        lock(&self.background).counted(self.clock.now())
    }

    /// 作業の終わった、待機中のプロセスを止める。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn park_finished_sessions(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
    ) {
        let live = runtime.live_sessions();
        let finished = state.sessions.iter().filter(|s| {
            s.role == Some(SessionRole::Work)
                && matches!(s.state, SessionState::Idle | SessionState::Interrupted)
                && live.contains(&s.id)
                && (dot_workers::pr_finished(state, &s.id) || settle::work_finished(state, &s.id))
        });
        let mut parked = 0;
        for session in finished {
            // 裏の作業が動いているものは、止めずに飛ばす。
            if runtime.park(&session.id) {
                eprintln!(
                    "deck-service: 作業の終わった会話 {} のプロセスを止めた（送れば再開する）",
                    session.id
                );
                parked += 1;
            }
            if parked >= PARK_AT_ONCE {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{Freshness, HostId, OwnedProcess, Provider, TurnFinished, Usage};

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn session(state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId("s".into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Fresh,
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
        }
    }

    fn turn_finished() -> DeckEvent {
        DeckEvent::TurnFinished(TurnFinished {
            session: SessionId("s".into()),
            turn_id: None,
            is_error: false,
            stop_reason: None,
            duration_ms: 0,
            usage: Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cost_usd: 0.0,
            },
            models: Vec::new(),
        })
    }

    #[test]
    fn only_moving_sessions_take_a_slot() {
        let none = HashSet::new();
        for state in [
            SessionState::Queued,
            SessionState::Working,
            SessionState::WaitingPermission,
            SessionState::WaitingInput,
        ] {
            assert!(takes_slot(&session(state), &none), "{state:?}");
        }
        for state in [
            SessionState::Idle,
            SessionState::Interrupted,
            SessionState::Done,
            SessionState::Failed,
            SessionState::Unknown,
        ] {
            assert!(!takes_slot(&session(state), &none), "{state:?}");
        }
        let background = HashSet::from([SessionId("s".into())]);
        assert!(takes_slot(&session(SessionState::Idle), &background));
        assert!(!takes_slot(&session(SessionState::Done), &background));
        let mut chat = session(SessionState::Working);
        chat.role = Some(SessionRole::Chat);
        assert!(!takes_slot(&chat, &background));
    }

    #[test]
    fn background_work_counts_for_a_while_after_the_last_turn() {
        let id = SessionId("s".into());
        let mut work = BackgroundWork::default();
        work.note(vec![id.clone()], &[], at(0));
        // 次のターンが終わったら、そこから数え直す。
        work.note(vec![id.clone()], &[turn_finished()], at(1_000));
        assert!(
            work.counted(at(1_000 + BACKGROUND_SLOT_SECS - 1))
                .contains(&id)
        );
        assert!(work.counted(at(1_000 + BACKGROUND_SLOT_SECS)).is_empty());
        // 終わったら、すぐ数えない。
        work.note(vec![], &[], at(1_001));
        assert!(work.counted(at(1_001)).is_empty());
    }
}
