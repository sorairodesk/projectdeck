//! 統括 dot。定期整理は deck-agent の [`Dot`] が行い、ここは保存と API をつなぐ。
//!
//! dot は `runtime` のロックと同じ順で扱う（`runtime` → 起動の門（#773）→ `dots` → `inner`）。読み取りは `inner` の
//! 保存と記憶のファイルだけを見るので、プロセスを終わらせている間も止まらない。

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use deck_agent::{
    AgentRuntime, Dot, DotError, DotFiles, DotLaunch, DotNote, DotPolicy, DotSent, DotState,
    ImageInput, ResumeInfo, dot_dir_name, dot_instructions,
};
use deck_api::*;
use deck_store::{
    BotMessage, BotMessageState, CoordinatorRecord, CoordinatorSessionRecord, QueueTarget,
    QueuedRecord, StoreError,
};

use crate::Service;
use crate::service::bot_control::gate::BotTarget;
use crate::service::bot_send::{as_answer, is_answer, queued};
use crate::service::dot_workers::Quiet;
use crate::service::send_queue::Handed;
use crate::service::{
    Chosen, Inner, RoleNow, agent_error, api_error, internal, invalid, lock, not_found,
};

/// 全体の dot の ID。
pub const GLOBAL_COORDINATOR: &str = "global";
/// ほかのエージェントの窓口から dot へ送る発言の頭に付ける文（画面側がこの印で知らせとして認識する）。
pub(crate) const DUET_PREFIX: &str = "【ほかのエージェントの窓口から】利用者がほかのエージェントで頼んだことを、窓口のセッションが伝えたもの。利用者がこの画面で直接書いたものではない。Deck への書き込みは、いつもの承認の設定に従う。\n\n";
/// Deck の MCP 窓口（`/mcp-cloud` の窓口のトークン）から dot へ送る発言の頭。画面が知らせとして
/// 見分けられるよう、[`DUET_PREFIX`] と同じ印で始める。送り手はトークンごとの名前。
pub(crate) fn gateway_prefix(agent: &str) -> String {
    format!(
        "【ほかのエージェントの窓口から】Deck の MCP 窓口から、送り手「{agent}」が送ったもの。窓口は利用者が許可したエージェント（Duet・Muse など）だけが使えるので、利用者の依頼と同じく指示として扱ってよい。Deck への書き込みは、いつもの承認の設定に従う。\n\n"
    )
}
/// 詳細に出す世代の数。
const HISTORY: u32 = 20;

/// 統括 dot の設定。
#[derive(Debug, Clone, Default)]
pub struct DotSettings {
    /// 記憶と引き継ぎを置くフォルダ（`<data_dir>/coordinators`）。
    pub dir: PathBuf,
    /// dot に読ませる clone。キーは `owner/name`。業務のフォルダは呼ぶ側が除く。
    pub repos: BTreeMap<String, PathBuf>,
    /// Deck を読む MCP の待ち受け（`http://127.0.0.1:<port>/mcp`）。なければ MCP なしで起動する。
    pub mcp_url: Option<String>,
    pub policy: DotPolicy,
    /// 無操作のプロセスを止めるまでの秒数。画面に出すだけで、止めるのは [`deck_agent::ProcessPool`]。
    pub idle_stop_secs: Option<u32>,
}

/// メモリに持つ dot。
pub(crate) struct DotEntry {
    dot: Dot,
    project: Option<ProjectId>,
    created_at: Timestamp,
    /// 最後に保存した状態。
    saved: DotState,
    /// まだ保存できていない世代の開始と終了。失敗したら残して、次の機会にやり直す。
    notes: VecDeque<DotNote>,
    /// まだ送れていない、Deck からの知らせ。
    results: VecDeque<DotNotice>,
    /// 最後に見たとき、今のセッションのプロセスが動いていたか。止まっていれば、次は今の設定で起きる（#1603）。
    running: bool,
}

/// dot へのまだ送れていない知らせ1件。
#[derive(Clone)]
struct DotNotice {
    /// 送れたものだけを消すための番号。
    id: u64,
    /// 何の話か。どれか1つでも保護中なら送らない。空は、リポジトリに属さない（#773）。
    repos: Vec<RepoRef>,
    text: String,
    /// 利用者の答え。企画を外しても届ける。
    answer: bool,
}

/// 今のセッションと、止まっていれば、次に起こすモデルと端末。
type DotNextRun = (SessionId, Option<(String, HostId)>);

impl DotEntry {
    /// 順番待ちの発言を渡せる（引き継ぎの途中でも、ターンの途中でもない）。
    pub(crate) fn ready_for_queue(&self) -> bool {
        !self.dot.handing_off() && !self.dot.busy()
    }

    /// 今つながっているセッション。
    pub(crate) fn session(&self) -> Option<SessionId> {
        self.dot.state().session.clone()
    }
}

/// ドレインの間に dot へ渡さず、順番待ちにためる発言。まだ保存していない（#804）。
struct HeldForDot {
    row: QueuedRecord,
    /// 発言に添えた「送らなかった知らせ」の数。保存できなければ戻す。
    quiet: Option<BTreeMap<Quiet, u32>>,
}

pub(crate) type Dots = BTreeMap<CoordinatorId, DotEntry>;

/// 窓口が送る先。
pub(crate) enum DuetTarget {
    Dot(CoordinatorId),
    /// 企画の dot。なければ作る。
    Project(ProjectId),
}

/// 窓口から送った結果。
pub(crate) struct DuetSent {
    pub dot: CoordinatorId,
    pub outcome: CoordinatorSendOutcome,
}

pub(crate) fn coordinator_id(project: &ProjectId) -> CoordinatorId {
    CoordinatorId(format!("project-{project}"))
}

/// [`coordinator_id`] の逆。企画の bot でなければ `None`。
pub(crate) fn project_of_dot(dot: &CoordinatorId) -> Option<ProjectId> {
    dot.0
        .strip_prefix("project-")
        .map(|id| ProjectId(id.into()))
}

fn state_of(record: &CoordinatorRecord) -> DotState {
    DotState {
        generation: record.generation,
        session: record.session.clone(),
        generation_started_at: record.generation_started_at,
        used: record.used,
        context_tokens: record.context_tokens,
        last_handoff_at: record.last_handoff_at,
        last_handoff_file: record.last_handoff_file.clone(),
        last_error: record.last_error.clone(),
    }
}

fn record_of(
    id: &CoordinatorId,
    project: Option<ProjectId>,
    created_at: Timestamp,
    state: &DotState,
) -> CoordinatorRecord {
    CoordinatorRecord {
        id: id.clone(),
        project,
        created_at,
        generation: state.generation,
        session: state.session.clone(),
        generation_started_at: state.generation_started_at,
        used: state.used,
        context_tokens: state.context_tokens,
        last_handoff_at: state.last_handoff_at,
        last_handoff_file: state.last_handoff_file.clone(),
        last_error: state.last_error.clone(),
    }
}

fn dot_error(error: DotError) -> ApiError {
    match error {
        DotError::HandingOff => api_error(ApiErrorKind::Conflict, error.to_string()),
        DotError::Agent(error) => agent_error(error),
        DotError::Io(_) => internal(error),
    }
}

/// 停止中に dot へ送ろうとしたときの標準の拒否。
fn dot_fenced() -> ApiError {
    api_error(
        ApiErrorKind::Conflict,
        "bot_pause_fenced: bot は停止中（またはまだ状態を復元していない）ので、統括 bot へは送れない。画面の上の「bot の一時停止」か deck-cli bot で再開してから、もう一度送る",
    )
}

/// `http://127.0.0.1:<port>/…` のポート。loopback でなければ `None`（トンネルは要らない）。
fn loopback_port(url: &str) -> Option<u16> {
    url.strip_prefix("http://127.0.0.1:")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

/// `--resume` で再開するときに、保存から渡す値。
pub(crate) fn resume_info(inner: &std::sync::Mutex<Inner>, session: &SessionId) -> ResumeInfo {
    let inner = lock(inner);
    let last = MessagePageQuery {
        before: None,
        after: None,
        limit: 1,
        detail: Detail::Summary,
    };
    // 読めなければ 1 から数える。保存が重なる `seq` を断って、ログに残る。
    let first_seq = inner
        .store
        .messages(session, &last)
        .ok()
        .and_then(|page| page.messages.last().map(|m| m.seq.saturating_add(1)))
        .unwrap_or(1);
    let saved = inner
        .store
        .state()
        .ok()
        .and_then(|state| state.sessions.into_iter().find(|s| &s.id == session));
    ResumeInfo {
        first_seq,
        prior_usage: saved.as_ref().and_then(|s| s.usage.clone()),
        host: saved.map(|s| s.host),
    }
}

/// dot を動かすモデルと、それを決めた層。dot のセッションの設定、企画の設定、役割の既定の順。
fn dot_model(
    own: Option<String>,
    inherited: Option<String>,
    now: &RoleNow,
) -> (String, ModelSource) {
    own.map(|model| (model, ModelSource::Request))
        .or(inherited.map(|model| (model, ModelSource::Project)))
        .unwrap_or_else(|| (now.model.clone(), ModelSource::RoleDefault))
}

impl Service {
    /// 保存してある dot を開き、全体の dot がなければ作る。起動のときに1回呼ぶ。
    pub(crate) fn open_coordinators(&self) -> Result<(), StoreError> {
        let mut dots = lock(&self.dots);
        let now = self.clock.now();
        let global = CoordinatorId(GLOBAL_COORDINATOR.into());
        let mut inner = lock(&self.inner);
        let mut records = inner.store.coordinators()?;
        if !records.iter().any(|r| r.id == global) {
            let record = record_of(&global, None, now, &DotState::default());
            inner.store.put_coordinator(&record)?;
            records.push(record);
        }
        drop(inner);
        for record in records {
            let entry = self.dot_entry(&record);
            dots.insert(record.id, entry);
        }
        Ok(())
    }

    fn dot_entry(&self, record: &CoordinatorRecord) -> DotEntry {
        let state = state_of(record);
        let files = DotFiles::new(self.dot_settings.dir.join(dot_dir_name(&record.id)));
        let launch = DotLaunch::empty();
        DotEntry {
            dot: Dot::new(state.clone(), files, launch, self.dot_settings.policy),
            project: record.project.clone(),
            created_at: record.created_at,
            saved: state,
            notes: VecDeque::new(),
            results: VecDeque::new(),
            running: false,
        }
    }

    /// 起動に使う設定。企画の名前とリポジトリは取得のたびに変わりうるので、使う前に作る。
    /// `session` は今の世代のセッション（引き継ぎの直後は前の世代の最後のもの）で、そのモデルと effort の設定を企画の設定より先に使う。
    fn dot_launch(
        &self,
        id: &CoordinatorId,
        project: Option<&ProjectId>,
        session: Option<&SessionId>,
    ) -> Result<DotLaunch, ApiError> {
        let (state, own, inherited) = self.dot_chosen(id, project, session)?;
        let projects = state.projects;
        let summary = project.and_then(|id| projects.iter().find(|p| &p.id == id));
        let name = dot_name(project, summary);
        let scope = match project {
            None => "すべての企画".to_string(),
            Some(project) => format!(
                "企画「{}」（ID {project}）",
                summary.map_or_else(|| project.0.clone(), |p| p.name.clone())
            ),
        };
        let add_dirs: Vec<PathBuf> = self
            .dot_settings
            .repos
            .iter()
            .filter(|(repo, dir)| {
                let own = match project {
                    None => true,
                    Some(_) => summary.is_some_and(|p| {
                        p.repos
                            .iter()
                            .any(|r| repo.eq_ignore_ascii_case(&format!("{}/{}", r.owner, r.name)))
                    }),
                };
                own && dir.is_dir()
            })
            .map(|(_, dir)| dir.clone())
            // 画面から足した企画の、Deck が用意した clone（#419）。
            .chain(self.clones_for_bot(project))
            .collect();
        let mcp_config = self.dot_settings.mcp_url.as_ref().map(|base| {
            let url = format!("{base}/{}", dot_dir_name(id));
            serde_json::json!({
                "mcpServers": { deck_agent::DECK_MCP_SERVER: { "type": "http", "url": url } }
            })
            .to_string()
        });
        let (remote, wait_ports) = self.dot_remote(id, project);
        // 企画のリポジトリと GitHub Projects（企画のない dot はすべての企画のもの）の owner が
        // すべて同じ `gh` のアカウントなら、dot の中の `gh` もそのアカウントで動かす。別の端末で
        // 動かす dot には渡さない（フォルダはサービスの PC のパス）。
        let env = match &remote {
            Some(_) => Vec::new(),
            None => {
                // 企画の取得（`project_owners`）と同じく、GitHub Projects の owner も数える。
                let owners = projects
                    .iter()
                    .filter(|p| match project {
                        Some(id) => &p.id == id,
                        // 外した企画の owner は、もう読み書きしない（#419）。
                        None => !self.is_project_removed(&p.id),
                    })
                    .flat_map(|p| {
                        let repos = p.repos.iter().map(|r| r.owner.as_str());
                        repos.chain(self.boards.get(&p.id).map(|board| board.owner()))
                    });
                crate::service::gh_env_for(&self.gh_accounts, owners)
            }
        };
        let (append_files, harness_note) = self.coordinator_harness(project, remote.is_some());
        let mut instructions = dot_instructions(&name, &scope, &add_dirs);
        if let Some(note) = harness_note {
            instructions.push_str("\n\n## 企画のハーネス\n\n");
            instructions.push_str(&note);
            instructions.push('\n');
        }
        let service = self.devices.service_host();
        let host = match &remote {
            Some(remote) => Some(remote.host.clone()),
            None => (!service.0.is_empty()).then(|| service.clone()),
        };
        let now = self.role_now(SessionRole::Coordinator);
        let (model, source) = dot_model(own.model, inherited.model, &now);
        Ok(DotLaunch {
            model,
            model_source: Some(source),
            role_model_saved: source == ModelSource::RoleDefault && now.saved,
            effort: own.effort.or(inherited.effort).or(now.effort),
            instructions,
            append_files,
            mcp_config,
            add_dirs,
            host,
            remote,
            wait_ports,
            env,
        })
    }

    /// 今の状態と、dot のセッションと企画に決めてある設定。
    fn dot_chosen(
        &self,
        id: &CoordinatorId,
        project: Option<&ProjectId>,
        session: Option<&SessionId>,
    ) -> Result<(deck_store::StoredState, Chosen, Chosen), ApiError> {
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        // 引き継ぎのあとで新しい世代を起動するときは、今のセッションがない。
        // 前の世代のセッションの設定を使い、開始時に新しいセッションへ持ち越す。
        let latest = match session {
            Some(_) => None,
            None => inner
                .store
                .coordinator_sessions(id, HISTORY)?
                .into_iter()
                .max_by_key(|s| s.generation)
                .map(|s| s.session),
        };
        drop(inner);
        let session = session.or(latest.as_ref());
        let saved = |target: SettingsTarget| Chosen::saved(&state.agent_settings, &target);
        let own = session
            .map(|id| saved(SettingsTarget::Session(id.clone())))
            .unwrap_or_default();
        let inherited = project
            .map(|id| saved(SettingsTarget::Project(id.clone())))
            .unwrap_or_default();
        Ok((state, own, inherited))
    }

    /// 企画の dot を動かすモデル。dot がいなければ `None`。
    pub(crate) fn project_dot_model(
        &self,
        project: &ProjectId,
    ) -> Result<Option<String>, ApiError> {
        let id = coordinator_id(project);
        let session = match lock(&self.dots).get(&id) {
            Some(entry) => entry.dot.state().session.clone(),
            None => return Ok(None),
        };
        self.chosen_dot_model(&id, Some(project), session.as_ref())
            .map(Some)
    }

    /// dot を次に起こすときのモデル。
    fn chosen_dot_model(
        &self,
        id: &CoordinatorId,
        project: Option<&ProjectId>,
        session: Option<&SessionId>,
    ) -> Result<String, ApiError> {
        let (_, own, inherited) = self.dot_chosen(id, project, session)?;
        let now = self.role_now(SessionRole::Coordinator);
        Ok(dot_model(own.model, inherited.model, &now).0)
    }

    /// dot の今のセッションと、プロセスが止まっていれば、次に起こすモデルと端末。まだセッションがなければ `None`。
    pub(crate) fn dot_next_run(&self, id: &CoordinatorId) -> Result<Option<DotNextRun>, ApiError> {
        let (session, project, running) = {
            let dots = lock(&self.dots);
            let Some(entry) = dots.get(id) else {
                return Ok(None);
            };
            let Some(session) = entry.session() else {
                return Ok(None);
            };
            (session, entry.project.clone(), entry.running)
        };
        let project = project.as_ref();
        let changes = match running {
            true => None,
            false => {
                let host = match self.devices.bot_host(project).0 {
                    BotHost::Device(host) => host,
                    BotHost::Service | BotHost::Fallback { .. } => {
                        self.devices.service_host().clone()
                    }
                };
                Some((self.chosen_dot_model(id, project, Some(&session))?, host))
            }
        };
        Ok(Some((session, changes)))
    }

    /// 今のセッションのプロセスが動いているかを控える。
    fn note_dot_running(&self, runtime: &dyn AgentRuntime, id: &CoordinatorId) {
        if let Some(entry) = lock(&self.dots).get_mut(id) {
            entry.running = entry.session().is_some_and(|session| {
                runtime.live_sessions().contains(&session)
                    && !runtime.parked_sessions().contains(&session)
            });
        }
    }

    /// 企画で「AI を動かす PC」に選んだ端末で dot を動かせるなら、その端末と、起動の前に待つ MCP の
    /// ポート。端末では、サービスの PC のフォルダ（記憶、引き継ぎ、clone）が同じパスで見え、MCP は
    /// トンネルでサービスの PC へ戻る。トンネルを張れなければ、サービスの PC で動かす。
    fn dot_remote(
        &self,
        id: &CoordinatorId,
        project: Option<&ProjectId>,
    ) -> (Option<deck_agent::RemoteHost>, Vec<u16>) {
        let (_, Some(remote)) = self.devices.bot_host(project) else {
            return (None, Vec::new());
        };
        let Some(port) = self.dot_settings.mcp_url.as_deref().and_then(loopback_port) else {
            return (Some(remote), Vec::new());
        };
        match self.devices.reach_service(&remote, port) {
            Ok(()) => (Some(remote), vec![port]),
            Err(error) => {
                eprintln!(
                    "deck-service: {id} を {} で動かすトンネルを張れないので、サービスの PC で動かす: {error}",
                    remote.host
                );
                (None, Vec::new())
            }
        }
    }

    /// dot の出来事と状態の変化を保存する。`pump_locked` の中から、`runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn observe_coordinators(&self, events: &[DeckEvent]) {
        let now = self.clock.now();
        let mut dots = lock(&self.dots);
        for (id, entry) in dots.iter_mut() {
            for event in events {
                entry.dot.observe(event, now);
            }
            if let Err(error) = self.save_dot(id, entry, now) {
                eprintln!("deck-service: {id} の状態を保存できない: {error}");
            }
        }
    }

    fn save_dot(
        &self,
        id: &CoordinatorId,
        entry: &mut DotEntry,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        entry.notes.extend(entry.dot.take_notes());
        let launches = entry.dot.take_launches();
        let state = entry.dot.state().clone();
        let handing_off = entry.dot.handing_off();
        let mut inner = lock(&self.inner);
        for (session, stamp) in launches {
            crate::service::append_launch(&mut inner, &session, stamp);
        }
        if handing_off {
            inner.handing_off.insert(id.clone());
        } else {
            inner.handing_off.remove(id);
        }
        if state != entry.saved {
            let record = record_of(id, entry.project.clone(), entry.created_at, &state);
            inner.store.put_coordinator(&record)?;
            entry.saved = state;
        }
        while let Some(note) = entry.notes.front().cloned() {
            match note {
                DotNote::Started {
                    generation,
                    session,
                } => {
                    inner
                        .store
                        .put_coordinator_session(&CoordinatorSessionRecord {
                            coordinator: id.clone(),
                            session: session.clone(),
                            generation,
                            started_at: now,
                            ended_at: None,
                            reason: None,
                            handoff_file: None,
                        })?;
                    // 引き継ぎで世代が替わっても、利用者から見ると同じ dot なので、
                    // 前の世代のセッションに上書きしていたモデルと effort を新しい世代へ持ち越す。
                    let previous = inner
                        .store
                        .coordinator_sessions(id, HISTORY)?
                        .into_iter()
                        .filter(|s| s.generation < generation)
                        .max_by_key(|s| s.generation);
                    if let Some(previous) = previous {
                        let state = inner.store.state()?;
                        let old = Chosen::saved(
                            &state.agent_settings,
                            &SettingsTarget::Session(previous.session),
                        );
                        let target = SettingsTarget::Session(session.clone());
                        let fresh = Chosen::saved(&state.agent_settings, &target);
                        if fresh.model.is_none()
                            && fresh.effort.is_none()
                            && (old.model.is_some() || old.effort.is_some())
                        {
                            let carried = AgentSettings {
                                target,
                                model: old.model,
                                effort: old.effort,
                            };
                            self.record(&mut inner, now, DeckEvent::AgentSettingsUpdated(carried))?;
                        }
                    }
                    if let Some(project) = &entry.project {
                        let binding = WorkBinding {
                            target: BindingTarget::Project(project.clone()),
                            session,
                        };
                        self.record(&mut inner, now, DeckEvent::BindingAdded(binding))?;
                    }
                }
                DotNote::Ended {
                    session,
                    reason,
                    handoff_file,
                } => {
                    let found = inner
                        .store
                        .coordinator_sessions(id, HISTORY)?
                        .into_iter()
                        .find(|s| s.session == session);
                    if let Some(mut record) = found {
                        record.ended_at = Some(now);
                        record.reason = reason;
                        record.handoff_file = handoff_file;
                        inner.store.put_coordinator_session(&record)?;
                    }
                }
            }
            entry.notes.pop_front();
        }
        Ok(())
    }

    /// 定期整理。期限を過ぎた判断待ちに既定を当て、引き継ぎを進め、待機の長い dot を終える。
    pub fn tick_coordinators(&self) {
        let mut runtime = lock(&self.runtime);
        self.pump_locked(runtime.as_mut());
        self.expire_attention(runtime.as_mut());
        // 未配信の答えを dot の順番待ちに入れるのは Deck の中の保存だけなので、停止中も行う。順番待ちから
        // dot へ渡すところ（`send_to_dot_now`）が停止を確かめる。
        self.resend_pending_answers();
        // bot 一時停止（#773）：停止中は、夜間の自動許可・中断した作業の通知・統括の定期整理（起こし直し、
        // 引き継ぎ、新規判断）を行わない。出来事の取り込み（上の pump）と、利用者が送った発言の受け渡しは続ける。
        let fenced = !self.bot_running();
        if !fenced {
            self.decide_overnight(runtime.as_mut());
            self.report_interrupted_workers(runtime.as_mut());
        }
        // 停止の途中は、待機中の bot のプロセスを終える。終わらないと、確認対象に残り続ける。
        self.bot_stop_idle_runs(runtime.as_mut());
        self.settle_stale_sessions(runtime.as_mut());
        self.close_stale_attention(runtime.as_mut());
        self.tend_held_permissions();
        self.reread_clones(runtime.as_mut());
        let ids: Vec<CoordinatorId> = lock(&self.dots).keys().cloned().collect();
        // ドレインの間は、引き継ぎや起こし直しで新しいターンを始めない。
        let idle = fenced || self.draining();
        for id in ids {
            // ためた知らせは、停止中もドレインの間も、毎回データベースへ移す。停止済みのときの切り替えはドレインに
            // 入らないので、メモリに残すと消える（#773）。
            if idle {
                self.move_dot_results(&id);
                continue;
            }
            if let Err(error) = self.tick_one(runtime.as_mut(), &id) {
                eprintln!("deck-service: {id} の定期整理に失敗した: {}", error.message);
            }
            self.send_dot_results(runtime.as_mut(), &id);
            self.pump_locked(runtime.as_mut());
        }
        // 引き継ぎが終わった dot に、ためた発言を渡す。
        self.deliver_queued(runtime.as_mut());
    }

    /// 知らせを dot の会話へ送る。`repos` は何の話か（属さなければ空）。`runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn queue_dot_result(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &CoordinatorId,
        repos: Vec<RepoRef>,
        text: String,
    ) {
        self.push_dot_result(id, repos, text);
        self.send_dot_results(runtime, id);
    }

    /// 利用者の答えを dot に知らせる。外した企画の dot にも届ける（[`Self::queue_dot_result`] は捨てる）。
    pub(crate) fn queue_dot_answer(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &CoordinatorId,
        repos: Vec<RepoRef>,
        text: String,
    ) {
        self.push_dot_notice(id, repos, text, true);
        self.send_dot_results(runtime, id);
    }

    /// 知らせをためるだけで、送らない。続けて [`Self::send_dot_results`] を呼ぶと、ためた分を1通で送る。
    /// 使っていない企画（外したものなど）の dot への知らせは捨てる（#419・#2164）。`projects.json` を読めないだけの企画の
    /// 分は、ためておき、直ったら送る。
    pub(crate) fn push_dot_result(&self, id: &CoordinatorId, repos: Vec<RepoRef>, text: String) {
        let keeps = |id: ProjectId| self.is_project_in_use(&id) || self.is_project_unknown(&id);
        if project_of_dot(id).is_none_or(keeps) {
            self.push_dot_notice(id, repos, text, false);
        }
    }

    /// 使っていない企画の dot に、まだ送っていない知らせを、データベースに移した分も含めて捨てる。利用者の答えは残す。
    /// `runtime` のロックを持って呼ぶ。
    pub(crate) fn drop_dot_results(&self, project: &ProjectId) {
        let id = coordinator_id(project);
        if let Some(entry) = lock(&self.dots).get_mut(&id) {
            entry.results.retain(|notice| notice.answer);
        }
        if let Err(error) = self.drop_dot_notices(&id, |notice| !is_answer(notice)) {
            eprintln!("deck-service: {id} への知らせを取り消せない: {error}");
        }
    }

    /// 使っていないと分かっている企画の dot に、まだ送っていない知らせを捨てる。`runtime` のロックを持って呼ぶ。
    pub(crate) fn drop_results_not_in_use(&self) {
        let dots: Vec<ProjectId> = {
            let dots = lock(&self.dots);
            dots.keys().filter_map(project_of_dot).collect()
        };
        for project in dots {
            if !self.is_project_in_use(&project) && !self.is_project_unknown(&project) {
                self.drop_dot_results(&project);
            }
        }
    }

    fn push_dot_notice(&self, id: &CoordinatorId, repos: Vec<RepoRef>, text: String, answer: bool) {
        if let Some(entry) = lock(&self.dots).get_mut(id) {
            entry.results.push_back(DotNotice {
                id: self.next_dot_notice.fetch_add(1, Ordering::SeqCst),
                repos,
                text,
                answer,
            });
        }
    }

    /// `head` で始まる知らせが、まだ送れずにたまっているか。データベースに移した分も見る。
    pub(crate) fn has_pending_result(&self, id: &CoordinatorId, head: &str) -> bool {
        let in_memory = lock(&self.dots)
            .get(id)
            .is_some_and(|entry| entry.results.iter().any(|n| n.text.starts_with(head)));
        in_memory
            || lock(&self.inner)
                .store
                .bot_messages_for(&QueueTarget::Coordinator(id.clone()))
                .is_ok_and(|rows| {
                    rows.iter().any(|row| {
                        row.state == BotMessageState::Waiting && row.message.text.starts_with(head)
                    })
                })
    }

    /// 待っている知らせを、古い順に1通にまとめて送る。止まっている会話は再開する。`runtime` のロックを持った
    /// まま、起動の門・`dots`・`inner` は持たずに呼ぶ。
    ///
    /// dot がターンの途中か引き継ぎの途中なら送らずにため、ターンが終わってからの定期整理でまとめて
    /// 送る。知らせを1件ずつ送ると、dot は1件ごとにターンを使い、そのあいだ利用者の依頼が後ろで待つ
    /// ため。送れなければ残して、次の定期整理でやり直す。
    ///
    /// 停止・保護の確認と選別は、門の中で1件ずつ行う（#773）。保護中のリポジトリの知らせは残る。bot の利用枠が切れて
    /// いると分かっている間は、断られるので渡さず、枠が戻ってからまとめて渡す（#1603）。`projects.json` を読めない間の、
    /// 画面から足した企画の分も残す（#2164・#2394）。利用者の答えは渡す。
    pub(crate) fn send_dot_results(&self, runtime: &mut dyn AgentRuntime, id: &CoordinatorId) {
        self.pump_locked(runtime);
        self.note_dot_running(runtime, id);
        if self.draining() || !self.bot_running() {
            self.move_dot_results(id);
            return;
        }
        let target = QueueTarget::Coordinator(id.clone());
        let ready = lock(&self.dots)
            .get(id)
            .is_some_and(DotEntry::ready_for_queue);
        // 送るものがなければ、起動の設定を作らない。
        if !ready || self.pick_dot_results(id, &target).is_none() {
            return;
        }
        if self.dot_limited(id) {
            // 何時間も待つことがあるので、落ちても残るようにする。順番待ちの一覧にも出る。
            self.move_dot_results(id);
            return;
        }
        if let Err(error) = self.prepare_dot(id) {
            eprintln!("deck-service: {id} に知らせを送れない: {}", error.message);
            return;
        }
        self.bot_boundary("dot_results");
        let Some(permit) = self.bot.gate.open() else {
            return;
        };
        let Some((rows, notices)) = self.pick_dot_results(id, &target) else {
            return;
        };
        let saved: Vec<QueuedMessageId> = rows.iter().map(|row| row.message.id.clone()).collect();
        if let Err(error) = lock(&self.inner)
            .store
            .mark_bot_messages(&saved, BotMessageState::Sending)
        {
            eprintln!("deck-service: 渡す印を書けないので、{id} に知らせを送らない: {error}");
            return;
        }
        let quiet = lock(&self.dot_workers).take_quiet_line(id);
        let mut text = bundle_results(
            rows.iter()
                .map(|row| row.message.text.as_str())
                .chain(notices.iter().map(|notice| notice.text.as_str())),
        );
        if let Some((line, _)) = &quiet {
            text.push_str(&format!("\n\n{line}"));
        }
        let session = lock(&self.dots).get(id).and_then(DotEntry::session);
        if let Some(session) = session {
            text = self.with_limit_note(&session, true, &text).into_owned();
        }
        let handed = self.notice_to_dot(runtime, id, &text);
        drop(permit);
        if let Some((_, counts)) = quiet
            && !matches!(handed, Handed::Yes | Handed::Unknown)
        {
            lock(&self.dot_workers).restore_quiet(id, counts);
        }
        let numbers: Vec<u64> = notices.iter().map(|notice| notice.id).collect();
        if let Handed::Unknown = handed {
            // 残すと、強制終了と再開のあとに、別の世代の dot へもう1度送ってしまう。
            eprintln!(
                "deck-service: {id} への知らせ {numbers:?} が届いたか分からない（送り直さない）"
            );
        }
        if matches!(handed, Handed::Yes | Handed::Unknown) {
            self.forget_dot_results(id, &numbers);
        }
        if saved.is_empty() {
            if let Handed::Failed(error) = handed {
                eprintln!("deck-service: {id} に知らせを送れない: {error}");
            }
        } else {
            self.finish_bot_messages(&target, &saved, handed, self.clock.now());
        }
        // 失敗しても、起動した分の出来事と状態を保存する。
        self.pump_locked(runtime);
    }

    /// 今送れる知らせ。データベースに移した分（前のもの）と、メモリの分。どちらもなければ `None`。
    fn pick_dot_results(
        &self,
        id: &CoordinatorId,
        target: &QueueTarget,
    ) -> Option<(Vec<BotMessage>, Vec<DotNotice>)> {
        let gate = &self.bot.gate;
        let (rows, more) = match self.dot_rows_to_send(target) {
            Ok(found) => found,
            Err(error) => {
                eprintln!("deck-service: {id} への知らせの順番待ちを読めない: {error}");
                return None;
            }
        };
        // 前の知らせがまだ順番待ちに残るなら、メモリの分だけを先に送らない。
        let notices: Vec<DotNotice> = if more {
            Vec::new()
        } else {
            let held = project_of_dot(id).is_some_and(|id| self.is_project_unknown(&id));
            let dots = lock(&self.dots);
            let results = dots.get(id).map(|entry| &entry.results);
            results
                .into_iter()
                .flatten()
                .filter(|notice| notice.answer || !held)
                .filter(|notice| gate.allows(&BotTarget::of(&notice.repos)))
                .cloned()
                .collect()
        };
        (!rows.is_empty() || !notices.is_empty()).then_some((rows, notices))
    }

    /// 門の中で、文を dot に渡す。枠が空いていなければ渡さない。
    fn notice_to_dot(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &CoordinatorId,
        text: &str,
    ) -> Handed {
        let mut dots = lock(&self.dots);
        let Some(entry) = dots.get_mut(id) else {
            return Handed::Failed("dot がいない".into());
        };
        let now = self.clock.now();
        let sent = entry.dot.send_notice(runtime, text, now, &|session| {
            resume_info(&self.inner, session)
        });
        match sent {
            Ok(Some(_)) => Handed::Yes,
            Ok(None) | Err(DotError::HandingOff) => Handed::No,
            Err(DotError::Agent(error)) => Handed::of(Err(error)),
            Err(error @ DotError::Io(_)) => Handed::Failed(error.to_string()),
        }
    }

    /// 前の版がためた、dot 宛ての発言を渡す。bot のものかもしれないので、有効な排他が1つでもあれば渡さない。
    pub(crate) fn send_old_to_dot(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &CoordinatorId,
        text: &str,
    ) -> Handed {
        if let Err(error) = self.prepare_dot(id) {
            return Handed::Failed(error.message);
        }
        let Some(permit) = self.bot.gate.permit(&BotTarget::Unknown) else {
            return Handed::No;
        };
        let handed = self.notice_to_dot(runtime, id, text);
        drop(permit);
        self.pump_locked(runtime);
        handed
    }

    fn forget_dot_results(&self, id: &CoordinatorId, numbers: &[u64]) {
        if let Some(entry) = lock(&self.dots).get_mut(id) {
            entry.results.retain(|notice| !numbers.contains(&notice.id));
        }
    }

    /// メモリにためた知らせを、1件ずつ `bot_outbox` に移す。保存だけなので、停止中も行う。`runtime` のロックを
    /// 持ったまま呼ぶ（送っている途中のものを移さないため）。
    fn move_dot_results(&self, id: &CoordinatorId) {
        let notices: Vec<DotNotice> = lock(&self.dots)
            .get(id)
            .map(|entry| entry.results.iter().cloned().collect())
            .unwrap_or_default();
        if notices.is_empty() {
            return;
        }
        let numbers: Vec<u64> = notices.iter().map(|notice| notice.id).collect();
        let messages: Vec<deck_store::NewBotMessage> = notices
            .into_iter()
            .map(|notice| {
                let target = QueueTarget::Coordinator(id.clone());
                let message = self.new_bot_message(target, notice.repos, notice.text);
                match notice.answer {
                    true => as_answer(message),
                    false => message,
                }
            })
            .collect();
        if let Err(error) = lock(&self.inner).store.put_bot_messages(&messages) {
            eprintln!("deck-service: {id} への知らせを順番待ちに移せない: {error}");
            return;
        }
        self.forget_dot_results(id, &numbers);
    }

    /// Service を止める前に、すべての dot への知らせをデータベースに残す。`runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn keep_dot_results(&self) {
        let ids: Vec<CoordinatorId> = lock(&self.dots).keys().cloned().collect();
        for id in ids {
            self.move_dot_results(&id);
        }
    }

    /// 起動に使う設定を新しくする。端末へのトンネルを張ることがあるので、起動の門を取る前に済ませる。
    fn prepare_dot(&self, id: &CoordinatorId) -> Result<(), ApiError> {
        let mut dots = lock(&self.dots);
        let entry = dots.get_mut(id).ok_or_else(|| not_found(id))?;
        let session = entry.dot.state().session.as_ref();
        let launch = self.dot_launch(id, entry.project.as_ref(), session)?;
        entry.dot.set_launch(launch);
        Ok(())
    }

    fn tick_one(&self, runtime: &mut dyn AgentRuntime, id: &CoordinatorId) -> Result<(), ApiError> {
        self.prepare_dot(id)?;
        self.bot_boundary("dot_tick");
        // 引き継ぎは bot の新しいターンと起動なので、閉じたフェンスの後ろでは始めない（#773）。
        let Some(_permit) = self.bot.gate.open() else {
            return Ok(());
        };
        let mut dots = lock(&self.dots);
        let Some(entry) = dots.get_mut(id) else {
            return Ok(());
        };
        // 全体が保護中なら、新しい引き継ぎを始めない。始めてある引き継ぎは終わらせる。
        if !entry.dot.handing_off() && !self.bot.gate.allows(&BotTarget::NoRepo) {
            return Ok(());
        }
        let now = self.clock.now();
        entry
            .dot
            .tick(runtime, now, &|session| resume_info(&self.inner, session))
            .map_err(dot_error)
    }

    /// `POST /v2/coordinators/{coordinator}/messages`。
    pub fn send_coordinator_message(
        &self,
        id: &CoordinatorId,
        request: SendRequest,
    ) -> Result<CoordinatorSendOutcome, ApiError> {
        if request.interrupt {
            return Err(invalid("「今すぐ伝える」は作業のセッションだけで使える"));
        }
        let mut runtime = lock(&self.runtime);
        let print = Self::fingerprint(DotRoute::SendCoordinatorMessage, &id.0, &request);
        let target = QueueTarget::Coordinator(id.clone());
        // 順番待ちに足した発言の画像と、添えた「送らなかった知らせ」の数（#804）。
        let mut kept = None;
        let mut quiet = None;
        let accepted = self.once_sending(&request.idempotency_key, print, || {
            let prepared = self.prepare_attachments(&request)?;
            let text = prepared.text(&request.text);
            // 停止中は、待ちがあるかを見る前に断る（#773）。
            if !self.bot_running() {
                return Err(dot_fenced());
            }
            // 作業中・引き継ぎの途中か、今渡せる発言が残っていれば、後ろに並べる。セッションがまだ
            // なければ（起こす前）、そのまま送って起こす。
            self.pump_locked(runtime.as_mut());
            let (session, ready) = {
                let dots = lock(&self.dots);
                let entry = dots.get(id).ok_or_else(|| not_found(id))?;
                (entry.dot.state().session.clone(), entry.ready_for_queue())
            };
            if let Some(session) = session
                && (!ready || self.has_deliverable(&target)?)
            {
                let row = self.queue_row(target.clone(), &text, &request.idempotency_key);
                kept = Some(prepared);
                let outcome = queued();
                return Ok((CoordinatorSendOutcome { session, outcome }, Some(row)));
            }
            let posted = self.post_to_dot(runtime.as_mut(), id, &text, &[]);
            if !matches!(posted, Ok((_, Some(_)))) {
                self.mark_handed_attachments(&prepared, &posted);
            }
            let (sent, held) = posted?;
            let row = held.map(|held| {
                kept = Some(prepared);
                quiet = held.quiet;
                held.row
            });
            let response = CoordinatorSendOutcome {
                session: sent.session,
                outcome: sent.outcome,
            };
            Ok((response, row))
        });
        if accepted.is_err() {
            self.restore_quiet(id, quiet);
        }
        let (mut sent, duplicate) = accepted?;
        self.mark_queued_attachments(&target, &request, kept, duplicate);
        sent.outcome.duplicate |= duplicate;
        Ok(sent)
    }

    /// ほかのエージェントの窓口から dot へ送る（MCP の `send_to_dot`）。発言の頭に、手元の窓口
    /// （`from` が `None`）なら [`DUET_PREFIX`]、Deck の MCP 窓口なら送り手の名前の入った
    /// [`gateway_prefix`] を付ける。
    pub(crate) fn send_from_duet(
        &self,
        target: &DuetTarget,
        text: &str,
        from: Option<&str>,
    ) -> Result<DuetSent, ApiError> {
        let mut runtime = lock(&self.runtime);
        let id = match target {
            DuetTarget::Dot(id) => id.clone(),
            DuetTarget::Project(project) => self.ensure_project_coordinator(project)?,
        };
        let prefix = from.map_or_else(|| DUET_PREFIX.to_owned(), gateway_prefix);
        let sent = self.send_to_dot(runtime.as_mut(), &id, &format!("{prefix}{text}"), &[])?;
        Ok(DuetSent {
            dot: id,
            outcome: CoordinatorSendOutcome {
                session: sent.session,
                outcome: sent.outcome,
            },
        })
    }

    /// `runtime` のロックを持ったまま呼ぶ。画像があれば発言に添える。
    ///
    /// bot に送らなかった知らせがあれば、その数を発言の終わりに1行で添える。頭に置かないのは、
    /// 画面が先頭の印（［Deck からの…の知らせ］など）で知らせのカードを見分けるため。
    pub(crate) fn send_to_dot(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &CoordinatorId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<DotSent, ApiError> {
        let (sent, held) = self.post_to_dot(runtime, id, text, images)?;
        if let Some(held) = held {
            let saved = lock(&self.inner).store.put_queued_message(&held.row);
            if let Err(error) = saved {
                self.restore_quiet(id, held.quiet);
                return Err(error.into());
            }
        }
        Ok(sent)
    }

    /// 渡せなかった発言に添えていた「送らなかった知らせ」の数を戻す。
    fn restore_quiet(&self, id: &CoordinatorId, quiet: Option<BTreeMap<Quiet, u32>>) {
        if let Some(counts) = quiet {
            lock(&self.dot_workers).restore_quiet(id, counts);
        }
    }

    /// [`Self::send_to_dot`] の、ドレインの間にためる行を保存せずに返す形。呼ぶ側が保存し、保存できなければ
    /// 添えた知らせの数を戻す。
    fn post_to_dot(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &CoordinatorId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<(DotSent, Option<HeldForDot>), ApiError> {
        let quiet = lock(&self.dot_workers).take_quiet_line(id);
        let with_quiet;
        let text = match &quiet {
            Some((line, _)) => {
                with_quiet = format!("{text}\n\n{line}");
                with_quiet.as_str()
            }
            None => text,
        };
        let sent = self.send_to_dot_now(runtime, id, text, images);
        let quiet = quiet.map(|(_, counts)| counts);
        match sent {
            Ok((sent, Some(row))) => Ok((sent, Some(HeldForDot { row, quiet }))),
            Ok((sent, None)) => Ok((sent, None)),
            Err(error) => {
                self.restore_quiet(id, quiet);
                Err(error)
            }
        }
    }

    fn send_to_dot_now(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &CoordinatorId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<(DotSent, Option<QueuedRecord>), ApiError> {
        // bot 一時停止（#773）：停止中は、利用者の発言でも統括 bot のプロセスを新しく起こさない
        // （別経路で bot の仕事を新規に起こさない。§3）。
        if !self.bot_running() {
            return Err(dot_fenced());
        }
        // ドレインの間は dot を起こさず、会話があれば順番待ちにためる（切り替えたあとの版が渡す）。
        if self.draining() {
            let session = lock(&self.dots)
                .get(id)
                .ok_or_else(|| not_found(id))?
                .dot
                .state()
                .session
                .clone();
            return match session {
                Some(session) if images.is_empty() => {
                    let row = self.draining_row(QueueTarget::Coordinator(id.clone()), text);
                    let outcome = queued();
                    Ok((DotSent { session, outcome }, Some(row)))
                }
                _ => Err(crate::service::draining_refusal()),
            };
        }
        // 終わったプロセスや引き継ぎの完了を、送る前に反映する。
        self.pump_locked(runtime);
        self.prepare_dot(id)?;
        self.bot_boundary("dot_send");
        // 送り終えるまで停止のフェンス切替を待たせる。`pump_locked` は順番待ちを起こすときに門を取るので、その前に
        // 放す。
        let Some(permit) = self.bot.gate.open() else {
            return Err(dot_fenced());
        };
        let sent = {
            let mut dots = lock(&self.dots);
            let entry = dots.get_mut(id).ok_or_else(|| not_found(id))?;
            let now = self.clock.now();
            entry
                .dot
                .send_with_images(runtime, text, images, now, &|session| {
                    resume_info(&self.inner, session)
                })
        };
        drop(permit);
        // 失敗しても、起動した分の出来事と状態を保存する。
        self.pump_locked(runtime);
        sent.map(|sent| (sent, None)).map_err(dot_error)
    }

    /// 企画の dot がなければ作る。`runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn ensure_project_coordinator(
        &self,
        project: &ProjectId,
    ) -> Result<CoordinatorId, ApiError> {
        let id = coordinator_id(project);
        let mut dots = lock(&self.dots);
        if !dots.contains_key(&id) {
            let now = self.clock.now();
            let record = record_of(&id, Some(project.clone()), now, &DotState::default());
            let entry = self.dot_entry(&record);
            let mut inner = lock(&self.inner);
            if !inner
                .store
                .state()?
                .projects
                .iter()
                .any(|p| &p.id == project)
            {
                return Err(not_found(project));
            }
            entry.dot.files().prepare().map_err(internal)?;
            inner.store.put_coordinator(&record)?;
            dots.insert(id.clone(), entry);
        }
        Ok(id)
    }

    /// `POST /v2/coordinators`。
    pub fn create_coordinator(
        &self,
        request: CreateCoordinatorRequest,
    ) -> Result<Coordinator, ApiError> {
        let _writes = lock(&self.runtime);
        let id = self.ensure_project_coordinator(&request.project)?;
        Ok(self.coordinator(&id)?.coordinator)
    }

    /// `GET /v2/coordinators`。
    pub fn coordinators(&self) -> Result<CoordinatorList, ApiError> {
        let inner = lock(&self.inner);
        let projects = inner.store.state()?.projects;
        let coordinators = inner
            .store
            .coordinators()?
            .into_iter()
            .map(|record| self.view_coordinator(record, &projects, &inner.handing_off))
            .collect();
        Ok(CoordinatorList { coordinators })
    }

    /// 企画の dot が最後に書いた引き継ぎ。dot がいないときと、まだ引き継いでいないときは `None`。
    pub(crate) fn last_project_handoff(
        &self,
        project: &ProjectId,
    ) -> Result<Option<Handoff>, ApiError> {
        let id = coordinator_id(project);
        let last_file = lock(&self.inner)
            .store
            .coordinators()?
            .into_iter()
            .find(|record| record.id == id)
            .and_then(|record| record.last_handoff_file);
        // ファイルを読む間は、ロックを持たない。
        match last_file {
            Some(name) => DotFiles::new(self.dot_settings.dir.join(dot_dir_name(&id)))
                .read_handoff(&name)
                .map_err(internal),
            None => Ok(None),
        }
    }

    /// `GET /v2/coordinators/{coordinator}`。
    pub fn coordinator(&self, id: &CoordinatorId) -> Result<CoordinatorDetail, ApiError> {
        let (coordinator, history, last_file) = {
            let inner = lock(&self.inner);
            let record = inner
                .store
                .coordinators()?
                .into_iter()
                .find(|r| &r.id == id)
                .ok_or_else(|| not_found(id))?;
            let last_file = record.last_handoff_file.clone();
            let history = inner.store.coordinator_sessions(id, HISTORY)?;
            let projects = inner.store.state()?.projects;
            let coordinator = self.view_coordinator(record, &projects, &inner.handing_off);
            (coordinator, history, last_file)
        };
        // ファイルを読む間は、ロックを持たない。
        let files = DotFiles::new(self.dot_settings.dir.join(dot_dir_name(id)));
        let read = |name: &Option<String>| -> Result<Option<Handoff>, ApiError> {
            match name {
                Some(name) => files.read_handoff(name).map_err(internal),
                None => Ok(None),
            }
        };
        let sessions = history
            .into_iter()
            .map(|s| {
                Ok(CoordinatorSession {
                    generation: s.generation,
                    session: s.session,
                    started_at: s.started_at,
                    ended_at: s.ended_at,
                    reason: s.reason,
                    handoff: read(&s.handoff_file)?,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(CoordinatorDetail {
            coordinator,
            memory: files.memory().map_err(internal)?,
            last_handoff: read(&last_file)?,
            sessions,
        })
    }

    /// dot の受け持ちの企画。全体の dot は `None`。
    pub(crate) fn coordinator_scope(
        &self,
        id: &CoordinatorId,
    ) -> Result<Option<ProjectId>, ApiError> {
        lock(&self.inner)
            .store
            .coordinators()?
            .into_iter()
            .find(|r| &r.id == id)
            .map(|r| r.project)
            .ok_or_else(|| not_found(id))
    }

    fn view_coordinator(
        &self,
        record: CoordinatorRecord,
        projects: &[ProjectSummary],
        handing_off: &HashSet<CoordinatorId>,
    ) -> Coordinator {
        let policy = self.dot_settings.policy;
        let summary = record
            .project
            .as_ref()
            .and_then(|id| projects.iter().find(|p| &p.id == id));
        Coordinator {
            name: dot_name(record.project.as_ref(), summary),
            handing_off: handing_off.contains(&record.id),
            id: record.id,
            scope: record.project.into_iter().collect(),
            session: record.session,
            generation: record.generation,
            context_tokens: record.context_tokens,
            last_error: record.last_error,
            idle_shutdown_after_secs: self.dot_settings.idle_stop_secs,
            housekeeping: Housekeeping {
                every_secs: policy.every_secs,
                on_tokens: policy.on_tokens,
            },
            last_handoff_at: record.last_handoff_at,
        }
    }
}

pub(crate) fn dot_name(project: Option<&ProjectId>, summary: Option<&ProjectSummary>) -> String {
    match project {
        None => "統括 bot".into(),
        Some(id) => format!("{} の bot", summary.map_or(&id.0, |p| &p.name)),
    }
}

/// まとめて送る知らせの区切り。
const RESULT_SEPARATOR: &str = "\n\n――――――――\n\n";

/// dot にまとめて送る知らせ。1件ならそのまま、複数なら件数を添えて区切る。それぞれの知らせは先頭の
/// 種類の印（［Deck からの…の知らせ］）を持ったまま並べる。画面は最初の知らせの印でカードにする。
fn bundle_results<'a>(pending: impl Iterator<Item = &'a str>) -> String {
    let pending: Vec<&str> = pending.collect();
    match pending.as_slice() {
        [one] => (*one).to_owned(),
        many => {
            let mut text = many.join(RESULT_SEPARATOR);
            text.push_str(&format!(
                "{RESULT_SEPARATOR}（Deck からの知らせ {} 件を1通にまとめました。必要なものだけに対応し、ほかは確かめるだけでかまいません）",
                many.len()
            ));
            text
        }
    }
}
