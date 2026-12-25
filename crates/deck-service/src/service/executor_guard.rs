//! 作業フォルダの守り（#90）。
//!
//! Codex のように、Deck が落ちた後もプロセスが残り得るものは、起こす前に、使う作業フォルダを保存先に残す
//! （`deck_store::ExecutorStore`）。前の起動が残したものがもういないと確かめるまで、そのフォルダを新しく使わせない。
//! 確かめるだけで、残りを止めることはしない（止めるのはユニットの停止、`bot_control/boots.rs`）。
//!
//! 守りを足すのは、今は起動のときだけ。守りがなければ、どの操作も、OS もファイルも見ない。

use std::path::{Path, PathBuf};

use deck_agent::{AgentRuntime, FencedWhy, both_paths, overlaps};
use deck_api::*;
use deck_store::{NewExecutorBinding, StoreError};

use super::bot_control::LeftBehind;
use super::revive::unresumable_session;
use super::{Inner, Service, batch, conflict, is_ended, lock, restart_record};

/// 守っている作業フォルダを使おうとしたときの断り。
const GUARDED: &str = "この作業フォルダを使っていた前の Codex が、まだ終わったと確かめられないので始められない。確かめられたら始められる（PC を再起動すると確かめられる）";

/// 守りの断りか。待てば始められるので、順番待ちはやめない（`start_gate.rs`）。終わる途中の Codex のフォルダも入る。
pub(super) fn is_guard_refusal(message: &str) -> bool {
    message == GUARDED || message == FencedWhy::Reclaiming.to_string()
}

/// 前の実行が残した、もう続きを送れない会話か。Codex の会話は起こし直せない。
pub(super) fn cannot_resume(session: &AgentSession) -> bool {
    session.state == SessionState::Unknown && session.provider == Provider::Codex
}

/// Codex の会話には、まだ発言を渡せない（#90）。ためると、渡せるようになった版で古い発言が届くので、ためずに断る。
pub(super) fn takes_no_messages(session: &AgentSession) -> bool {
    session.provider == Provider::Codex
}

/// [`takes_no_messages`] の会話なら断る。終わった会話は、呼ぶ側の、終わっているという断りに任せる。
pub(super) fn ensure_takes_messages(session: &AgentSession) -> Result<(), ApiError> {
    if !takes_no_messages(session) || is_ended(session.state) {
        return Ok(());
    }
    Err(match cannot_resume(session) {
        true => unresumable_session(),
        false => conflict("Codex の会話には、まだ発言を送れない"),
    })
}

/// 守っているフォルダ `guarded`（書いてあるパスと実体のパス）のどれかと重なれば断る。
pub(crate) fn refuse_guarded(guarded: &[PathBuf], dir: &Path) -> Result<(), String> {
    match overlaps(guarded, dir) {
        true => Err(GUARDED.into()),
        false => Ok(()),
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
            let why = match prior.left_behind(guard.service_boot) {
                LeftBehind::Maybe => continue,
                LeftBehind::Nothing => restart_record::reason::EXECUTOR_GONE,
                LeftBehind::Elsewhere => restart_record::reason::EXECUTOR_ELSEWHERE,
            };
            match self.reclaim_guarded(&guard, why) {
                Ok(()) => lock(&self.executor_guards).retain(|kept| *kept != guard),
                Err(error) => eprintln!(
                    "deck-service: {} の作業フォルダの守りを解けない: {error}",
                    guard.session
                ),
            }
        }
    }

    /// 守りの終わりとセッションの終わりを、1つにまとめて記録する。
    fn reclaim_guarded(&self, guard: &NewExecutorBinding, why: &str) -> Result<(), StoreError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let events = ended_by_restart(&inner, now, &guard.session, why)?;
        let written =
            inner
                .store
                .reclaim_executor(now, &guard.session, &guard.generation, why, &events)?;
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

    /// 守っている作業フォルダ（リンクをたどったパスも）。
    pub(super) fn guarded_dirs(&self) -> Vec<PathBuf> {
        let guards = lock(&self.executor_guards).clone();
        guards
            .iter()
            .flat_map(|guard| [Some(&guard.workdir), guard.worktree.as_ref()])
            .flatten()
            .flat_map(|dir| both_paths(Path::new(dir)))
            .collect()
    }

    /// `dir` を、残っているかもしれない Codex が使っているか。
    pub fn is_guarded(&self, dir: &Path) -> bool {
        overlaps(&self.guarded_dirs(), dir)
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

    /// このセッションの作業フォルダを守っているか。
    pub(super) fn guards_session(&self, id: &SessionId) -> bool {
        lock(&self.executor_guards).iter().any(|g| g.session == *id)
    }
}

/// 守りの断り `message` を、API の誤りにする。
pub(super) fn guard_refusal(message: String) -> ApiError {
    conflict(message).with_hint(ApiErrorHint::RetryLater)
}

/// セッション `id` が、再起動で終わったことを記録する出来事。もう終わっていれば空。
fn ended_by_restart(
    inner: &Inner,
    now: Timestamp,
    id: &SessionId,
    why: &str,
) -> Result<Vec<DeckEvent>, StoreError> {
    let sessions = inner.store.state()?.sessions;
    let found = sessions.into_iter().find(|session| session.id == *id);
    let Some(mut session) = found.filter(|session| !is_ended(session.state)) else {
        return Ok(Vec::new());
    };
    fail_on_restart(&mut session, now, why);
    batch(inner, now, vec![DeckEvent::SessionUpdated(session)])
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
/// する。守りのない `Unknown` は、残っているか分からないので触らない。
pub(super) fn left_codex(
    mut session: AgentSession,
    guarded: bool,
    now: Timestamp,
) -> Option<AgentSession> {
    if is_ended(session.state) {
        return None;
    }
    if !guarded {
        let lost = session.state == SessionState::Unknown;
        fail_on_restart(&mut session, now, restart_record::reason::EXECUTOR_GONE);
        return (!lost).then_some(session);
    }
    let why = restart_record::reason::EXECUTOR_GUARDED;
    let told = session.restart_handling.as_ref();
    if session.state == SessionState::Unknown && told.is_some_and(|told| told.reason == why) {
        return None;
    }
    restart_record::handled(&mut session, now, RestartAction::Left, why);
    session.state = SessionState::Unknown;
    session.observed = None;
    Some(session)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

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
        // 作業中でも、ためない。
        let sent = service.bot_send_to_session(runtime.as_mut(), &id, "x", &[]);
        assert!(sent.unwrap_err().message.contains("まだ発言を送れない"));
        let target = service.bot_target_of(&id, &[]).unwrap();
        let permit = service.bot.gate.permit(&target).unwrap();
        let sent = service.bot_deliver(&permit, runtime.as_mut(), &id, "x");
        assert_eq!(sent, refused);
        // 渡さない会話に「bot の仕事」の印を付けない。
        let state = lock(&service.inner).store.state().unwrap();
        assert!(!service.is_bot_work(&state, &id).unwrap());
        // ドレイン中も、ためない。
        let target = deck_store::QueueTarget::Session(id.clone());
        let held = service.hold_while_draining(target, "x");
        assert!(held.unwrap_err().message.contains("まだ発言を送れない"));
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
