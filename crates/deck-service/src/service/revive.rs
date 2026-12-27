//! 前の実行が持っていたセッションを、同じ会話のまま起こし直す。
//!
//! サービスを再起動すると（本番の入れ替えなど）、Deck が起動したセッションはプロセスを失い、状態を
//! `Unknown` にする（`Service::forget_owned_processes`）。前は、そこへ送ると「前の実行のもの」で断り、
//! bot は新しいセッションで最初からやり直していた。ここでは `claude --resume` で同じ会話を起こし直して
//! から送る。統括 dot は再起動のあと同じ道（`StartFrom::Resume`）で再開しているので、作業用と会話用の
//! セッションにもそれを通す。
//!
//! 再起動でターンの途中に止まった、dot が始めた作業セッションは、起動のあとに続きを頼む
//! （`Service::resume_interrupted_worker`）。dot には、続きを頼んだことだけを知らせる。

use std::path::Path;

use deck_agent::{AgentRuntime, StartFrom, StartedBy};
use deck_api::*;

use super::bot_send::BotSent;
use super::{Chosen, Service, agent_error, api_error, conflict, is_ended, launch_spec};
use crate::coordinator::resume_info;

/// 再起動でターンの途中に止まったセッションに、続きを頼む文。
pub(crate) const RESUME_TEXT: &str = "［Deck からの自動の知らせ］Deck のサービスの再起動で、前のターンが途中で止まりました。\
同じ会話を再開しています。途中までの作業（作業フォルダの変更、コミット、PR）を確かめてから、続きを進めてください。";

/// 再起動でターンの途中に止まった作業に、続きを頼んだ結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resumption {
    /// 頼んだ。
    Asked,
    /// bot の停止中か、リポジトリの保護中か、作業フォルダの守りの間。頼んでいないので、解けたあとに頼み直す（#773）。
    Held,
    /// 書いたが、届いたか分からない。頼み直すと2回届き得るので、会話を見て確かめる。
    Unconfirmed,
    /// 頼めなかった。
    Failed,
}

/// 前の実行が持っていたプロセスが、まだこのセッションの会話を持って動いているか。
pub(super) fn previous_process_running(session: &AgentSession) -> bool {
    match &session.ownership {
        Ownership::Owned(process) => previous_process_alive(process.pid, &session.id),
        _ => false,
    }
}

/// `pid` のプロセスが、まだこのセッションの会話を持っているか。コマンドラインに会話の ID があるかで見る
/// （pid が別のプロセスに使い回されていても巻き込まない）。`/proc` がなければ `false`。
fn previous_process_alive(pid: u32, id: &SessionId) -> bool {
    if pid == 0 {
        return false;
    }
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(id.0.as_str()))
}

/// 終わったセッションへの送信を断る誤り。
pub(super) fn ended_session() -> ApiError {
    conflict(
        "このセッションは終わっていて再開できない。Track の作業なら start_track_session で新しい\
         セッションを始める",
    )
    .with_hint(ApiErrorHint::NewSession)
}

/// Claude でない、前の実行のセッションへの送信を断る誤り。
pub(super) fn unresumable_session() -> ApiError {
    conflict("このセッションは再開できない。続けるときは新しいセッションで始める")
        .with_hint(ApiErrorHint::NewSession)
}

impl Service {
    /// `id` が前の実行のもの（`Unknown`）で、この実行のプロセスが持っていなければ、`--resume` で
    /// 起こし直す。それ以外のときは何もしない。`runtime` のロックを持ったまま呼ぶ。
    ///
    /// `by` は起こし直す側（#773）。bot が起こした会話は、利用者の発言で起こし直しても bot の実行のままにする。
    /// `person` は、Deck の画面を開いている人の発言を渡すためか。利用者の会話なら、bot の停止中も起こす（#1455）。
    pub(crate) fn revive_if_unknown(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        by: StartedBy,
        person: bool,
    ) -> Result<(), ApiError> {
        if runtime.live_sessions().contains(id) || runtime.parked_sessions().contains(id) {
            return Ok(());
        }
        let session = self.owned_session(id)?;
        // 終わったセッションは起こせない。送っても「Deck が持つセッションでない」と断られるだけなので、
        // 次にすることが分かる文で断る。
        if is_ended(session.state) {
            return Err(ended_session());
        }
        if session.provider != Provider::ClaudeCode {
            return Err(unresumable_session());
        }
        if session.state != SessionState::Unknown {
            return Ok(());
        }
        if person {
            self.refuse_bot_session_while_paused(id)?;
        }
        // 起こすと、前の起動の裏の作業のことが分からなくなるので、先に見る（#1237）。
        self.settle_lost(runtime, id);
        let role = session.role.unwrap_or(SessionRole::Chat);
        if role == SessionRole::Coordinator {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                "統括 dot のセッションはサービスが再開する",
            ));
        }
        let remote = self.remote_for(&session, role)?;
        let cwd = session.cwd.clone().ok_or_else(|| {
            conflict("前の実行のセッションの作業フォルダが分からないので再開できない。続けるときは fork する")
                .with_hint(ApiErrorHint::NewSession)
        })?;
        // 別の端末のフォルダは、ここからは確かめられない。サービスの PC のフォルダは、片付けで消えて
        // いることがある（PR が merge された worktree）。
        if remote.is_none() && !Path::new(&cwd).is_dir() {
            eprintln!("deck-service: {id} の作業フォルダ {cwd} がない");
            return Err(conflict(
                "前の実行のセッションの作業フォルダがもうないので再開できない。新しいセッションで始める",
            )
            .with_hint(ApiErrorHint::NewSession));
        }
        // チェックポイントへ戻している worktree では起こさない。
        if remote.is_none() {
            self.ensure_dir_free(&cwd)?;
        }
        // 前の実行のプロセスが残っていると（`KillMode=mixed` で、止めた直後に SIGKILL が届くまでの間）、
        // 同じ会話に2つのプロセスが書き込む。ロックを持ったまま待たず、生きていれば起こさずに断る。
        if remote.is_none() && previous_process_running(&session) {
            return Err(conflict(
                "前の実行のプロセスがまだ動いているので、二重に動かさないよう再開しない。少し待ってからもう一度送る",
            )
            .with_hint(ApiErrorHint::RetryLater));
        }
        let saved = {
            let state = super::lock(&self.inner).store.state()?;
            Chosen::saved(&state.agent_settings, &SettingsTarget::Session(id.clone()))
        };
        let mut spec = launch_spec(role, cwd.into(), StartFrom::Resume(id.clone()), None);
        spec.started_by = if self.started_by_bot(id)? {
            StartedBy::Bot
        } else {
            by
        };
        spec.by_person = person;
        spec.permission_mode = self.permission_mode_for(role);
        spec.risk_policy = self.risk_policy_for(role);
        spec.remote = remote;
        // 別の端末で動かすセッションには渡さない（フォルダはサービスの PC のパス）。
        if spec.remote.is_none() {
            spec.env = self.gh_env_of_session(id);
        }
        // 新しく起動したときと同じく、作業用の worktree のポートの帯と DB 名も渡す。
        super::sessions::add_slot_env(&mut spec);
        // 起こし直すときも、その時点の current を渡す（前の起動と commit が変わることがある）。
        let mut used = self.add_agent_plugins(&mut spec, || self.agent_plugins_of_session(id));
        // 足した MCP サーバーも、その時点の一覧で渡し直す（#88）。
        self.add_mcp_servers(&mut spec);
        let screen = self.screen_launch(&spec);
        // 企画が選んだハーネスも、その時点の current で重ねる。読めなければ起こし直さない。
        let targets = self.targets_of_session(id);
        if let Some(harness) = self.work_harness(role, spec.remote.is_some(), &targets)? {
            super::harness::apply_harness(&mut spec, &harness);
            used.push(harness.used);
        }
        // 許可の決まりも、その時点の設定で重ねる（#810）。
        self.apply_work_autonomy(&mut spec, &targets)?;
        // 企画のアカウントは、このセッションに残った名前で渡す（会話の記録はそのアカウントのフォルダに
        // ある）。名前が残っていなければ、その時点の企画の対応で渡す（#646）。使えなければ起こし直さない。
        let recorded = self.recorded_account(id)?;
        spec.claude_account =
            self.session_account(role, &targets, spec.remote.as_ref(), &recorded, by)?;
        // セッションに保存した設定で決めたら手の層。前の実行がモデルを知らせずに終わっていたら
        // 役割の既定。どちらでもなければ前の実行のモデルの続きなので、前の記録の層を引き継ぐ
        // （`append_launch`）。
        let source = if saved.model.is_some() {
            Some(ModelSource::Request)
        } else if session.model.is_none() {
            Some(ModelSource::RoleDefault)
        } else {
            None
        };
        let resumed = session.clone();
        let model = saved.model.or(session.model);
        spec.model = Some(model.unwrap_or_else(|| self.role_now(role).model));
        spec.effort = saved.effort.or(session.effort);
        let info = resume_info(&self.inner, id);
        spec.first_seq = info.first_seq;
        spec.prior_usage = info.prior_usage;
        let mut stamp = deck_agent::launch_stamp(runtime.executor_name(), &spec, self.clock.now());
        self.note_model_source(&mut stamp, role, source);
        stamp.cli_version = runtime.start(spec).map_err(agent_error)?.cli_version;
        // 閉じるのを待っていた前のプロセスは、もうない。ここから止まったものは、続きにする（#1722）。
        self.not_closing(id);
        // 再起動のあとにまとめて起こし直しているところへ、新しい作業を重ねないようにする（#807）。
        self.note_work_start(role, &resumed);
        self.note_agent_config(id, &used);
        self.note_launch(id, stamp);
        self.pump_locked(runtime);
        screen.bind(id);
        // 再起動で答えられなくなった権限の確認の代わりに出した、再開の判断待ちは、もう要らない。
        if let Err(error) = self.close_restart_asks(id) {
            eprintln!("deck-service: {id} の再開の判断待ちを閉じられない: {error}");
        }
        Ok(())
    }

    /// 保存した起動元が bot のセッションか。読めなければ起こし直さない（手動の作業と取り違えない）。
    pub(super) fn started_by_bot(&self, id: &SessionId) -> Result<bool, ApiError> {
        let docs = super::lock(&self.inner)
            .store
            .bot_docs(deck_store::BotTable::SessionOrigins)?;
        Ok(super::restart_permission::bot_origin_ids(docs).contains(&id.0))
    }

    /// サービスを止める前に閉じたセッションを、前の実行のもの（`Unknown`）として残す。閉じると終わった
    /// （`Done`）記録になり、一覧にも `resumable` にも出ず、`send_to_session` にも断られて、続きを頼めなく
    /// なる。`Unknown` なら、起動のあとに同じ会話を `--resume` で起こし直せる。`shutdown` から、`runtime`
    /// のロックを持ったまま、閉じて出来事を記録したあとに呼ぶ。
    ///
    /// 保存だけをして、ブラウザは閉じない。閉じるのを待つと、記録を残す前に落とされ得る（#1814）。`shutdown` は、
    /// 残すものを全部保存してから、[`Service::stop_screens`] で全部を同時に閉じる。
    pub(super) fn save_resumable(&self, held: &[SessionId]) {
        let now = self.clock.now();
        let mut inner = super::lock(&self.inner);
        let Ok(state) = inner.store.state() else {
            return;
        };
        for mut session in state.sessions {
            let owned = matches!(session.ownership, Ownership::Owned(_));
            if !owned || !held.contains(&session.id) || session.state == SessionState::Unknown {
                continue;
            }
            // Codex の会話は起こし直せないので、終わったものは終わったままにする。
            if session.provider == Provider::Codex && is_ended(session.state) {
                continue;
            }
            let id = session.id.clone();
            session.state = SessionState::Unknown;
            session.observed = None;
            if let Err(error) = self.record(&mut inner, now, DeckEvent::SessionUpdated(session)) {
                eprintln!("deck-service: {id} を再開できる形で残せない: {error}");
            }
        }
    }

    /// Deck が動いているあいだにプロセスが終わった会話1つを、[`Self::save_resumable`] と同じ形で残し、渡していた
    /// 画面の道具を使えなくする。終わったと記録しないので、見回りでは消えない。起こし直すときは、新しい合言葉を渡す。
    pub(super) fn keep_resumable(&self, id: &SessionId) {
        self.save_resumable(std::slice::from_ref(id));
        self.forget_screens(id);
    }

    /// 再起動でターンの途中に止まった作業セッションを起こし直し、続きを頼む。
    /// `runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn resume_interrupted_worker(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
    ) -> Resumption {
        let work = self
            .owned_session(id)
            .is_ok_and(|s| s.role == Some(SessionRole::Work));
        if !work {
            return Resumption::Failed;
        }
        let sent = self.bot_send_to_session(runtime, id, RESUME_TEXT, &[]);
        match sent {
            Ok(BotSent::Sent(_) | BotSent::Queued(_)) => Resumption::Asked,
            Ok(BotSent::Held) => {
                eprintln!(
                    "deck-service: bot が停止中か、リポジトリが保護中なので、再起動で止まった {id} に続きを頼むのを待つ"
                );
                Resumption::Held
            }
            Ok(BotSent::Unconfirmed) => {
                self.tell_unconfirmed_resume(id);
                Resumption::Unconfirmed
            }
            // 前の Codex がいないと確かめられたら、頼み直す（#90）。
            Err(error) if super::executor_guard::is_guard_refusal(&error.message) => {
                Resumption::Held
            }
            Err(error) => {
                eprintln!(
                    "deck-service: 再起動で止まった {id} に続きを頼めない: {}",
                    error.message
                );
                Resumption::Failed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_previous_process_is_found_only_by_its_session_id() {
        let me = std::process::id();
        let own = std::fs::read(format!("/proc/{me}/cmdline")).unwrap();
        let own = String::from_utf8_lossy(&own).into_owned();
        // 自分のコマンドラインにある文字列なら「生きている」、ない ID なら別のプロセスとして数えない。
        let known = SessionId(own.split('\0').next().unwrap().into());
        assert!(previous_process_alive(me, &known));
        assert!(!previous_process_alive(
            me,
            &SessionId("00000000-0000-0000-0000-00000000dead".into())
        ));
        assert!(!previous_process_alive(0, &known));
    }
}
