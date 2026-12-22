//! #773：実行ごとの cgroup がない配備では、プロセスグループの外へ逃げた子孫（setsid）を見つけられない。グループが
//! 空になっても停止の証拠にしない。サービスが孤児の引き取り先（サブリーパー）になることもない。
//! 逃げた子孫を証拠に入れるのは cgroup がある配備だけで、`stop_real_cgroup.rs` が確かめる。

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, BotStopRequest, ClaudeRuntime, LaunchSpec, ProcessCliLauncher, StartedSession,
    StopOp, StopPort, Supervision, scope_digest,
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
    #[allow(dead_code)]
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

fn parent(pid: u32) -> u32 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = stat.rsplit_once(')').unwrap().1;
    rest.split_whitespace().nth(1).unwrap().parse().unwrap()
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

/// 書いたばかりの偽の CLI を別の試験の子が開いたままにしないよう、1つずつ走らせる。
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(20)
}

/// 子が setsid で別のセッションに子孫を逃がして終わる。グループは空になるが、その子孫は書込める可能性が
/// あるので、証拠にならない（Pausing を維持）。その子孫が終わっても、分からないので証拠にはならない。逃げた子孫は
/// サービスの子にならない（終わったあと、サービスにゾンビがたまらない）。
#[test]
fn an_escaped_descendant_is_never_taken_as_gone_and_is_not_adopted() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    if std::process::Command::new("setsid")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("setsid がないので飛ばす");
        return;
    }
    let dir = work_dir("escaped");
    let pidfile = dir.join("escaped.pid");
    let body = format!(
        "setsid sh -c 'echo $$ > \'{}\'; exec sleep 300' &\nwhile [ ! -s '{}' ]; do sleep 0.05; done\nexit 0",
        pidfile.display(),
        pidfile.display()
    );
    let mut s = start(&dir, &body);
    let escaped = read_pid(&pidfile);
    std::thread::sleep(Duration::from_millis(500));
    assert!(alive(escaped));

    let done = s
        .port
        .request(request(&s, StopOp::Terminate), soon())
        .unwrap();
    assert!(
        !done.proves_no_write() && done.supervision == Supervision::ProcessWide,
        "グループ外の子孫が残るのに証拠になった: {done:?}"
    );
    assert!(alive(escaped), "グループの外の者は止められない前提");
    let check = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(!check.proves_no_write(), "{check:?}");
    assert_ne!(parent(escaped), std::process::id(), "サービスが引き取った");

    kill9(escaped);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(escaped) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(after.supervision_unverified(), "{after:?}");
    let _ = s.runtime.close(&SessionId("exec-1".into()));
}

fn kill9(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
}

/// 環境を消して（`env -i`）グループから逃げた子孫は、どの実行のものか決められない。消滅と区別できないので、
/// 証拠にしない。
#[test]
fn an_escaped_descendant_with_no_unit_mark_is_never_taken_as_gone() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    if std::process::Command::new("setsid")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("setsid がないので飛ばす");
        return;
    }
    let dir = work_dir("unmarked");
    let pidfile = dir.join("escaped.pid");
    let body = format!(
        "env -i PATH=\"$PATH\" setsid sh -c 'echo $$ > \'{}\'; exec sleep 300' &\nwhile [ ! -s '{}' ]; do sleep 0.05; done\nexit 0",
        pidfile.display(),
        pidfile.display()
    );
    let mut s = start(&dir, &body);
    let escaped = read_pid(&pidfile);
    std::thread::sleep(Duration::from_millis(500));
    assert!(alive(escaped));
    let check = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(
        !check.proves_no_write(),
        "目印のない子孫が残るのに証拠になった: {check:?}"
    );
    kill9(escaped);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(escaped) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(after.supervision_unverified(), "{after:?}");
    let _ = s.runtime.close(&SessionId("exec-1".into()));
}

/// 別の実行の目印を名乗ってグループから逃げた子孫も、OS が帰属を保証しないので対象外にしない（目印は診断用）。
#[test]
fn an_escaped_descendant_claiming_another_unit_is_never_taken_as_gone() {
    let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    if std::process::Command::new("setsid")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("setsid がないので飛ばす");
        return;
    }
    let dir = work_dir("othermark");
    let pidfile = dir.join("escaped.pid");
    let body = format!(
        "env DECK_SUPERVISION_UNIT=another-run setsid sh -c 'echo $$ > \'{}\'; exec sleep 300' &\nwhile [ ! -s '{}' ]; do sleep 0.05; done\nexit 0",
        pidfile.display(),
        pidfile.display()
    );
    let mut s = start(&dir, &body);
    let escaped = read_pid(&pidfile);
    std::thread::sleep(Duration::from_millis(500));
    assert!(alive(escaped));
    let check = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(
        !check.proves_no_write(),
        "別の目印の子孫が残るのに証拠になった: {check:?}"
    );
    kill9(escaped);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(escaped) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = s
        .port
        .request(request(&s, StopOp::CapabilityCheck), soon())
        .unwrap();
    assert!(after.supervision_unverified(), "{after:?}");
    let _ = s.runtime.close(&SessionId("exec-1".into()));
}
