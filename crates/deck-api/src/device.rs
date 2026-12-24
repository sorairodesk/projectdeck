//! 開発に使う端末と、端末ごとの「開発に使える」の印。
//!
//! 端末はサービスの設定（`devices`）に書く。印は利用者が画面（Mac と iPhone のアプリ、Web）で
//! 切り替え、サービスが保存する。作業用のセッションを動かせる端末（設定に SSH の接続先があるもの）の
//! 印が立っていると、新しい作業用のセッションはその端末で動く。どの端末も使えなければ、今までどおり
//! サービスの PC で動く。
//!
//! 企画ごとに、2つの端末を決められる（[`ProjectHosts`]）。
//!
//! - 作業の PC（[`WorkHostChoice`]）：作業用のセッションの `claude` を動かす PC。決めていない企画は
//!   上の決まりで動く。決めた端末の印が下りているときは、サービスの PC で動かす。
//! - データの PC（[`DataHostChoice`]）：企画の作業フォルダ（worktree）と書類の置き場所（Deck の
//!   Vault）を置く PC。決めていなければ、作業フォルダは `claude` を動かす PC に置く（今までどおり）。
//!   印には関わらない。
//!
//! 2つが違う PC のときは、作業の PC からデータの PC のフォルダが同じパスで見えている（設定の
//! `mounts`）必要がある。見えていなければ、データの PC で `claude` を動かす（[`HostPlan`]）。
//!
//! 携帯（[`DeviceKind::Phone`]）の印は「使っていいよ」の合図になる。立っている間、統括 dot は
//! 利用者に頼まれなくても、承認を待たずに Track の作業用のセッションを始めてよい。dot からも、
//! 印を立ててほしいと判断待ちで頼める。立ててから7日で自動で下りる（[`Device::off_at`]、#865）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{HostId, ProjectId, Timestamp};

/// 端末の種類。画面のアイコンと文言に使う。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Mac,
    Phone,
    Other,
}

/// 開発に使う端末。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Device {
    /// 端末の ID。この端末で動いたセッションの [`crate::AgentSession::host`] と同じ値。
    pub id: HostId,
    /// 画面に出す名前。
    pub name: String,
    pub kind: DeviceKind,
    /// Deck がこの端末で作業用のセッションを動かせる（設定に SSH の接続先がある）。
    pub runs_sessions: bool,
    /// 利用者が立てた「開発に使える」の印。
    pub available: bool,
    /// 印を最後に切り替えた時刻。一度も切り替えていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<Timestamp>,
    /// 印が自動で下りる時刻。携帯の印（「使っていいよ」）が立っている間だけ入る。立て直すと数え直す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_at: Option<Timestamp>,
    /// この端末から同じパスで見える、ほかの PC（サービスの PC か端末）のデータ（設定の `mounts`）。
    pub mounts: Vec<HostId>,
}

impl Device {
    /// `now` に印が立っているか。受け取ってから時間がたち、自動で下りる時刻を過ぎていれば立っていない。
    pub fn is_on(&self, now: Timestamp) -> bool {
        self.available && self.off_at.is_none_or(|at| now < at)
    }
}

/// 端末の一覧（`GET /v2/devices`）。並びは設定の順。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceList {
    pub generated_at: Timestamp,
    pub devices: Vec<Device>,
    /// 今、新しい作業用のセッションを動かす端末。印が立っていて作業用のセッションを動かせる端末のうち、
    /// 設定で最初のもの。ないときは省き、サービスの PC で動かす。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_host: Option<HostId>,
    /// 「使っていいよ」：携帯の印が立っている。立っている間、統括 dot は承認を待たずに作業を始めてよい。
    pub go_ahead: bool,
    /// 端末を決めた企画。何も決めていない（すべて既定の）企画は入らない。並びは企画の ID の順。
    pub project_hosts: Vec<ProjectHosts>,
    /// サービスの PC の ID（設定の `host_id`）。
    pub service_host: HostId,
    /// サービスの PC から同じパスで見える、端末のデータ（設定の `mounts`）。
    pub service_mounts: Vec<HostId>,
}

/// 企画の作業用のセッションを、どの端末で動かすか。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum WorkHostChoice {
    /// 決めない：印が立っていて作業用のセッションを動かせる端末のうち設定で最初のもの、なければ
    /// サービスの PC（[`DeviceList::work_host`]）。
    #[default]
    Auto,
    /// いつもサービスの PC で動かす。
    Service,
    /// この端末で動かす。端末の印が下りている、または設定から消えたときは、サービスの PC で動かす。
    Device(HostId),
}
crate::adjacent::adjacent_deserialize!(WorkHostChoice, content = "data", {
    "auto" => Auto,
    "service" => Service,
    "device" => Device(HostId),
});

/// 企画の作業フォルダと書類の置き場所を、どの PC に置くか。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum DataHostChoice {
    /// 決めない：作業フォルダは `claude` を動かす PC に置く。書類の置き場所はサービスの PC。
    #[default]
    Auto,
    /// サービスの PC（設定の `worktree_root` と `repos`）。
    Service,
    /// この端末（端末の設定の `worktree_root` と `repos`）。SSH の接続先がある端末だけ選べる。
    Device(HostId),
}
crate::adjacent::adjacent_deserialize!(DataHostChoice, content = "data", {
    "auto" => Auto,
    "service" => Service,
    "device" => Device(HostId),
});

/// 1つの企画の、端末の決め方。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectHosts {
    pub project: ProjectId,
    /// 作業用のセッションの `claude` を動かす PC。
    pub work: WorkHostChoice,
    /// 作業フォルダと書類の置き場所を置く PC。
    pub data: DataHostChoice,
}

impl ProjectHosts {
    /// 何も決めていない（すべて既定の）企画の値。
    pub fn unset(project: ProjectId) -> Self {
        Self {
            project,
            work: WorkHostChoice::Auto,
            data: DataHostChoice::Auto,
        }
    }

    pub fn is_unset(&self) -> bool {
        self.work == WorkHostChoice::Auto && self.data == DataHostChoice::Auto
    }
}

/// 企画の端末を決める（`POST /v2/projects/{project}/hosts`）。省いた項目は変えない。値を置き換える
/// だけなので、鍵を持たない。どちらも `auto` にすると決めていない状態に戻す。設定にない端末は `not_found`、
/// SSH の接続先がない端末は `conflict`。データの PC を変えても、今ある作業フォルダは動かさない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetProjectHostsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkHostChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<DataHostChoice>,
}

/// 企画の新しい作業用のセッションを、どこで動かし、どこにフォルダを置くか（[`DeviceList::plan_for`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPlan {
    /// `claude` を動かす端末。サービスの PC なら `None`。
    pub run: Option<HostId>,
    /// 作業フォルダを置く端末。サービスの PC なら `None`。
    pub data: Option<HostId>,
    /// 決めたとおりにならなかったこと。
    pub notes: Vec<PlanNote>,
}

/// 決めたとおりにならなかったこと。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanNote {
    /// 決めた作業の端末が使えないので、サービスの PC で動かす（データの PC が別なら、さらに
    /// [`PlanNote::RunOnData`] が続くことがある）。
    WorkFallback {
        chosen: HostId,
        reason: FallbackReason,
    },
    /// 作業の PC（`None` はサービスの PC）からデータの PC のフォルダが見えないので、データの PC で動かす。
    RunOnData {
        work: Option<HostId>,
        data: Option<HostId>,
    },
}

/// 新しい作業用のセッションを始められないわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// データの PC が設定から消えた、または SSH の接続先がない。
    DataMissing(HostId),
    /// 作業の PC からデータの PC のフォルダが見えず、データの PC の「開発に使える」の印も下りている。
    DataUnreachable { work: Option<HostId>, data: HostId },
}

/// 企画の新しい作業用のセッションが、今どこで動くか（[`DeviceList::pick_work_host_for`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkHostPick {
    /// この端末で動く。
    Device(HostId),
    /// サービスの PC で動く。
    Service,
    /// 決めた端末が使えないので、サービスの PC で動く。
    Fallback {
        chosen: HostId,
        reason: FallbackReason,
    },
}

/// 決めた端末が使えない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    /// 「開発に使える」の印が下りている。
    NotAvailable,
    /// 設定から消えた、または作業用のセッションを動かせない。
    Missing,
}

impl WorkHostPick {
    /// 動かす端末。サービスの PC なら `None`。
    pub fn host(&self) -> Option<&HostId> {
        match self {
            WorkHostPick::Device(host) => Some(host),
            WorkHostPick::Service | WorkHostPick::Fallback { .. } => None,
        }
    }
}

/// 企画の統括 bot（dot）を動かす端末（[`DeviceList::bot_host_for`]）。
///
/// bot は記憶と引き継ぎをサービスの PC のフォルダに置き、Deck の窓口をサービスの PC で読む。なので
/// 「AI を動かす PC」に端末を選び、その端末からサービスの PC のフォルダが同じパスで見える（設定の
/// `mounts` にサービスの PC がある）ときだけ、その端末で動かす。「自動」では今までどおりサービスの PC。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotHost {
    /// サービスの PC で動く。
    Service,
    /// 選んだ端末で動く。
    Device(HostId),
    /// 選んだ端末で動かせないので、サービスの PC で動く。
    Fallback {
        chosen: HostId,
        reason: BotFallbackReason,
    },
}

/// bot を選んだ端末で動かせない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotFallbackReason {
    /// 作業の端末としても使えない。
    Work(FallbackReason),
    /// その端末からサービスの PC のフォルダが見えない。
    ServiceFilesUnseen,
}

impl BotHost {
    /// 動かす端末。サービスの PC なら `None`。
    pub fn host(&self) -> Option<&HostId> {
        match self {
            BotHost::Device(host) => Some(host),
            BotHost::Service | BotHost::Fallback { .. } => None,
        }
    }
}

/// 端末の「開発に使える」の印を切り替える（`POST /v2/devices/{device}/available`）。値を置き換える
/// だけで、同じ要求を何度送っても同じ結果になるので、鍵を持たない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetDeviceAvailableRequest {
    pub available: bool,
}

impl DeviceList {
    /// 新しい作業用のセッションを動かす端末（[`DeviceList::work_host`]）を決める。
    pub fn pick_work_host(devices: &[Device]) -> Option<HostId> {
        devices
            .iter()
            .find(|device| device.available && device.runs_sessions)
            .map(|device| device.id.clone())
    }

    /// 企画ごとの決め方に従って、新しい作業用のセッションを動かす端末を決める。
    pub fn pick_work_host_for(devices: &[Device], choice: &WorkHostChoice) -> WorkHostPick {
        match choice {
            WorkHostChoice::Auto => match Self::pick_work_host(devices) {
                Some(host) => WorkHostPick::Device(host),
                None => WorkHostPick::Service,
            },
            WorkHostChoice::Service => WorkHostPick::Service,
            WorkHostChoice::Device(chosen) => {
                let reason = match devices
                    .iter()
                    .find(|device| &device.id == chosen && device.runs_sessions)
                {
                    Some(device) if device.available => {
                        return WorkHostPick::Device(chosen.clone());
                    }
                    Some(_) => FallbackReason::NotAvailable,
                    None => FallbackReason::Missing,
                };
                WorkHostPick::Fallback {
                    chosen: chosen.clone(),
                    reason,
                }
            }
        }
    }

    /// 企画の端末の決め方。決めていなければ既定。
    pub fn hosts_for(&self, project: &ProjectId) -> ProjectHosts {
        self.project_hosts
            .iter()
            .find(|hosts| &hosts.project == project)
            .cloned()
            .unwrap_or_else(|| ProjectHosts::unset(project.clone()))
    }

    /// 企画の新しい作業用のセッションを、今どこで動かし、どこにフォルダを置くか。
    pub fn plan_for(&self, project: &ProjectId) -> Result<HostPlan, PlanError> {
        let hosts = self.hosts_for(project);
        Self::plan(
            &self.devices,
            &self.service_host,
            &self.service_mounts,
            &hosts.work,
            &hosts.data,
        )
    }

    /// [`DeviceList::plan_for`] の中身。サービスも、一覧を作らずに同じ決まりで決める。
    pub fn plan(
        devices: &[Device],
        service_host: &HostId,
        service_mounts: &[HostId],
        work: &WorkHostChoice,
        data: &DataHostChoice,
    ) -> Result<HostPlan, PlanError> {
        let find = |id: &HostId| devices.iter().find(|device| &device.id == id);
        let data = match data {
            DataHostChoice::Auto => {
                let pick = Self::pick_work_host_for(devices, work);
                let notes = match &pick {
                    WorkHostPick::Fallback { chosen, reason } => vec![PlanNote::WorkFallback {
                        chosen: chosen.clone(),
                        reason: *reason,
                    }],
                    _ => Vec::new(),
                };
                let run = pick.host().cloned();
                return Ok(HostPlan {
                    data: run.clone(),
                    run,
                    notes,
                });
            }
            DataHostChoice::Service => None,
            DataHostChoice::Device(id) => match find(id) {
                Some(device) if device.runs_sessions => Some(id.clone()),
                _ => return Err(PlanError::DataMissing(id.clone())),
            },
        };
        let mut notes = Vec::new();
        let pick = Self::pick_work_host_for(devices, work);
        if let WorkHostPick::Fallback { chosen, reason } = &pick {
            notes.push(PlanNote::WorkFallback {
                chosen: chosen.clone(),
                reason: *reason,
            });
        }
        let run = pick.host().cloned();
        if run == data {
            return Ok(HostPlan { run, data, notes });
        }
        let data_id = data.as_ref().unwrap_or(service_host);
        let mounts = match &run {
            None => service_mounts,
            Some(host) => find(host).map(|d| d.mounts.as_slice()).unwrap_or_default(),
        };
        if mounts.contains(data_id) {
            return Ok(HostPlan { run, data, notes });
        }
        // 作業の PC からフォルダが見えないので、データの PC で動かす。
        if let Some(id) = &data
            && !find(id).is_some_and(|device| device.available)
        {
            return Err(PlanError::DataUnreachable {
                work: run,
                data: id.clone(),
            });
        }
        notes.push(PlanNote::RunOnData {
            work: run,
            data: data.clone(),
        });
        Ok(HostPlan {
            run: data.clone(),
            data,
            notes,
        })
    }

    /// 企画の統括 bot を、今どこで動かすか。
    pub fn bot_host_for(&self, project: &ProjectId) -> BotHost {
        Self::bot_host(
            &self.devices,
            &self.service_host,
            &self.hosts_for(project).work,
        )
    }

    /// [`DeviceList::bot_host_for`] の中身。サービスも、一覧を作らずに同じ決まりで決める。
    pub fn bot_host(devices: &[Device], service_host: &HostId, work: &WorkHostChoice) -> BotHost {
        let WorkHostChoice::Device(chosen) = work else {
            return BotHost::Service;
        };
        match Self::pick_work_host_for(devices, work) {
            WorkHostPick::Device(host) => {
                let sees_service = devices
                    .iter()
                    .find(|device| device.id == host)
                    .is_some_and(|device| device.mounts.contains(service_host));
                if sees_service {
                    BotHost::Device(host)
                } else {
                    BotHost::Fallback {
                        chosen: host,
                        reason: BotFallbackReason::ServiceFilesUnseen,
                    }
                }
            }
            WorkHostPick::Fallback { reason, .. } => BotHost::Fallback {
                chosen: chosen.clone(),
                reason: BotFallbackReason::Work(reason),
            },
            WorkHostPick::Service => BotHost::Service,
        }
    }

    /// 企画の決め方を置き換える。何も決めていなければ一覧から外す。
    pub fn put_project_hosts(&mut self, updated: ProjectHosts) {
        self.project_hosts
            .retain(|hosts| hosts.project != updated.project);
        if !updated.is_unset() {
            self.project_hosts.push(updated);
            self.project_hosts
                .sort_by(|a, b| a.project.0.cmp(&b.project.0));
        }
    }

    /// 「使っていいよ」（[`DeviceList::go_ahead`]）か。携帯のどれかの印が `now` に立っていれば立つ。
    pub fn pick_go_ahead(devices: &[Device], now: Timestamp) -> bool {
        devices
            .iter()
            .any(|device| device.kind == DeviceKind::Phone && device.is_on(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, runs_sessions: bool, available: bool) -> Device {
        Device {
            id: HostId(id.into()),
            name: id.into(),
            kind: DeviceKind::Mac,
            runs_sessions,
            available,
            changed_at: None,
            off_at: None,
            mounts: Vec::new(),
        }
    }

    #[test]
    fn bot_moves_only_to_a_chosen_device_that_sees_the_service_files() {
        let server = HostId("server".into());
        let mut seeing = device("mac", true, true);
        seeing.mounts = vec![server.clone()];
        let devices = [
            seeing,
            device("mini", true, true),
            device("off", true, false),
        ];
        let bot = |work| DeviceList::bot_host(&devices, &server, &work);
        assert_eq!(bot(WorkHostChoice::Auto), BotHost::Service);
        assert_eq!(bot(WorkHostChoice::Service), BotHost::Service);
        assert_eq!(
            bot(WorkHostChoice::Device(HostId("mac".into()))),
            BotHost::Device(HostId("mac".into()))
        );
        assert_eq!(
            bot(WorkHostChoice::Device(HostId("mini".into()))),
            BotHost::Fallback {
                chosen: HostId("mini".into()),
                reason: BotFallbackReason::ServiceFilesUnseen,
            }
        );
        assert_eq!(
            bot(WorkHostChoice::Device(HostId("off".into()))),
            BotHost::Fallback {
                chosen: HostId("off".into()),
                reason: BotFallbackReason::Work(FallbackReason::NotAvailable),
            }
        );
    }

    #[test]
    fn work_host_is_the_first_available_device_that_runs_sessions() {
        let devices = [
            device("phone", false, true),
            device("mac-off", true, false),
            device("mac", true, true),
            device("mac-2", true, true),
        ];
        assert_eq!(
            DeviceList::pick_work_host(&devices),
            Some(HostId("mac".into()))
        );
        assert_eq!(DeviceList::pick_work_host(&devices[..2]), None);
    }

    #[test]
    fn project_choice_picks_its_device_or_falls_back_to_the_service() {
        let devices = [device("mac", true, true), device("mac-off", true, false)];
        let pick = |choice| DeviceList::pick_work_host_for(&devices, &choice);
        assert_eq!(
            pick(WorkHostChoice::Auto),
            WorkHostPick::Device(HostId("mac".into()))
        );
        assert_eq!(pick(WorkHostChoice::Service), WorkHostPick::Service);
        assert_eq!(
            pick(WorkHostChoice::Device(HostId("mac".into()))),
            WorkHostPick::Device(HostId("mac".into()))
        );
        assert_eq!(
            pick(WorkHostChoice::Device(HostId("mac-off".into()))),
            WorkHostPick::Fallback {
                chosen: HostId("mac-off".into()),
                reason: FallbackReason::NotAvailable,
            }
        );
        assert_eq!(
            pick(WorkHostChoice::Device(HostId("gone".into()))),
            WorkHostPick::Fallback {
                chosen: HostId("gone".into()),
                reason: FallbackReason::Missing,
            }
        );
    }

    #[test]
    fn put_project_hosts_replaces_and_drops_unset() {
        let mut list = DeviceList {
            generated_at: Timestamp::from_unix_secs(0).unwrap(),
            devices: vec![device("mac", true, true)],
            work_host: Some(HostId("mac".into())),
            go_ahead: false,
            project_hosts: Vec::new(),
            service_host: HostId("server".into()),
            service_mounts: Vec::new(),
        };
        let project = ProjectId("deck".into());
        let plan = |list: &DeviceList| list.plan_for(&project).map(|plan| plan.run);
        list.put_project_hosts(ProjectHosts {
            work: WorkHostChoice::Service,
            ..ProjectHosts::unset(project.clone())
        });
        assert_eq!(list.hosts_for(&project).work, WorkHostChoice::Service);
        assert_eq!(plan(&list), Ok(None));
        list.put_project_hosts(ProjectHosts::unset(project.clone()));
        assert!(list.project_hosts.is_empty());
        // 決めていない企画は、作業フォルダも mac に置いて mac で動かす。
        assert_eq!(
            list.plan_for(&project),
            Ok(HostPlan {
                run: Some(HostId("mac".into())),
                data: Some(HostId("mac".into())),
                notes: vec![],
            })
        );
        // データをサービスの PC にすると、mac から見えていなければ、サービスの PC で動かす。
        list.put_project_hosts(ProjectHosts {
            data: DataHostChoice::Service,
            ..ProjectHosts::unset(project.clone())
        });
        assert_eq!(
            list.plan_for(&project),
            Ok(HostPlan {
                run: None,
                data: None,
                notes: vec![PlanNote::RunOnData {
                    work: Some(HostId("mac".into())),
                    data: None,
                }],
            })
        );
        list.devices[0].mounts = vec![HostId("server".into())];
        assert_eq!(plan(&list), Ok(Some(HostId("mac".into()))));
    }

    #[test]
    fn data_host_decides_the_folder_and_where_claude_can_run() {
        let server = HostId("server".into());
        let nas = HostId("nas".into());
        let mac = HostId("mac".into());
        let mut nas_device = device("nas", true, false);
        let mut mac_device = device("mac", true, true);
        mac_device.mounts = vec![nas.clone()];
        let devices = [mac_device.clone(), nas_device.clone()];
        let data = DataHostChoice::Device(nas.clone());
        let plan = |devices: &[Device], work: WorkHostChoice| {
            DeviceList::plan(devices, &server, &[], &work, &data)
        };
        // mac は nas のフォルダが見えるので、mac で動かし、フォルダは nas に置く。
        assert_eq!(
            plan(&devices, WorkHostChoice::Device(mac.clone())),
            Ok(HostPlan {
                run: Some(mac.clone()),
                data: Some(nas.clone()),
                notes: vec![],
            })
        );
        // サービスの PC からは見えず、nas の印も下りているので始められない。
        assert_eq!(
            plan(&devices, WorkHostChoice::Service),
            Err(PlanError::DataUnreachable {
                work: None,
                data: nas.clone(),
            })
        );
        // nas の印が立っていれば、nas で動かす。
        nas_device.available = true;
        mac_device.mounts.clear();
        let devices = [mac_device, nas_device];
        assert_eq!(
            plan(&devices, WorkHostChoice::Device(mac.clone())),
            Ok(HostPlan {
                run: Some(nas.clone()),
                data: Some(nas.clone()),
                notes: vec![PlanNote::RunOnData {
                    work: Some(mac),
                    data: Some(nas.clone()),
                }],
            })
        );
        assert_eq!(
            DeviceList::plan(
                &devices,
                &server,
                &[],
                &WorkHostChoice::Auto,
                &DataHostChoice::Device(HostId("gone".into())),
            ),
            Err(PlanError::DataMissing(HostId("gone".into())))
        );
    }

    #[test]
    fn go_ahead_is_the_phone_flag() {
        let mut phone = device("phone", false, false);
        phone.kind = DeviceKind::Phone;
        let mac = device("mac", true, true);
        let at = |secs| Timestamp::from_unix_secs(secs).unwrap();
        assert!(!DeviceList::pick_go_ahead(
            &[phone.clone(), mac.clone()],
            at(0)
        ));
        phone.available = true;
        let mut devices = [phone, mac];
        assert!(DeviceList::pick_go_ahead(&devices, at(99)));
        // 取ってから時間がたって、切る時刻を過ぎた。
        devices[0].off_at = Some(at(100));
        assert!(DeviceList::pick_go_ahead(&devices, at(99)));
        assert!(!DeviceList::pick_go_ahead(&devices, at(100)));
    }
}
