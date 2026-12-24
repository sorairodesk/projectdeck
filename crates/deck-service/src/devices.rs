//! 開発に使う端末（Mac、iPhone など）と、端末ごとの「開発に使える」の印。
//!
//! 端末は設定（`devices`）で決める。印は利用者が画面で切り替え、`<data_dir>/devices.json` に残す
//! （SQLite には入れない。出来事の記録に残すほどのものではなく、端末の一覧も設定にあるため）。
//! SSH の接続先がある端末の印が立っていると、新しい作業用のセッションはその端末で動く。
//! 企画ごとの作業の PC とデータの PC（[`ProjectHosts`]）も同じファイルに残す。設定から端末が消えても決め方は
//! 捨てず、その間はサービスの PC で動かす（端末を書き戻せば元に戻る）。

pub mod capacity;
pub mod notifications;
pub mod placement;
pub mod push;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deck_agent::{RemoteHost, SshKeys};
use deck_api::{
    BotHost, DataHostChoice, Device, DeviceKind, DeviceList, HostCapacityList, HostId, HostPlan,
    PlanError, ProjectHostPool, ProjectHosts, ProjectId, SetProjectHostsRequest, Timestamp,
    WorkHostChoice,
};
use serde::{Deserialize, Serialize};

use crate::WorkspaceResolver;
use crate::tunnel::Tunnels;
use capacity::{HostCapacities, ProbeTarget};
use placement::{AskedBy, Candidate, Refusal};

/// SSH で入って作業用のセッションを動かす端末の設定。
#[derive(Clone)]
pub struct RemoteDevice {
    /// `ssh` に渡す接続先（`user@host` や `~/.ssh/config` の名前）。
    pub ssh: String,
    /// この端末に入る鍵と known_hosts（設定の `identity_file`・`known_hosts`）。省くと `ssh` の既定。
    pub keys: SshKeys,
    /// 端末の `claude` の絶対パス。
    pub program: String,
    /// 端末の上に作業フォルダ（worktree）を用意する。
    pub workspaces: WorkspaceResolver,
}

/// 設定に書いた端末1つ。
#[derive(Clone)]
pub struct DeviceSettings {
    /// [`deck_api::AgentSession::host`] と同じ値。
    pub id: HostId,
    pub name: String,
    pub kind: DeviceKind,
    /// ないときは印だけを持ち、セッションは動かさない。
    pub remote: Option<RemoteDevice>,
    /// この端末から同じパスで見える、ほかの PC のデータ（設定の `mounts`）。
    pub mounts: Vec<HostId>,
}

impl DeviceSettings {
    pub fn remote_host(&self) -> Option<RemoteHost> {
        let remote = self.remote.as_ref()?;
        Some(RemoteHost {
            host: self.id.clone(),
            ssh: remote.ssh.clone(),
            program: remote.program.clone(),
            keys: remote.keys.clone(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct SavedFlag {
    available: bool,
    changed_at: Timestamp,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedFile {
    #[serde(default)]
    devices: BTreeMap<String, SavedFlag>,
    /// 企画ごとの端末。何も決めていない企画は入れない。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    projects: BTreeMap<String, SavedHosts>,
}

/// 1つの企画の端末の決め方。項目を足しても前のファイルを読めるよう、どれも省ける。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SavedHosts {
    #[serde(default)]
    work: WorkHostChoice,
    #[serde(default)]
    data: DataHostChoice,
}

impl SavedHosts {
    fn is_unset(&self) -> bool {
        self.api(&ProjectId(String::new())).is_unset()
    }

    fn api(&self, project: &ProjectId) -> ProjectHosts {
        ProjectHosts {
            project: project.clone(),
            work: self.work.clone(),
            data: self.data.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Saved {
    flags: BTreeMap<HostId, SavedFlag>,
    projects: BTreeMap<ProjectId, SavedHosts>,
}

/// 企画の作業の端末を決められないわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkHostError {
    /// 設定にない端末。
    UnknownDevice(HostId),
    /// SSH の接続先がない端末。
    NoSessions(String),
    /// ファイルに残せない。
    Save(String),
}

/// 新しい作業用のセッションを起こすホストを決められないわけ（[`Devices::place`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceError {
    /// 企画の決め方どおりにならない。
    Plan(PlanError),
    /// 設定にない端末を選んだ。
    Unknown(HostId),
    /// SSH の接続先がない端末を選んだ。
    NoSessions(HostId),
    /// 「開発に使える」の印が立っていない端末を選んだ。
    NotAvailable(HostId),
    /// 選んだホスト、または候補のどれにも、新しい作業を置けない。
    Refused(Vec<(HostId, Refusal)>),
}

/// 端末と、その印。
pub struct Devices {
    settings: Vec<DeviceSettings>,
    /// サービスの PC の ID と、そこから見える端末のデータ（設定の `host_id` と `mounts`）。
    service: HostId,
    service_mounts: Vec<HostId>,
    /// 印を残すファイル。ないときは、印はサービスを止めると消える（試験用）。
    file: Option<PathBuf>,
    saved: Mutex<Saved>,
    /// 別の端末で動かす dot が、サービスの PC の MCP を読むトンネル。ないときは張らない（試験用）。
    tunnels: Option<Tunnels>,
    /// ホストごとの空き。
    capacity: HostCapacities,
    /// ホストごとの、同時に動かす作業用のセッションの上限（設定の `max_work_sessions`）。
    /// ないホストは、件数では止めない（機械の重さで待たせる、[`placement`]）。
    limits: BTreeMap<HostId, u32>,
    /// `host` を省いた作業を置かない端末（設定の `placement: "explicit"`）。
    explicit: BTreeSet<HostId>,
}

impl Devices {
    /// 端末がない。
    pub fn none() -> Self {
        Self::in_memory(Vec::new())
    }

    /// 印をファイルに残さない（試験用）。
    pub fn in_memory(settings: Vec<DeviceSettings>) -> Self {
        Self {
            settings,
            service: HostId(String::new()),
            service_mounts: Vec::new(),
            file: None,
            saved: Mutex::new(Saved::default()),
            tunnels: None,
            capacity: HostCapacities::default(),
            limits: BTreeMap::new(),
            explicit: BTreeSet::new(),
        }
    }

    /// サービスの PC の ID と、そこから同じパスで見える端末のデータ。
    pub fn serving(mut self, host: HostId, mounts: Vec<HostId>) -> Self {
        self.service = host;
        self.service_mounts = mounts;
        self
    }

    /// `file` から印を読む。ファイルがなければ、どの印も立っていない。設定にない端末の印は捨てる。
    pub fn load(settings: Vec<DeviceSettings>, file: PathBuf) -> Result<Self, String> {
        let saved = match fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str::<SavedFile>(&text)
                .map_err(|error| format!("{}: {error}", file.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => SavedFile::default(),
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        let flags = saved
            .devices
            .into_iter()
            .map(|(id, flag)| (HostId(id), flag))
            .filter(|(id, _)| settings.iter().any(|device| &device.id == id))
            .collect();
        let projects = saved
            .projects
            .into_iter()
            .filter(|(_, hosts)| !hosts.is_unset())
            .map(|(id, hosts)| (ProjectId(id), hosts))
            .collect();
        Ok(Self {
            settings,
            service: HostId(String::new()),
            service_mounts: Vec::new(),
            file: Some(file),
            saved: Mutex::new(Saved { flags, projects }),
            tunnels: None,
            capacity: HostCapacities::default(),
            limits: BTreeMap::new(),
            explicit: BTreeSet::new(),
        })
    }

    /// 別の端末で dot を動かすとき、`ssh_program` でサービスの PC へ戻るトンネルを張る。
    pub fn tunneling(mut self, ssh_program: PathBuf) -> Self {
        self.tunnels = Some(Tunnels::new(ssh_program));
        self
    }

    /// ホストごとの空きを測る（本番の起動）。端末は `ssh_program` で読み、作業フォルダのディスクを
    /// `service_root`（サービスの PC）と `roots`（端末の `worktree_root`）で選ぶ。呼ばなければ端末は読まない。
    pub fn measuring(
        mut self,
        ssh_program: &Path,
        service_root: PathBuf,
        roots: BTreeMap<HostId, PathBuf>,
    ) -> Self {
        self.capacity = HostCapacities::new(ssh_program, Some(service_root), roots);
        self
    }

    /// ホストごとの、同時に動かす作業用のセッションの上限。書かないホストは件数では止めない。
    pub fn limiting(mut self, limits: BTreeMap<HostId, u32>) -> Self {
        self.limits = limits;
        self
    }

    /// `host` を省いた作業の候補に入れない端末。`host` で選んだときと企画で決めた PC には使える。
    pub fn keeping_explicit(mut self, explicit: BTreeSet<HostId>) -> Self {
        self.explicit = explicit;
        self
    }

    /// ホストの作業用のセッションの上限。書いていなければ `None`。
    pub fn work_limit(&self, host: &HostId) -> Option<u32> {
        self.limits.get(host).copied()
    }

    /// ホストごとの空きの置き場。
    pub fn capacity(&self) -> &HostCapacities {
        &self.capacity
    }

    /// 空きを SSH で測る端末（SSH の接続先がある端末）。設定の順。
    pub fn probe_targets(&self) -> Vec<ProbeTarget> {
        self.settings
            .iter()
            .filter_map(|settings| {
                let remote = settings.remote.as_ref()?;
                Some(ProbeTarget {
                    host: settings.id.clone(),
                    ssh: remote.ssh.clone(),
                    keys: remote.keys.clone(),
                })
            })
            .collect()
    }

    /// ホストごとの空き。`work_sessions` はホストごとの作業用のセッションの数。
    pub fn capacity_list(
        &self,
        now: Timestamp,
        work_sessions: &BTreeMap<HostId, u32>,
    ) -> HostCapacityList {
        let count = |host: &HostId| work_sessions.get(host).copied().unwrap_or(0);
        let mut hosts =
            vec![
                self.capacity
                    .capacity(&self.service, None, true, count(&self.service)),
            ];
        hosts.extend(
            self.settings
                .iter()
                .filter(|settings| settings.remote.is_some())
                .map(|settings| {
                    self.capacity.capacity(
                        &settings.id,
                        Some(&settings.name),
                        false,
                        count(&settings.id),
                    )
                }),
        );
        HostCapacityList {
            generated_at: now,
            hosts,
            projects: self.host_pools(),
        }
    }

    /// 企画に結びつけたホスト（作業の PC とデータの PC）。何も決めていない企画は入れない。
    fn host_pools(&self) -> Vec<ProjectHostPool> {
        let saved = self.lock();
        let devices = self.devices(&saved);
        let service = &self.service;
        saved
            .projects
            .iter()
            .map(|(project, hosts)| {
                let work = match &hosts.work {
                    WorkHostChoice::Auto => self
                        .auto_work_host(&devices)
                        .unwrap_or_else(|| service.clone()),
                    WorkHostChoice::Service => service.clone(),
                    WorkHostChoice::Device(id) => id.clone(),
                };
                let data = match &hosts.data {
                    DataHostChoice::Auto => work.clone(),
                    DataHostChoice::Service => service.clone(),
                    DataHostChoice::Device(id) => id.clone(),
                };
                let rank = |host: &HostId| {
                    if host == service {
                        0
                    } else {
                        1 + self
                            .settings
                            .iter()
                            .position(|settings| &settings.id == host)
                            .unwrap_or(self.settings.len())
                    }
                };
                let mut pool = vec![work, data];
                pool.sort_by_key(|host| rank(host));
                pool.dedup();
                ProjectHostPool {
                    project: project.clone(),
                    hosts: pool,
                }
            })
            .collect()
    }

    pub fn list(&self, now: Timestamp) -> DeviceList {
        let saved = self.lock();
        let devices = self.devices(&saved);
        DeviceList {
            generated_at: now,
            work_host: self.auto_work_host(&devices),
            go_ahead: DeviceList::pick_go_ahead(&devices),
            devices,
            project_hosts: saved
                .projects
                .iter()
                .map(|(project, hosts)| hosts.api(project))
                .collect(),
            service_host: self.service.clone(),
            service_mounts: self.service_mounts.clone(),
        }
    }

    /// 印を切り替える。知らない端末なら `None`。同じ値でも時刻を更新して残す。
    pub fn set_available(
        &self,
        id: &HostId,
        available: bool,
        now: Timestamp,
    ) -> Result<Option<Device>, String> {
        let Some(settings) = self.find(id) else {
            return Ok(None);
        };
        let mut saved = self.lock();
        let mut next = saved.clone();
        let flag = SavedFlag {
            available,
            changed_at: now,
        };
        next.flags.insert(id.clone(), flag);
        if let Some(file) = &self.file {
            save(file, &next)?;
        }
        *saved = next;
        Ok(Some(device(settings, Some(&flag))))
    }

    /// 企画の端末を決める。省いた項目は変えない。決めるのは「どこで動かすか」だけで、端末の印は
    /// 変えない。
    pub fn set_project_hosts(
        &self,
        project: &ProjectId,
        request: SetProjectHostsRequest,
    ) -> Result<ProjectHosts, WorkHostError> {
        let chosen = [
            match &request.work {
                Some(WorkHostChoice::Device(id)) => Some(id),
                _ => None,
            },
            match &request.data {
                Some(DataHostChoice::Device(id)) => Some(id),
                _ => None,
            },
        ];
        for id in chosen.into_iter().flatten() {
            let settings = self
                .find(id)
                .ok_or_else(|| WorkHostError::UnknownDevice(id.clone()))?;
            if settings.remote.is_none() {
                return Err(WorkHostError::NoSessions(settings.name.clone()));
            }
        }
        let mut saved = self.lock();
        let mut next = saved.clone();
        let mut hosts = next.projects.remove(project).unwrap_or_default();
        if let Some(work) = request.work {
            hosts.work = work;
        }
        if let Some(data) = request.data {
            hosts.data = data;
        }
        let updated = hosts.api(project);
        if !hosts.is_unset() {
            next.projects.insert(project.clone(), hosts);
        }
        if let Some(file) = &self.file {
            save(file, &next).map_err(WorkHostError::Save)?;
        }
        *saved = next;
        Ok(updated)
    }

    /// 企画の新しい作業用のセッションを、どこで動かし、どこにフォルダを置くか。企画が分からなければ
    /// 決めていない企画と同じ。
    /// 企画の統括 bot を動かす端末（[`DeviceList::bot_host`]）と、その端末の SSH の設定。企画のない
    /// dot はサービスの PC で動かす。
    pub fn bot_host(&self, project: Option<&ProjectId>) -> (BotHost, Option<RemoteHost>) {
        let Some(project) = project else {
            return (BotHost::Service, None);
        };
        let saved = self.lock();
        let devices = self.devices(&saved);
        let work = saved
            .projects
            .get(project)
            .map(|hosts| hosts.work.clone())
            .unwrap_or_default();
        drop(saved);
        let bot = DeviceList::bot_host(&devices, &self.service, &work);
        let remote = bot
            .host()
            .and_then(|host| self.find(host))
            .and_then(DeviceSettings::remote_host);
        (bot, remote)
    }

    /// サービスの PC の ID。
    pub fn service_host(&self) -> &HostId {
        &self.service
    }

    /// `remote` の `127.0.0.1:port` からサービスの PC の同じポートへ戻るトンネルを張る。トンネルを
    /// 張らない設定（試験）なら何もしない。
    pub fn reach_service(&self, remote: &RemoteHost, port: u16) -> std::io::Result<()> {
        match &self.tunnels {
            Some(tunnels) => tunnels.ensure(&remote.keys, &remote.ssh, port),
            None => Ok(()),
        }
    }

    pub fn plan(&self, project: Option<&ProjectId>) -> Result<HostPlan, PlanError> {
        let saved = self.lock();
        let devices = self.devices(&saved);
        let hosts = project
            .and_then(|project| saved.projects.get(project))
            .cloned()
            .unwrap_or_default();
        DeviceList::plan(
            &devices,
            &self.service,
            &self.service_mounts,
            &hosts.work,
            &hosts.data,
        )
    }

    /// 新しい作業用のセッションを、どのホストで起こすか。
    ///
    /// `asked` に bot が選んだホスト（サービスの PC なら [`WorkHostChoice::Service`]）が入る。選んでいなくて、
    /// 企画の作業の PC とデータの PC がどちらも `auto` なら、`capacity` の空きを見て選ぶ
    /// （[`placement`]）。`prefer` は同じ作業を前に動かしたホスト（新しい順）。企画でホストを決めて
    /// いれば、それに従う。どの場合も、動かすホストが混んでいれば断る（[`placement::busy`]）。
    pub fn place(
        &self,
        project: Option<&ProjectId>,
        asked: AskedBy,
        capacity: &HostCapacityList,
        prefer: &[HostId],
    ) -> Result<HostPlan, PlaceError> {
        let saved = self.lock();
        let devices = self.devices(&saved);
        let hosts = project
            .and_then(|project| saved.projects.get(project))
            .cloned()
            .unwrap_or_default();
        drop(saved);
        let host = match asked {
            AskedBy::User => None,
            AskedBy::Bot(host) => host,
        };
        let candidate = |id: &HostId, service: bool| Candidate {
            host: id.clone(),
            service,
            capacity: capacity.host(id),
            limit: self.work_limit(id),
            free_memory_mib: self.capacity.free_memory(id),
            starting: self.capacity.starting(id, capacity.generated_at),
            ignore_weight: matches!(asked, AskedBy::User),
        };
        let work = match host {
            Some(choice) => {
                let id = match choice {
                    WorkHostChoice::Service => self.service.clone(),
                    WorkHostChoice::Device(id) => {
                        match devices.iter().find(|device| &device.id == id) {
                            None => return Err(PlaceError::Unknown(id.clone())),
                            Some(device) if !device.runs_sessions => {
                                return Err(PlaceError::NoSessions(id.clone()));
                            }
                            Some(device) if !device.available => {
                                return Err(PlaceError::NotAvailable(id.clone()));
                            }
                            Some(_) => id.clone(),
                        }
                    }
                    WorkHostChoice::Auto => {
                        return self.place(project, AskedBy::Bot(None), capacity, prefer);
                    }
                };
                let service = matches!(choice, WorkHostChoice::Service);
                if let Some(why) = placement::refusal(&candidate(&id, service)) {
                    return Err(PlaceError::Refused(vec![(id, why)]));
                }
                choice.clone()
            }
            None if hosts.work == WorkHostChoice::Auto && hosts.data == DataHostChoice::Auto => {
                let usable = devices
                    .iter()
                    .filter(|device| device.available && device.runs_sessions);
                let (explicit, auto): (Vec<_>, Vec<_>) =
                    usable.partition(|device| self.explicit.contains(&device.id));
                let mut candidates: Vec<Candidate> = auto
                    .iter()
                    .map(|device| candidate(&device.id, false))
                    .collect();
                candidates.push(candidate(&self.service, true));
                match placement::choose(&candidates, prefer) {
                    Ok(id) if id == self.service => WorkHostChoice::Service,
                    Ok(id) => WorkHostChoice::Device(id),
                    Err(mut refused) => {
                        // 外した端末も、断るわけに添える。
                        refused.extend(
                            explicit
                                .iter()
                                .map(|device| (device.id.clone(), Refusal::Explicit)),
                        );
                        return Err(PlaceError::Refused(refused));
                    }
                }
            }
            // 作業の PC が自動でデータの PC だけ決めた企画も、explicit の端末は選ばない。
            None if hosts.work == WorkHostChoice::Auto => match self.auto_work_host(&devices) {
                Some(id) => WorkHostChoice::Device(id),
                None => WorkHostChoice::Service,
            },
            None => hosts.work.clone(),
        };
        let plan = DeviceList::plan(
            &devices,
            &self.service,
            &self.service_mounts,
            &work,
            &hosts.data,
        )
        .map_err(PlaceError::Plan)?;
        // 企画で PC を決めていても、データの PC に合わせて動かす先が変わっても、動かすホストの重さは見る。
        let run = plan.run.as_ref().unwrap_or(&self.service);
        let run_on = candidate(run, plan.run.is_none());
        // 利用者が始めるときは、測ったあとにつながるようになったかもしれないので、つないでみる。
        let unreachable = matches!(asked, AskedBy::Bot(_)) && placement::unreachable(&run_on);
        let why = unreachable
            .then_some(Refusal::Unreachable)
            .or_else(|| placement::busy(&run_on));
        match why {
            Some(why) => Err(PlaceError::Refused(vec![(run.clone(), why)])),
            None => Ok(plan),
        }
    }

    /// 作業の PC が自動のとき、印の立った端末から選ぶ端末。`explicit` の端末は選ばない。
    fn auto_work_host(&self, devices: &[Device]) -> Option<HostId> {
        let usable: Vec<Device> = devices
            .iter()
            .filter(|device| !self.explicit.contains(&device.id))
            .cloned()
            .collect();
        DeviceList::pick_work_host(&usable)
    }

    fn devices(&self, saved: &Saved) -> Vec<Device> {
        self.settings
            .iter()
            .map(|settings| device(settings, saved.flags.get(&settings.id)))
            .collect()
    }

    /// 「使っていいよ」：携帯のどれかの印が立っているか。
    pub fn go_ahead(&self) -> bool {
        let saved = self.lock();
        self.settings.iter().any(|settings| {
            settings.kind == DeviceKind::Phone
                && saved
                    .flags
                    .get(&settings.id)
                    .is_some_and(|flag| flag.available)
        })
    }

    /// 「使っていいよ」の印を立てる携帯。設定で最初のもの。
    pub fn phone(&self) -> Option<&DeviceSettings> {
        self.settings
            .iter()
            .find(|settings| settings.kind == DeviceKind::Phone)
    }

    pub fn find(&self, id: &HostId) -> Option<&DeviceSettings> {
        self.settings.iter().find(|settings| &settings.id == id)
    }

    pub fn is_available(&self, id: &HostId) -> bool {
        self.lock().flags.get(id).is_some_and(|flag| flag.available)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Saved> {
        self.saved
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn device(settings: &DeviceSettings, flag: Option<&SavedFlag>) -> Device {
    Device {
        id: settings.id.clone(),
        name: settings.name.clone(),
        kind: settings.kind,
        runs_sessions: settings.remote.is_some(),
        available: flag.is_some_and(|flag| flag.available),
        changed_at: flag.map(|flag| flag.changed_at),
        mounts: settings.mounts.clone(),
    }
}

/// 途中で止まっても前の中身が残るように、別のファイルに書いてから置き換える。
fn save(file: &Path, saved: &Saved) -> Result<(), String> {
    let saved = SavedFile {
        devices: saved
            .flags
            .iter()
            .map(|(id, flag)| (id.0.clone(), *flag))
            .collect(),
        projects: saved
            .projects
            .iter()
            .map(|(id, hosts)| (id.0.clone(), hosts.clone()))
            .collect(),
    };
    let text = serde_json::to_string_pretty(&saved).map_err(|error| error.to_string())?;
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let temp = file.with_extension("json.tmp");
    fs::write(&temp, text).map_err(|error| format!("{}: {error}", temp.display()))?;
    fs::rename(&temp, file).map_err(|error| format!("{}: {error}", file.display()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use deck_api::{FallbackReason, PlanNote};

    use super::*;

    fn settings(id: &str, kind: DeviceKind, remote: bool) -> DeviceSettings {
        DeviceSettings {
            id: HostId(id.into()),
            name: id.into(),
            kind,
            remote: remote.then(|| RemoteDevice {
                ssh: format!("user@{id}"),
                keys: SshKeys::default(),
                program: "/opt/claude".into(),
                workspaces: Arc::new(|_, _, _| Ok(PathBuf::from("/w"))),
            }),
            mounts: Vec::new(),
        }
    }

    fn work(choice: WorkHostChoice) -> SetProjectHostsRequest {
        SetProjectHostsRequest {
            work: Some(choice),
            data: None,
        }
    }

    /// `claude` を動かす端末。サービスの PC なら `None`。
    fn run(devices: &Devices, project: Option<&ProjectId>) -> Option<HostId> {
        devices.plan(project).unwrap().run
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn flags_survive_a_restart_and_pick_the_work_device() {
        let dir = std::env::temp_dir().join(format!("deck-devices-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("devices.json");
        let all = || {
            vec![
                settings("phone", DeviceKind::Phone, false),
                settings("mac", DeviceKind::Mac, true),
            ]
        };
        let devices = Devices::load(all(), file.clone()).unwrap();
        assert!(run(&devices, None).is_none());
        assert_eq!(devices.list(at(1)).work_host, None);

        let phone = HostId("phone".into());
        let mac = HostId("mac".into());
        assert!(!devices.go_ahead());
        assert_eq!(devices.phone().map(|d| d.id.clone()), Some(phone.clone()));
        devices.set_available(&phone, true, at(2)).unwrap().unwrap();
        // 携帯の印は、セッションを動かす端末を決めない。「使っていいよ」になる。
        assert!(run(&devices, None).is_none());
        assert!(devices.go_ahead());
        assert!(devices.list(at(2)).go_ahead);
        let changed = devices.set_available(&mac, true, at(3)).unwrap().unwrap();
        assert!(changed.available && changed.runs_sessions);
        assert_eq!(changed.changed_at, Some(at(3)));
        assert!(
            devices
                .set_available(&HostId("nope".into()), true, at(4))
                .unwrap()
                .is_none()
        );

        let again = Devices::load(all(), file.clone()).unwrap();
        assert_eq!(run(&again, None), Some(mac.clone()));
        let list = again.list(at(5));
        assert_eq!(list.work_host, Some(mac.clone()));
        assert_eq!(
            list.devices
                .iter()
                .map(|d| (d.id.0.as_str(), d.available))
                .collect::<Vec<_>>(),
            [("phone", true), ("mac", true)]
        );
        assert_eq!(
            again.find(&mac).and_then(DeviceSettings::remote_host),
            Some(RemoteHost {
                host: mac.clone(),
                ssh: "user@mac".into(),
                program: "/opt/claude".into(),
                keys: SshKeys::default(),
            })
        );

        again.set_available(&mac, false, at(6)).unwrap();
        assert!(run(&again, None).is_none());
        // 設定から消した端末の印は読まない。
        let fewer = Devices::load(vec![settings("mac", DeviceKind::Mac, true)], file).unwrap();
        assert_eq!(fewer.list(at(7)).devices.len(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn project_hosts_choose_devices_survive_a_restart_and_fall_back() {
        let dir = std::env::temp_dir().join(format!("deck-work-hosts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("devices.json");
        let all = || {
            let mut mini = settings("mini", DeviceKind::Mac, true);
            mini.mounts = vec![HostId("nas".into())];
            vec![
                settings("phone", DeviceKind::Phone, false),
                settings("mac", DeviceKind::Mac, true),
                mini,
                settings("nas", DeviceKind::Other, true),
            ]
        };
        let load = |all: Vec<DeviceSettings>| {
            Devices::load(all, file.clone())
                .unwrap()
                .serving(HostId("server".into()), Vec::new())
        };
        let deck = ProjectId("deck".into());
        let other = ProjectId("other".into());
        let mac = HostId("mac".into());
        let mini = HostId("mini".into());
        let nas = HostId("nas".into());
        let devices = load(all());
        assert_eq!(
            devices.set_project_hosts(&deck, work(WorkHostChoice::Device(HostId("nope".into())))),
            Err(WorkHostError::UnknownDevice(HostId("nope".into())))
        );
        assert_eq!(
            devices.set_project_hosts(&deck, work(WorkHostChoice::Device(HostId("phone".into())))),
            Err(WorkHostError::NoSessions("phone".into()))
        );
        devices
            .set_project_hosts(&deck, work(WorkHostChoice::Device(mini.clone())))
            .unwrap();
        // 印が下りていれば、決めた端末ではなくサービスの PC で動かす。
        assert_eq!(
            devices.plan(Some(&deck)).unwrap().notes,
            vec![PlanNote::WorkFallback {
                chosen: mini.clone(),
                reason: FallbackReason::NotAvailable,
            }]
        );
        assert_eq!(run(&devices, Some(&deck)), None);
        devices.set_available(&mac, true, at(1)).unwrap();
        devices.set_available(&mini, true, at(2)).unwrap();
        // 決めた企画は決めた端末、決めていない企画は設定で最初の端末。
        assert_eq!(run(&devices, Some(&deck)), Some(mini.clone()));
        assert_eq!(run(&devices, Some(&other)), Some(mac.clone()));
        devices
            .set_project_hosts(&other, work(WorkHostChoice::Service))
            .unwrap();
        assert_eq!(run(&devices, Some(&other)), None);
        // データを nas に置く。mini から nas は見えるので、mini で動かしてフォルダは nas に置く。
        let data = SetProjectHostsRequest {
            work: None,
            data: Some(DataHostChoice::Device(nas.clone())),
        };
        let hosts = devices.set_project_hosts(&deck, data).unwrap();
        assert_eq!(hosts.work, WorkHostChoice::Device(mini.clone()));
        let plan = devices.plan(Some(&deck)).unwrap();
        assert_eq!(
            (plan.run, plan.data),
            (Some(mini.clone()), Some(nas.clone()))
        );

        let again = load(all());
        assert_eq!(
            again.list(at(3)).project_hosts,
            vec![
                ProjectHosts {
                    project: deck.clone(),
                    work: WorkHostChoice::Device(mini.clone()),
                    data: DataHostChoice::Device(nas.clone()),
                },
                ProjectHosts {
                    work: WorkHostChoice::Service,
                    ..ProjectHosts::unset(other.clone())
                },
            ]
        );
        again
            .set_project_hosts(&other, work(WorkHostChoice::Auto))
            .unwrap();
        assert_eq!(again.list(at(4)).project_hosts.len(), 1);

        // 設定から端末が消えても決め方は残す。作業の端末が消えればサービスの PC で動かし、
        // データの端末が消えれば始めない。
        let fewer = load(vec![settings("nas", DeviceKind::Other, true)]);
        assert_eq!(
            fewer.plan(Some(&deck)),
            Err(PlanError::DataUnreachable {
                work: None,
                data: nas.clone(),
            })
        );
        let none = load(vec![settings("mac", DeviceKind::Mac, true)]);
        assert_eq!(
            none.plan(Some(&deck)),
            Err(PlanError::DataMissing(nas.clone()))
        );
        assert_eq!(none.list(at(5)).project_hosts.len(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn room(host: &str, sessions: u32, free_gib: u32) -> deck_api::HostCapacity {
        deck_api::HostCapacity {
            host: HostId(host.into()),
            name: host.into(),
            service: host == "server",
            measured_at: Some(at(1)),
            reachable: true,
            cpu: None,
            disk: Some(deck_api::HostDiskFree {
                mount: "/".into(),
                total_mib: 500 * 1024,
                free_mib: free_gib * 1024,
            }),
            work_sessions: sessions,
            runner: None,
            error: None,
        }
    }

    #[test]
    fn explicit_devices_are_left_out_of_auto_placement_but_can_be_chosen() {
        let mac = HostId("mac".into());
        let server = HostId("server".into());
        // Mac からサービスの PC のフォルダが見えるので、データの PC がサービスでも Mac で動かせる。
        let mut mac_settings = settings("mac", DeviceKind::Mac, true);
        mac_settings.mounts = vec![server.clone()];
        let devices = Devices::in_memory(vec![mac_settings])
            .serving(server.clone(), Vec::new())
            .limiting(BTreeMap::from([(server.clone(), 1)]))
            .keeping_explicit(BTreeSet::from([mac.clone()]));
        let p = ProjectId("p".into());
        devices.set_available(&mac, true, at(1)).unwrap();

        // host を省くと、空いていてもサービスの PC に置く。
        let open = rooms(vec![room("server", 0, 100), room("mac", 0, 100)]);
        assert_eq!(
            devices
                .place(Some(&p), AskedBy::Bot(None), &open, &[])
                .unwrap()
                .run,
            None
        );
        // 前に動かしたホストでも、explicit の端末は選ばない。
        assert_eq!(
            devices
                .place(
                    Some(&p),
                    AskedBy::Bot(None),
                    &open,
                    std::slice::from_ref(&mac)
                )
                .unwrap()
                .run,
            None
        );
        // サービスの PC が埋まっていても、explicit の端末へは逃がさず、わけを添えて断る。
        let full = rooms(vec![room("server", 1, 100), room("mac", 0, 100)]);
        let Err(PlaceError::Refused(refused)) =
            devices.place(Some(&p), AskedBy::Bot(None), &full, &[])
        else {
            panic!("置けてしまった");
        };
        assert!(refused.contains(&(mac.clone(), Refusal::Explicit)));
        // host で選べば置ける。
        let chosen = WorkHostChoice::Device(mac.clone());
        assert_eq!(
            devices
                .place(Some(&p), AskedBy::Bot(Some(&chosen)), &full, &[])
                .unwrap()
                .run,
            Some(mac.clone())
        );
        // 作業の PC が自動でデータの PC だけ決めた企画も、explicit の端末には置かない。
        let q = ProjectId("q".into());
        devices
            .set_project_hosts(
                &q,
                SetProjectHostsRequest {
                    work: None,
                    data: Some(DataHostChoice::Service),
                },
            )
            .unwrap();
        assert_eq!(
            devices
                .place(Some(&q), AskedBy::Bot(None), &open, &[])
                .unwrap()
                .run,
            None
        );
        assert_eq!(devices.list(at(5)).work_host, None);
        // 企画で決めた PC にも置ける。
        devices.set_project_hosts(&p, work(chosen)).unwrap();
        assert_eq!(
            devices
                .place(Some(&p), AskedBy::Bot(None), &full, &[])
                .unwrap()
                .run,
            Some(mac)
        );
    }

    fn rooms(hosts: Vec<deck_api::HostCapacity>) -> HostCapacityList {
        HostCapacityList {
            generated_at: at(1),
            hosts,
            projects: Vec::new(),
        }
    }

    #[test]
    fn places_new_work_on_a_host_with_room_unless_the_project_chose_one() {
        let devices = Devices::in_memory(vec![settings("mac", DeviceKind::Mac, true)])
            .serving(HostId("server".into()), Vec::new())
            .limiting(BTreeMap::from([
                (HostId("server".into()), 2),
                (HostId("mac".into()), 4),
            ]));
        let mac = HostId("mac".into());
        let server = HostId("server".into());
        let p = ProjectId("p".into());
        devices.set_available(&mac, true, at(1)).unwrap();
        let place = |list: &HostCapacityList, host: Option<&WorkHostChoice>, prefer: &[HostId]| {
            devices.place(Some(&p), AskedBy::Bot(host), list, prefer)
        };

        // 空いていれば、これまでどおり印の立った端末を先に選ぶ。
        let both = rooms(vec![room("server", 0, 100), room("mac", 0, 100)]);
        let plan = place(&both, None, &[]).unwrap();
        assert_eq!(
            (plan.run.clone(), plan.data),
            (Some(mac.clone()), Some(mac.clone()))
        );
        // 同じ作業を前に動かしたホストを先に選ぶ。
        assert_eq!(
            place(&both, None, std::slice::from_ref(&server))
                .unwrap()
                .run,
            None
        );
        // ディスクの空きが下限を割る端末には置かない。
        let low = rooms(vec![room("server", 1, 100), room("mac", 0, 5)]);
        assert_eq!(place(&low, None, &[]).unwrap().run, None);
        // どれも置けなければ、ホストごとのわけを返す。
        let full = rooms(vec![room("server", 2, 100), room("mac", 4, 100)]);
        let Err(PlaceError::Refused(refused)) = place(&full, None, &[]) else {
            panic!("置けてしまった");
        };
        let hosts: Vec<_> = refused.iter().map(|(host, _)| host.0.as_str()).collect();
        assert_eq!(hosts, ["mac", "server"]);

        // bot が選んだホストは、空きがあればそこで起こし、なければ断る。
        let service = WorkHostChoice::Service;
        assert_eq!(place(&both, Some(&service), &[]).unwrap().run, None);
        assert!(matches!(
            place(&full, Some(&service), &[]),
            Err(PlaceError::Refused(_))
        ));
        let gone = WorkHostChoice::Device(HostId("nope".into()));
        assert_eq!(
            place(&both, Some(&gone), &[]),
            Err(PlaceError::Unknown(HostId("nope".into())))
        );
        devices.set_available(&mac, false, at(2)).unwrap();
        assert_eq!(
            place(&both, Some(&WorkHostChoice::Device(mac.clone())), &[]),
            Err(PlaceError::NotAvailable(mac.clone()))
        );
        devices.set_available(&mac, true, at(3)).unwrap();

        // 企画でホストを決めていれば、ほかが空いていてもそれに従い、混んでいれば待たせる。
        devices
            .set_project_hosts(&p, work(WorkHostChoice::Service))
            .unwrap();
        assert_eq!(place(&both, None, &[]).unwrap().run, None);
        let Err(PlaceError::Refused(refused)) = place(&full, None, &[]) else {
            panic!("置けてしまった");
        };
        assert_eq!(refused[0].0, server);
        assert!(refused[0].1.passes());
        // 決めた PC のディスクの不足は、これまでどおり作業フォルダの用意に任せる。
        let low = rooms(vec![room("server", 0, 5)]);
        assert_eq!(place(&low, None, &[]).unwrap().run, None);
    }
}
