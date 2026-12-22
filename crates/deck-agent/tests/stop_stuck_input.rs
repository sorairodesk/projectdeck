//! #773：標準入力を読まない子で書き込みが詰まっても、送信は時間の上限で戻り、終了の観測・強制終了・回収は進むことを、
//! 実プロセスで確かめる。子孫の消滅はプロセス全体で数えるので、この試験だけを別の実行ファイルにする。

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, BotStopRequest, ClaudeRuntime, LaunchSpec, PoolLimits,
    ProcessCliLauncher, ProcessPool, StopOp, StopPort, WRITE_LIMIT, scope_digest,
};
use deck_api::*;

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

#[test]
fn a_child_that_never_reads_neither_blocks_the_sender_nor_the_stop() {
    let dir = std::env::temp_dir().join(format!("deck-stop-stuck-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = dir.join("claude");
    std::fs::write(&program, "#!/bin/sh\nexec sleep 300\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let port = StopPort::new(1);
    let runtime = ClaudeRuntime::new(
        ProcessCliLauncher::default().with_program(program),
        HostId("test".into()),
    )
    .with_stop_port(port.clone())
    .with_close_grace(Duration::from_secs(5));
    // 待機中のプロセスをすぐ止める設定でも、届いたか分からない実行は止めない。
    let limits = PoolLimits {
        max_live_processes: Some(1),
        idle_stop_secs: Some(0),
    };
    let mut pool = ProcessPool::new(runtime, limits, HostId("test".into()));
    let mut spec = LaunchSpec::work(&dir);
    spec.session_id = Some(SessionId("exec-1".into()));
    let before = threads();
    let id = pool.start(spec).unwrap().id;
    let registered = port.registered().pop().unwrap().0;

    // パイプの容量（64 KiB）を超える発言を送る。
    let sent = Instant::now();
    let text = "x".repeat(1 << 20);
    assert_eq!(pool.send(&id, &text), Err(AgentError::DeliveryUnknown));
    let waited = sent.elapsed();
    assert!(waited >= WRITE_LIMIT, "{waited:?}");
    assert!(waited < Duration::from_secs(10), "{waited:?}");
    // 以後は書かない。待つこともなく、待機による終了の対象にもならない。
    let again = Instant::now();
    assert_eq!(pool.send(&id, "もう1度"), Err(AgentError::InputStuck));
    assert!(again.elapsed() < Duration::from_secs(1));
    assert!(pool.write_unknown(&id));
    assert!(!pool.can_run_now(&id));
    pool.drain_events();
    assert_eq!(pool.live_sessions(), std::slice::from_ref(&id));
    assert_eq!(port.registered().len(), 1, "確認対象に残る");

    // 強制終了は、書き込みのスレッドを待たずに進み、全員の消滅まで確かめる。
    let stop = Instant::now();
    let done = port
        .request(
            BotStopRequest {
                request_id: "r1".into(),
                stop_generation: 1,
                execution_id: registered.execution_id,
                execution_generation: registered.execution_generation,
                service_boot: registered.service_boot,
                scope_digest: scope_digest(&[&dir.to_string_lossy(), "exec-1"]),
                op: StopOp::Terminate,
            },
            Instant::now() + Duration::from_secs(20),
        )
        .unwrap();
    assert!(done.exit_observed(), "{done:?}");
    assert!(stop.elapsed() < WRITE_LIMIT, "{:?}", stop.elapsed());
    let _ = pool.close(&id);
    // 子が死ぬと書き込みは戻り、スレッドは自分で終わる。
    let deadline = Instant::now() + Duration::from_secs(5);
    while threads() > before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(threads() <= before, "スレッドが残っている");
    let _ = std::fs::remove_dir_all(&dir);
}
