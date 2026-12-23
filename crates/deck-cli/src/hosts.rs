//! つないでいる機械の空きと、サービスの PC の稼働状況（`hosts`、#267 の続き）。
//!
//! - `hosts`（`list`）：`GET /v2/host-capacity`。サービスの PC と SSH で入れる端末の CPU・作業フォルダの
//!   ディスクの空き・作業用のセッションの数・runner と、企画ごとに結びつけたホスト。サービスが約1分ごとに
//!   測った値。
//! - `hosts status`：`GET /v2/host-status`。サービスの PC の CPU・メモリ・GPU・ディスクと、Deck が動かして
//!   いるものごとの使用量、Claude の5時間の利用枠の今のブロック。呼んだときに測る。
//!
//! 読むだけの口で、ホストの割り当てを変える操作（`SetProjectHosts` など）は画面に任せる。

use deck_api::{
    ClaudeAccountUsage, ClaudeUsage, ClaudeUsageBlock, DeviceRoute, HostCapacity, HostCapacityList,
    HostJob, HostJobKind, HostStatus, RunnerState, SessionState,
};

use crate::board::endpoint;
use crate::http::get_json;
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

pub const HOSTS_USAGE: &str = "deck-cli hosts [list] [--json] [--server <URL>]
    つないでいる機械（サービスの PC と SSH で入れる端末）の空きを出す：CPU、作業フォルダのディスクの
    空き、動いている作業用のセッションの数、runner、企画ごとに結びつけたホスト。値はサービスが約1分
    ごとに測ったもの。

deck-cli hosts status [--jobs <件数>] [--json] [--server <URL>]
    サービスの PC の今の稼働状況を出す：CPU・メモリ・GPU・ディスクの使用量（うち Deck の分）、
    動いている claude の数、Deck が動かしているもの（CPU の多い順に --jobs 件、既定 10）、
    Claude の5時間の利用枠の今のブロック。呼んだときに測る（約0.5秒かかる）。";

/// `hosts status` で並べる、Deck が動かしているものの既定の件数。
pub const HOSTS_DEFAULT_JOBS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostsAction {
    List,
    /// 並べるジョブの件数。
    Status {
        jobs: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostsCommand {
    pub server: Endpoint,
    pub action: HostsAction,
    pub json: bool,
}

pub fn parse_hosts(args: &[String], server: Option<String>) -> Result<HostsCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{HOSTS_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "hosts" {
        return Err(usage("知らないコマンド"));
    }
    let (action, rest) = match rest.first().map(String::as_str) {
        Some(name) if !name.starts_with("--") => (name, &rest[1..]),
        _ => ("list", rest),
    };
    let (rest, json) = args::take_flag(rest, "--json");
    let status = action == "status";
    let mut server = server;
    let mut jobs = None;
    let mut bad = None;
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            "--jobs" if status => match value.parse::<usize>() {
                Ok(count) => jobs = Some(count),
                Err(_) => bad = Some(format!("--jobs は 0 以上の数にする: {value}")),
            },
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    let action = match action {
        "list" => HostsAction::List,
        "status" => HostsAction::Status {
            jobs: jobs.unwrap_or(HOSTS_DEFAULT_JOBS),
        },
        _ => return Err(usage("知らない操作")),
    };
    Ok(HostsCommand {
        server: endpoint(server),
        action,
        json,
    })
}

pub fn fetch_host_capacity(server: &Endpoint) -> Result<HostCapacityList, CliError> {
    get_json(server, DeviceRoute::GetHostCapacity.path())
}

pub fn fetch_host_status(server: &Endpoint) -> Result<HostStatus, CliError> {
    get_json(server, DeviceRoute::GetHostStatus.path())
}

/// 千分率を `23.4%` の形にする。
fn percent(permille: u32) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

/// MiB を読みやすい単位にする（1 GiB 以上は GiB で小数1桁）。
fn size(mib: u32) -> String {
    if mib >= 1024 {
        let tenths = u64::from(mib) * 10 / 1024;
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    } else {
        format!("{mib} MiB")
    }
}

/// 使っている量と全体を `3.2 GiB / 16.0 GiB（20%）` の形にする。
fn used_of(used: u32, total: u32) -> String {
    let share = (u64::from(used) * 100)
        .checked_div(u64::from(total))
        .unwrap_or(0);
    format!("{} / {}（{share}%）", size(used), size(total))
}

fn load(centi: u32) -> String {
    format!("{}.{:02}", centi / 100, centi % 100)
}

fn runner(state: RunnerState) -> &'static str {
    match state {
        RunnerState::Off => "止まっている",
        RunnerState::Idle => "ジョブ待ち",
        RunnerState::Busy => "ジョブ中",
    }
}

fn host_line(host: &HostCapacity, offset_secs: i32) -> Vec<String> {
    let mut head = host.name.clone();
    if !host.host.0.is_empty() && host.name != host.host.0 {
        head.push_str(&format!("（{}）", host.host.0));
    }
    if host.service {
        head.push_str("  サービスの PC");
    }
    if !host.reachable {
        head.push_str("  つながらない");
    }
    let mut lines = vec![head];
    let mut parts = Vec::new();
    if let Some(cpu) = &host.cpu {
        let mut text = format!("CPU {} コア", cpu.cores);
        if let Some(used) = cpu.used_permille {
            text.push_str(&format!(" 使用 {}", percent(used)));
        }
        if let Some(centi) = cpu.load_1m_centi {
            text.push_str(&format!(" 負荷 {}", load(centi)));
        }
        parts.push(text);
    }
    if let Some(disk) = &host.disk {
        parts.push(format!(
            "空き {} / {}（{}）",
            size(disk.free_mib),
            size(disk.total_mib),
            disk.mount
        ));
    }
    parts.push(format!("作業のセッション {}", host.work_sessions));
    if let Some(state) = host.runner {
        parts.push(format!("runner {}", runner(state)));
    }
    lines.push(format!("  {}", parts.join("  ")));
    match host.measured_at {
        Some(at) => lines.push(format!("  測った {}", short(at, offset_secs))),
        None => lines.push("  まだ測れていない".into()),
    }
    if let Some(error) = &host.error {
        lines.push(format!("  測れなかったわけ：{error}"));
    }
    lines
}

/// `hosts` の行。ホストごとの空きと、企画ごとに結びつけたホスト。
pub fn host_capacity_lines(list: &HostCapacityList, offset_secs: i32) -> Vec<String> {
    if list.hosts.is_empty() {
        return vec!["測ったホストはない".into()];
    }
    let mut lines: Vec<String> = list
        .hosts
        .iter()
        .flat_map(|host| host_line(host, offset_secs))
        .collect();
    if !list.projects.is_empty() {
        lines.push("企画ごとのホスト".into());
        for pool in &list.projects {
            let names: Vec<String> = pool
                .hosts
                .iter()
                .map(|id| list.host(id).map_or(id.0.clone(), |h| h.name.clone()))
                .collect();
            lines.push(format!("  {}：{}", pool.project.0, names.join("、")));
        }
    }
    lines
}

fn job_kind(job: &HostJob) -> &'static str {
    match job.kind {
        HostJobKind::Service => "サービス",
        HostJobKind::Session => "セッション",
        HostJobKind::Ci => "CI",
        HostJobKind::Other => "ほか",
    }
}

fn job_line(job: &HostJob) -> String {
    if job.session_state == Some(SessionState::Queued) {
        return format!("  - {} {}  順番待ち", job_kind(job), job.label);
    }
    let mut text = format!(
        "  - {} {}  CPU {}  メモリ {}",
        job_kind(job),
        job.label,
        percent(job.cpu_permille),
        size(job.memory_mib)
    );
    if let Some(gpu) = job.gpu_memory_mib {
        text.push_str(&format!("  GPU {}", size(gpu)));
    }
    if let Some(command) = &job.busiest_command {
        text.push_str(&format!("  （{command}）"));
    }
    if let Some(host) = &job.remote_host {
        text.push_str(&format!("  {} で動く", host.0));
    }
    if job.busy {
        text.push_str("  処理中");
    }
    text
}

/// トークン数を `1.2M`・`34k` の形にする。
fn tokens(count: i64) -> String {
    if count >= 1_000_000 {
        format!("{}.{}M", count / 1_000_000, count % 1_000_000 / 100_000)
    } else if count >= 1_000 {
        format!("{}k", count / 1_000)
    } else {
        count.to_string()
    }
}

/// 100万分の1ドルを `$1.23` の形にする。
fn dollars(micro: i64) -> String {
    let cents = micro / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn usage_lines(usage: &ClaudeUsage, offset_secs: i32) -> Vec<String> {
    block_lines(
        "Claude の利用枠",
        usage.current.as_ref(),
        usage.largest_finished_tokens,
        offset_secs,
        BlockText {
            idle: "直近の5時間は使っていない",
            projected_cost: false,
        },
    )
}

/// アカウントごとの利用枠の行（#646）。枠はアカウントごとに別なので、1つずつ出す。
fn account_lines(account: &ClaudeAccountUsage, offset_secs: i32) -> Vec<String> {
    let name = account.account.as_deref().unwrap_or("既定のログイン");
    let head = format!("Claude の利用枠（{name}）");
    if account.no_records {
        return vec![format!("{head}：この PC では使っていない")];
    }
    let mut lines = block_lines(
        &head,
        account.current.as_ref(),
        account.largest_finished_tokens,
        offset_secs,
        BlockText {
            idle: "いまのブロックはない",
            projected_cost: true,
        },
    );
    if account.current.is_none()
        && let Some(last) = account.last_used_at
    {
        lines[0].push_str(&format!("（最後は {}）", short(last, offset_secs)));
    }
    lines
}

/// 利用枠の行の言い方。アカウントを書いていないときの行は、今までの言い方のまま（見込みの金額を足さない）。
struct BlockText {
    /// いまのブロックがないときの言い方。
    idle: &'static str,
    /// 終わりまでの見込みに、金額の目安を添えるか。
    projected_cost: bool,
}

fn block_lines(
    head: &str,
    current: Option<&ClaudeUsageBlock>,
    largest: Option<i64>,
    offset_secs: i32,
    text: BlockText,
) -> Vec<String> {
    let Some(block) = current else {
        return vec![format!("{head}：{}", text.idle)];
    };
    let show_cost = text.projected_cost;
    let mut text = format!(
        "{head}：{} 〜 {} のブロックで {}（{} 回、目安 {}）",
        short(block.started_at, offset_secs),
        short(block.ends_at, offset_secs),
        tokens(block.tokens.total()),
        block.requests,
        dollars(block.cost_micro_usd)
    );
    if let Some(largest) = largest {
        text.push_str(&format!(
            "。これまでで最も多いブロックは {}",
            tokens(largest)
        ));
    }
    let mut lines = vec![text];
    if let Some(projected) = block.projected_tokens {
        let cost = block
            .projected_cost_micro_usd
            .filter(|_| show_cost)
            .map(|micro| format!("（目安 {}）", dollars(micro)))
            .unwrap_or_default();
        lines.push(format!(
            "  今の速さなら終わりまでに {}{cost}",
            tokens(projected)
        ));
    }
    lines
}

/// `hosts status` の行。
pub fn host_status_lines(status: &HostStatus, jobs: usize, offset_secs: i32) -> Vec<String> {
    let mut head = status
        .host_name
        .clone()
        .unwrap_or_else(|| status.host.0.clone());
    if !status.host.0.is_empty() && head != status.host.0 {
        head.push_str(&format!("（{}）", status.host.0));
    }
    let mut lines = vec![format!(
        "{head}  測った {}",
        short(status.generated_at, offset_secs)
    )];
    let cpu = &status.cpu;
    let mut cpu_line = format!(
        "CPU {} コア  使用 {}（Deck {}、ほか {}）",
        cpu.cores,
        percent(cpu.used_permille),
        percent(cpu.deck_permille),
        percent(status.cpu_others_permille())
    );
    if let Some(centi) = cpu.load_1m_centi {
        cpu_line.push_str(&format!("  負荷 {}", load(centi)));
    }
    if let Some(temp) = cpu.temperature_c {
        cpu_line.push_str(&format!("  {temp}℃"));
    }
    lines.push(cpu_line);
    let memory = &status.memory;
    let mut memory_line = format!(
        "メモリ {}（Deck {}）",
        used_of(memory.used_mib, memory.total_mib),
        size(memory.deck_mib)
    );
    if memory.swap_total_mib > 0 {
        memory_line.push_str(&format!(
            "  スワップ {}",
            used_of(memory.swap_used_mib, memory.swap_total_mib)
        ));
    }
    lines.push(memory_line);
    for gpu in &status.gpus {
        let mut text = format!(
            "GPU {} {}  メモリ {}（Deck {}）",
            gpu.index,
            gpu.name,
            used_of(gpu.memory_used_mib, gpu.memory_total_mib),
            size(gpu.deck_memory_mib)
        );
        if let Some(util) = gpu.utilization_percent {
            text.push_str(&format!("  稼働 {util}%"));
        }
        if let Some(temp) = gpu.temperature_c {
            text.push_str(&format!("  {temp}℃"));
        }
        lines.push(text);
    }
    for disk in &status.disks {
        lines.push(format!(
            "ディスク {}  {}",
            disk.mount,
            used_of(disk.used_mib, disk.total_mib)
        ));
    }
    lines.push(match status.max_live_processes {
        Some(max) => format!("動いている claude {} / 上限 {max}", status.live_processes),
        None => format!("動いている claude {}", status.live_processes),
    });
    let (running, queued) = status.job_counts();
    lines.push(format!(
        "Deck が動かしているもの {running} 件、順番待ち {queued} 件"
    ));
    lines.extend(status.jobs.iter().take(jobs).map(job_line));
    if status.jobs.len() > jobs {
        lines.push(format!(
            "  ほか {} 件（--jobs で増やす）",
            status.jobs.len() - jobs
        ));
    }
    if status.claude_accounts.is_empty() {
        if let Some(usage) = &status.claude_usage {
            lines.extend(usage_lines(usage, offset_secs));
        }
    } else {
        for account in &status.claude_accounts {
            lines.extend(account_lines(account, offset_secs));
        }
    }
    if let Some(note) = &status.note {
        lines.push(format!("測れなかったもの：{note}"));
    }
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::{
        ClaudeTokens, CpuStatus, DiskStatus, HostCpuLoad, HostDiskFree, HostId, MemoryStatus,
        ProjectHostPool, ProjectId, Timestamp,
    };

    use super::*;

    const JST: i32 = 9 * 3600;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    /// 2026-12-14 の日本時間 `h:m`。
    fn jst(h: i64, m: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_797_174_000 + h * 3600 + m * 60).unwrap()
    }

    #[test]
    fn parse_reads_each_action() {
        let parse = |line: &str| parse_hosts(&words(line), None);
        assert_eq!(parse("hosts").unwrap().action, HostsAction::List);
        assert!(parse("hosts --json").unwrap().json);
        assert_eq!(
            parse("hosts status").unwrap().action,
            HostsAction::Status {
                jobs: HOSTS_DEFAULT_JOBS
            }
        );
        assert_eq!(
            parse("hosts status --jobs 3 --json").unwrap().action,
            HostsAction::Status { jobs: 3 }
        );
        let err = |line: &str| match parse(line) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err("hosts list --jobs 3").contains("知らない指定 --jobs"));
        assert!(err("hosts status --jobs x").contains("--jobs は 0 以上"));
        assert!(err("hosts free").contains("知らない操作"));
    }

    #[test]
    fn capacity_lines_show_each_host_and_pool() {
        let list = HostCapacityList {
            generated_at: jst(14, 30),
            hosts: vec![
                HostCapacity {
                    host: HostId("thinkpad".into()),
                    name: "thinkpad-server".into(),
                    service: true,
                    measured_at: Some(jst(14, 29)),
                    reachable: true,
                    cpu: Some(HostCpuLoad {
                        cores: 8,
                        used_permille: Some(234),
                        load_1m_centi: Some(120),
                    }),
                    disk: Some(HostDiskFree {
                        mount: "/".into(),
                        total_mib: 512_000,
                        free_mib: 204_800,
                    }),
                    work_sessions: 2,
                    runner: Some(RunnerState::Idle),
                    error: None,
                },
                HostCapacity {
                    host: HostId("mac".into()),
                    name: "mac".into(),
                    service: false,
                    measured_at: None,
                    reachable: false,
                    cpu: None,
                    disk: None,
                    work_sessions: 0,
                    runner: None,
                    error: Some("SSH でつながらない".into()),
                },
            ],
            projects: vec![ProjectHostPool {
                project: ProjectId("deck".into()),
                hosts: vec![HostId("thinkpad".into()), HostId("gone".into())],
            }],
        };
        assert_eq!(
            host_capacity_lines(&list, JST),
            [
                "thinkpad-server（thinkpad）  サービスの PC",
                "  CPU 8 コア 使用 23.4% 負荷 1.20  空き 200.0 GiB / 500.0 GiB（/）  作業のセッション 2  runner ジョブ待ち",
                "  測った 12/14 14:29",
                "mac  つながらない",
                "  作業のセッション 0",
                "  まだ測れていない",
                "  測れなかったわけ：SSH でつながらない",
                "企画ごとのホスト",
                "  deck：thinkpad-server、gone",
            ]
        );
        let empty = HostCapacityList {
            generated_at: jst(0, 0),
            hosts: Vec::new(),
            projects: Vec::new(),
        };
        assert_eq!(host_capacity_lines(&empty, JST), ["測ったホストはない"]);
    }

    fn job(label: &str, cpu: u32, state: Option<SessionState>) -> HostJob {
        HostJob {
            kind: HostJobKind::Session,
            label: label.into(),
            busy: cpu > 0,
            session: None,
            role: None,
            session_state: state,
            project: None,
            remote_host: None,
            pid: None,
            processes: 1,
            cpu_permille: cpu,
            memory_mib: 2048,
            gpu_memory_mib: None,
            busiest_command: (cpu > 0).then(|| "cargo".into()),
            started_at: None,
        }
    }

    #[test]
    fn status_lines_show_usage_jobs_and_claude_block() {
        let status = HostStatus {
            generated_at: jst(14, 30),
            host: HostId("thinkpad".into()),
            host_name: Some("thinkpad-server".into()),
            cpu: CpuStatus {
                cores: 8,
                used_permille: 500,
                deck_permille: 300,
                load_1m_centi: Some(305),
                temperature_c: Some(61),
                frequency_mhz: None,
                model: None,
            },
            memory: MemoryStatus {
                total_mib: 16_384,
                used_mib: 8_192,
                deck_mib: 4_096,
                swap_total_mib: 0,
                swap_used_mib: 0,
            },
            gpus: Vec::new(),
            disks: vec![DiskStatus {
                mount: "/".into(),
                total_mib: 1024,
                used_mib: 512,
            }],
            jobs: vec![
                job("W2", 1500, Some(SessionState::Working)),
                job("A", 0, Some(SessionState::Working)),
                job("B", 0, Some(SessionState::Queued)),
            ],
            live_processes: 2,
            max_live_processes: Some(6),
            note: None,
            claude_usage: Some(ClaudeUsage {
                counted_since: jst(0, 0),
                current: Some(ClaudeUsageBlock {
                    started_at: jst(14, 0),
                    ends_at: jst(19, 0),
                    first_used_at: jst(14, 5),
                    last_used_at: jst(14, 29),
                    tokens: ClaudeTokens {
                        input: 1_000,
                        output: 200_000,
                        cache_creation: 0,
                        cache_read: 1_000_000,
                    },
                    requests: 42,
                    models: Vec::new(),
                    tokens_per_minute: None,
                    projected_tokens: Some(9_000_000),
                    cost_micro_usd: 1_234_567,
                    // アカウントを書いていなければ、見込みの金額は今までどおり出さない。
                    projected_cost_micro_usd: Some(9_870_000),
                    unpriced_requests: 0,
                    breakdown: None,
                }),
                finished: Vec::new(),
                largest_finished_tokens: Some(30_000_000),
                range: Default::default(),
            }),
            claude_accounts: Vec::new(),
        };
        assert_eq!(
            host_status_lines(&status, 2, JST),
            [
                "thinkpad-server（thinkpad）  測った 12/14 14:30",
                "CPU 8 コア  使用 50.0%（Deck 30.0%、ほか 20.0%）  負荷 3.05  61℃",
                "メモリ 8.0 GiB / 16.0 GiB（50%）（Deck 4.0 GiB）",
                "ディスク /  512 MiB / 1.0 GiB（50%）",
                "動いている claude 2 / 上限 6",
                "Deck が動かしているもの 2 件、順番待ち 1 件",
                "  - セッション W2  CPU 150.0%  メモリ 2.0 GiB  （cargo）  処理中",
                "  - セッション A  CPU 0.0%  メモリ 2.0 GiB",
                "  ほか 1 件（--jobs で増やす）",
                "Claude の利用枠：12/14 14:00 〜 12/14 19:00 のブロックで 1.2M（42 回、目安 $1.23）。これまでで最も多いブロックは 30.0M",
                "  今の速さなら終わりまでに 9.0M",
            ]
        );
        assert_eq!(
            job_line(&job("B", 0, Some(SessionState::Queued))),
            "  - セッション B  順番待ち"
        );

        // アカウントを書いていれば、利用枠はアカウントごとに分けて出す（#646）。
        let mut status = status;
        let current = status.claude_usage.as_ref().unwrap().current.clone();
        status.claude_accounts = vec![
            ClaudeAccountUsage {
                account: None,
                no_records: false,
                current,
                largest_finished_tokens: Some(30_000_000),
                last_used_at: Some(jst(14, 29)),
            },
            ClaudeAccountUsage {
                account: Some("lab".into()),
                no_records: false,
                current: None,
                largest_finished_tokens: None,
                last_used_at: Some(jst(9, 5)),
            },
            ClaudeAccountUsage {
                account: Some("work".into()),
                no_records: true,
                current: None,
                largest_finished_tokens: None,
                last_used_at: None,
            },
        ];
        let lines = host_status_lines(&status, 2, JST);
        assert_eq!(
            lines[lines.len() - 4..],
            [
                "Claude の利用枠（既定のログイン）：12/14 14:00 〜 12/14 19:00 のブロックで 1.2M（42 回、目安 $1.23）。これまでで最も多いブロックは 30.0M",
                "  今の速さなら終わりまでに 9.0M（目安 $9.87）",
                "Claude の利用枠（lab）：いまのブロックはない（最後は 12/14 09:05）",
                "Claude の利用枠（work）：この PC では使っていない",
            ]
        );
    }
}
