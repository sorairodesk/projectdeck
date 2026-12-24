//! 保存先に書く Service を1つだけにする排他（#773）。
//!
//! 停止のフェンス・起動の門・台帳の直列化は Service ごとのメモリにあるので、2つの Service が同じ保存先で動くと、
//! 片方の停止はもう片方の書き込みを止められない。保存先を開く前に `data_dir/service.lock` へ排他の `flock` を取り、
//! プロセスが終わるまで放さない。落ちたときはカーネルが放す。

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::time::{Duration, Instant};

pub const SERVICE_LOCK_FILE: &str = "service.lock";

/// 取り直す間隔。
const RETRY: Duration = Duration::from_millis(100);

/// 持っている間だけ、ほかの Service を締め出す。
#[derive(Debug)]
pub struct ServiceLock {
    _file: File,
}

/// 排他を取る。ほかの Service が持っていれば、`wait` まで取り直す（切り替えで、前の版の終わりを待つ余裕）。
pub fn hold_service_lock(data_dir: &Path, wait: Duration) -> Result<ServiceLock, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = data_dir.join(SERVICE_LOCK_FILE);
    // 標準ライブラリが開くファイルは close-on-exec なので、起こした子には渡らない。
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("{} を開けない: {error}", path.display()))?;
    let until = Instant::now() + wait;
    loop {
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(ServiceLock { _file: file }),
            Err(rustix::io::Errno::WOULDBLOCK) if Instant::now() < until => {
                std::thread::sleep(RETRY);
            }
            Err(rustix::io::Errno::WOULDBLOCK) => {
                return Err(format!(
                    "同じ保存先で別の deck-service が動いているので起動しない（{}）",
                    path.display()
                ));
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(format!("{} の排他を取れない: {error}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    const DIR: &str = "DECK_TEST_SERVICE_LOCK_DIR";

    #[test]
    fn a_second_service_on_the_same_store_is_refused_until_the_first_ends() {
        let dir = tempfile::tempdir().unwrap();
        let first = hold_service_lock(dir.path(), Duration::ZERO).unwrap();
        let error = hold_service_lock(dir.path(), Duration::ZERO).unwrap_err();
        assert!(error.contains("別の deck-service"), "{error}");
        // 別の保存先は止めない。
        let other = tempfile::tempdir().unwrap();
        hold_service_lock(other.path(), Duration::ZERO).unwrap();
        // 前の Service の終わりを待って取れる。
        let waiting = std::thread::spawn({
            let dir = dir.path().to_path_buf();
            move || hold_service_lock(&dir, Duration::from_secs(20))
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiting.is_finished());
        drop(first);
        waiting.join().unwrap().unwrap();
    }

    /// 次の試験が起こすプロセスの中身。`DIR` がなければ何もしない。
    #[test]
    fn a_service_process_for_the_next_test() {
        let Ok(dir) = std::env::var(DIR) else {
            return;
        };
        let dir = Path::new(&dir);
        let _lock = hold_service_lock(dir, Duration::ZERO).unwrap();
        // 実行の代わりの子。Service が強制終了されても残る。
        let mut child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::fs::write(dir.join("child.part"), child.id().to_string()).unwrap();
        std::fs::rename(dir.join("child.part"), dir.join("child")).unwrap();
        child.wait().unwrap();
    }

    /// 落ちた Service（強制終了を含む）の排他は残らない。起こした子が残っていても、次の Service は起動できる。
    #[test]
    fn a_killed_service_leaves_no_lock_even_when_its_child_survives() {
        let dir = tempfile::tempdir().unwrap();
        let mut service = Command::new(std::env::current_exe().unwrap())
            .args(["a_service_process_for_the_next_test", "--test-threads=1"])
            .env(DIR, dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        let child = loop {
            if let Ok(pid) = std::fs::read_to_string(dir.path().join("child")) {
                break pid.parse::<i32>().unwrap();
            }
            assert!(Instant::now() < until, "Service の代わりが始まらない");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(hold_service_lock(dir.path(), Duration::ZERO).is_err());
        service.kill().unwrap();
        service.wait().unwrap();
        let child = rustix::process::Pid::from_raw(child).unwrap();
        rustix::process::test_kill_process(child).expect("子は残っている");
        let next = hold_service_lock(dir.path(), Duration::ZERO);
        rustix::process::kill_process(child, rustix::process::Signal::KILL).unwrap();
        next.unwrap();
    }
}
