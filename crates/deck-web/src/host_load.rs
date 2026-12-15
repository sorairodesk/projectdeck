//! 稼働状況の画面の値（`GET /v2/host-status`）。棒の長さと、表に出す文をここで作り、
//! 画面（`view::host_load`）は描くだけにする。ブラウザなしで試験できる。

use std::collections::HashMap;

use deck_api::{
    HostCapacityList, HostId, HostJob, HostJobKind, HostStatus, ProjectId, RunnerState,
    SessionRole, SessionState, Timestamp,
};

use crate::route;

/// 使用がこの千分率以上なら、棒を「超過」の色にする。
pub const OVER_PERMILLE: u32 = 900;

/// 棒の1区切り。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Segment {
    /// Deck の使用。
    Deck,
    /// ほかの使用。
    Others,
    /// 誰の分か分けない使用（ディスク、GPU の稼働率、プロセスの数）。
    Used,
}

impl Segment {
    /// 読み上げと、棒にかざしたときに出す短い名前。
    pub fn label(self) -> &'static str {
        match self {
            Segment::Deck => "Deck",
            Segment::Others => "ほか",
            Segment::Used => "使用",
        }
    }

    pub fn class(self) -> &'static str {
        match self {
            Segment::Deck => "load-deck",
            Segment::Others => "load-others",
            Segment::Used => "load-used",
        }
    }
}

/// 横棒。区切りの長さは千分率（合わせて 1000 を超えない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub segments: Vec<(Segment, u32)>,
    /// 使用が [`OVER_PERMILLE`] 以上。
    pub over: bool,
}

impl Bar {
    fn new(segments: Vec<(Segment, u32)>) -> Self {
        let mut left = 1000_u32;
        let segments: Vec<(Segment, u32)> = segments
            .into_iter()
            .map(|(kind, value)| {
                let value = value.min(left);
                left -= value;
                (kind, value)
            })
            .filter(|(_, value)| *value > 0)
            .collect();
        let used: u32 = segments.iter().map(|(_, value)| value).sum();
        Self {
            segments,
            over: used >= OVER_PERMILLE,
        }
    }

    /// 使っている分の千分率。
    pub fn used(&self) -> u32 {
        self.segments.iter().map(|(_, value)| value).sum()
    }

    /// 棒の中身を言葉にしたもの（「Deck 6%・ほか 19%・空き 75%」）。読み上げと、かざしたときに出す（#316）。
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = self
            .segments
            .iter()
            .map(|(segment, permille)| format!("{} {}%", segment.label(), percent(*permille)))
            .collect();
        parts.push(format!("空き {}%", percent(1000 - self.used())));
        if self.over {
            parts.push("9割以上を使用".to_owned());
        }
        parts.join("・")
    }
}

/// 千分率を四捨五入した百分率にする。
fn percent(permille: u32) -> u32 {
    (permille + 5) / 10
}

/// 資源の1行（GPU・CPU・メモリ・ディスク・Claude のプロセス）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceRow {
    pub key: String,
    pub name: String,
    /// 名前の横に小さく出す型番など。
    pub model: Option<String>,
    /// 温度・電力・クロックなど（名前と値）。
    pub facts: Vec<(&'static str, String)>,
    pub bar: Bar,
    /// 下の細い棒（GPU の稼働率など）。
    pub sub_bar: Option<Bar>,
    /// 右に大きく出す値（「空き 12.0」）と、その後ろの小さな値（「/ 64.0 GB」）。
    pub free: (String, String),
    /// 右の2行目（「使用 41%」など）。
    pub side: Option<String>,
}

/// 千分率を割合にする。
fn ratio(part: u64, total: u64) -> u32 {
    part.saturating_mul(1000)
        .checked_div(total)
        .map_or(0, |permille| {
            u32::try_from(permille).unwrap_or(1000).min(1000)
        })
}

/// MiB を GB（小数1桁）の文字にする。
pub fn gb(mib: u32) -> String {
    format!("{:.1}", f64::from(mib) / 1024.0)
}

/// 千分率（1 コア 1000）をコア数（小数1桁）の文字にする。
pub fn cores(permille: u32) -> String {
    format!("{:.1}", f64::from(permille) / 1000.0)
}

/// 経過時間（「45秒」「52分」「1時間40分」「2日3時間」）。
pub fn elapsed(since: Timestamp, now: Timestamp) -> String {
    let secs = since.secs_until(now).max(0);
    match secs {
        s if s < 60 => format!("{s}秒"),
        s if s < 3600 => format!("{}分", s / 60),
        s if s < 86_400 => format!("{}時間{}分", s / 3600, s % 3600 / 60),
        s => format!("{}日{}時間", s / 86_400, s % 86_400 / 3600),
    }
}

/// 時刻を「11:54:44」にする。`offset_secs` は利用者の時間帯の UTC からのずれ。
pub fn clock(at: Timestamp, offset_secs: i64) -> String {
    let secs = (at.unix_secs() + offset_secs).rem_euclid(86_400);
    format!("{}:{:02}:{:02}", secs / 3600, secs % 3600 / 60, secs % 60)
}

/// 資源の行を、GPU・CPU・メモリ・Claude のプロセス・ディスクの順に作る。
pub fn resource_rows(status: &HostStatus) -> Vec<ResourceRow> {
    let mut rows = Vec::new();
    for gpu in &status.gpus {
        let mut facts = Vec::new();
        push_fact(
            &mut facts,
            "温度",
            gpu.temperature_c.map(|t| format!("{t}℃")),
        );
        push_fact(&mut facts, "電力", gpu.power_w.map(|w| format!("{w}W")));
        push_fact(&mut facts, "クロック", gpu.clock_mhz.map(ghz));
        push_fact(
            &mut facts,
            "ファン",
            gpu.fan_percent.map(|f| format!("{f}%")),
        );
        let total = u64::from(gpu.memory_total_mib);
        let deck = u64::from(gpu.deck_memory_mib.min(gpu.memory_used_mib));
        let others = u64::from(gpu.memory_used_mib) - deck;
        rows.push(ResourceRow {
            key: format!("gpu-{}", gpu.index),
            name: format!("GPU {}", gpu.index),
            model: Some(gpu.name.clone()),
            facts,
            bar: Bar::new(vec![
                (Segment::Deck, ratio(deck, total)),
                (Segment::Others, ratio(others, total)),
            ]),
            sub_bar: gpu
                .utilization_percent
                .map(|p| Bar::new(vec![(Segment::Used, p.min(100) * 10)])),
            free: (
                format!(
                    "空き {}",
                    gb(gpu.memory_total_mib.saturating_sub(gpu.memory_used_mib))
                ),
                format!("/ {} GB", gb(gpu.memory_total_mib)),
            ),
            side: gpu.utilization_percent.map(|p| format!("稼働 {p}%")),
        });
    }

    let cpu = &status.cpu;
    let mut facts = Vec::new();
    push_fact(
        &mut facts,
        "温度",
        cpu.temperature_c.map(|t| format!("{t}℃")),
    );
    push_fact(&mut facts, "クロック", cpu.frequency_mhz.map(ghz));
    push_fact(
        &mut facts,
        "負荷",
        cpu.load_1m_centi
            .map(|l| format!("{:.2}", f64::from(l) / 100.0)),
    );
    let free_cores = u64::from(cpu.cores) * u64::from(1000 - cpu.used_permille.min(1000));
    rows.push(ResourceRow {
        key: "cpu".into(),
        name: "CPU".into(),
        model: cpu.model.clone(),
        facts,
        bar: Bar::new(vec![
            (Segment::Deck, cpu.deck_permille),
            (Segment::Others, status.cpu_others_permille()),
        ]),
        sub_bar: None,
        free: (
            format!("空き {:.1}", free_cores as f64 / 1000.0),
            format!("/ {} コア", cpu.cores),
        ),
        side: Some(format!("使用 {}%", percent(cpu.used_permille.min(1000)))),
    });

    let memory = &status.memory;
    let deck = memory.deck_mib.min(memory.used_mib);
    let mut facts = Vec::new();
    if memory.swap_total_mib > 0 {
        facts.push((
            "スワップ",
            format!(
                "{} / {} GB",
                gb(memory.swap_used_mib),
                gb(memory.swap_total_mib)
            ),
        ));
    }
    rows.push(ResourceRow {
        key: "memory".into(),
        name: "メモリ".into(),
        model: None,
        facts,
        bar: Bar::new(vec![
            (
                Segment::Deck,
                ratio(u64::from(deck), u64::from(memory.total_mib)),
            ),
            (
                Segment::Others,
                ratio(
                    u64::from(memory.used_mib - deck),
                    u64::from(memory.total_mib),
                ),
            ),
        ]),
        sub_bar: None,
        free: (
            format!(
                "空き {}",
                gb(memory.total_mib.saturating_sub(memory.used_mib))
            ),
            format!("/ {} GB", gb(memory.total_mib)),
        ),
        // 棒と同じ割合を数字でも出す（#316）。
        side: Some(format!(
            "使用 {}%・Deck {} GB",
            percent(ratio(
                u64::from(memory.used_mib),
                u64::from(memory.total_mib)
            )),
            gb(deck)
        )),
    });

    let (_, queued) = status.job_counts();
    rows.push(ResourceRow {
        key: "claude".into(),
        name: "Claude のプロセス".into(),
        model: None,
        facts: if queued > 0 {
            vec![("順番待ち", queued.to_string())]
        } else {
            Vec::new()
        },
        bar: Bar::new(match status.max_live_processes {
            Some(max) => vec![(
                Segment::Used,
                ratio(u64::from(status.live_processes), u64::from(max)),
            )],
            None => Vec::new(),
        }),
        sub_bar: None,
        free: (
            format!("動作 {}", status.live_processes),
            match status.max_live_processes {
                Some(max) => format!("/ 上限 {max}"),
                // 「上限なし」だけでは何の上限か読めない（#316）。数で止めないことを言う。
                None => "/ 上限なし（数では止めません）".into(),
            },
        ),
        side: None,
    });

    for disk in &status.disks {
        rows.push(ResourceRow {
            key: format!("disk-{}", disk.mount),
            name: "ディスク".into(),
            model: Some(disk.mount.clone()),
            facts: Vec::new(),
            bar: Bar::new(vec![(
                Segment::Used,
                ratio(u64::from(disk.used_mib), u64::from(disk.total_mib)),
            )]),
            sub_bar: None,
            free: (
                format!("空き {}", gb(disk.total_mib.saturating_sub(disk.used_mib))),
                format!("/ {} GB", gb(disk.total_mib)),
            ),
            side: Some(format!(
                "使用 {}%",
                percent(ratio(u64::from(disk.used_mib), u64::from(disk.total_mib)))
            )),
        });
    }
    rows
}

fn push_fact(facts: &mut Vec<(&'static str, String)>, name: &'static str, value: Option<String>) {
    if let Some(value) = value {
        facts.push((name, value));
    }
}

fn ghz(mhz: u32) -> String {
    format!("{:.1}GHz", f64::from(mhz) / 1000.0)
}

/// ジョブの状態の見せ方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Running,
    Waiting,
    Queued,
}

impl JobState {
    pub fn class(self) -> &'static str {
        match self {
            JobState::Running => "job-running",
            JobState::Waiting => "job-waiting",
            JobState::Queued => "job-queued",
        }
    }
}

/// ジョブの表の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    pub key: String,
    pub state: JobState,
    pub state_text: &'static str,
    pub kind_text: &'static str,
    pub label: String,
    /// セッションなら会話の画面への `href`。
    pub href: Option<String>,
    pub project: Option<String>,
    /// 端末で動くセッションの端末。
    pub remote: Option<String>,
    pub cpu: String,
    pub memory: String,
    pub gpu: String,
    pub processes: String,
    pub elapsed: String,
    pub busiest: Option<String>,
    pub pid: String,
}

const DASH: &str = "—";

/// ジョブの表の行。並びはサービスの並び（CPU の多い順、順番待ちは後ろ）のまま。
pub fn job_rows(
    status: &HostStatus,
    project_names: &HashMap<ProjectId, String>,
    now: Timestamp,
) -> Vec<JobRow> {
    status
        .jobs
        .iter()
        .enumerate()
        .map(|(index, job)| job_row(index, job, project_names, now))
        .collect()
}

fn job_row(
    index: usize,
    job: &HostJob,
    project_names: &HashMap<ProjectId, String>,
    now: Timestamp,
) -> JobRow {
    let (state, state_text) = job_state(job);
    let queued = state == JobState::Queued;
    let value = |text: String| if queued { DASH.to_owned() } else { text };
    JobRow {
        key: job
            .session
            .as_ref()
            .map(|s| s.0.clone())
            .or_else(|| job.pid.map(|pid| pid.to_string()))
            .unwrap_or_else(|| index.to_string()),
        state,
        state_text,
        kind_text: kind_text(job),
        label: job.label.clone(),
        href: job.session.as_ref().map(route::session_href),
        project: job.project.as_ref().map(|id| {
            project_names
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.0.clone())
        }),
        remote: job.remote_host.as_ref().map(|host| host.0.clone()),
        cpu: value(cores(job.cpu_permille)),
        memory: value(gb(job.memory_mib)),
        gpu: job
            .gpu_memory_mib
            .map(gb)
            .unwrap_or_else(|| DASH.to_owned()),
        processes: value(job.processes.to_string()),
        elapsed: job
            .started_at
            .map(|at| elapsed(at, now))
            .unwrap_or_else(|| DASH.to_owned()),
        busiest: job.busiest_command.clone(),
        pid: job
            .pid
            .map(|pid| pid.to_string())
            .unwrap_or_else(|| DASH.to_owned()),
    }
}

fn job_state(job: &HostJob) -> (JobState, &'static str) {
    match job.kind {
        HostJobKind::Session => match job.session_state {
            Some(SessionState::Queued) => (JobState::Queued, "順番待ち"),
            Some(SessionState::Working) => (JobState::Running, "実行中"),
            Some(SessionState::WaitingPermission) => (JobState::Waiting, "権限待ち"),
            Some(SessionState::WaitingInput) => (JobState::Waiting, "入力待ち"),
            _ => (JobState::Waiting, "待機"),
        },
        HostJobKind::Ci if job.busy => (JobState::Running, "実行中"),
        HostJobKind::Ci => (JobState::Waiting, "待機"),
        HostJobKind::Service => (JobState::Running, "動作中"),
        HostJobKind::Other if job.cpu_permille > 0 => (JobState::Running, "実行中"),
        HostJobKind::Other => (JobState::Waiting, "待機"),
    }
}

fn kind_text(job: &HostJob) -> &'static str {
    match job.kind {
        HostJobKind::Session => match job.role {
            Some(SessionRole::Work) => "作業",
            Some(SessionRole::Chat) => "会話",
            Some(SessionRole::Coordinator) => "bot",
            None => "セッション",
        },
        HostJobKind::Ci => "CI",
        HostJobKind::Service => "Deck",
        HostJobKind::Other => "そのほか",
    }
}

/// ディスクの空きがこの千分率を割ったら、ホストの行で知らせる。
pub const LOW_DISK_PERMILLE: u32 = 100;

/// ホストごとの空き（`GET /v2/host-capacity`）の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapacityRow {
    pub key: String,
    pub name: String,
    /// サービスの PC。
    pub service: bool,
    /// つながらないときの知らせ（「つながらない・12:30 の値」）。
    pub stale: Option<String>,
    /// CPU（「使用 41%・負荷 7.12・16 コア」）。測れていなければ「—」。
    pub cpu: String,
    /// ディスクの空き（「空き 539.7 / 931.5 GB」）。
    pub disk: String,
    /// ディスクのマウント先。
    pub mount: Option<String>,
    /// ディスクの空きが少ない（[`LOW_DISK_PERMILLE`] 未満）。
    pub low_disk: bool,
    pub work_sessions: u32,
    pub runner: &'static str,
    pub error: Option<String>,
}

/// ホストごとの空きの行。並びはサービスの PC を先に、あとは設定の順（サービスが返した順）。
pub fn capacity_rows(list: &HostCapacityList, offset_secs: i64) -> Vec<CapacityRow> {
    list.hosts
        .iter()
        .map(|host| {
            let cpu = host.cpu.as_ref().map_or_else(
                || "—".to_owned(),
                |cpu| {
                    let mut parts = Vec::new();
                    if let Some(used) = cpu.used_permille {
                        parts.push(format!("使用 {}%", (used + 5) / 10));
                    }
                    if let Some(load) = cpu.load_1m_centi {
                        parts.push(format!("負荷 {:.2}", f64::from(load) / 100.0));
                    }
                    parts.push(format!("{} コア", cpu.cores));
                    parts.join("・")
                },
            );
            let (disk, mount, low_disk) = match &host.disk {
                Some(disk) => (
                    format!("空き {} / {} GB", gb(disk.free_mib), gb(disk.total_mib)),
                    Some(disk.mount.clone()),
                    ratio(u64::from(disk.free_mib), u64::from(disk.total_mib)) < LOW_DISK_PERMILLE,
                ),
                None => ("—".to_owned(), None, false),
            };
            let runner = match host.runner {
                Some(RunnerState::Busy) => "CI 実行中",
                Some(RunnerState::Idle) => "CI 待機",
                Some(RunnerState::Off) => "runner なし",
                None => "—",
            };
            let stale = (!host.reachable).then(|| match host.measured_at {
                Some(at) => format!("つながらない・{} の値", clock(at, offset_secs)),
                None => "まだ測れていない".to_owned(),
            });
            CapacityRow {
                key: host.host.0.clone(),
                name: host.name.clone(),
                service: host.service,
                stale,
                cpu,
                disk,
                mount,
                low_disk,
                work_sessions: host.work_sessions,
                runner,
                error: host.error.clone(),
            }
        })
        .collect()
}

/// 企画ごとの置き場（「Project Deck：deck-server + Laptop」）。企画の名前とホストの名前で書く。
pub fn pool_lines(list: &HostCapacityList, projects: &HashMap<ProjectId, String>) -> Vec<String> {
    let host_name = |id: &HostId| {
        list.host(id)
            .map_or_else(|| id.0.clone(), |host| host.name.clone())
    };
    list.projects
        .iter()
        .map(|pool| {
            let project = projects
                .get(&pool.project)
                .cloned()
                .unwrap_or_else(|| pool.project.0.clone());
            let hosts: Vec<String> = pool.hosts.iter().map(host_name).collect();
            format!("{project}：{}", hosts.join(" + "))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        CpuStatus, DiskStatus, GpuStatus, HostCapacity, HostCpuLoad, HostDiskFree, MemoryStatus,
        ProjectHostPool, SessionId,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn job(kind: HostJobKind) -> HostJob {
        HostJob {
            kind,
            label: "x".into(),
            busy: false,
            session: None,
            role: None,
            session_state: None,
            project: None,
            remote_host: None,
            pid: Some(10),
            processes: 3,
            cpu_permille: 1250,
            memory_mib: 2048,
            gpu_memory_mib: None,
            busiest_command: None,
            started_at: Some(at(1_000)),
        }
    }

    fn status() -> HostStatus {
        HostStatus {
            generated_at: at(10_000),
            host: HostId("deck-server".into()),
            host_name: None,
            cpu: CpuStatus {
                cores: 16,
                used_permille: 950,
                deck_permille: 600,
                load_1m_centi: Some(1234),
                temperature_c: Some(71),
                frequency_mhz: Some(3800),
                model: None,
            },
            memory: MemoryStatus {
                total_mib: 65_536,
                used_mib: 16_384,
                deck_mib: 8_192,
                swap_total_mib: 0,
                swap_used_mib: 0,
            },
            gpus: vec![GpuStatus {
                index: 0,
                name: "RTX".into(),
                memory_total_mib: 16_384,
                memory_used_mib: 4_096,
                deck_memory_mib: 1_024,
                utilization_percent: Some(37),
                temperature_c: Some(43),
                power_w: Some(31),
                clock_mhz: Some(210),
                fan_percent: None,
            }],
            disks: vec![DiskStatus {
                mount: "/".into(),
                total_mib: 1_024_000,
                used_mib: 256_000,
            }],
            jobs: vec![],
            live_processes: 3,
            max_live_processes: Some(4),
            note: None,
            claude_usage: None,
            claude_accounts: Vec::new(),
        }
    }

    #[test]
    fn builds_the_resource_rows_in_order() {
        let rows = resource_rows(&status());
        let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["gpu-0", "cpu", "memory", "claude", "disk-/"]);

        let gpu = &rows[0];
        assert_eq!(
            gpu.facts,
            [
                ("温度", "43℃".to_owned()),
                ("電力", "31W".to_owned()),
                ("クロック", "0.2GHz".to_owned()),
            ]
        );
        assert_eq!(
            gpu.bar.segments,
            [(Segment::Deck, 62), (Segment::Others, 187)]
        );
        assert_eq!(gpu.free, ("空き 12.0".to_owned(), "/ 16.0 GB".to_owned()));
        assert_eq!(
            gpu.sub_bar.as_ref().unwrap().segments,
            [(Segment::Used, 370)]
        );
        assert_eq!(gpu.side.as_deref(), Some("稼働 37%"));

        let cpu = &rows[1];
        assert!(cpu.bar.over);
        assert_eq!(
            cpu.bar.segments,
            [(Segment::Deck, 600), (Segment::Others, 350)]
        );
        assert_eq!(cpu.free, ("空き 0.8".to_owned(), "/ 16 コア".to_owned()));
        assert_eq!(cpu.side.as_deref(), Some("使用 95%"));
        assert_eq!(cpu.facts[2], ("負荷", "12.34".to_owned()));

        let memory = &rows[2];
        assert!(!memory.bar.over);
        assert_eq!(
            memory.bar.segments,
            [(Segment::Deck, 125), (Segment::Others, 125)]
        );
        assert_eq!(memory.free.0, "空き 48.0");
        assert_eq!(memory.side.as_deref(), Some("使用 25%・Deck 8.0 GB"));
        assert_eq!(memory.bar.describe(), "Deck 13%・ほか 13%・空き 75%");

        let claude = &rows[3];
        assert_eq!(claude.bar.segments, [(Segment::Used, 750)]);
        assert_eq!(claude.free, ("動作 3".to_owned(), "/ 上限 4".to_owned()));
    }

    #[test]
    fn bars_never_exceed_the_whole() {
        let bar = Bar::new(vec![(Segment::Deck, 700), (Segment::Others, 700)]);
        assert_eq!(bar.segments, [(Segment::Deck, 700), (Segment::Others, 300)]);
        assert!(bar.over);
        assert_eq!(ratio(5, 0), 0);
        assert_eq!(bar.describe(), "Deck 70%・ほか 30%・空き 0%・9割以上を使用");
        assert_eq!(Bar::new(Vec::new()).describe(), "空き 100%");
    }

    #[test]
    fn job_rows_word_the_state_and_values() {
        let mut status = status();
        let mut session = job(HostJobKind::Session);
        session.session = Some(SessionId("s1".into()));
        session.role = Some(SessionRole::Coordinator);
        session.session_state = Some(SessionState::WaitingPermission);
        session.project = Some(ProjectId("p".into()));
        session.busiest_command = Some("cargo".into());
        let mut queued = job(HostJobKind::Session);
        queued.session = Some(SessionId("s2".into()));
        queued.session_state = Some(SessionState::Queued);
        queued.pid = None;
        queued.started_at = None;
        let mut ci = job(HostJobKind::Ci);
        ci.busy = true;
        ci.gpu_memory_mib = Some(512);
        status.jobs = vec![ci, session, queued];
        let names = HashMap::from([(ProjectId("p".into()), "ProjectDeck".to_owned())]);
        let rows = job_rows(&status, &names, at(1_000 + 6_000));

        assert_eq!((rows[0].state_text, rows[0].kind_text), ("実行中", "CI"));
        assert_eq!(rows[0].gpu, "0.5");
        assert_eq!(rows[0].elapsed, "1時間40分");

        assert_eq!(
            (rows[1].state, rows[1].state_text),
            (JobState::Waiting, "権限待ち")
        );
        assert_eq!(rows[1].kind_text, "bot");
        assert_eq!(rows[1].project.as_deref(), Some("ProjectDeck"));
        assert_eq!(rows[1].href.as_deref(), Some("#/sessions/s1"));
        assert_eq!(
            (rows[1].cpu.as_str(), rows[1].memory.as_str()),
            ("1.2", "2.0")
        );

        assert_eq!(rows[2].state, JobState::Queued);
        assert_eq!(
            (
                rows[2].cpu.as_str(),
                rows[2].pid.as_str(),
                rows[2].elapsed.as_str()
            ),
            ("—", "—", "—")
        );
    }

    #[test]
    fn formats_times() {
        assert_eq!(elapsed(at(0), at(45)), "45秒");
        assert_eq!(elapsed(at(0), at(52 * 60)), "52分");
        assert_eq!(elapsed(at(0), at(2 * 86_400 + 3 * 3600)), "2日3時間");
        assert_eq!(elapsed(at(100), at(0)), "0秒");
        // 2026-12-07T02:54:44Z は日本時間で 11:54:44。
        let t = Timestamp::parse_rfc3339("2026-12-07T02:54:44Z").unwrap();
        assert_eq!(clock(t, 9 * 3600), "11:54:44");
    }

    #[test]
    fn capacity_rows_show_each_host_and_the_project_pools() {
        let host = |id: &str, service: bool| HostCapacity {
            host: HostId(id.into()),
            name: id.to_uppercase(),
            service,
            measured_at: Some(at(3_600)),
            reachable: service,
            cpu: Some(HostCpuLoad {
                cores: 16,
                used_permille: service.then_some(412),
                load_1m_centi: Some(712),
            }),
            disk: Some(HostDiskFree {
                mount: "/".into(),
                total_mib: 10_240,
                free_mib: if service { 5_120 } else { 512 },
            }),
            work_sessions: 2,
            runner: service.then_some(RunnerState::Busy),
            error: (!service).then(|| "つながらない".into()),
        };
        let list = HostCapacityList {
            generated_at: at(3_660),
            hosts: vec![host("deck-server", true), host("laptop", false)],
            projects: vec![ProjectHostPool {
                project: ProjectId("p".into()),
                hosts: vec![HostId("deck-server".into()), HostId("laptop".into())],
            }],
        };
        let rows = capacity_rows(&list, 0);
        assert_eq!(rows[0].cpu, "使用 41%・負荷 7.12・16 コア");
        assert_eq!(rows[0].disk, "空き 5.0 / 10.0 GB");
        assert!(!rows[0].low_disk);
        assert_eq!(
            (rows[0].runner, rows[0].stale.as_deref()),
            ("CI 実行中", None)
        );
        assert_eq!(rows[1].cpu, "負荷 7.12・16 コア");
        assert!(rows[1].low_disk);
        assert_eq!(rows[1].runner, "—");
        assert_eq!(rows[1].stale.as_deref(), Some("つながらない・1:00:00 の値"));
        let names = HashMap::from([(ProjectId("p".into()), "Project Deck".to_owned())]);
        assert_eq!(
            pool_lines(&list, &names),
            ["Project Deck：DECK-SERVER + LAPTOP"]
        );
    }
}
