//! 予定の確かめのコマンドを1回動かす。
//!
//! 決めるのは利用者だけで、サービスと同じ利用者の権限で動く（閉じ込めない）。その代わり、気づかずに
//! 秘密やリポジトリの中身を使わないよう、空の一時フォルダと、選んだ環境変数だけを渡す。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::Permissions;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

use super::super::lock;
use crate::redact::redacted;

/// 1つの出力から持つ大きさ。超えた分は読み捨てる（コマンドは止めない）。
const KEEP_BYTES: usize = 64 * 1024;
/// 伏せてから残す字数。標準出力は頭、標準エラーは終わり。
const STDOUT_CHARS: usize = 4000;
const STDERR_CHARS: usize = 1000;
/// 止めるかを見る間隔。
const POLL: Duration = Duration::from_millis(50);
/// 終わったあと、出力の残りを読む時間。`setsid` で抜けた孫が出力を握っていても、ここで打ち切る。
const DRAIN: Duration = Duration::from_secs(2);
const TOO_LONG: &str = "（1行が長すぎるので出さない）";

/// サービスの環境から渡すもの。トークンや鍵は渡らない。
const PASSED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TZ",
    "XDG_CONFIG_HOME",
    "XDG_RUNTIME_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

/// どう終わったか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum End {
    /// 何か出た。
    Found,
    /// 終了コード 0 で、空白のほかに何も出なかった。
    Nothing,
    Failed(String),
    /// 途中で止めた。
    Stopped,
}

/// 1回の結果。出力は伏せて、短くしてある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Checked {
    pub(super) end: End,
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) secs: u32,
}

/// `command` を動かして待つ。`stop` が `true` を返したら、すぐ止める。
pub(super) fn run(
    command: &str,
    timeout: Duration,
    env: &[(&str, OsString)],
    stop: &dyn Fn() -> bool,
) -> Checked {
    let started = Instant::now();
    let done = |end: End, stdout: String, stderr: String| Checked {
        end,
        stdout,
        stderr,
        secs: u32::try_from(started.elapsed().as_secs()).unwrap_or(u32::MAX),
    };
    let dir = match tempfile::Builder::new()
        .prefix("deck-schedule-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
    {
        Ok(dir) => dir,
        Err(error) => {
            let why = format!("作業フォルダを作れない: {error}");
            return done(End::Failed(why), String::new(), String::new());
        }
    };
    let mut child = match spawn(command, env, dir.path()) {
        Ok(child) => child,
        Err(error) => {
            let why = format!("起動できない: {error}");
            return done(End::Failed(why), String::new(), String::new());
        }
    };
    let stdout = Pipe::read(child.stdout.take(), Keep::Head);
    let stderr = Pipe::read(child.stderr.take(), Keep::Tail);
    let mut why = None;
    while !exited(&child) {
        if stop() {
            why = Some(End::Stopped);
        } else if started.elapsed() >= timeout {
            why = Some(End::Failed(format!(
                "{} 秒で終わらなかったので止めた",
                timeout.as_secs()
            )));
        }
        if why.is_some() {
            break;
        }
        std::thread::sleep(POLL);
    }
    // 残った孫も止める。回収すると番号が使い回されうるので、その前に行う。
    let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
    let status = child.wait();
    let until = Instant::now() + DRAIN;
    let (out, blank) = stdout.finish(until);
    let (err, _) = stderr.finish(until);
    let end = why.unwrap_or_else(|| match status {
        Ok(status) if status.success() && blank => End::Nothing,
        Ok(status) if status.success() => End::Found,
        Ok(status) => End::Failed(why_failed(status)),
        Err(error) => End::Failed(format!("終わり方を読めない: {error}")),
    });
    done(
        end,
        head(&redacted(&out)),
        tail(&redacted(&err), STDERR_CHARS),
    )
}

fn why_failed(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("終了コード {code} で終わった"),
        (None, Some(signal)) => format!("シグナル {signal} で止まった"),
        (None, None) => "異常に終わった".into(),
    }
}

fn spawn(command: &str, env: &[(&str, OsString)], dir: &Path) -> std::io::Result<Child> {
    let passed = PASSED_ENV
        .iter()
        .filter_map(|name| Some((*name, std::env::var_os(name)?)));
    Command::new("sh")
        .arg("-c")
        .arg(command)
        .env_clear()
        .envs(passed)
        .envs(env.iter().map(|(name, value)| (*name, value)))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
}

/// 終わったかを、回収せずに見る。
fn exited(child: &Child) -> bool {
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
    match waitid(WaitId::Pid(Pid::from_child(child)), options) {
        Ok(status) => status.is_some(),
        Err(rustix::io::Errno::INTR) => false,
        // 見られないなら、終わったものとして `wait` に任せる（その前に止める）。
        Err(_) => true,
    }
}

/// 長い出力の、どちら側を持つか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keep {
    Head,
    Tail,
}

#[derive(Debug)]
struct Kept {
    keep: Keep,
    bytes: VecDeque<u8>,
    /// 持ちきれずに捨てた。
    cut: bool,
    /// 空白のほかに何も来ていない。
    blank: bool,
}

impl Kept {
    fn new(keep: Keep) -> Self {
        Self {
            keep,
            bytes: VecDeque::new(),
            cut: false,
            blank: true,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.blank &= chunk.iter().all(u8::is_ascii_whitespace);
        match self.keep {
            Keep::Head => {
                let room = KEEP_BYTES - self.bytes.len();
                self.bytes.extend(chunk.iter().take(room));
                self.cut |= chunk.len() > room;
            }
            Keep::Tail => {
                self.bytes.extend(chunk);
                let over = self.bytes.len().saturating_sub(KEEP_BYTES);
                self.bytes.drain(..over);
                self.cut |= over > 0;
            }
        }
    }

    /// 切れ目の途中の行は落とす。秘密が途中で切れると、伏せる形として見つけられないため。
    fn text(&self) -> String {
        let bytes: Vec<u8> = self.bytes.iter().copied().collect();
        let whole = match (self.cut, self.keep) {
            (false, _) => Some(bytes.as_slice()),
            (true, Keep::Head) => bytes
                .iter()
                .rposition(|b| *b == b'\n')
                .map(|at| &bytes[..at]),
            (true, Keep::Tail) => bytes
                .iter()
                .position(|b| *b == b'\n')
                .map(|at| &bytes[at + 1..]),
        };
        whole.map_or_else(
            || TOO_LONG.to_owned(),
            |bytes| String::from_utf8_lossy(bytes).trim_end().to_owned(),
        )
    }
}

/// 裏で読んでいる出力。
struct Pipe {
    kept: Arc<Mutex<Kept>>,
    ended: Receiver<()>,
}

impl Pipe {
    fn read(source: Option<impl Read + Send + 'static>, keep: Keep) -> Self {
        let kept = Arc::new(Mutex::new(Kept::new(keep)));
        let (tell, ended) = channel();
        if let Some(mut source) = source {
            let kept = kept.clone();
            std::thread::spawn(move || {
                let mut chunk = [0; 8192];
                loop {
                    match source.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(size) => lock(&kept).push(&chunk[..size]),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = tell.send(());
            });
        }
        Self { kept, ended }
    }

    /// `until` まで待ち、読めた分と、空白だけだったかを返す。
    fn finish(self, until: Instant) -> (String, bool) {
        let _ = self
            .ended
            .recv_timeout(until.saturating_duration_since(Instant::now()));
        let kept = lock(&self.kept);
        (kept.text(), kept.blank)
    }
}

fn head(text: &str) -> String {
    match text.char_indices().nth(STDOUT_CHARS) {
        Some((at, _)) => format!("{}…（省略）", &text[..at]),
        None => text.to_owned(),
    }
}

/// 終わりの `max` 字。
pub(super) fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    match text.char_indices().nth(count.saturating_sub(max)) {
        Some((at, _)) if at > 0 => format!("（省略）…{}", &text[at..]),
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quick(command: &str) -> Checked {
        run(command, Duration::from_secs(20), &[], &|| false)
    }

    #[test]
    fn output_means_found_and_silence_means_nothing() {
        let found = quick("echo ある; echo 注意 >&2");
        assert_eq!(found.end, End::Found);
        assert_eq!(
            (found.stdout.as_str(), found.stderr.as_str()),
            ("ある", "注意")
        );
        for silent in ["true", "echo", "printf ' \\n\\t\\n'", "echo 注意 >&2"] {
            assert_eq!(quick(silent).end, End::Nothing, "{silent}");
        }
    }

    #[test]
    fn every_other_end_is_a_failure_even_with_output() {
        for (command, why) in [
            ("echo ある; exit 1", "終了コード 1"),
            ("no-such-command-here", "終了コード 127"),
            ("kill -TERM $$", "シグナル 15"),
        ] {
            let End::Failed(shown) = quick(command).end else {
                panic!("{command}");
            };
            assert!(shown.contains(why), "{shown}");
        }
    }

    #[test]
    fn a_timeout_stops_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let command = format!("sleep 300 & echo $! > {}; wait", file.display());
        let started = Instant::now();
        let checked = run(&command, Duration::from_secs(1), &[], &|| false);
        assert!(matches!(&checked.end, End::Failed(why) if why.contains("1 秒")));
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid = std::fs::read_to_string(&file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        gone(pid);
    }

    /// 孫は init に引き取られて回収されるので、少し待つ。
    fn gone(pid: i32) {
        for _ in 0..100 {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
            if stat.is_err() || stat.is_ok_and(|text| text.contains(") Z ")) {
                return;
            }
            std::thread::sleep(POLL);
        }
        panic!("孫が残っている");
    }

    #[test]
    fn a_grandchild_that_holds_the_output_does_not_hold_us() {
        // 同じまとまりの孫は、`sh` が終わったときに止まる。
        let started = Instant::now();
        assert_eq!(quick("sleep 300 & echo ある").end, End::Found);
        assert!(started.elapsed() < Duration::from_secs(10));
        // `setsid` で抜けた孫は止められないが、待つのは決めた時間まで。
        let started = Instant::now();
        assert_eq!(quick("setsid sleep 15 & echo ある").end, End::Found);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn stops_when_told_to() {
        let started = Instant::now();
        let stop = || started.elapsed() > Duration::from_millis(200);
        let checked = run("echo ある; sleep 300", Duration::from_secs(60), &[], &stop);
        assert_eq!(checked.end, End::Stopped);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn long_output_does_not_block_and_keeps_the_useful_end() {
        let checked = quick(
            "yes 行 | head -n 500000; echo 途中 >&2; yes 誤り | head -n 500000 >&2; echo 最後 >&2",
        );
        assert_eq!(checked.end, End::Found);
        assert!(checked.stdout.starts_with("行\n") && checked.stdout.ends_with("（省略）"));
        assert!(checked.stderr.ends_with("誤り\n最後"), "{}", checked.stderr);
        assert!(!checked.stderr.contains("途中"));
        // 1行だけで上限を超えたら、中身は出さない。
        let checked = quick("yes | tr -d '\\n' | head -c 100000");
        assert_eq!(
            (checked.end, checked.stdout.as_str()),
            (End::Found, TOO_LONG)
        );
    }

    #[test]
    fn secrets_are_masked_even_at_the_cut() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let checked = quick(&format!("echo {token}; echo {token} >&2"));
        assert!(!checked.stdout.contains("a1B2") && !checked.stdout.is_empty());
        assert!(!checked.stderr.contains("a1B2") && !checked.stderr.is_empty());
        // 上限のちょうど境目で切れる鍵は、行ごと落ちる。
        let mut kept = Kept::new(Keep::Head);
        kept.push(b"ok\n");
        kept.push(&vec![b'x'; KEEP_BYTES - 3 - 20]);
        kept.push(b"\n");
        kept.push(token.as_bytes());
        assert!(kept.cut);
        assert!(!kept.text().contains("ghp_"));
        let mut kept = Kept::new(Keep::Tail);
        kept.push(token.as_bytes());
        kept.push(b"\n");
        kept.push(&vec![b'x'; KEEP_BYTES - 20]);
        assert!(kept.cut);
        assert!(!kept.text().contains("a1B2"));
    }

    #[test]
    fn sees_only_the_chosen_environment_and_an_empty_folder() {
        let checked = quick("env | cut -d= -f1 | sort");
        // `cargo test` が渡す変数は、サービスの環境にある秘密の変数の代わり。
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        for name in checked.stdout.lines() {
            // `sh` が自分で足すもの。
            let own = ["PWD", "OLDPWD", "SHLVL", "_"].contains(&name);
            assert!(own || PASSED_ENV.contains(&name), "{name}");
        }
        let given = [("DECK_PROJECT", OsString::from("p"))];
        let checked = run(
            "echo \"$DECK_PROJECT\"; ls -A | wc -l; stat -c %a .; pwd",
            Duration::from_secs(20),
            &given,
            &|| false,
        );
        let lines: Vec<&str> = checked.stdout.lines().map(str::trim).collect();
        assert_eq!(lines[..3], ["p", "0", "700"]);
        assert!(!Path::new(lines[3]).exists(), "終わったら消す");
    }
}
