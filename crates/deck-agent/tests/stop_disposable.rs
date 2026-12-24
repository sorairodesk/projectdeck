//! [`stop_disposable_runs`] で、動いている使い捨ての `claude` が止まり、そのあとは起動しないか（#837）。
//!
//! [`stop_disposable_runs`] はプロセス全体の印を立て、戻す手段がない。同じバイナリのほかのテストの
//! 使い捨ての `claude` まで断ってしまうので、このテストだけを別のバイナリにしている（ここに足さないこと）。

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::thread;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, ClaudeIdeaDrafter, IdeaDrafter, ProcessCliLauncher, stop_disposable_runs,
};

#[test]
fn stopping_ends_a_running_disposable_claude_and_starts_no_more() {
    let dir = std::env::temp_dir().join(format!("deck-stop-disposable-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    // 起動するたびに自分の番号を書いて、答えないまま眠る `claude`。
    let started = dir.join("started");
    let program = dir.join("claude");
    let script = format!(
        "#!/bin/sh\necho $$ >> '{}'\nexec sleep 300\n",
        started.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let pids = || -> Vec<String> {
        let text = fs::read_to_string(&started).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    };
    let launcher = ProcessCliLauncher::default().with_program(&program);
    let drafter = ClaudeIdeaDrafter::new(launcher, dir.join("drafts"), "sonnet");

    let (stopped, took) = thread::scope(|scope| {
        let running = scope.spawn(|| drafter.draft("一言"));
        let limit = Instant::now() + Duration::from_secs(20);
        while pids().is_empty() {
            assert!(Instant::now() < limit, "claude が起動しない");
            thread::sleep(Duration::from_millis(20));
        }
        let asked = Instant::now();
        stop_disposable_runs();
        (running.join().unwrap(), asked.elapsed())
    });

    assert!(
        matches!(&stopped, Err(AgentError::Draft(reason)) if reason.contains("打ち切った")),
        "{stopped:?}"
    );
    assert!(took < Duration::from_secs(5), "{took:?}");
    // 子プロセスは回収してあり、残っていない。
    let pid = pids().remove(0);
    if cfg!(target_os = "linux") {
        assert!(!fs::exists(format!("/proc/{pid}")).unwrap());
    }

    // 止まり始めたあとは、起動もしない。
    let refused = drafter.draft("もう1つ");
    assert!(
        matches!(&refused, Err(AgentError::Draft(reason)) if reason.contains("起動しない")),
        "{refused:?}"
    );
    assert_eq!(pids().len(), 1);
    fs::remove_dir_all(&dir).unwrap();
}
