//! [`stop_commands`] で、アカウントのフォルダを渡して（`run_env` で）実行中のコマンドも止まるか。
//!
//! [`stop_commands`] はプロセス全体の印を立て、戻す手段がない。同じバイナリのほかのテストの
//! コマンドまで断ってしまうので、このテストだけを別のバイナリにしている（ここに足さないこと）。

use std::thread;
use std::time::{Duration, Instant};

use deck_sources::{AccountRunner, CommandRunner, SourceError, SystemRunner, stop_commands};

#[test]
fn stop_ends_running_command_run_through_an_account() {
    let dir = tempfile::TempDir::new().unwrap();
    let system = SystemRunner {
        timeout: Duration::from_secs(30),
        stop_running: true,
    };
    // フォルダがあるので、SystemRunner の run_env（GH_CONFIG_DIR を足す）を通る。
    let runner = AccountRunner::new(&system, Some(dir.path().to_path_buf()));
    let started = Instant::now();
    let result = thread::scope(|scope| {
        let running = scope.spawn(|| runner.run("sleep", &["5"]));
        thread::sleep(Duration::from_millis(200));
        stop_commands();
        running.join().unwrap()
    });
    assert!(matches!(result, Err(SourceError::Failed(_))), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    // 止めたあとは起動もしない。
    let refused = runner.run("sh", &["-c", "exit 0"]);
    assert!(
        matches!(refused, Err(SourceError::Unavailable(_))),
        "{refused:?}"
    );
}
