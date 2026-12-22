//! #773：実プロセスを起動して、停止の証拠が「プロセスグループの全員（子孫を含む）の終了」まで確かめることの確認。
//! 直接の子の終了だけでは証拠にならない。

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, BotStopRequest, ClaudeRuntime, LaunchSpec, ProcessCliLauncher, StartedSession,
    StopOp, StopPort, StopResult, scope_digest,
};
use deck_api::*;

fn work_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deck-stop-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `body` を動かす偽の `claude`。版の問い合わせ（`--version`）には答えて終わる。
fn fake_cli(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("claude");
    std::fs::write(
        &path,
        format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.0.0 (Claude Code)'; exit 0; fi\n{body}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    // 書いた直後の ETXTBSY を避けるため、動かせるまで待つ。
    for _ in 0..200 {
        match std::process::Command::new(&path).arg("--version").output() {
            Ok(_) => return path,
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    panic!("動かせない");
}

struct Started {
    runtime: ClaudeRuntime,
    port: StopPort,
    started: StartedSession,
    registered: deck_agent::Registered,
    digest: String,
}

fn start(dir: &Path, body: &str) -> Started {
    let program = fake_cli(dir, body);
    let launcher = ProcessCliLauncher::default().with_program(program);
    let port = StopPort::new(1);
    let mut runtime = ClaudeRuntime::new(launcher, HostId("test".into()))
        .with_stop_port(port.clone())
        .with_close_grace(Duration::from_secs(5));
    let mut spec = LaunchSpec::work(dir);
    spec.session_id = Some(SessionId("exec-1".into()));
    let started = runtime.start(spec).unwrap();
    let registered = port.registered().pop().unwrap().0;
    let digest = scope_digest(&[&dir.to_string_lossy(), "exec-1"]);
    Started {
        runtime,
        port,
        started,
        registered,
        digest,
    }
}

fn request(s: &Started, op: StopOp) -> BotStopRequest {
    BotStopRequest {
        request_id: "r1".into(),
        stop_generation: 1,
        execution_id: s.registered.execution_id.clone(),
        execution_generation: s.registered.execution_generation,
        service_boot: s.registered.service_boot,
        scope_digest: s.digest.clone(),
        op,
    }
}

fn alive(pid: u32) -> bool {
    // ゾンビ（回収待ち）は動いているとは言わない。
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with('Z'),
        Err(_) => false,
    }
}

fn read_pid(file: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(file)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "子孫の PID が書かれない");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 実行ごとの cgroup がないと、子孫は同じプロセスの子を全体で数える。別の試験の子孫と混ざらないよう、1つずつ走らせる。
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|p| p.into_inner())
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(20)
}

/// 子が自分で終わっても、残った子孫が動いている間は「書込み能力なし」の証拠にならない。
/// 直接の子を回収したあとは、グループの番号が使い回され得るので、終了の要求は子孫に何も送らず、「確かめられない」と
/// 答える（実行ごとの cgroup があれば、中の全員を止められる）。子孫が終われば、終了を観測できる。
#[test]
fn a_direct_child_exit_alone_is_not_proof_and_leftovers_are_only_counted() {
    let _serial = serial();
    let dir = work_dir("descendant");
    let pidfile = dir.join("grandchild.pid");
    // 子は、背景に子孫（sleep）を残して、自分は先に終わる。
    let body = format!("sleep 300 &\necho $! > '{}'\nexit 0", pidfile.display());
    let mut s = start(&dir, &body);
    let grandchild = read_pid(&pidfile);
    // 直接の子の終了を待つ（回収は監督者の観測で行う）。
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(grandchild));

    let check = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert_ne!(check.result, StopResult::ExitedAndReaped, "{check:?}");
    assert!(
        !check.proves_no_write(),
        "子孫が残っているのに証拠になった: {check:?}"
    );
    assert!(alive(grandchild));

    let done = s
        .port
        .request(request(&s, StopOp::Terminate), soon())
        .unwrap();
    assert_eq!(done.result, StopResult::Unknown, "{done:?}");
    assert!(!done.exit_observed() && done.unknown_reason.is_some());
    assert!(alive(grandchild), "使い回され得る番号に送っている");

    std::process::Command::new("kill")
        .args(["-9", &grandchild.to_string()])
        .status()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(grandchild) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert_eq!(after.result, StopResult::ExitedAndReaped, "{after:?}");
    assert_eq!(after.process_group, Some(s.started.pid));
    // 実行ごとの cgroup を持たない配備では、終了を観測しても、書込み可能な引き渡しの証拠にはしない。
    assert!(after.supervision_unverified() && !after.proves_no_write());
    let _ = s.runtime.close(&SessionId("exec-1".into()));
}

/// 動いている子と孫を、終了の要求で止め、全員の消滅を確かめてから証拠にする。
#[test]
fn terminate_kills_the_whole_process_group_before_it_is_proof() {
    let _serial = serial();
    let dir = work_dir("whole-group");
    let pidfile = dir.join("grandchild.pid");
    let body = format!(
        "sleep 300 &\necho $! > '{}'\nwhile true; do sleep 1; done",
        pidfile.display()
    );
    let mut s = start(&dir, &body);
    let grandchild = read_pid(&pidfile);
    assert!(alive(grandchild) && alive(s.started.pid));

    // 動いている間は証拠にならない。
    let check = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(!check.proves_no_write());

    let done = s
        .port
        .request(request(&s, StopOp::Terminate), soon())
        .unwrap();
    assert!(done.exit_observed(), "{done:?}");
    assert!(!alive(grandchild) && !alive(s.started.pid));
    let _ = s.runtime.close(&SessionId("exec-1".into()));
}

/// セッションを閉じるときも、子孫を止めて全員の消滅を確かめた実行だけ、登録を外して証明を残す。
/// 外したあとの確認は、その証明で答える（ライブ一覧から消えたことでは確定しない）。
#[test]
fn closing_a_session_keeps_the_proof_of_exit_for_later_checks() {
    let _serial = serial();
    let dir = work_dir("close");
    let pidfile = dir.join("grandchild.pid");
    let body = format!(
        "sleep 300 &\necho $! > '{}'\nwhile true; do sleep 1; done",
        pidfile.display()
    );
    let mut s = start(&dir, &body);
    let grandchild = read_pid(&pidfile);
    s.runtime.close(&SessionId("exec-1".into())).unwrap();
    assert!(!alive(grandchild) && !alive(s.started.pid));
    assert!(s.port.registered().is_empty());
    let later = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(later.exit_observed(), "{later:?}");
    assert_eq!(later.process_group, Some(s.started.pid));
    // 別の世代・区画では答えない。
    let mut other = request(&s, StopOp::CapabilityCheck);
    other.execution_generation += 1;
    assert!(s.port.request(other, soon()).is_err());
}

/// 停止状態で起こした子は、開始を許可するまで実行役のプログラムを動かさない。許可すると動く。
#[test]
fn a_held_child_runs_nothing_until_released() {
    let _serial = serial();
    use deck_agent::{CliLauncher, CliWriter};
    let dir = work_dir("held");
    let marker = dir.join("ran");
    let program = fake_cli(&dir, &format!("touch {}\nsleep 30", marker.display()));
    let launcher = ProcessCliLauncher::default().with_program(program);
    let mut child = launcher.launch_held(&spec_for(&dir)).unwrap();
    // 止まっているので、プログラムはまだ動いていない。グループの頭として OS が見ている。
    std::thread::sleep(Duration::from_millis(300));
    assert!(!marker.exists(), "許可の前に実行役が動いた");
    assert_eq!(child.stdin.process_group(), Some(child.pid));
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.pid)).unwrap();
    assert!(
        stat.rsplit(')')
            .next()
            .unwrap()
            .trim_start()
            .starts_with('T'),
        "{stat}"
    );
    child.stdin.release().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(marker.exists(), "許可のあとに動かない");
    let _ = child.stdin.kill_group();
    let _ = child.stdin.wait();
}

/// 止めたまま捨てる（許可しない）なら、グループごと回収でき、プログラムは一度も動かない。
#[test]
fn a_held_child_that_is_never_released_never_runs_and_is_reaped() {
    let _serial = serial();
    use deck_agent::{CliLauncher, CliWriter};
    let dir = work_dir("held-drop");
    let marker = dir.join("ran");
    let program = fake_cli(&dir, &format!("touch {}", marker.display()));
    let launcher = ProcessCliLauncher::default().with_program(program);
    let mut child = launcher.launch_held(&spec_for(&dir)).unwrap();
    child.stdin.kill_group().unwrap();
    child.stdin.wait().unwrap();
    // プロセス全体で数えるので、同じ試験プロセスの別の試験の一時的な子が消えるまで待つ。
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.stdin.group_empty() != Some(true) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(child.stdin.group_empty(), Some(true));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!marker.exists());
}

/// 見つからない実行役は、停止状態の起動でも、これまでどおり「起動できない」（起こす前の失敗）になる。
#[test]
fn a_missing_program_is_still_a_plain_spawn_failure_when_held() {
    let _serial = serial();
    use deck_agent::CliLauncher;
    let dir = work_dir("held-missing");
    let launcher = ProcessCliLauncher::default().with_program(dir.join("no-such-claude"));
    let error = launcher.launch_held(&spec_for(&dir)).err().unwrap();
    assert!(
        matches!(&error, deck_agent::AgentError::Spawn(m) if m.contains("見つからない")),
        "{error:?}"
    );
}

fn spec_for(dir: &Path) -> LaunchSpec {
    let mut spec = LaunchSpec::work(dir);
    spec.session_id = Some(SessionId("held-1".into()));
    spec
}
