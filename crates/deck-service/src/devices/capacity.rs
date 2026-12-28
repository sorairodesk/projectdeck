//! ホストごとの空き（`GET /v2/host-capacity`）。
//!
//! サービスの PC と SSH で入れる端末を1つの置き場として扱えるよう、ホストごとに CPU の負荷、作業フォルダの
//! ディスクの空き、self-hosted runner の様子を約1分ごとに測って持っておく。作業用のセッションの数は、
//! 一覧を作るときに Deck の状態から数える。
//!
//! - サービスの PC は、稼働状況（[`HostStatus`]）から取る。
//! - 端末は `ssh <接続先> -- sh -c '<読むだけのスクリプト>'` で読む。Linux と macOS の両方で動く POSIX の
//!   sh で書き、CPU の使用率は Linux（`/proc/stat`）でだけ出す。つながらなかったときは、前に測れた値を
//!   残したまま `reachable: false` とわけを返す。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use deck_agent::{SshKeys, shell_quote, ssh_args_with};
use deck_api::{
    HostCapacity, HostCpuLoad, HostDiskFree, HostId, HostJobKind, HostStatus, RunnerState,
    Timestamp,
};
use deck_sources::{CommandRunner, SystemRunner};

/// 端末を読む SSH を待つ時間（つながらない端末で定期の処理を長く止めない）。
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// 作業を始めてから、測った値（1分ごと、load average は1分の平均）に重さが出るまでと見る秒数。
const RECENT_SECS: i64 = 120;

const KIB_PER_MIB: u64 = 1024;

/// 端末で動かす、読むだけのスクリプト。`{root}` に作業フォルダの置き場所（シェルの引用つき）が入る。
/// 1行に1つ、`名前 値…` の形で出す。`pgrep` の型は `[.]` にして、このスクリプト自身（`sh -c` の引数に
/// 同じ文字が入る）に当たらないようにする。
const PROBE_SCRIPT: &str = r#"echo "cores $(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null)"
if [ -r /proc/loadavg ]; then
  echo "load $(cut -d' ' -f1 /proc/loadavg)"
else
  echo "load $(sysctl -n vm.loadavg 2>/dev/null | tr -d '{}' | awk '{print $1}')"
fi
if [ -r /proc/stat ]; then
  a=$(awk 'NR==1{t=0;for(i=2;i<=NF;i++)t+=$i;print t, $5+$6}' /proc/stat)
  sleep 0.5
  b=$(awk 'NR==1{t=0;for(i=2;i<=NF;i++)t+=$i;print t, $5+$6}' /proc/stat)
  echo "cpu $a $b"
fi
d={root}
while [ ! -e "$d" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
if [ -r /proc/meminfo ]; then awk '/^MemAvailable:/{print "memory", $2}' /proc/meminfo; fi
df -Pk "$d" 2>/dev/null | awk 'NR==2{m=$6;for(i=7;i<=NF;i++)m=m" "$i;print "disk", $2, $4, m}'
if command -v pgrep >/dev/null 2>&1; then
  if pgrep -f 'Runner[.]Worker' >/dev/null 2>&1; then echo "runner busy"
  elif pgrep -f 'Runner[.]Listener' >/dev/null 2>&1; then echo "runner idle"
  else echo "runner off"; fi
fi
"#;

/// 1台を1回読んだ値。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    pub cpu: Option<HostCpuLoad>,
    pub disk: Option<HostDiskFree>,
    /// すぐ使えるメモリ（MiB）。macOS では読まない（`None`）。
    pub free_memory_mib: Option<u32>,
    pub runner: Option<RunnerState>,
}

/// 1台について持っておく値。
#[derive(Debug, Clone, Default)]
struct Held {
    name: Option<String>,
    measured_at: Option<Timestamp>,
    reachable: bool,
    reading: Reading,
    error: Option<String>,
}

/// 測る相手の端末。
#[derive(Debug, Clone)]
pub struct ProbeTarget {
    pub host: HostId,
    pub ssh: String,
    pub keys: SshKeys,
}

/// ホストごとの空きの置き場。[`crate::Devices`] が1つ持つ。
pub struct HostCapacities {
    /// 端末を読むコマンド。ないとき（試験の既定）は端末を読まない。
    runner: Option<Arc<dyn CommandRunner>>,
    ssh_program: String,
    /// サービスの PC の作業フォルダの置き場所。ディスクを選ぶのに使う。
    service_root: Option<PathBuf>,
    /// 端末ごとの作業フォルダの置き場所（設定の `worktree_root`）。ない端末はホームのディスクを読む。
    roots: BTreeMap<HostId, PathBuf>,
    held: Mutex<BTreeMap<HostId, Held>>,
    /// ホストごとの、作業を始めた時刻（[`RECENT_SECS`] より前のものは捨てる）。測った値にまだ出ない
    /// 重さを見込むのに使う。
    starts: Mutex<BTreeMap<HostId, Vec<Timestamp>>>,
}

impl Default for HostCapacities {
    /// 端末は読まない（試験用）。
    fn default() -> Self {
        Self {
            runner: None,
            ssh_program: "ssh".into(),
            service_root: None,
            roots: BTreeMap::new(),
            held: Mutex::new(BTreeMap::new()),
            starts: Mutex::new(BTreeMap::new()),
        }
    }
}

impl HostCapacities {
    /// 端末を `ssh_program` で読み、作業フォルダのディスクを `service_root`（サービスの PC）と
    /// `roots`（端末）で選ぶ。
    pub fn new(
        ssh_program: &Path,
        service_root: Option<PathBuf>,
        roots: BTreeMap<HostId, PathBuf>,
    ) -> Self {
        Self {
            runner: Some(Arc::new(SystemRunner {
                timeout: PROBE_TIMEOUT,
                ..Default::default()
            })),
            ssh_program: ssh_program.display().to_string(),
            service_root,
            roots,
            held: Mutex::new(BTreeMap::new()),
            starts: Mutex::new(BTreeMap::new()),
        }
    }

    /// 端末を読むコマンドを差し替える（試験用）。
    pub fn with_runner(mut self, runner: Arc<dyn CommandRunner>) -> Self {
        self.runner = Some(runner);
        self
    }

    /// まだ一度も測っていない。
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// サービスの PC の稼働状況から、空きを記録する。
    pub fn record_service(&self, now: Timestamp, status: &HostStatus) {
        let reading = service_reading(status, self.service_root.as_deref());
        let mut held = self.lock();
        let entry = held.entry(status.host.clone()).or_default();
        entry.name = status.host_name.clone();
        entry.measured_at = Some(now);
        entry.reachable = true;
        entry.reading = reading;
        entry.error = None;
    }

    /// サービスの PC を測れなかった。
    pub fn record_service_error(&self, host: &HostId, error: String) {
        let mut held = self.lock();
        let entry = held.entry(host.clone()).or_default();
        entry.reachable = false;
        entry.error = Some(error);
    }

    /// 端末を1台読んで記録する。つながらなければ前の値を残す。
    pub fn probe(&self, now: Timestamp, target: &ProbeTarget) {
        let root = self.roots.get(&target.host).cloned().unwrap_or_default();
        let result = self.read_remote(&target.keys, &target.ssh, &root);
        let mut held = self.lock();
        let entry = held.entry(target.host.clone()).or_default();
        match result {
            Ok(reading) => {
                entry.measured_at = Some(now);
                entry.reachable = true;
                entry.reading = reading;
                entry.error = None;
            }
            Err(error) => {
                entry.reachable = false;
                entry.error = Some(error);
            }
        }
    }

    fn read_remote(&self, keys: &SshKeys, ssh: &str, root: &Path) -> Result<Reading, String> {
        let root = if root.as_os_str().is_empty() {
            "\"$HOME\"".to_owned()
        } else {
            let text = root.to_str().ok_or("作業フォルダのパスが UTF-8 でない")?;
            shell_quote(text)
        };
        let script = PROBE_SCRIPT.replace("{root}", &root);
        let command = format!("sh -c {}", shell_quote(&script));
        let args = ssh_args_with(keys, ssh, &command).map_err(|error| error.to_string())?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let runner = self.runner.as_ref().ok_or("端末の空きは測らない設定")?;
        let output = runner
            .run(&self.ssh_program, &args)
            .map_err(|error| format!("{ssh} を読めない: {error}"))?;
        // ssh は、つながらないときに 255 で終わる。
        if output.code == Some(255) {
            return Err(format!(
                "{ssh} に SSH でつながらない: {}",
                output.stderr.trim()
            ));
        }
        let reading = parse_reading(&output.stdout);
        if reading == Reading::default() {
            return Err(format!(
                "{ssh} の値を読めない（終了コード {:?}）: {}",
                output.code,
                output.stderr.trim()
            ));
        }
        Ok(reading)
    }

    /// `host` で作業を始めたことを覚える。
    pub fn note_start(&self, host: &HostId, now: Timestamp) {
        let mut starts = self.starts.lock().unwrap_or_else(PoisonError::into_inner);
        let starts = starts.entry(host.clone()).or_default();
        starts.retain(|at| recent(*at, now));
        starts.push(now);
    }

    /// 始めたばかりで、測った値にまだ重さが出ていない作業の数。
    pub fn starting(&self, host: &HostId, now: Timestamp) -> u32 {
        let starts = self.starts.lock().unwrap_or_else(PoisonError::into_inner);
        let count = starts
            .get(host)
            .map_or(0, |at| at.iter().filter(|at| recent(**at, now)).count());
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// 最後に測った、すぐ使えるメモリ（MiB）。測れていなければ `None`。
    pub fn free_memory(&self, host: &HostId) -> Option<u32> {
        self.lock().get(host)?.reading.free_memory_mib
    }

    /// 持っている値から、ホスト1台の空きを作る。一度も測っていなければ、値なしで返す。
    pub fn capacity(
        &self,
        host: &HostId,
        name: Option<&str>,
        service: bool,
        work_sessions: u32,
    ) -> HostCapacity {
        let held = self.lock().get(host).cloned().unwrap_or_default();
        HostCapacity {
            host: host.clone(),
            name: name
                .map(str::to_owned)
                .or(held.name)
                .unwrap_or_else(|| host.0.clone()),
            service,
            measured_at: held.measured_at,
            reachable: held.reachable,
            cpu: held.reading.cpu,
            disk: held.reading.disk,
            work_sessions,
            runner: held.reading.runner,
            error: held.error,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<HostId, Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn recent(at: Timestamp, now: Timestamp) -> bool {
    (0..RECENT_SECS).contains(&at.secs_until(now))
}

/// サービスの PC の稼働状況から読む。ディスクは作業フォルダを含むもの（マウント先がいちばん長く
/// 当たるもの）、なければ `/`、それもなければ最初のもの。
pub fn service_reading(status: &HostStatus, root: Option<&Path>) -> Reading {
    let disk = root
        .and_then(|root| {
            status
                .disks
                .iter()
                .filter(|disk| root.starts_with(&disk.mount))
                .max_by_key(|disk| disk.mount.len())
        })
        .or_else(|| status.disks.iter().find(|disk| disk.mount == "/"))
        .or_else(|| status.disks.first())
        .map(|disk| HostDiskFree {
            mount: disk.mount.clone(),
            total_mib: disk.total_mib,
            free_mib: disk.total_mib.saturating_sub(disk.used_mib),
        });
    let runners: Vec<bool> = status
        .jobs
        .iter()
        .filter(|job| job.kind == HostJobKind::Ci)
        .map(|job| job.busy)
        .collect();
    let runner = if runners.iter().any(|busy| *busy) {
        RunnerState::Busy
    } else if runners.is_empty() {
        RunnerState::Off
    } else {
        RunnerState::Idle
    };
    Reading {
        cpu: Some(HostCpuLoad {
            cores: status.cpu.cores,
            used_permille: Some(status.cpu.used_permille),
            load_1m_centi: status.cpu.load_1m_centi,
        }),
        disk,
        // Linux 以外では測れず、全体も 0 になる。
        free_memory_mib: (status.memory.total_mib > 0).then(|| {
            status
                .memory
                .total_mib
                .saturating_sub(status.memory.used_mib)
        }),
        runner: Some(runner),
    }
}

/// [`PROBE_SCRIPT`] の出力を読む。読めない行は飛ばす。
pub fn parse_reading(stdout: &str) -> Reading {
    let mut cores = None;
    let mut load = None;
    let mut used = None;
    let mut disk = None;
    let mut memory = None;
    let mut runner = None;
    for line in stdout.lines() {
        let mut words = line.split_whitespace();
        let Some(key) = words.next() else {
            continue;
        };
        match key {
            "cores" => cores = words.next().and_then(|n| n.parse::<u32>().ok()),
            "load" => {
                load = words
                    .next()
                    .and_then(|n| n.parse::<f64>().ok())
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .map(|n| (n * 100.0).round().min(f64::from(u32::MAX)) as u32);
            }
            "cpu" => {
                let numbers: Vec<u64> = words.filter_map(|n| n.parse().ok()).collect();
                if let [total_a, idle_a, total_b, idle_b] = numbers[..] {
                    let total = total_b.saturating_sub(total_a);
                    let idle = idle_b.saturating_sub(idle_a).min(total);
                    used = ((total - idle) * 1000)
                        .checked_div(total)
                        .and_then(|n| u32::try_from(n).ok());
                }
            }
            "memory" => memory = words.next().and_then(|n| n.parse().ok()).map(mib),
            "disk" => {
                let total = words.next().and_then(|n| n.parse::<u64>().ok());
                let free = words.next().and_then(|n| n.parse::<u64>().ok());
                let mount = words.collect::<Vec<_>>().join(" ");
                if let (Some(total), Some(free)) = (total, free)
                    && !mount.is_empty()
                {
                    disk = Some(HostDiskFree {
                        mount,
                        total_mib: mib(total),
                        free_mib: mib(free),
                    });
                }
            }
            "runner" => {
                runner = match words.next() {
                    Some("busy") => Some(RunnerState::Busy),
                    Some("idle") => Some(RunnerState::Idle),
                    Some("off") => Some(RunnerState::Off),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    let cpu = cores.filter(|n| *n > 0).map(|cores| HostCpuLoad {
        cores,
        used_permille: used,
        load_1m_centi: load,
    });
    Reading {
        cpu,
        disk,
        free_memory_mib: memory,
        runner,
    }
}

fn mib(kib: u64) -> u32 {
    u32::try_from(kib / KIB_PER_MIB).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use deck_api::{CpuStatus, DiskStatus, HostJob, MemoryStatus};
    use deck_sources::{CommandOutput, SourceError};

    use super::*;

    const LINUX: &str = "cores 8\nload 1.25\ncpu 1000 800 1200 900\nmemory 8388608\ndisk 488386584 308428800 /home\nrunner idle\n";

    #[test]
    fn reads_a_linux_host() {
        let reading = parse_reading(LINUX);
        assert_eq!(
            reading.cpu,
            Some(HostCpuLoad {
                cores: 8,
                // 200 のうち 100 が idle。
                used_permille: Some(500),
                load_1m_centi: Some(125),
            })
        );
        assert_eq!(
            reading.disk,
            Some(HostDiskFree {
                mount: "/home".into(),
                total_mib: 476_940,
                free_mib: 301_200,
            })
        );
        assert_eq!(reading.free_memory_mib, Some(8 * 1024));
        assert_eq!(reading.runner, Some(RunnerState::Idle));
    }

    #[test]
    fn reads_a_mac_without_cpu_usage_or_runner() {
        let reading =
            parse_reading("cores 10\nload 2.50\ndisk 971350180 400000000 /System/Volumes/Data\n");
        let cpu = reading.cpu.unwrap();
        assert_eq!(
            (cpu.cores, cpu.used_permille, cpu.load_1m_centi),
            (10, None, Some(250))
        );
        assert_eq!(reading.disk.unwrap().mount, "/System/Volumes/Data");
        assert_eq!(reading.runner, None);
    }

    #[test]
    fn mounts_with_spaces_and_broken_lines_are_handled() {
        let reading = parse_reading("cores x\nload -\ndisk 2048 1024 /Volumes/My Disk\ncpu 1 2\n");
        assert_eq!(reading.cpu, None);
        assert_eq!(reading.disk.unwrap().mount, "/Volumes/My Disk");
    }

    struct Fixed(Mutex<Vec<String>>, CommandOutput);

    impl CommandRunner for Fixed {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            Ok(self.1.clone())
        }
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn target() -> ProbeTarget {
        ProbeTarget {
            host: HostId("laptop".into()),
            ssh: "user@laptop".into(),
            keys: SshKeys::default(),
        }
    }

    #[test]
    fn probes_over_ssh_and_keeps_the_last_reading_when_unreachable() {
        let ok = Arc::new(Fixed(
            Mutex::new(Vec::new()),
            CommandOutput {
                code: Some(0),
                stdout: LINUX.into(),
                stderr: String::new(),
            },
        ));
        let roots = BTreeMap::from([(HostId("laptop".into()), PathBuf::from("/srv/work trees"))]);
        let capacities =
            HostCapacities::new(Path::new("/usr/bin/ssh"), None, roots).with_runner(ok.clone());
        assert!(capacities.is_empty());
        capacities.probe(at(100), &target());
        let calls = ok.0.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("/usr/bin/ssh -T -o BatchMode=yes"));
        assert!(calls[0].contains("user@laptop -- PATH="));
        assert!(calls[0].contains("; sh -c "));
        // 作業フォルダの置き場所は引用して渡す。
        assert!(calls[0].contains("/srv/work trees"));
        let first = capacities.capacity(&HostId("laptop".into()), Some("Laptop"), false, 1);
        assert!(first.reachable);
        assert_eq!(first.measured_at, Some(at(100)));
        assert_eq!(first.work_sessions, 1);
        assert_eq!(first.name, "Laptop");

        let down = Arc::new(Fixed(
            Mutex::new(Vec::new()),
            CommandOutput {
                code: Some(255),
                stdout: String::new(),
                stderr: "ssh: connect to host laptop port 22: Connection timed out\n".into(),
            },
        ));
        let capacities = capacities.with_runner(down);
        capacities.probe(at(160), &target());
        let second = capacities.capacity(&HostId("laptop".into()), None, false, 0);
        assert!(!second.reachable);
        assert_eq!(second.measured_at, Some(at(100)));
        assert_eq!(second.cpu, first.cpu);
        assert!(second.error.unwrap().contains("つながらない"));
    }

    fn status(disks: Vec<DiskStatus>, jobs: Vec<HostJob>) -> HostStatus {
        HostStatus {
            generated_at: at(0),
            host: HostId("deck-server".into()),
            host_name: Some("deck-server".into()),
            cpu: CpuStatus {
                cores: 16,
                used_permille: 300,
                deck_permille: 100,
                load_1m_centi: Some(400),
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
            disks,
            jobs,
            live_processes: 0,
            max_live_processes: None,
            note: None,
            claude_usage: None,
            claude_accounts: Vec::new(),
        }
    }

    fn disk(mount: &str, total: u32, used: u32) -> DiskStatus {
        DiskStatus {
            mount: mount.into(),
            total_mib: total,
            used_mib: used,
        }
    }

    fn ci(busy: bool) -> HostJob {
        HostJob {
            kind: HostJobKind::Ci,
            label: "runner".into(),
            busy,
            session: None,
            role: None,
            session_state: None,
            project: None,
            remote_host: None,
            pid: Some(1),
            processes: 1,
            cpu_permille: 0,
            memory_mib: 0,
            gpu_memory_mib: None,
            busiest_command: None,
            started_at: None,
        }
    }

    #[test]
    fn the_service_host_uses_the_disk_of_its_worktrees() {
        let disks = vec![disk("/", 100, 90), disk("/mnt/hdd", 1000, 100)];
        let reading = service_reading(
            &status(disks.clone(), vec![ci(false)]),
            Some(Path::new("/mnt/hdd/worktrees")),
        );
        assert_eq!(reading.disk.unwrap().free_mib, 900);
        assert_eq!(reading.runner, Some(RunnerState::Idle));
        assert_eq!(reading.cpu.unwrap().used_permille, Some(300));

        let reading = service_reading(&status(disks, vec![ci(false), ci(true)]), None);
        assert_eq!(reading.disk.unwrap().mount, "/");
        assert_eq!(reading.runner, Some(RunnerState::Busy));

        let reading = service_reading(&status(vec![], vec![]), None);
        assert_eq!(
            (reading.disk, reading.runner),
            (None, Some(RunnerState::Off))
        );
    }
}
