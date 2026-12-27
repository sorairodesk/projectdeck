//! チャンネルのスレッドの起点と会話。
//!
//! スレッドの会話のセッションは、最初の発言を受けたときに作る。リポジトリを書き換えない会話用で、
//! 起点の発言が Claude Code のセッションのものなら、そこから fork する。

use deck_agent::{AgentRuntime, StartFrom, StartedBy};
use deck_api::*;
use deck_store::StoreError;

use super::quoted::quoted;
use super::{
    Chosen, Service, agent_error, api_error, check_target, conflict, invalid, launch_spec, lock,
    not_found,
};
use crate::WorkHint;
use crate::coordinator::resume_info;

/// 起点の発言の最初の行から取る題名の長さの上限。
const TITLE_CHARS: usize = 80;
/// 最初の発言に添える、起点の発言と投稿の長さの上限。
const QUOTE_CHARS: usize = 2000;

impl Service {
    /// 要求の起点を確かめ、保存する形にする。企画のチャンネルで起点の発言がないものは `None`。
    /// 2つ目は、起点の発言の本文（発言がなければ `None`）。
    pub(super) fn checked_anchor(
        &self,
        project: &ProjectId,
        anchor: Option<&ThreadAnchor>,
    ) -> Result<(Option<ThreadAnchor>, Option<String>), ApiError> {
        let Some(anchor) = anchor else {
            return Ok((None, None));
        };
        match &anchor.channel {
            ChannelRef::Project(id) => {
                if id != project {
                    return Err(invalid("チャンネルの企画がパスの企画と違う"));
                }
            }
            ChannelRef::Track(id) => {
                let inner = lock(&self.inner);
                check_target(&inner, &BindingTarget::Track(id.clone()))?;
                let tracks = inner.store.state()?.tracks;
                if !tracks.iter().any(|t| &t.id == id && &t.project == project) {
                    return Err(invalid("Track の企画がパスの企画と違う"));
                }
            }
        }
        let text = match &anchor.message {
            Some(at) => {
                let message = self
                    .origin_message(at)?
                    .ok_or_else(|| not_found("起点の発言"))?;
                Some(message.text())
            }
            None => None,
        };
        let default = *anchor == ThreadAnchor::project(project.clone());
        Ok(((!default).then(|| anchor.clone()), text))
    }

    /// 指した発言。会話にその番号がなければ `None`。
    pub(super) fn origin_message(
        &self,
        at: &MessageRef,
    ) -> Result<Option<ConversationMessage>, ApiError> {
        let query = MessagePageQuery {
            before: at.seq.checked_add(1),
            after: None,
            limit: 1,
            detail: Detail::Summary,
        };
        let page = self.messages(&at.session, query)?;
        Ok(page.messages.into_iter().find(|m| m.seq == at.seq))
    }

    /// `POST /v2/threads/{thread}/messages`。`person` は、Deck の画面を開いている人の発言か（#1455）。
    pub fn send_thread_message(
        &self,
        id: &ThreadId,
        request: SendRequest,
        person: bool,
    ) -> Result<ThreadSendOutcome, ApiError> {
        if request.interrupt {
            return Err(invalid("「今すぐ伝える」は作業のセッションだけで使える"));
        }
        let mut runtime = lock(&self.runtime);
        let print = Self::fingerprint(ThreadRoute::SendThreadMessage, &id.0, &request);
        let (mut sent, duplicate) = self.once(&request.idempotency_key, print, || {
            let prepared = self.prepare_attachments(&request)?;
            let body = prepared.text(&request.text);
            let page = lock(&self.inner).store.thread(id).map_err(|e| match e {
                StoreError::NotFound => not_found(id),
                other => other.into(),
            })?;
            self.pump_locked(runtime.as_mut());
            let (session, text) = match &page.session {
                Some(session) => {
                    self.ensure_not_restoring(session)?;
                    self.wake(runtime.as_mut(), session, person)?;
                    (session.clone(), body.clone())
                }
                None => {
                    let session = self.start_thread_session(runtime.as_mut(), &page, person)?;
                    let text = format!("{}\n\n{body}", self.thread_lead(&page));
                    (session, text)
                }
            };
            let sent = match person {
                true => runtime.send_by_person(&session, &text, false),
                false => runtime.send(&session, &text),
            }
            .map_err(agent_error);
            self.mark_handed_attachments(&prepared, &sent);
            let outcome = sent?;
            self.pump_locked(runtime.as_mut());
            Ok((ThreadSendOutcome { session, outcome }, Vec::new()))
        })?;
        sent.outcome.duplicate |= duplicate;
        Ok(sent)
    }

    /// プロセスが終わっているスレッドのセッションを、`--resume` で起動し直す。
    fn wake(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        person: bool,
    ) -> Result<(), ApiError> {
        if runtime.live_sessions().contains(id) {
            return Ok(());
        }
        let session = self.owned_session(id)?;
        let cwd = session
            .cwd
            .ok_or_else(|| conflict("スレッドのセッションの作業フォルダが分からない"))?;
        let saved = {
            let state = lock(&self.inner).store.state()?;
            Chosen::saved(&state.agent_settings, &SettingsTarget::Session(id.clone()))
        };
        self.ensure_dir_free(&cwd)?;
        let start = StartFrom::Resume(id.clone());
        let mut spec = launch_spec(SessionRole::Chat, cwd.into(), start, None);
        // スレッドの会話は、利用者の発言で起こす。
        spec.started_by = StartedBy::Manual;
        spec.by_person = person;
        spec.env = self.gh_env_of_session(id);
        // 層の決め方は `revive.rs` と同じ。
        let source = if saved.model.is_some() {
            Some(ModelSource::Request)
        } else if session.model.is_none() {
            Some(ModelSource::RoleDefault)
        } else {
            None
        };
        let model = saved.model.or(session.model);
        spec.model = Some(model.unwrap_or_else(|| self.role_now(SessionRole::Chat).model));
        spec.effort = saved.effort.or(session.effort);
        let info = resume_info(&self.inner, id);
        spec.first_seq = info.first_seq;
        spec.prior_usage = info.prior_usage;
        let mut stamp = deck_agent::launch_stamp(runtime.executor_name(), &spec, self.clock.now());
        self.note_model_source(&mut stamp, SessionRole::Chat, source);
        stamp.cli_version = runtime.start(spec).map_err(agent_error)?.cli_version;
        self.note_launch(id, stamp);
        self.pump_locked(runtime);
        Ok(())
    }

    /// スレッドの会話のセッションを起動し、チャンネルに紐づけて、スレッドに記録する。
    fn start_thread_session(
        &self,
        runtime: &mut dyn AgentRuntime,
        page: &ThreadPage,
        person: bool,
    ) -> Result<SessionId, ApiError> {
        let target = match &page.anchor.channel {
            ChannelRef::Project(id) => BindingTarget::Project(id.clone()),
            ChannelRef::Track(id) => BindingTarget::Track(id.clone()),
        };
        // しまった Track からは企画を引けないので、スレッドの企画で見る。
        self.check_not_removed(&[BindingTarget::Project(page.project.clone())], &[])?;
        // 起点のセッションが見つからないか fork できなければ、新しいセッションにする。
        let parent = page.anchor.message.as_ref().and_then(|at| {
            let inner = lock(&self.inner);
            self.find_session(&inner, &at.session)
                .ok()
                .filter(|s| s.provider == Provider::ClaudeCode && s.cwd.is_some())
                // 別の端末で動いたセッションの記録は、この PC にない。
                .filter(|s| self.devices.find(&s.host).is_none())
        });
        // Claude のアカウントで起こした作業セッションの会話は、そのアカウントのフォルダにある。会話用の
        // セッションは既定のログインで動くので、fork せず新しいセッションにする（#646）。
        let parent = parent.filter(|s| {
            !matches!(
                self.recorded_account(&s.id),
                Ok(super::claude_account::RecordedAccount::Named(_))
            )
        });
        let (parent, project, own) = {
            let state = lock(&self.inner).store.state()?;
            // 外した企画の会話は、別の企画のスレッドからも分けない。
            let parent = parent.filter(|parent| {
                let bound = state.bindings.iter().filter(|b| b.session == parent.id);
                let targets: Vec<BindingTarget> = bound.map(|b| b.target.clone()).collect();
                self.check_not_removed(&targets, &state.tracks).is_ok()
            });
            let target = SettingsTarget::Project(page.project.clone());
            let project = Chosen::saved(&state.agent_settings, &target);
            let own = parent
                .as_ref()
                .map(|parent| {
                    let target = SettingsTarget::Session(parent.id.clone());
                    Chosen::saved(&state.agent_settings, &target)
                })
                .unwrap_or_default();
            (parent, project, own)
        };
        let (cwd, start, inherited, prior_usage) = match parent {
            Some(parent) => (
                parent.cwd.unwrap_or_default().into(),
                StartFrom::Fork(parent.id),
                parent.model,
                parent.usage,
            ),
            None => {
                let cwd = (self.workspaces)(SessionRole::Chat, &target, WorkHint::default())
                    .map_err(|reason| conflict(format!("作業フォルダを用意できない: {reason}")))?;
                (cwd, StartFrom::New, None, None)
            }
        };
        let mut spec = launch_spec(SessionRole::Chat, cwd, start, None);
        spec.started_by = StartedBy::Manual;
        spec.by_person = person;
        let fallback = self.role_now(SessionRole::Chat);
        let (model, source) = [
            (own.model.clone(), ModelSource::Request),
            (inherited, ModelSource::Parent),
            (project.model, ModelSource::Project),
        ]
        .into_iter()
        .find_map(|(model, source)| model.map(|model| (model, source)))
        .unwrap_or((fallback.model, ModelSource::RoleDefault));
        spec.model = Some(model);
        spec.effort = own.effort.or(project.effort).or(fallback.effort);
        spec.prior_usage = prior_usage;
        let session = self
            .launch(runtime, spec, vec![target], own, None, (source, None))?
            .session
            .id;
        let event = DeckEvent::ThreadSessionStarted(ThreadSession {
            thread: page.id.clone(),
            session: session.clone(),
        });
        let recorded = {
            let mut inner = lock(&self.inner);
            self.record(&mut inner, self.clock.now(), event)
        };
        if let Err(error) = recorded {
            if let Err(close) = runtime.close(&session) {
                let message = "起動したセッションを止められない";
                eprintln!("deck-service: {message}: {close}");
            }
            self.pump_locked(runtime);
            return Err(api_error(ApiErrorKind::Internal, error.to_string()));
        }
        Ok(session)
    }

    /// 会話の最初の発言に添える、スレッドの題名・起点の発言・投稿。
    fn thread_lead(&self, page: &ThreadPage) -> String {
        let mut lead = format!("スレッド「{}」での会話です。", quoted(&page.title));
        let origin = page
            .anchor
            .message
            .as_ref()
            .and_then(|at| self.origin_message(at).ok().flatten());
        if let Some(message) = origin {
            lead.push_str("\n\n起点の発言:\n");
            lead.push_str(&quote(&message.text()));
        }
        let posts: Vec<&str> = page
            .posts
            .iter()
            .map(|p| p.body.trim())
            .filter(|body| !body.is_empty())
            .collect();
        if !posts.is_empty() {
            lead.push_str("\n\nスレッドの投稿:\n");
            lead.push_str(&quote(&posts.join("\n\n")));
        }
        lead
    }
}

fn quote(text: &str) -> String {
    let cut: String = text.chars().take(QUOTE_CHARS).collect();
    let lines: Vec<String> = cut.lines().map(|line| format!("> {line}")).collect();
    lines.join("\n")
}

/// 題名を省いたスレッドの題名。起点の発言の、空でない最初の行を使う。
pub(super) fn title_from(origin: &str) -> String {
    origin
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(TITLE_CHARS).collect())
        .unwrap_or_else(|| "スレッド".into())
}
