//! bot の停止中も、利用者が Deck の画面から作業を始められるようにする（#1455）。
//!
//! 停止中に起こすのは、画面を開いている人（`http/person.rs`）が、その1回のために頼んだ、利用者の会話だけ。印は
//! [`deck_agent::LaunchSpec::by_person`] と [`deck_agent::AgentRuntime::send_by_person`] で渡し、会話には残さない。
//! ここには、bot の会話でないことの確かめと、bot の仕事を頼んだ印と、画面の人がためた発言の覚えを置く。

use std::sync::{Arc, Weak};

use deck_agent::{AgentError, AgentRuntime, FencedWhy, Permit, StartPermit};
use deck_api::{ApiError, QueuedMessageId, RepoRef, SessionId, SessionRole};
use deck_store::{BotTable, QueueTarget, StoreError};

use super::bot_control::gate::BotGate;
use super::restart_permission::SessionOrigin;
use super::{Service, internal, lock};

/// 枠の順番待ちが聞く先。bot の停止と保護は [`BotGate`]、bot の会話かは [`Service`] に聞く。
pub(super) struct RunPermit {
    pub(super) gate: Arc<BotGate>,
    pub(super) service: Weak<Service>,
}

impl StartPermit for RunPermit {
    fn allowed(&self, repos: &[RepoRef]) -> bool {
        self.gate.allowed(repos)
    }

    fn acquire<'a>(&'a self, repos: &[RepoRef]) -> Option<Permit<'a>> {
        self.gate.acquire(repos)
    }

    fn acquire_open(&self) -> Option<Permit<'_>> {
        self.gate.acquire_open()
    }

    fn user_may_run(&self, session: &SessionId) -> bool {
        self.service
            .upgrade()
            .is_some_and(|service| service.user_may_run(session))
    }
}

impl Service {
    /// 利用者が、bot の停止中にこの会話を起こしてよいか。次のどれかなら `false`。読めないときも `false`。
    ///
    /// - 統括 dot
    /// - bot が始めたか、bot が仕事を頼んだ会話（起動元の行、dot への割り当て、Track の自動の開始）
    /// - 停止の確認がまだ終わっていない会話（起こすと、停止済みに進まなくなる）
    ///
    /// まだ記録のない ID は、これから起こす新しい会話なので、これらに当てはまらなければ `true`。`runtime` のロックの
    /// 中から呼ばれる。`inner` と `dot_workers` は1つずつ取り、bot の門と dot のロックは取らない。
    pub(super) fn user_may_run(&self, id: &SessionId) -> bool {
        let read = || -> Result<bool, StoreError> {
            let origin = lock(&self.inner)
                .store
                .bot_doc(BotTable::SessionOrigins, &id.0)?;
            // 行があるのに読めなければ、bot の会話とみなす。
            let bots = origin.is_some_and(|body| {
                serde_json::from_str::<SessionOrigin>(&body).map_or(true, |o| o.is_bots())
            });
            if bots || self.bot_confirming(id)? {
                return Ok(false);
            }
            let assigned = lock(&self.dot_workers).dot_of(id).is_some();
            if assigned {
                return Ok(false);
            }
            // 枠の順番待ちが定期に何度も聞くので、保存先の全部（`state()`）は読まない（#1809）。
            let start = lock(&self.inner).store.session_start(id)?;
            Ok(start.role != Some(SessionRole::Coordinator) && !start.auto_started)
        };
        read().unwrap_or_else(|error| {
            eprintln!("deck-service: {id} が bot の会話かを読めない: {error}");
            false
        })
    }

    /// 停止中に、画面の人の発言でも起こせない会話なら、断る。
    pub(super) fn refuse_bot_session_while_paused(&self, id: &SessionId) -> Result<(), ApiError> {
        if self.bot_running() || self.user_may_run(id) {
            return Ok(());
        }
        Err(super::agent_error(AgentError::Fenced(
            FencedWhy::BotSession,
        )))
    }

    /// bot が仕事を頼んだ会話だと、起動元の行に残す。サービスを起動し直しても、停止中に利用者の会話として起こさない
    /// ため。起こす・渡す前に呼び、残せなければ起こさず、渡さない。
    pub(super) fn note_bot_work(&self, id: &SessionId) -> Result<(), ApiError> {
        let body = lock(&self.inner)
            .store
            .bot_doc(BotTable::SessionOrigins, &id.0)?;
        let origin = match body {
            Some(body) => serde_json::from_str(&body)
                .map_err(|error| internal(format!("起動元の記録を読めない: {error}")))?,
            None => SessionOrigin::new(id, None)?,
        };
        if origin.is_bots() {
            return Ok(());
        }
        let origin = SessionOrigin {
            bot_work: true,
            ..origin
        };
        let body = serde_json::to_string(&origin)
            .map_err(|error| internal(format!("起動元を書き出せない: {error}")))?;
        self.bot_write_session_origin(&id.0, body)
    }

    /// bot の文を渡す直前に、会話と、いまの実行の両方に「bot の仕事を受けた」と残す。
    pub(super) fn mark_for_bot(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
    ) -> Result<(), AgentError> {
        self.note_bot_work(id)
            .map_err(|error| AgentError::BotWorkUnrecorded(error.message))?;
        runtime.mark_bot_work(id)
    }

    /// 送り先の順番待ちに、画面の人がためた発言が残っているか。
    pub(super) fn person_row_waits(&self, target: &QueueTarget) -> bool {
        let rows = lock(&self.inner).store.queued_messages(target);
        let retry = lock(&self.queue_retry);
        rows.is_ok_and(|rows| rows.iter().any(|row| retry.by_person.contains(&row.id)))
    }

    /// 画面の人がためた発言を覚える。起きる順番を待っている会話なら、停止中も起こす。
    pub(super) fn note_person_row(
        &self,
        runtime: &mut dyn AgentRuntime,
        session: &SessionId,
        row: QueuedMessageId,
    ) {
        lock(&self.queue_retry).by_person.insert(row);
        runtime.note_person_waits(session, true);
    }

    /// `row` を画面の人の発言として数えない（取り消したか、画面の外から書き直した）。ほかに残っていなければ、
    /// 起きる順番を待っている会話の印も外す。
    pub(super) fn drop_person_row(
        &self,
        runtime: &mut dyn AgentRuntime,
        target: &QueueTarget,
        row: &QueuedMessageId,
    ) {
        let known = lock(&self.queue_retry).by_person.remove(row);
        if let QueueTarget::Session(session) = target
            && known
            && !self.person_row_waits(target)
        {
            runtime.note_person_waits(session, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::DeckEvent;

    use super::*;
    use crate::service::checkpoints::tests::{service, work_session};

    /// 統括 bot の会話は、起動元の行も担当もなくても、停止中に利用者の会話として起こさない（#1809）。
    #[test]
    fn a_coordinator_session_is_not_the_users_alone() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let id = work_session(&service, folder.path());
        assert!(service.user_may_run(&id));
        let mut session = service.owned_session(&id).unwrap();
        session.role = Some(SessionRole::Coordinator);
        let now = service.clock.now();
        service
            .record(
                &mut lock(&service.inner),
                now,
                DeckEvent::SessionUpdated(session),
            )
            .unwrap();
        assert!(!service.user_may_run(&id));
    }
}
