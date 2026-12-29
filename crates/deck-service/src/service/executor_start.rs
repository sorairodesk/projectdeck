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
use crate::codex_copy::CopyError;
use crate::codex_workshop::{CodexWorkshop, End, Outcome};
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

    /// 2段で始める。1段目で断れるものを断り、`runtime` を放して写しを作り、2段目で同じ検査をもう一度して予約と
    /// 起動をする。`runtime` を持たずに呼ぶ。
    pub(super) fn start_codex(
        &self,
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
        let _starting = lock(&self.codex_starting);
        let asked = Asked {
            print: Self::fingerprint(SessionRoute::StartSession, "", &request),
            id: new_session_id().map_err(agent_error)?,
            generation: new_session_id().map_err(agent_error)?.0,
            request,
        };
        let first = match self.plan_codex(lock(&self.runtime).as_mut(), &asked)? {
            Planned::Known(response) => return Ok(*response),
            Planned::Go(plan) => plan,
        };
        let workshop = first.workshop.clone();
        let tree = workshop
            .make(&asked.id, &first.spec.cwd, &first.repo)
            .map_err(copy_error)?;
        // `runtime` より先に作る（消すのは、`runtime` を放した後）。
        let mut copy = Unused {
            workshop,
            id: &asked.id,
            keep: false,
        };
        let mut runtime = lock(&self.runtime);
        let runtime = runtime.as_mut();
        let Planned::Go(plan) = self.plan_codex(runtime, &asked)? else {
            return Err(internal("写しを作る間に、同じ開始の応答ができた"));
        };
        if plan.spec.cwd != first.spec.cwd {
            return Err(conflict(
                "写しを作る間に、作業フォルダが変わった。もう一度始める",
            ));
        }
        let Plan { mut spec, gate, .. } = *plan;
        spec.run_dir = Some(tree);
        // 「企画」の層の検査は、Codex が実際に読む写しに対して行う。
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

        // 起こせるまでは「起こせなかった」と書いておく。途中で Deck が落ちても、消せなくても、片付けが拾う。
        copy.not_started(self.clock.now());
        let known = self.reserve_codex(gate.as_ref(), &spec, inputs, &asked)?;
        if let Some(response) = known {
            return Ok(response);
        }
        let id = &asked.id;
        let mut stamp = launch_stamp(CodexAppServerExecutor::NAME, &spec, self.clock.now());
        stamp.claude_default_login = false;
        stamp.cli_version = Some(gate.version().into());
        let started = match gate.configure(&spec) {
            Ok(()) => runtime
                .start(spec)
                .map_err(|error| match error {
                    // `Spawn` の文は「claude を」で始まる。
                    AgentError::LaunchedThenFailed { reason, .. } | AgentError::Spawn(reason) => {
                        reason
                    }
                    error => error.to_string(),
                })
                // 印が残ったまま動かすと、終わった後に写しごと消える。最初の発言を渡す（`pump_locked`）前に止める。
                .and_then(|_| {
                    copy.started().map_err(|error| {
                        if let Err(error) = runtime.close(id) {
                            eprintln!("deck-service: {id} の Codex を終わらせられない: {error}");
                        }
                        format!("写しの記録を書けない: {error}")
                    })
                }),
            Err(error) => Err(format!("設定を書けない: {error}")),
        };
        let begun = started.is_ok();
        match started {
            Ok(()) => {
                copy.keep = true;
                self.note_launch(id, stamp);
            }
            Err(why) => {
                let left = runtime.unreaped().contains(id);
                // 子が残っていれば、写しは消えたと確かめた後の片付けに任せる。
                if left {
                    copy.keep = true;
                }
                self.executor_failed(id, left, Some(format!("Codex を始められなかった: {why}")));
            }
        }
        self.pump_locked(runtime);
        let response = self.session(id)?;
        if begun {
            // setup のフックは動かさない。Deck の権限で、箱の外で動くため。
            self.note_work_start(SessionRole::Work, &response.session);
            self.user_started(runtime, &response.session);
        }
        self.settle_lane_waits();
        Ok(response)
    }

    /// 始める前の確かめの窓に出す、写しに入らない（commit していない）変更の数。
    pub fn codex_uncommitted(&self, target: &BindingTarget) -> Result<usize, ApiError> {
        let workshop = self.workshop()?;
        let repo = repo_of(target)?;
        let folder = {
            let _runtime = lock(&self.runtime);
            let primary =
                self.check_start_targets(SessionRole::Work, std::slice::from_ref(target))?;
            self.codex_folder(primary)?
        };
        workshop.uncommitted(&folder, &repo).map_err(copy_error)
    }

    fn workshop(&self) -> Result<Arc<dyn CodexWorkshop>, ApiError> {
        let workshop = self.codex_workshop.get().cloned();
        workshop.ok_or_else(|| conflict("この Deck には、Codex の写しを置く場所がない"))
    }

    /// Issue の作業フォルダ（用意できていなければ用意する）。`runtime` のロックを持ったまま呼ぶ。
    fn codex_folder(&self, primary: &BindingTarget) -> Result<PathBuf, ApiError> {
        let summary = self.work_summary(primary)?;
        let guarded = self.guarded_dirs();
        let hint = work_hint(summary.as_ref(), &guarded);
        let folder = self.folder_here(SessionRole::Work, primary, hint)?;
        self.ensure_dir_free(&folder.to_string_lossy())?;
        Ok(folder)
    }

    /// 予約の前の検査の全部。何も残さない。`runtime` のロックを持ったまま呼ぶ。
    fn plan_codex(
        &self,
        runtime: &mut dyn AgentRuntime,
        asked: &Asked,
    ) -> Result<Planned, ApiError> {
        let request = &asked.request;
        let key = &request.idempotency_key;
        if let Some(response) = Self::replay(&lock(&self.inner), key, &asked.print)? {
            return Ok(Planned::Known(Box::new(response)));
        }
        if request.role != SessionRole::Work {
            return Err(invalid("Codex で始められるのは、作業だけ"));
        }
        if request.model.is_some() || request.effort.is_some() {
            return Err(invalid(
                "Codex では、モデルと推論の強さを選べない（Codex の既定で動く）",
            ));
        }
        let targets = std::slice::from_ref(&request.target);
        let primary = self.check_start_targets(SessionRole::Work, targets)?;
        let (gate, allowed) = self.codex_gate()?;
        let workshop = self.workshop()?;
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
        let repo = repo_of(primary)?;

        let mut spec = launch_spec(SessionRole::Work, PathBuf::new(), StartFrom::New, None);
        spec.route = ExecutorRoute::CodexAppServer;
        spec.started_by = StartedBy::Manual;
        spec.by_person = true;
        spec.session_id = Some(asked.id.clone());
        spec.generation = Some(asked.generation.clone());
        let room = runtime.codex_room(&spec);
        // 枠のために止めた会話を、先に記録する。
        self.pump_locked(runtime);
        room.map_err(agent_error)?;
        spec.cwd = self.codex_folder(primary)?;
        Ok(Planned::Go(Box::new(Plan {
            spec,
            repo,
            gate,
            workshop,
        })))
    }

    /// 起こす前の予約。同じ鍵の応答がもうあれば、それを返す（起こさない）。
    fn reserve_codex(
        &self,
        gate: &dyn CodexGate,
        spec: &LaunchSpec,
        inputs: String,
        asked: &Asked,
    ) -> Result<Option<SessionResponse>, ApiError> {
        let Asked {
            id, request, print, ..
        } = asked;
        let targets = std::slice::from_ref(&request.target);
        let now = self.clock.now();
        let host = self.devices.service_host().clone();
        // 守るのは、Codex が触る写し。作業フォルダは、Codex に渡さない。
        let workdir = shown(spec.run_dir())?;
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

/// 始める頼み。2段の検査で、同じ会話の ID と世代を使う。
struct Asked {
    request: StartSessionRequest,
    print: String,
    id: SessionId,
    generation: String,
}

enum Planned {
    /// 同じ鍵の応答がもうある（起こさない）。
    Known(Box<SessionResponse>),
    Go(Box<Plan>),
}

/// 検査を通った始め方。`spec` の `run_dir` は、まだ入っていない。
struct Plan {
    spec: LaunchSpec,
    repo: RepoRef,
    gate: Arc<dyn CodexGate>,
    workshop: Arc<dyn CodexWorkshop>,
}

/// 作った写し。起こせなければ、落とすときに消す。
struct Unused<'a> {
    workshop: Arc<dyn CodexWorkshop>,
    id: &'a SessionId,
    keep: bool,
}

impl Unused<'_> {
    fn started(&self) -> Result<(), CopyError> {
        self.workshop.set_end(self.id, &End::default())
    }

    fn not_started(&self, now: Timestamp) {
        let end = End {
            outcome: Some((Outcome::NotStarted, now)),
            ..End::default()
        };
        if let Err(error) = self.workshop.set_end(self.id, &end) {
            eprintln!("deck-service: {} の写しの記録を書けない: {error}", self.id);
        }
    }
}

impl Drop for Unused<'_> {
    fn drop(&mut self) {
        if !self.keep
            && let Err(error) = self.workshop.remove(self.id)
        {
            eprintln!("deck-service: {} の写しを消せない: {error}", self.id);
        }
    }
}

fn repo_of(target: &BindingTarget) -> Result<RepoRef, ApiError> {
    match target {
        BindingTarget::Work(work) => Ok(work.repo.clone()),
        _ => Err(invalid("Codex で始められるのは、Issue の作業だけ")),
    }
}

fn copy_error(error: CopyError) -> ApiError {
    match error {
        CopyError::Refused(_) => {
            conflict(error.to_string()).with_approval_kind(approval_kinds::APPROVAL_POLICY_REJECTED)
        }
        CopyError::Git { ref detail, .. } => {
            eprintln!("deck-service: Codex の写し: {detail}");
            conflict(error.to_string())
        }
        other => conflict(format!("Codex の写しを作れない: {other}")),
    }
}

fn shown(path: &Path) -> Result<String, ApiError> {
    let text = path.to_str().map(str::to_string);
    text.ok_or_else(|| conflict("パスが UTF-8 でないので、Codex では使えない"))
}
