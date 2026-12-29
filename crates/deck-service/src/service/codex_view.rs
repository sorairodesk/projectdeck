//! Codex を使えるかと、まだ残っているかもしれない Codex を画面に渡す（#90）。
//!
//! 作業フォルダの守り（`executor_guard.rs`）は設定と関係なく働くので、設定を外した後も、守っている間は出す。守りのせいで
//! 起こせない会話は、調べるのにファイルと `inner` が要るので、見回り（`waiting.rs`）で作り、状態の一覧には写すだけにする。

use std::collections::BTreeSet;

use deck_api::*;
use deck_store::StoredState;

use super::dot_workers::tracks_of;
use super::executor_start::{NO_SETTING, NO_TOKEN};
use super::{Service, is_ended, lock, shown_message, start_queue};
use crate::CodexPort;

/// 前の Codex の残りを待っている Track の札。
const LEFTOVER_WAIT: &str =
    "前の Codex が残っていないと確かめるのを待っている（確かめたら自動で開始）";

/// 前の見回りで見た、守りの会話と、守りのせいで起こせない会話。
#[derive(Debug, Default)]
pub(super) struct ShownGuards {
    guards: BTreeSet<SessionId>,
    held: BTreeSet<SessionId>,
}

impl Service {
    /// 設定も守りもなければ `None`。`inner` は取らない。
    pub(super) fn codex_view(&self) -> Option<CodexView> {
        let guards = self.codex_guards();
        let mut projects = Vec::new();
        let refused = match self.codex.get() {
            None | Some(CodexPort::Off) if guards.is_empty() => return None,
            None | Some(CodexPort::Off) => Some(NO_SETTING.into()),
            // 起動のときのわけは、OS のエラーを含むことがある。
            Some(CodexPort::Refused { why, .. }) => Some(shown_message(why)),
            Some(CodexPort::Ready(..)) if self.api_token().is_none() => Some(NO_TOKEN.into()),
            Some(CodexPort::Ready(_, allowed)) => {
                projects.extend(allowed.iter().cloned());
                None
            }
        };
        let held = lock(&self.shown_waits).guards.held.clone();
        Some(CodexView {
            refused,
            projects,
            guards,
            held: held.into_iter().collect(),
        })
    }

    /// 守りの会話と、守りのせいで起こせない会話を見直し、前の回から出入りしたものを返す。`waiting` は、続きか発言が
    /// 待っている会話。
    pub(super) fn guards_changed(
        &self,
        state: &StoredState,
        waiting: &BTreeSet<SessionId>,
    ) -> Vec<SessionId> {
        let guards: BTreeSet<_> = self.codex_guards().into_iter().map(|g| g.session).collect();
        // 守りがなければ、OS もファイルも見ず、`runtime` も待たない。
        let held = match guards.is_empty() {
            true => BTreeSet::new(),
            false => self.held_by_guards(state, waiting),
        };
        let mut shown = lock(&self.shown_waits);
        let before = std::mem::replace(&mut shown.guards, ShownGuards { guards, held });
        let now = &shown.guards;
        let guards = before.guards.symmetric_difference(&now.guards);
        let held = before.held.symmetric_difference(&now.held);
        guards.chain(held).cloned().collect()
    }

    /// 手が空いて止めてあるだけの会話は、守りが解けても何も続けないので入れない。
    fn held_by_guards(
        &self,
        state: &StoredState,
        waiting: &BTreeSet<SessionId>,
    ) -> BTreeSet<SessionId> {
        let waits = |s: &&AgentSession| {
            s.provider != Provider::Codex
                && !is_ended(s.state)
                && (waiting.contains(&s.id) || lock(&self.dot_workers).asks(&s.id))
        };
        let waits: Vec<_> = state.sessions.iter().filter(waits).collect();
        let runtime = lock(&self.runtime);
        let held = waits
            .into_iter()
            .filter(|s| self.waits_for_folder(runtime.as_ref(), s));
        held.map(|s| s.id.clone()).collect()
    }
}

/// 作業フォルダを用意できずに待っている Track のうち、残っているかもしれない Codex が受け持つものの札に、わけを出す。
pub(super) fn fill_cards(state: &StoredState, guards: &[CodexGuard], cards: &mut [TrackCard]) {
    for guard in guards {
        let tracks = tracks_of(state, &guard.session);
        for card in cards.iter_mut().filter(|c| tracks.contains(&c.track.id)) {
            let badge = card.display.order.as_mut().and_then(|o| o.badge.as_mut());
            if let Some(badge) = badge.filter(|badge| badge.label == start_queue::FOLDER_WAIT) {
                badge.label = LEFTOVER_WAIT.into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::*;

    /// 守りがなければ、見回りは `runtime` を取らない（ほかの処理を待たせず、待たない）。
    #[test]
    fn a_round_without_a_guard_does_not_wait_for_the_runtime() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let (done, wait) = channel();
        std::thread::scope(|scope| {
            let busy = lock(&service.runtime);
            scope.spawn(|| {
                service.show_waits_again().unwrap();
                let _ = done.send(());
            });
            let ended = wait.recv_timeout(Duration::from_secs(10));
            drop(busy);
            ended.expect("runtime を待った");
        });
    }
}
