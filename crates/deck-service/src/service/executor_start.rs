//! 利用者が、Codex で新しい作業を始める（#90）。
//!
//! Codex は、Deck が落ちた後も残り得るので、起こす前に、セッション・紐づけ・作業フォルダの守り・最初の発言・再送の鍵を
//! 1つにまとめて保存先に残す（予約）。予約の前の断りは、何も残さない。予約の後の失敗は、終わったセッションとして残り、
//! わけを会話の中で知らせる。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deck_agent::{
    AgentError, AgentRuntime, CodexAppServerExecutor, ExecutorRoute, FencedWhy,
    LaunchPreparationError, LaunchSpec, StartFrom, StartedBy, launch_stamp, new_session_id,
};
use deck_api::*;
use deck_store::{
    NewExecutorBinding, NewMessage, QueueTarget, Reserved, SessionReservation, StoreError,
};

use super::executor_guard::{Held, guard_refusal};
use super::sessions::work_hint;
use super::{
    Remembered, Service, agent_error, api_error, batch, conflict, internal, invalid, launch_spec,
    lock, project_of,
};
use crate::{CODEX_FILE, CodexGate, CodexPort};

/// 保存先に残す、プロファイルの名前。今は1つだけ。
const PROFILE: &str = "default";

/// Codex の設定がない。画面にも、このまま出す（`codex_view.rs`）。
pub(super) const NO_SETTING: &str = "この Deck には Codex の設定がない";

/// API のトークンがない Deck には、だれでも届くので、始めるのが画面の人かを決められない。画面にも、このまま出す。
pub(super) const NO_TOKEN: &str =
    "この Deck には API のトークンがないので、Codex は使えない（設定の api_token_file）";

/// 前の起動の Codex が残っているかもしれない間の断り。作業フォルダが違っても、認証のフォルダを共有するので始めない。
const UNRECLAIMED: &str = "前の Codex が、まだ終わったと確かめられないので、次の Codex を始められない。PC を再起動すると確かめられる";

impl Service {
    /// Codex を使う口を入れる。起動のときに1回だけ呼ぶ。
    pub fn enable_codex(&self, port: CodexPort) {
        let _ = self.codex.set(port);
    }

    /// Codex の口と、使ってよい企画。
    fn codex_gate(&self) -> Result<(Arc<dyn CodexGate>, &BTreeSet<ProjectId>), ApiError> {
        match self.codex.get() {
            None | Some(CodexPort::Off) => {
                Err(invalid(format!("{NO_SETTING}ので、Codex では始められない")))
            }
            Some(CodexPort::Refused { why, kind }) => {
                let refused = conflict(format!("この Deck では、まだ Codex を使えない: {why}"));
                Err(refused.with_approval_kind(kind))
            }
            Some(CodexPort::Ready(gate, projects)) => Ok((gate.clone(), projects)),
        }
    }

    /// `runtime` のロックを持ったまま呼ぶ。
    pub(super) fn start_codex(
        &self,
        runtime: &mut dyn AgentRuntime,
        request: StartSessionRequest,
        person: bool,
    ) -> Result<SessionResponse, ApiError> {
        if self.api_token().is_none() {
            return Err(api_error(ApiErrorKind::Forbidden, NO_TOKEN));
        }
        // bot の道は、どれもここへ来ない。同じ PC のほかのプロセスが、API を直に呼んで始められないようにする。
        if !person {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                "Codex で作業を始められるのは、Deck の画面を開いている人だけ",
            ));
        }
        let print = Self::fingerprint(SessionRoute::StartSession, "", &request);
        let key = &request.idempotency_key;
        if let Some(response) = Self::replay(&lock(&self.inner), key, &print)? {
            return Ok(response);
        }
        if request.role != SessionRole::Work {
            return Err(invalid("Codex で始められるのは、作業だけ"));
        }
        if request.model.is_some() || request.effort.is_some() {
            return Err(invalid(
                "Codex では、モデルと推論の強さを選べない（Codex の既定で動く）",
            ));
        }
        let targets = vec![request.target.clone()];
        let primary = self.check_start_targets(SessionRole::Work, &targets)?;
        let (gate, allowed) = self.codex_gate()?;
        self.refuse_while_draining()?;
        if !lock(&self.executor_guards).is_empty() {
            return Err(conflict(UNRECLAIMED).with_approval_kind(approval_kinds::UNRECLAIMED));
        }
        self.pump_locked(runtime);
        if self.executor_is_ending() {
            return Err(guard_refusal(FencedWhy::Reclaiming.to_string()));
        }
        {
            let state = lock(&self.inner).store.state()?;
            let project = project_of(primary, &state.tracks);
            if !project.is_some_and(|project| allowed.contains(project)) {
                let refused = conflict(format!(
                    "この企画では Codex を使えない（{CODEX_FILE} の projects にない）"
                ));
                return Err(refused.with_approval_kind(approval_kinds::APPROVAL_POLICY_REJECTED));
            }
            self.ensure_place_here(&state, project)?;
        }

        let id = new_session_id().map_err(agent_error)?;
        let mut spec = launch_spec(SessionRole::Work, PathBuf::new(), StartFrom::New, None);
        spec.route = ExecutorRoute::CodexAppServer;
        spec.started_by = StartedBy::Manual;
        spec.by_person = person;
        spec.session_id = Some(id.clone());
        spec.generation = Some(new_session_id().map_err(agent_error)?.0);
        let room = runtime.codex_room(&spec);
        // 枠のために止めた会話を、先に記録する。
        self.pump_locked(runtime);
        room.map_err(agent_error)?;

        let summary = self.work_summary(primary)?;
        let hint = self.guarded_dirs();
        let hint = work_hint(summary.as_ref(), &hint);
        spec.cwd = self.folder_here(SessionRole::Work, primary, hint)?;
        self.ensure_dir_free(&spec.cwd.to_string_lossy())?;
        let inputs = gate.examine(&spec).map_err(|denial| {
            let refused = |kind| {
                let refused = conflict(format!("Codex を起こす前の検査で断った: {denial}"));
                refused.with_approval_kind(kind)
            };
            match denial.why {
                LaunchPreparationError::BinaryUnverified
                | LaunchPreparationError::UnsupportedVersion => {
                    refused(approval_kinds::BINARY_UNVERIFIED)
                }
                LaunchPreparationError::InvalidLaunchSpec => internal(denial),
                _ => refused(approval_kinds::APPROVAL_POLICY_REJECTED),
            }
        })?;

        let known =
            self.reserve_codex(gate.as_ref(), &spec, &id, inputs, &targets, &request, print)?;
        if let Some(response) = known {
            return Ok(response);
        }
        let mut stamp = launch_stamp(CodexAppServerExecutor::NAME, &spec, self.clock.now());
        stamp.claude_default_login = false;
        stamp.cli_version = Some(gate.version().into());
        let cwd = spec.cwd.clone();
        let started = match gate.configure(&spec) {
            Ok(()) => runtime.start(spec).map(drop).map_err(|error| match error {
                // `Spawn` の文は「claude を」で始まる。
                AgentError::LaunchedThenFailed { reason, .. } | AgentError::Spawn(reason) => reason,
                error => error.to_string(),
            }),
            Err(error) => Err(format!("設定を書けない: {error}")),
        };
        let begun = started.is_ok();
        match started {
            Ok(()) => self.note_launch(&id, stamp),
            Err(why) => {
                let left = runtime.unreaped().contains(&id);
                self.executor_failed(&id, left, Some(format!("Codex を始められなかった: {why}")));
            }
        }
        self.pump_locked(runtime);
        let response = self.session(&id)?;
        if begun {
            self.start_worktree_setup(&id, &cwd);
            self.note_work_start(SessionRole::Work, &response.session);
            self.user_started(runtime, &response.session);
        }
        self.settle_lane_waits();
        Ok(response)
    }

    /// 起こす前の予約。同じ鍵の応答がもうあれば、それを返す（起こさない）。
    #[allow(clippy::too_many_arguments)]
    fn reserve_codex(
        &self,
        gate: &dyn CodexGate,
        spec: &LaunchSpec,
        id: &SessionId,
        inputs: String,
        targets: &[BindingTarget],
        request: &StartSessionRequest,
        print: String,
    ) -> Result<Option<SessionResponse>, ApiError> {
        let now = self.clock.now();
        let host = self.devices.service_host().clone();
        let workdir = shown(&spec.cwd)?;
        let binding = NewExecutorBinding {
            session: id.clone(),
            route: spec.route.name().into(),
            host_id: host.0.clone(),
            service_boot: self.bot_boot_generation(),
            generation: spec.generation.clone().unwrap_or_default(),
            worktree: Some(workdir.clone()),
            workdir,
            codex_home: shown(gate.codex_home())?,
            codex_home_hash: inputs,
            profile: PROFILE.into(),
            profile_version: gate.version().into(),
            permission_limit: gate.permission_limit(),
        };
        let mut events = vec![DeckEvent::SessionUpdated(gate.record(
            spec,
            id.clone(),
            host,
        ))];
        events.extend(targets.iter().map(|target| {
            DeckEvent::BindingAdded(WorkBinding {
                target: target.clone(),
                session: id.clone(),
            })
        }));
        let first = request.prompt.as_ref().map(|prompt| {
            let target = QueueTarget::Session(id.clone());
            NewMessage::User(self.queue_row(target, prompt, &request.idempotency_key))
        });
        // 予約が確定してから覚えると、間で失敗したときに、守りのない Codex になる。
        self.hold_executor(Held::starting(binding.clone()));
        let mut inner = lock(&self.inner);
        let reserved = batch(&inner, now, events).and_then(|events| {
            let reservation = SessionReservation {
                binding,
                events,
                origin: None,
                first,
            };
            let mut respond = |session: &AgentSession| {
                let response = SessionResponse {
                    generated_at: now,
                    session: session.clone(),
                    agent_configs: Vec::new(),
                    launches: Vec::new(),
                };
                Self::remembered(print.clone(), &response)
                    .map_err(|error| StoreError::Conflict(error.to_string()))
            };
            let key = Some(&request.idempotency_key);
            let store = &mut inner.store;
            store.reserve_session(now, &reservation, key, &mut respond)
        });
        match reserved {
            Ok(Reserved::Reserved { rev, count }) => {
                // 書けているので、配れなくても起こす。
                if let Err(error) = self.publish(&inner, rev, count) {
                    eprintln!("deck-service: {id} を始めたことを配れない: {error}");
                }
                Ok(None)
            }
            Ok(Reserved::KeyKnown(stored)) => {
                self.forget_executor(id);
                let stored: Remembered = serde_json::from_str(&stored).map_err(internal)?;
                let response = serde_json::from_value(stored.response).map_err(internal)?;
                Ok(Some(response))
            }
            // 断りは、確定する前に決まる。
            Err(error @ StoreError::Conflict(_)) => {
                self.forget_executor(id);
                Err(error.into())
            }
            // 確定だけは済んでいるかもしれない。次の回に、行があれば終わりにし、なければ忘れる。
            Err(error) => {
                self.executor_failed(id, false, None);
                Err(error.into())
            }
        }
    }
}

fn shown(path: &Path) -> Result<String, ApiError> {
    let text = path.to_str().map(str::to_string);
    text.ok_or_else(|| conflict("パスが UTF-8 でないので、Codex では使えない"))
}
