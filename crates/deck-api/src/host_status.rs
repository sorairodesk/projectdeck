//! サービスの PC の稼働状況（`GET /v2/host-status`）。
//!
//! Deck は作業用のセッション・統括 dot・CI を並べて動かすので、PC の負荷が上がりすぎていないかを
//! 画面で見られるようにする。CPU・メモリ・GPU・ディスクの使用量と、Deck が動かしているもの
//! （[`HostJob`]）ごとの使用量を返す。
//!
//! - 「Deck の使用」は、サービスのプロセスとその子孫（`claude` と、そこから動くツールやビルド）と、
//!   CI の runner の子孫の合計。全体からこれを引いた残りが「ほかの使用」になる。
//! - CPU の値は千分率で、使用率は PC 全体（全コア）を 1000 とする。ジョブの CPU は 1 コアを 1000 と
//!   する（4 コアを使い切っていれば 4000）。
//! - メモリとディスクの量は MiB（`u32` に収めるため）。
//! - 量を測れない値（温度、GPU のファンなど）は省く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{HostId, ProjectId, SessionId, SessionRole, SessionState, Timestamp};

/// サービスの PC の稼働状況。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostStatus {
    /// 測った時刻。CPU の使用率は、この直前の短い間の平均。
    pub generated_at: Timestamp,
    /// サービスの PC の ID（設定の `host_id`）。
    pub host: HostId,
    /// PC の名前（ホスト名）。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    pub cpu: CpuStatus,
    pub memory: MemoryStatus,
    /// NVIDIA の GPU。`nvidia-smi` がない PC では空。
    pub gpus: Vec<GpuStatus>,
    /// 中身のあるディスク（同じ装置は1つにまとめる）。並びはマウント先の順。
    pub disks: Vec<DiskStatus>,
    /// Deck が動かしているもの。動いているものを CPU の多い順に並べ、順番待ちのセッションを後ろに置く。
    pub jobs: Vec<HostJob>,
    /// Deck が持つ `claude` のプロセスのうち、いま動いているものの数。
    pub live_processes: u32,
    /// 同時に動かす `claude` のプロセスの上限（設定の `max_live_processes`）。設定がなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_live_processes: Option<u32>,
    /// 測れなかったものの説明（Linux 以外で動かしたときなど）。なければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// CPU。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CpuStatus {
    /// 論理コアの数。
    pub cores: u32,
    /// 全体の使用率（千分率。全コアを使い切って 1000）。
    pub used_permille: u32,
    /// そのうち Deck が使った分（千分率。`used_permille` を超えない）。
    pub deck_permille: u32,
    /// 1分の平均の負荷（load average）の 100 倍。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_1m_centi: Option<u32>,
    /// 温度（℃）。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<u32>,
    /// クロック（MHz、コアの平均）。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_mhz: Option<u32>,
    /// CPU の型番。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// メモリ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryStatus {
    pub total_mib: u32,
    /// 使っている量（全体から、すぐ使える量を引いたもの）。
    pub used_mib: u32,
    /// そのうち Deck のプロセスが使っている量（RSS の合計。`used_mib` を超えない）。
    pub deck_mib: u32,
    pub swap_total_mib: u32,
    pub swap_used_mib: u32,
}

/// GPU 1つ（`nvidia-smi` で読む）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GpuStatus {
    pub index: u32,
    pub name: String,
    pub memory_total_mib: u32,
    pub memory_used_mib: u32,
    /// そのうち Deck のプロセスが使っている量。
    pub deck_memory_mib: u32,
    /// 稼働率（%）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization_percent: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<u32>,
    /// 電力（W）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_w: Option<u32>,
    /// クロック（MHz）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_mhz: Option<u32>,
    /// ファン（%）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fan_percent: Option<u32>,
}

/// ディスク1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiskStatus {
    /// マウント先。
    pub mount: String,
    pub total_mib: u32,
    pub used_mib: u32,
}

/// Deck が動かしているものの種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostJobKind {
    /// deck-service そのもの（子プロセスは含めない）。
    Service,
    /// Deck が動かしている Claude Code のセッション（子孫のプロセスを含む）。
    Session,
    /// GitHub Actions の self-hosted runner（子孫のプロセスを含む）。
    Ci,
    /// サービスが動かしているほかのもの（`gh`、SSH のトンネル、ほかのエージェントの窓口など）。
    Other,
}

/// Deck が動かしているもの1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostJob {
    pub kind: HostJobKind,
    /// 画面に出す名前（セッションの名前、コマンドの名前など）。
    pub label: String,
    /// 処理している（セッションならターンの途中、CI ならジョブを動かしている）。
    pub busy: bool,
    /// セッションのとき、その ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<SessionRole>,
    /// セッションの状態。順番待ち（`queued`）のセッションは、プロセスがなく使用量は 0。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_state: Option<SessionState>,
    /// セッションを紐づけた企画。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// セッションが動く端末。サービスの PC で動くものは省く。端末で動くセッションの使用量は、
    /// サービスの PC の SSH の分だけになる。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<HostId>,
    /// 先頭のプロセスの pid。順番待ちのセッションは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// 子孫を含めたプロセスの数。
    pub processes: u32,
    /// CPU（千分率。1 コアを使い切って 1000）。
    pub cpu_permille: u32,
    /// メモリ（RSS の合計、MiB）。
    pub memory_mib: u32,
    /// GPU のメモリ（MiB）。GPU を使っていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_memory_mib: Option<u32>,
    /// 子孫のうち CPU をいちばん使っているプロセスの名前（`cargo`、`node` など）。先頭のプロセス
    /// 自身のときは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busiest_command: Option<String>,
    /// 先頭のプロセスが始まった時刻。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
}

/// ホストごとの空き（`GET /v2/host-capacity`）。サービスの PC と、SSH で入れる端末（設定の `devices` の
/// `ssh` がある端末）を、サービスが定期的（約1分ごと）に測った値。作業用のセッションをどのホストで
/// 起こすかを、統括 bot と画面が判断するのに使う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostCapacityList {
    /// この一覧を作った時刻（各ホストを測った時刻は [`HostCapacity::measured_at`]）。
    pub generated_at: Timestamp,
    /// サービスの PC を先に、あとは設定の順。
    pub hosts: Vec<HostCapacity>,
    /// 企画ごとに結びつけたホスト（`SetProjectHosts` で決めた作業の PC とデータの PC）。何も決めていない
    /// 企画は入らない。並びは企画の ID の順。
    pub projects: Vec<ProjectHostPool>,
}

/// 1台のホストの空き。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostCapacity {
    /// サービスの PC は設定の `host_id`、端末は devices の id。
    pub host: HostId,
    /// 画面に出す名前。
    pub name: String,
    /// サービスの PC（Deck の頭脳がある PC）。
    pub service: bool,
    /// 最後に測れた時刻。まだ一度も測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_at: Option<Timestamp>,
    /// 直近の測定でつながった。`false` のときの値は、最後に測れたときのもの。
    pub reachable: bool,
    /// CPU。測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<HostCpuLoad>,
    /// 作業フォルダ（worktree）を置くディスク。測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<HostDiskFree>,
    /// このホストで動いている、Deck の作業用のセッションの数（終わったものは数えない）。
    pub work_sessions: u32,
    /// GitHub Actions の self-hosted runner。測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<RunnerState>,
    /// 直近の測定で失敗したわけ（SSH でつながらない、など）。なければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// ホストの CPU の負荷。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostCpuLoad {
    /// 論理コアの数。
    pub cores: u32,
    /// 全体の使用率（千分率。全コアを使い切って 1000）。測れない PC（macOS の端末など）では省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_permille: Option<u32>,
    /// 1分の平均の負荷（load average）の 100 倍。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_1m_centi: Option<u32>,
}

/// 作業フォルダを置くディスクの空き。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostDiskFree {
    /// マウント先。
    pub mount: String,
    pub total_mib: u32,
    /// 空き（ふつうの利用者が使える量）。
    pub free_mib: u32,
}

/// self-hosted runner の様子。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerState {
    /// runner が動いていない（入れていないか、止まっている）。
    Off,
    /// 動いていて、ジョブを待っている。
    Idle,
    /// ジョブを動かしている。
    Busy,
}

/// 企画に結びつけたホスト。2台を1つの置き場として扱う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectHostPool {
    pub project: ProjectId,
    /// 作業の PC とデータの PC（重なりは1つ）。「サービスの PC」を選んだところはサービスの PC の ID、
    /// 「自動」は今の決まりで選ばれるホスト。並びはサービスの PC を先に、あとは設定の順。
    pub hosts: Vec<HostId>,
}

impl HostCapacityList {
    /// ホストを ID で探す。
    pub fn host(&self, id: &HostId) -> Option<&HostCapacity> {
        self.hosts.iter().find(|host| &host.host == id)
    }
}

impl HostStatus {
    /// CPU の「ほかの使用」（千分率）。
    pub fn cpu_others_permille(&self) -> u32 {
        self.cpu
            .used_permille
            .saturating_sub(self.cpu.deck_permille)
    }

    /// 動いているジョブと順番待ちのジョブの数。
    pub fn job_counts(&self) -> (usize, usize) {
        let queued = self
            .jobs
            .iter()
            .filter(|job| job.session_state == Some(SessionState::Queued))
            .count();
        (self.jobs.len() - queued, queued)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(state: Option<SessionState>) -> HostJob {
        HostJob {
            kind: HostJobKind::Session,
            label: "s".into(),
            busy: false,
            session: None,
            role: None,
            session_state: state,
            project: None,
            remote_host: None,
            pid: None,
            processes: 0,
            cpu_permille: 0,
            memory_mib: 0,
            gpu_memory_mib: None,
            busiest_command: None,
            started_at: None,
        }
    }

    #[test]
    fn counts_running_and_queued_jobs() {
        let status = HostStatus {
            generated_at: Timestamp::from_unix_secs(0).unwrap(),
            host: HostId("h".into()),
            host_name: None,
            cpu: CpuStatus {
                cores: 4,
                used_permille: 300,
                deck_permille: 400,
                load_1m_centi: None,
                temperature_c: None,
                frequency_mhz: None,
                model: None,
            },
            memory: MemoryStatus {
                total_mib: 1,
                used_mib: 1,
                deck_mib: 0,
                swap_total_mib: 0,
                swap_used_mib: 0,
            },
            gpus: vec![],
            disks: vec![],
            jobs: vec![
                job(Some(SessionState::Working)),
                job(Some(SessionState::Queued)),
                job(None),
            ],
            live_processes: 1,
            max_live_processes: None,
            note: None,
        };
        assert_eq!(status.job_counts(), (2, 1));
        assert_eq!(status.cpu_others_permille(), 0);
    }
}
