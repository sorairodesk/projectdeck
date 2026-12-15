//! サービスの PC の稼働状況（`GET /v2/host-status`）を測る。
//!
//! - [`HostProbe`]：PC の値（CPU・メモリ・ディスク・温度・GPU・プロセスの一覧）を読む。本番は
//!   [`SystemProbe`]（sysinfo と `nvidia-smi`）、試験は差し替える。
//! - [`HostMonitor`]：読んだ値と Deck のセッションから [`HostStatus`] を作る。プロセスの木を
//!   たどり、サービスの子孫をセッションごと・コマンドごとに、CI の runner の子孫を runner ごとにまとめる。
//! - [`claude_usage`]：Claude の5時間の利用枠のうち、この PC で使った量を Claude Code の記録から数える。
//!   金額の目安は [`claude_prices`] の単価から出す。
//!
//! 画面を開いている間だけ測る（裏で定期には測らない）。CPU の使用率は2回読んだ差から出すので、
//! 前に読んでから時間がたっていれば、短く間をおいて2回読む。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

mod claude_prices;
mod claude_usage;

use claude_prices::PriceTable;
pub use claude_prices::{ClaudePrice, per_mtok};
use claude_usage::ClaudeUsageReader;
pub use claude_usage::{AccountUsage, ClaudeBlockLeft};
use deck_api::{
    AgentSession, BindingTarget, ClaudeAccountUsage, ClaudeUsage, ClaudeUsageBlock, CpuStatus,
    DiskStatus, GpuStatus, HostId, HostJob, HostJobKind, HostStatus, MemoryStatus, Ownership,
    ProjectId, SessionId, SessionRole, SessionState, Timestamp, TrackId, WorkBinding,
};
use deck_sources::{CommandRunner, SourceError};

/// この時間内の再要求には、前に測った値を返す。
const REUSE_FOR: Duration = Duration::from_secs(2);
/// Claude の利用枠の集計を使い回す長さ（記録のフォルダをたどるので、CPU より間をあける）。
const USAGE_REUSE_FOR: Duration = Duration::from_secs(30);
/// 前に読んでからこれより時間がたっていれば、CPU の使用率のために間をおいて2回読む。
const STALE_CPU_AFTER: Duration = Duration::from_secs(10);
/// 2回読むときの間。sysinfo の最小の間隔（200ミリ秒）より長くする。
const CPU_GAP: Duration = Duration::from_millis(400);

/// CI の runner（GitHub Actions の self-hosted runner）の待ち受けのプロセス名。
const RUNNER_LISTENER: &str = "Runner.Listener";
/// runner がジョブを動かしている間だけいるプロセス名。
const RUNNER_WORKER: &str = "Runner.Worker";

const MIB: u64 = 1024 * 1024;

/// プロセス1つ。
#[derive(Debug, Clone, PartialEq)]
pub struct ProcRow {
    pub pid: u32,
    pub parent: Option<u32>,
    /// コマンドの名前（Linux は `/proc/<pid>/comm`、15文字まで）。
    pub name: String,
    /// CPU（千分率。1 コアを使い切って 1000）。
    pub cpu_permille: u32,
    /// RSS（バイト）。
    pub memory_bytes: u64,
    /// 始まった時刻（UNIX 時刻の秒）。
    pub start_unix: u64,
}

/// [`HostProbe`] が読んだ値。Deck の分け方を入れる前のもの。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostSample {
    pub host_name: Option<String>,
    pub cores: u32,
    pub cpu_used_permille: u32,
    pub load_1m_centi: Option<u32>,
    pub cpu_temperature_c: Option<u32>,
    pub cpu_frequency_mhz: Option<u32>,
    pub cpu_model: Option<String>,
    pub memory_total_mib: u32,
    pub memory_used_mib: u32,
    pub swap_total_mib: u32,
    pub swap_used_mib: u32,
    /// GPU（`deck_memory_mib` は 0 のまま。[`HostMonitor`] が埋める）。
    pub gpus: Vec<GpuStatus>,
    /// GPU を使っているプロセスの pid と、その GPU のメモリ（MiB）。
    pub gpu_memory_by_pid: HashMap<u32, u32>,
    pub disks: Vec<DiskStatus>,
    pub processes: Vec<ProcRow>,
    /// 測れなかったものの説明。
    pub note: Option<String>,
}

/// PC の値を読む。
pub trait HostProbe: Send {
    /// 今の値を読む。`fresh_cpu` なら、CPU の使用率のために間をおいて2回読む。
    fn sample(&mut self, fresh_cpu: bool) -> HostSample;
}

/// Deck のセッションのうち、稼働状況に出すもの。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionInfo {
    pub id: SessionId,
    pub pid: Option<u32>,
    pub role: Option<SessionRole>,
    pub state: SessionState,
    pub label: String,
    pub project: Option<ProjectId>,
    /// セッションを紐づけた Track（Claude の利用枠の内訳に出す）。
    pub track: Option<TrackId>,
    pub remote_host: Option<HostId>,
}

impl SessionInfo {
    /// Deck が持つセッションだけを拾う（観測しているだけのものは Deck のプロセスではない）。
    pub(crate) fn collect(
        sessions: &[AgentSession],
        bindings: &[WorkBinding],
        service_host: &HostId,
    ) -> Vec<SessionInfo> {
        sessions
            .iter()
            .filter_map(|session| {
                let Ownership::Owned(owned) = &session.ownership else {
                    return None;
                };
                let project = bindings
                    .iter()
                    .filter(|b| b.session == session.id)
                    .find_map(|b| match &b.target {
                        BindingTarget::Project(project) => Some(project.clone()),
                        BindingTarget::Work(work) => Some(work.project.clone()),
                        BindingTarget::Track(_) => None,
                    });
                let track = bindings
                    .iter()
                    .filter(|b| b.session == session.id)
                    .find_map(|b| match &b.target {
                        BindingTarget::Track(track) => Some(track.clone()),
                        _ => None,
                    });
                Some(SessionInfo {
                    id: session.id.clone(),
                    pid: (owned.pid != 0).then_some(owned.pid),
                    role: session.role,
                    state: session.state,
                    label: session_label(session),
                    project,
                    track,
                    remote_host: (&session.host != service_host).then(|| session.host.clone()),
                })
            })
            .collect()
    }
}

fn session_label(session: &AgentSession) -> String {
    if let Some(name) = session
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        return name.to_owned();
    }
    match session.role {
        Some(SessionRole::Work) => "作業のセッション",
        Some(SessionRole::Chat) => "会話のセッション",
        Some(SessionRole::Coordinator) => "統括 bot",
        None => "セッション",
    }
    .to_owned()
}

/// 測った値の置き場。サービスに1つ持つ。
pub struct HostMonitor {
    state: Mutex<MonitorState>,
    service_pid: u32,
    max_live_processes: Option<u32>,
    claude_usage: Option<ClaudeUsageReader>,
}

struct MonitorState {
    probe: Box<dyn HostProbe>,
    last_sample: Option<Instant>,
    cached: Option<(Instant, HostStatus)>,
    /// 最後に数えた利用枠。最初が既定のログインで、そのあとが Claude のアカウント（#646）。
    usage: Option<(Instant, Vec<AccountUsage>)>,
}

impl HostMonitor {
    pub fn new(probe: Box<dyn HostProbe>, max_live_processes: Option<u32>) -> Self {
        Self {
            state: Mutex::new(MonitorState {
                probe,
                last_sample: None,
                cached: None,
                usage: None,
            }),
            service_pid: std::process::id(),
            max_live_processes,
            claude_usage: None,
        }
    }

    /// 本番の値を読む。`max_live_processes` は設定の同じ名前の値。Claude の利用枠は、環境変数
    /// （`CLAUDE_CONFIG_DIR` と `HOME`）が指す Claude Code の記録から数える。
    pub fn system(max_live_processes: Option<u32>) -> Self {
        let mut monitor = Self::new(Box::new(SystemProbe::new()), max_live_processes);
        monitor.claude_usage = Some(ClaudeUsageReader::from_env());
        monitor
    }

    /// Claude の利用枠を、この置き場（`<設定のフォルダ>/projects`）の記録から数える（試験用）。
    pub fn with_claude_usage_roots(mut self, roots: Vec<std::path::PathBuf>) -> Self {
        self.claude_usage = Some(ClaudeUsageReader::new(roots));
        self
    }

    /// Claude の利用枠を、既定とは別に、`claude-accounts.json` に書いたアカウントのフォルダ（名前と
    /// `CLAUDE_CONFIG_DIR`）ごとにも数える（#646）。`GET /v2/host-status` の `claude_usage` は既定の分のままで、
    /// アカウントごとの分は `claude_accounts` に並ぶ。
    pub fn with_claude_accounts(
        mut self,
        accounts: impl IntoIterator<Item = (String, std::path::PathBuf)>,
    ) -> Self {
        if let Some(reader) = self.claude_usage.take() {
            self.claude_usage = Some(reader.with_accounts(accounts));
        }
        self
    }

    /// Claude の利用枠の金額に、設定の隣の `claude-prices.json` の単価を重ねる。組み込みの単価表にないモデルを
    /// 足したり、単価を変えたりする。
    pub fn with_claude_prices(mut self, prices: Vec<(String, ClaudePrice)>) -> Self {
        if let Some(reader) = self.claude_usage.take() {
            let table = PriceTable::with_overrides(
                prices
                    .into_iter()
                    .map(|(model, price)| (model, price.into()))
                    .collect(),
            );
            self.claude_usage = Some(reader.with_prices(table));
        }
        self
    }

    /// サービスのプロセスの pid を変える（試験用）。
    pub fn with_service_pid(mut self, pid: u32) -> Self {
        self.service_pid = pid;
        self
    }

    pub(crate) fn status(
        &self,
        now: Timestamp,
        host: HostId,
        sessions: &[SessionInfo],
    ) -> HostStatus {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let clock = Instant::now();
        if let Some((at, status)) = &state.cached
            && clock.duration_since(*at) < REUSE_FOR
        {
            return status.clone();
        }
        let fresh_cpu = state
            .last_sample
            .is_none_or(|at| clock.duration_since(at) > STALE_CPU_AFTER);
        let sample = state.probe.sample(fresh_cpu);
        state.last_sample = Some(Instant::now());
        let mut status = build_status(
            sample,
            now,
            host,
            sessions,
            self.service_pid,
            self.max_live_processes,
        );
        let by_account = self.usage_in(&mut state, clock, now, sessions);
        // アカウントを書いていれば（既定のほかに1つ以上あれば）、アカウントごとにも出す（#646）。
        if by_account.len() > 1 {
            status.claude_accounts = by_account.iter().map(account_usage).collect();
        }
        status.claude_usage = by_account
            .into_iter()
            .next()
            .and_then(|account| account.usage);
        state.cached = Some((Instant::now(), status.clone()));
        status
    }

    /// Claude の5時間の利用枠だけを読む（CPU やプロセスは測らない）。稼働状況と同じ置き場を使い回す
    /// （予算の決まり、#223）。記録の置き場がなければ `None`。既定のログインの分だけ。
    pub(crate) fn claude_usage(
        &self,
        now: Timestamp,
        sessions: &[SessionInfo],
    ) -> Option<ClaudeUsage> {
        self.claude_usage_by_account(now, sessions)
            .into_iter()
            .next()
            .and_then(|account| account.usage)
    }

    /// Claude の利用枠を、アカウントごとに読む（#646）。最初が既定のログイン。数える仕組みがなければ空。
    pub(crate) fn claude_usage_by_account(
        &self,
        now: Timestamp,
        sessions: &[SessionInfo],
    ) -> Vec<AccountUsage> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.usage_in(&mut state, Instant::now(), now, sessions)
    }

    /// 利用枠を、[`USAGE_REUSE_FOR`] のあいだは前に数えたものを使い回して返す。
    fn usage_in(
        &self,
        state: &mut MonitorState,
        clock: Instant,
        now: Timestamp,
        sessions: &[SessionInfo],
    ) -> Vec<AccountUsage> {
        let Some(reader) = self.claude_usage.as_ref() else {
            return Vec::new();
        };
        let reuse = state
            .usage
            .as_ref()
            .filter(|(at, _)| clock.duration_since(*at) < USAGE_REUSE_FOR)
            .map(|(_, usage)| usage.clone());
        match reuse {
            Some(usage) => usage,
            None => {
                let usage = reader.usage_by_account(now, sessions);
                state.usage = Some((clock, usage.clone()));
                usage
            }
        }
    }
}

/// 読んだ値と Deck のセッションから稼働状況を作る。
pub(crate) fn build_status(
    sample: HostSample,
    now: Timestamp,
    host: HostId,
    sessions: &[SessionInfo],
    service_pid: u32,
    max_live_processes: Option<u32>,
) -> HostStatus {
    let tree = Tree::new(&sample.processes);
    let mut jobs = Vec::new();
    let mut taken: HashSet<u32> = HashSet::new();

    // CI の runner。サービスの子孫でなくても数える（別のサービスとして動かしている）。
    for row in &sample.processes {
        if row.name == RUNNER_LISTENER && !taken.contains(&row.pid) {
            let members = tree.subtree(row.pid, &taken);
            let busy = members
                .iter()
                .any(|pid| tree.rows[pid].name == RUNNER_WORKER);
            let mut job = tree.job(
                HostJobKind::Ci,
                "GitHub Actions の runner".into(),
                row.pid,
                &members,
                &sample.gpu_memory_by_pid,
            );
            job.busy = busy;
            taken.extend(members);
            jobs.push(job);
        }
    }

    // セッション。プロセスが生きているものだけ（止めたセッションの pid は残っていることがある）。
    let in_service: HashSet<u32> = tree
        .subtree(service_pid, &HashSet::new())
        .into_iter()
        .collect();
    let mut live_processes = 0;
    for session in sessions {
        match session.pid {
            Some(pid) if in_service.contains(&pid) && !taken.contains(&pid) => {
                let members = tree.subtree(pid, &taken);
                let mut job = tree.job(
                    HostJobKind::Session,
                    session.label.clone(),
                    pid,
                    &members,
                    &sample.gpu_memory_by_pid,
                );
                job.busy = session.state == SessionState::Working;
                job.session = Some(session.id.clone());
                job.role = session.role;
                job.session_state = Some(session.state);
                job.project = session.project.clone();
                job.remote_host = session.remote_host.clone();
                taken.extend(members);
                live_processes += 1;
                jobs.push(job);
            }
            None if session.state == SessionState::Queued => jobs.push(HostJob {
                kind: HostJobKind::Session,
                label: session.label.clone(),
                busy: false,
                session: Some(session.id.clone()),
                role: session.role,
                session_state: Some(SessionState::Queued),
                project: session.project.clone(),
                remote_host: session.remote_host.clone(),
                pid: None,
                processes: 0,
                cpu_permille: 0,
                memory_mib: 0,
                gpu_memory_mib: None,
                busiest_command: None,
                started_at: None,
            }),
            _ => {}
        }
    }

    // サービスのほかの子孫は、サービスの直下のプロセスのコマンドの名前でまとめる。
    if tree.rows.contains_key(&service_pid) {
        taken.insert(service_pid);
        let mut others: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for child in tree.children(service_pid) {
            if taken.contains(&child) {
                continue;
            }
            let members = tree.subtree(child, &taken);
            if members.is_empty() {
                continue;
            }
            taken.extend(members.iter().copied());
            others
                .entry(tree.rows[&child].name.clone())
                .or_default()
                .extend(members);
        }
        for (name, members) in others {
            let lead = members[0];
            jobs.push(tree.job(
                HostJobKind::Other,
                name,
                lead,
                &members,
                &sample.gpu_memory_by_pid,
            ));
        }
        let mut own = tree.job(
            HostJobKind::Service,
            "deck-service".into(),
            service_pid,
            &[service_pid],
            &sample.gpu_memory_by_pid,
        );
        own.busy = true;
        jobs.push(own);
    }

    let deck_cpu: u64 = jobs.iter().map(|job| u64::from(job.cpu_permille)).sum();
    let deck_memory: u64 = jobs.iter().map(|job| u64::from(job.memory_mib)).sum();
    let cores = sample.cores.max(1);
    let deck_permille = to_u32(deck_cpu / u64::from(cores)).min(sample.cpu_used_permille);
    let deck_mib = to_u32(deck_memory).min(sample.memory_used_mib);

    // nvidia-smi のプロセスごとの値は GPU を分けないので、GPU が1つのときだけ Deck の分を入れる。
    let mut gpus = sample.gpus;
    if let [gpu] = gpus.as_mut_slice() {
        let deck_gpu: u32 = jobs.iter().filter_map(|job| job.gpu_memory_mib).sum();
        gpu.deck_memory_mib = deck_gpu.min(gpu.memory_used_mib);
    }

    sort_jobs(&mut jobs);
    HostStatus {
        generated_at: now,
        host,
        host_name: sample.host_name,
        cpu: CpuStatus {
            cores: sample.cores,
            used_permille: sample.cpu_used_permille,
            deck_permille,
            load_1m_centi: sample.load_1m_centi,
            temperature_c: sample.cpu_temperature_c,
            frequency_mhz: sample.cpu_frequency_mhz,
            model: sample.cpu_model,
        },
        memory: MemoryStatus {
            total_mib: sample.memory_total_mib,
            used_mib: sample.memory_used_mib,
            deck_mib,
            swap_total_mib: sample.swap_total_mib,
            swap_used_mib: sample.swap_used_mib,
        },
        gpus,
        disks: sample.disks,
        jobs,
        live_processes,
        max_live_processes,
        note: sample.note,
        claude_usage: None,
        claude_accounts: Vec::new(),
    }
}

/// アカウント1つの利用枠を、応答の形にする（#646）。5時間のブロックはアカウントの中のものだけで、
/// ほかのアカウントとは混ぜない。いまのブロックの内訳は入れない（合計の欄に出す）。
fn account_usage(account: &AccountUsage) -> ClaudeAccountUsage {
    let usage = account.usage.as_ref();
    let current = usage
        .and_then(|usage| usage.current.clone())
        .map(|block| ClaudeUsageBlock {
            breakdown: None,
            ..block
        });
    let last_used_at = current
        .as_ref()
        .map(|block| block.last_used_at)
        .or_else(|| usage.and_then(|usage| usage.finished.first().map(|b| b.last_used_at)));
    ClaudeAccountUsage {
        account: account.account.clone(),
        no_records: usage.is_none(),
        current,
        largest_finished_tokens: usage.and_then(|usage| usage.largest_finished_tokens),
        last_used_at,
    }
}

/// 動いているものを CPU の多い順（同じならメモリの多い順）に、順番待ちを後ろに並べる。
fn sort_jobs(jobs: &mut [HostJob]) {
    jobs.sort_by(|a, b| {
        let queued = |job: &HostJob| job.session_state == Some(SessionState::Queued);
        queued(a)
            .cmp(&queued(b))
            .then(b.cpu_permille.cmp(&a.cpu_permille))
            .then(b.memory_mib.cmp(&a.memory_mib))
            .then(a.label.cmp(&b.label))
    });
}

fn to_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// プロセスの親子。
struct Tree<'a> {
    rows: HashMap<u32, &'a ProcRow>,
    children: HashMap<u32, Vec<u32>>,
}

impl<'a> Tree<'a> {
    fn new(processes: &'a [ProcRow]) -> Self {
        let rows: HashMap<u32, &ProcRow> = processes.iter().map(|row| (row.pid, row)).collect();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for row in processes {
            if let Some(parent) = row.parent
                && parent != row.pid
            {
                children.entry(parent).or_default().push(row.pid);
            }
        }
        for list in children.values_mut() {
            list.sort_unstable();
        }
        Self { rows, children }
    }

    fn children(&self, pid: u32) -> Vec<u32> {
        self.children.get(&pid).cloned().unwrap_or_default()
    }

    /// `root` とその子孫（`skip` に入っているものと、その下は除く）。`root` がなければ空。
    fn subtree(&self, root: u32, skip: &HashSet<u32>) -> Vec<u32> {
        if !self.rows.contains_key(&root) || skip.contains(&root) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) || skip.contains(&pid) || !self.rows.contains_key(&pid) {
                continue;
            }
            out.push(pid);
            if let Some(kids) = self.children.get(&pid) {
                stack.extend(kids.iter().rev());
            }
        }
        out
    }

    fn job(
        &self,
        kind: HostJobKind,
        label: String,
        lead: u32,
        members: &[u32],
        gpu: &HashMap<u32, u32>,
    ) -> HostJob {
        let rows: Vec<&ProcRow> = members
            .iter()
            .filter_map(|pid| self.rows.get(pid).copied())
            .collect();
        let cpu: u64 = rows.iter().map(|row| u64::from(row.cpu_permille)).sum();
        let memory: u64 = rows.iter().map(|row| row.memory_bytes).sum();
        let gpu_memory: u32 = members.iter().filter_map(|pid| gpu.get(pid)).sum();
        let lead_row = self.rows.get(&lead);
        let busiest = rows
            .iter()
            .filter(|row| row.pid != lead && row.cpu_permille > 0)
            .max_by_key(|row| (row.cpu_permille, std::cmp::Reverse(row.pid)))
            .map(|row| row.name.clone())
            .filter(|name| lead_row.is_none_or(|lead| &lead.name != name));
        HostJob {
            kind,
            label,
            busy: false,
            session: None,
            role: None,
            session_state: None,
            project: None,
            remote_host: None,
            pid: Some(lead),
            processes: to_u32(rows.len() as u64),
            cpu_permille: to_u32(cpu),
            memory_mib: to_u32(memory / MIB),
            gpu_memory_mib: (gpu_memory > 0).then_some(gpu_memory),
            busiest_command: busiest,
            started_at: lead_row.and_then(|row| {
                i64::try_from(row.start_unix)
                    .ok()
                    .filter(|secs| *secs > 0)
                    .and_then(Timestamp::from_unix_secs)
            }),
        }
    }
}

/// 本番の [`HostProbe`]。sysinfo で PC の値を読み、`nvidia-smi` で GPU を読む。
pub struct SystemProbe {
    system: Option<sysinfo::System>,
    components: Option<sysinfo::Components>,
    disks: Option<sysinfo::Disks>,
    nvidia: Option<Arc<dyn CommandRunner>>,
}

impl SystemProbe {
    pub fn new() -> Self {
        Self {
            system: sysinfo::System::new().ok(),
            components: sysinfo::Components::new_with_refreshed_list().ok(),
            disks: sysinfo::Disks::new_with_refreshed_list().ok(),
            nvidia: Some(Arc::new(deck_sources::SystemRunner {
                timeout: Duration::from_secs(3),
                ..Default::default()
            })),
        }
    }

    fn refresh_cpu(system: &mut sysinfo::System) {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
        system.refresh_cpu_usage();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .without_tasks(),
        );
    }

    fn gpus(&mut self) -> (Vec<GpuStatus>, HashMap<u32, u32>) {
        let Some(runner) = self.nvidia.clone() else {
            return (Vec::new(), HashMap::new());
        };
        let gpus = match runner.run(
            "nvidia-smi",
            &[
                "--query-gpu=index,name,temperature.gpu,power.draw,clocks.sm,fan.speed,memory.total,memory.used,utilization.gpu",
                "--format=csv,noheader,nounits",
            ],
        ) {
            Ok(output) if output.code == Some(0) => parse_gpus(&output.stdout),
            Ok(_) => Vec::new(),
            Err(SourceError::Unavailable(_)) => {
                // GPU のない PC。次からは呼ばない。
                self.nvidia = None;
                return (Vec::new(), HashMap::new());
            }
            Err(_) => Vec::new(),
        };
        if gpus.is_empty() {
            return (gpus, HashMap::new());
        }
        let by_pid = match runner.run(
            "nvidia-smi",
            &[
                "--query-compute-apps=pid,used_memory",
                "--format=csv,noheader,nounits",
            ],
        ) {
            Ok(output) if output.code == Some(0) => parse_gpu_apps(&output.stdout),
            _ => HashMap::new(),
        };
        (gpus, by_pid)
    }
}

impl Default for SystemProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl HostProbe for SystemProbe {
    fn sample(&mut self, fresh_cpu: bool) -> HostSample {
        let (gpus, gpu_memory_by_pid) = self.gpus();
        let Some(system) = self.system.as_mut() else {
            return HostSample {
                gpus,
                gpu_memory_by_pid,
                note: Some("この PC では CPU とメモリを測れません".into()),
                ..HostSample::default()
            };
        };
        if fresh_cpu {
            Self::refresh_cpu(system);
            std::thread::sleep(CPU_GAP);
        }
        Self::refresh_cpu(system);
        system.refresh_memory();
        system.refresh_cpu_frequency();

        let cpus = system.cpus();
        let cores = to_u32(cpus.len() as u64).max(1);
        let frequency = (!cpus.is_empty())
            .then(|| cpus.iter().map(|cpu| cpu.frequency()).sum::<u64>() / cpus.len() as u64)
            .filter(|mhz| *mhz > 0)
            .map(to_u32);
        let model = cpus
            .first()
            .map(|cpu| cpu.brand().trim().to_owned())
            .filter(|brand| !brand.is_empty());
        let processes = system
            .processes()
            .values()
            .filter(|process| process.thread_kind().is_none())
            .map(|process| ProcRow {
                pid: process.pid().as_u32(),
                parent: process.parent().map(|pid| pid.as_u32()),
                name: process.name().to_string_lossy().into_owned(),
                cpu_permille: permille(f64::from(process.cpu_usage()) * 10.0),
                memory_bytes: process.memory(),
                start_unix: process.start_time(),
            })
            .collect();
        let temperature = self.components.as_mut().and_then(|components| {
            components.refresh(false);
            cpu_temperature(
                components
                    .iter()
                    .map(|c| (c.label().to_owned(), c.temperature())),
            )
        });
        let disks = self
            .disks
            .as_mut()
            .map(|disks| {
                disks.refresh(true);
                pick_disks(disks.iter().map(|disk| DiskRow {
                    device: disk.name().to_string_lossy().into_owned(),
                    mount: disk.mount_point().to_string_lossy().into_owned(),
                    file_system: disk.file_system().to_string_lossy().into_owned(),
                    total_bytes: disk.total_space(),
                    available_bytes: disk.available_space(),
                }))
            })
            .unwrap_or_default();
        let available = system.available_memory();
        let total = system.total_memory();
        HostSample {
            host_name: sysinfo::System::host_name().ok(),
            cores,
            cpu_used_permille: permille(f64::from(system.global_cpu_usage()) * 10.0).min(1000),
            load_1m_centi: sysinfo::System::load_average()
                .ok()
                .map(|load| permille(load.one * 100.0)),
            cpu_temperature_c: temperature,
            cpu_frequency_mhz: frequency,
            cpu_model: model,
            memory_total_mib: to_u32(total / MIB),
            memory_used_mib: to_u32(total.saturating_sub(available) / MIB),
            swap_total_mib: to_u32(system.total_swap() / MIB),
            swap_used_mib: to_u32(system.used_swap() / MIB),
            gpus,
            gpu_memory_by_pid,
            disks,
            processes,
            note: None,
        }
    }
}

/// 0 以上の数を丸めて `u32` にする。
fn permille(value: f64) -> u32 {
    if value.is_finite() && value > 0.0 {
        // `as` は範囲の外を端に寄せる。
        value.round() as u32
    } else {
        0
    }
}

/// `nvidia-smi --query-gpu=index,name,temperature.gpu,power.draw,clocks.sm,fan.speed,memory.total,
/// memory.used,utilization.gpu --format=csv,noheader,nounits` の出力を読む。
pub(crate) fn parse_gpus(text: &str) -> Vec<GpuStatus> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            let [index, name, temp, power, clock, fan, total, used, util] = fields.as_slice()
            else {
                return None;
            };
            Some(GpuStatus {
                index: index.parse().ok()?,
                name: (*name).to_owned(),
                memory_total_mib: number(total)?,
                memory_used_mib: number(used).unwrap_or(0),
                deck_memory_mib: 0,
                utilization_percent: number(util),
                temperature_c: number(temp),
                power_w: number(power),
                clock_mhz: number(clock),
                fan_percent: number(fan),
            })
        })
        .collect()
}

/// `nvidia-smi --query-compute-apps=pid,used_memory --format=csv,noheader,nounits` の出力を読む。
/// 同じ pid が GPU ごとに並ぶときは足す。
pub(crate) fn parse_gpu_apps(text: &str) -> HashMap<u32, u32> {
    let mut out: HashMap<u32, u32> = HashMap::new();
    for line in text.lines() {
        let mut fields = line.split(',').map(str::trim);
        let (Some(pid), Some(memory)) = (fields.next(), fields.next()) else {
            continue;
        };
        if let (Ok(pid), Some(memory)) = (pid.parse::<u32>(), number(memory)) {
            *out.entry(pid).or_default() += memory;
        }
    }
    out
}

/// `[N/A]` や `[Not Supported]` は `None`。小数は丸める。
fn number(text: &str) -> Option<u32> {
    let value: f64 = text.trim().parse().ok()?;
    (value.is_finite() && value >= 0.0).then(|| permille(value))
}

/// 温度の部品から CPU の温度を選ぶ。パッケージ全体の値（Intel の `Package id`、AMD の `Tctl`・
/// `Tdie`）を優先し、なければ CPU らしい部品のいちばん高い値。
pub(crate) fn cpu_temperature(
    components: impl Iterator<Item = (String, Option<f32>)>,
) -> Option<u32> {
    let mut package: Option<f32> = None;
    let mut cpu: Option<f32> = None;
    for (label, value) in components {
        let Some(value) = value.filter(|v| v.is_finite() && *v > 0.0) else {
            continue;
        };
        let label = label.to_lowercase();
        let slot = if ["package id", "tctl", "tdie"]
            .iter()
            .any(|key| label.contains(key))
        {
            &mut package
        } else if ["coretemp", "k10temp", "zenpower", "cpu"]
            .iter()
            .any(|key| label.contains(key))
        {
            &mut cpu
        } else {
            continue;
        };
        *slot = Some(slot.map_or(value, |old| old.max(value)));
    }
    package.or(cpu).map(|v| permille(f64::from(v)))
}

/// ディスク1つ（sysinfo から読んだもの）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DiskRow {
    pub device: String,
    pub mount: String,
    pub file_system: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

const DISK_FILE_SYSTEMS: [&str; 9] = [
    "ext4", "ext3", "xfs", "btrfs", "zfs", "f2fs", "apfs", "ntfs", "ntfs3",
];
const DISK_SKIP_PREFIXES: [&str; 6] = [
    "/boot",
    "/snap",
    "/run",
    "/dev",
    "/var/lib/docker",
    "/System/Volumes",
];

/// 中身のあるディスクを選ぶ。同じ装置（btrfs のサブボリュームなど）はマウント先の短いもの1つにする。
pub(crate) fn pick_disks(rows: impl Iterator<Item = DiskRow>) -> Vec<DiskStatus> {
    let mut by_device: BTreeMap<String, DiskRow> = BTreeMap::new();
    for row in rows {
        let fs = row.file_system.to_lowercase();
        let skipped = DISK_SKIP_PREFIXES
            .iter()
            .any(|prefix| row.mount == *prefix || row.mount.starts_with(&format!("{prefix}/")));
        if !DISK_FILE_SYSTEMS.contains(&fs.as_str()) || skipped || row.total_bytes < 1024 * MIB {
            continue;
        }
        match by_device.get(&row.device) {
            Some(kept) if kept.mount.len() <= row.mount.len() => {}
            _ => {
                by_device.insert(row.device.clone(), row);
            }
        }
    }
    let mut disks: Vec<DiskStatus> = by_device
        .into_values()
        .map(|row| DiskStatus {
            mount: row.mount,
            total_mib: to_u32(row.total_bytes / MIB),
            used_mib: to_u32(row.total_bytes.saturating_sub(row.available_bytes) / MIB),
        })
        .collect();
    disks.sort_by(|a, b| a.mount.cmp(&b.mount));
    disks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, parent: Option<u32>, name: &str, cpu: u32, mib: u64) -> ProcRow {
        ProcRow {
            pid,
            parent,
            name: name.into(),
            cpu_permille: cpu,
            memory_bytes: mib * MIB,
            start_unix: 1_765_000_000 + u64::from(pid),
        }
    }

    fn session(id: &str, pid: Option<u32>, state: SessionState) -> SessionInfo {
        SessionInfo {
            id: SessionId(id.into()),
            pid,
            role: Some(SessionRole::Work),
            state,
            label: format!("label-{id}"),
            project: Some(ProjectId("p".into())),
            track: None,
            remote_host: None,
        }
    }

    fn sample(processes: Vec<ProcRow>) -> HostSample {
        HostSample {
            cores: 4,
            cpu_used_permille: 900,
            memory_total_mib: 16_000,
            memory_used_mib: 8_000,
            processes,
            ..HostSample::default()
        }
    }

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_765_000_000).unwrap()
    }

    #[test]
    fn groups_service_descendants_by_session_and_command() {
        let processes = vec![
            row(1, None, "systemd", 0, 10),
            row(100, Some(1), "deck-service", 20, 50),
            // セッション（claude）と、その下のビルド。
            row(200, Some(100), "claude", 100, 300),
            row(201, Some(200), "bash", 0, 5),
            row(202, Some(201), "cargo", 1500, 900),
            // 止めたセッションの pid は別のプロセスに使い回されていることがある（サービスの子孫ではない）。
            row(300, Some(1), "firefox", 2000, 2000),
            // サービスが動かすほかのもの（同じ名前はまとめる）。
            row(400, Some(100), "ssh", 1, 8),
            row(401, Some(100), "ssh", 1, 8),
            row(500, Some(100), "gh", 30, 40),
        ];
        let sessions = vec![
            session("live", Some(200), SessionState::Working),
            session("gone", Some(300), SessionState::Idle),
            session("waiting", None, SessionState::Queued),
            session("stopped", None, SessionState::Idle),
        ];
        let status = build_status(
            sample(processes),
            at(),
            HostId("deck-server".into()),
            &sessions,
            100,
            Some(8),
        );
        let labels: Vec<&str> = status.jobs.iter().map(|j| j.label.as_str()).collect();
        assert_eq!(
            labels,
            ["label-live", "gh", "deck-service", "ssh", "label-waiting"]
        );
        let live = &status.jobs[0];
        assert_eq!(live.kind, HostJobKind::Session);
        assert_eq!(live.processes, 3);
        assert_eq!(live.cpu_permille, 1600);
        assert_eq!(live.memory_mib, 1205);
        assert_eq!(live.busiest_command.as_deref(), Some("cargo"));
        assert!(live.busy);
        assert_eq!(live.session, Some(SessionId("live".into())));
        assert_eq!(live.started_at, Timestamp::from_unix_secs(1_765_000_200));
        let ssh = status.jobs.iter().find(|j| j.label == "ssh").unwrap();
        assert_eq!(
            (ssh.kind, ssh.processes, ssh.pid),
            (HostJobKind::Other, 2, Some(400))
        );
        let service = status
            .jobs
            .iter()
            .find(|j| j.label == "deck-service")
            .unwrap();
        assert_eq!((service.kind, service.processes), (HostJobKind::Service, 1));
        let waiting = status.jobs.last().unwrap();
        assert_eq!(waiting.session_state, Some(SessionState::Queued));
        assert_eq!(waiting.pid, None);
        assert_eq!(status.live_processes, 1);
        assert_eq!(status.max_live_processes, Some(8));
        assert_eq!(status.job_counts(), (4, 1));
        // Deck の CPU は 20+1600+2+30 = 1652（1 コア 1000）を 4 コアで割る。
        assert_eq!(status.cpu.deck_permille, 413);
        assert_eq!(status.memory.deck_mib, 50 + 1205 + 16 + 40);
    }

    #[test]
    fn counts_the_ci_runner_and_marks_it_busy_while_a_job_runs() {
        let processes = vec![
            row(100, None, "deck-service", 0, 50),
            row(700, Some(1), RUNNER_LISTENER, 5, 80),
            row(701, Some(700), RUNNER_WORKER, 10, 120),
            row(702, Some(701), "just", 0, 4),
            row(703, Some(702), "rustc", 3000, 1500),
        ];
        let status = build_status(sample(processes), at(), HostId("h".into()), &[], 100, None);
        let ci = &status.jobs[0];
        assert_eq!(ci.kind, HostJobKind::Ci);
        assert!(ci.busy);
        assert_eq!(ci.processes, 4);
        assert_eq!(ci.busiest_command.as_deref(), Some("rustc"));
        // Deck の使用は、全体の使用を超えない。
        assert_eq!(status.cpu.deck_permille, 753);

        let idle = vec![row(700, Some(1), RUNNER_LISTENER, 0, 80)];
        let status = build_status(sample(idle), at(), HostId("h".into()), &[], 100, None);
        assert!(!status.jobs[0].busy);
        // サービスのプロセスが見えないときは、サービスの行を出さない。
        assert_eq!(status.jobs.len(), 1);
    }

    #[test]
    fn deck_share_never_exceeds_the_measured_total() {
        let processes = vec![row(100, None, "deck-service", 8000, 99_000)];
        let mut s = sample(processes);
        s.cpu_used_permille = 500;
        let status = build_status(s, at(), HostId("h".into()), &[], 100, None);
        assert_eq!(status.cpu.deck_permille, 500);
        assert_eq!(status.memory.deck_mib, 8_000);
    }

    #[test]
    fn gpu_memory_is_added_to_jobs_and_to_the_only_gpu() {
        let processes = vec![
            row(100, None, "deck-service", 0, 50),
            row(200, Some(100), "python3", 100, 500),
        ];
        let mut s = sample(processes);
        s.gpus = parse_gpus("0, NVIDIA GeForce RTX 4060 Ti, 43, 31.27, 210, 33, 16380, 2048, 7\n");
        s.gpu_memory_by_pid = parse_gpu_apps("200, 1500\n999, 300\n");
        let status = build_status(s, at(), HostId("h".into()), &[], 100, None);
        let python = status.jobs.iter().find(|j| j.label == "python3").unwrap();
        assert_eq!(python.gpu_memory_mib, Some(1500));
        assert_eq!(status.gpus[0].deck_memory_mib, 1500);
    }

    #[test]
    fn parses_nvidia_smi_with_missing_values() {
        let gpus = parse_gpus(
            "0, NVIDIA A6000, 43, 31.27, 210, 33, 46068, 1, 0\n1, NVIDIA A6000, [N/A], [Not Supported], 210, [N/A], 46068, 0, 0\nbroken line\n",
        );
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].power_w, Some(31));
        assert_eq!(gpus[0].fan_percent, Some(33));
        assert_eq!(gpus[1].temperature_c, None);
        assert_eq!(gpus[1].power_w, None);
        assert_eq!(gpus[1].memory_total_mib, 46068);
        assert_eq!(
            parse_gpu_apps("12, 100\n12, 50\nx, 1\n"),
            HashMap::from([(12, 150)])
        );
    }

    #[test]
    fn prefers_the_package_temperature() {
        let pick = |list: &[(&str, Option<f32>)]| {
            cpu_temperature(list.iter().map(|(l, v)| ((*l).to_owned(), *v)))
        };
        assert_eq!(
            pick(&[
                ("coretemp Core 0", Some(80.0)),
                ("coretemp Package id 0", Some(71.4)),
                ("nvme Composite", Some(40.0)),
            ]),
            Some(71)
        );
        assert_eq!(pick(&[("k10temp Tctl", Some(64.6))]), Some(65));
        assert_eq!(
            pick(&[
                ("coretemp Core 0", Some(50.0)),
                ("coretemp Core 1", Some(55.0))
            ]),
            Some(55)
        );
        assert_eq!(
            pick(&[("nvme Composite", Some(40.0)), ("acpitz temp1", None)]),
            None
        );
    }

    #[test]
    fn picks_real_disks_once_per_device() {
        let gib = 1024 * MIB;
        let disk = |device: &str, mount: &str, fs: &str, total: u64| DiskRow {
            device: device.into(),
            mount: mount.into(),
            file_system: fs.into(),
            total_bytes: total * gib,
            available_bytes: total * gib / 4,
        };
        let disks = pick_disks(
            vec![
                disk("/dev/nvme0n1p2", "/home", "btrfs", 1000),
                disk("/dev/nvme0n1p2", "/", "btrfs", 1000),
                disk("/dev/nvme0n1p1", "/boot/efi", "vfat", 1),
                disk("/dev/sda1", "/mnt/data", "ext4", 4000),
                disk("/dev/loop0", "/snap/core/1", "squashfs", 1),
                disk("tmpfs", "/tmp", "tmpfs", 8),
            ]
            .into_iter(),
        );
        assert_eq!(
            disks,
            vec![
                DiskStatus {
                    mount: "/".into(),
                    total_mib: 1_024_000,
                    used_mib: 768_000
                },
                DiskStatus {
                    mount: "/mnt/data".into(),
                    total_mib: 4_096_000,
                    used_mib: 3_072_000
                },
            ]
        );
    }

    #[test]
    fn reuses_a_recent_measurement() {
        struct Counting(Arc<Mutex<Vec<bool>>>);
        impl HostProbe for Counting {
            fn sample(&mut self, fresh_cpu: bool) -> HostSample {
                self.0.lock().unwrap().push(fresh_cpu);
                sample(vec![])
            }
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let monitor = HostMonitor::new(Box::new(Counting(calls.clone())), None).with_service_pid(1);
        let first = monitor.status(at(), HostId("h".into()), &[]);
        let second = monitor.status(at(), HostId("h".into()), &[]);
        assert_eq!(first, second);
        // 初めは CPU の使用率のために2回読ませる。2秒以内の再要求は読まない。
        assert_eq!(*calls.lock().unwrap(), [true]);
    }

    struct Empty;
    impl HostProbe for Empty {
        fn sample(&mut self, _fresh_cpu: bool) -> HostSample {
            sample(vec![])
        }
    }

    #[test]
    fn lists_accounts_only_when_some_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".claude/projects");
        std::fs::create_dir_all(&root).unwrap();
        let host = HostId("h".into());

        // アカウントを書いていなければ、今までどおり既定の分だけ。
        let plain =
            HostMonitor::new(Box::new(Empty), None).with_claude_usage_roots(vec![root.clone()]);
        let status = plain.status(at(), host.clone(), &[]);
        assert!(status.claude_usage.is_some());
        assert!(status.claude_accounts.is_empty());

        // 書いていれば、既定のログインを先頭に、アカウントごとに並ぶ。フォルダのないものは「記録なし」。
        let monitor = HostMonitor::new(Box::new(Empty), None)
            .with_claude_usage_roots(vec![root])
            .with_claude_accounts([("lab".to_string(), dir.path().join(".claude-lab"))]);
        let status = monitor.status(at(), host, &[]);
        assert!(status.claude_usage.is_some());
        let rows: Vec<(Option<&str>, bool)> = status
            .claude_accounts
            .iter()
            .map(|a| (a.account.as_deref(), a.no_records))
            .collect();
        assert_eq!(rows, [(None, false), (Some("lab"), true)]);
    }

    #[test]
    fn an_account_row_drops_the_breakdown_and_keeps_the_last_use() {
        let block = |start: i64, breakdown: bool| ClaudeUsageBlock {
            started_at: Timestamp::from_unix_secs(start).unwrap(),
            ends_at: Timestamp::from_unix_secs(start + 5 * 3600).unwrap(),
            first_used_at: Timestamp::from_unix_secs(start).unwrap(),
            last_used_at: Timestamp::from_unix_secs(start + 600).unwrap(),
            tokens: Default::default(),
            requests: 1,
            models: Vec::new(),
            tokens_per_minute: None,
            projected_tokens: None,
            cost_micro_usd: 0,
            projected_cost_micro_usd: None,
            unpriced_requests: 0,
            breakdown: breakdown.then(Default::default),
        };
        let usage = |current: Option<ClaudeUsageBlock>| ClaudeUsage {
            counted_since: at(),
            current,
            finished: vec![block(1_765_100_000, false), block(1_765_000_000, false)],
            largest_finished_tokens: Some(99),
            range: Default::default(),
        };
        let now = account_usage(&AccountUsage {
            account: Some("lab".into()),
            usage: Some(usage(Some(block(1_765_200_000, true)))),
        });
        let current = now.current.unwrap();
        assert!(current.breakdown.is_none());
        assert_eq!(now.last_used_at, Some(current.last_used_at));
        assert_eq!(now.largest_finished_tokens, Some(99));
        assert!(!now.no_records);

        // 今のブロックがなければ、いちばん新しい終わったブロックの最後。
        let idle = account_usage(&AccountUsage {
            account: Some("lab".into()),
            usage: Some(usage(None)),
        });
        assert_eq!(
            idle.last_used_at,
            Some(Timestamp::from_unix_secs(1_765_100_600).unwrap())
        );
    }
}
