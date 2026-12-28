//! 実行役の CLI の版（#225 の③）：作業セッションを起動する `claude` が、どの版だったか。
//!
//! `<プログラム> --version`（実行役が [`crate::Executor::version_args`] で答えるもの）を読む。
//!
//! - 起動のたびには呼ばない。実行ファイル（起動と同じ PATH から探し、リンクは辿った先）のパス・大きさ・
//!   更新時刻（Unix ではさらに inode と ctime）のどれかが変わったときだけ読み直す。CLI を更新すると、
//!   リンクの先か中身が変わるので読み直しになる。
//! - 読むのは別のスレッドで、起動は待たない（起動はサービスのロックの中で動くので、CLI の立ち上がりを
//!   待つと、その間ほかの操作が止まるため）。覚えた版があればすぐ返し、ファイルが変わっていれば読み
//!   終わるまで「不明」（`None`）を返す。
//! - 答えないとき（[`WAIT`] で打ち切る）・動かせないときは覚えず、次の起動で読み直す。動いて版に見え
//!   ない答えを返したときは「不明」として覚える。
//!
//! セッションの記録では、起動したときにこの版を入れておき、CLI が最初に知らせる版
//! （stream-json の `init` の `claude_code_version`）が届いたら、そちらで置き換える。

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// `--version` の答えを待つ長さ。これを過ぎたら止めて、覚えずに次の起動で読み直す。
pub const WAIT: Duration = Duration::from_secs(5);

/// 版として受け取る長さの上限（それより長い答えは版と見なさない）。
const MAX_LEN: usize = 64;

/// 答えを読む量の上限。
const MAX_READ: u64 = 4096;

/// 実行ファイルごとに、最後に読んだ版を覚えておく。
#[derive(Debug)]
pub struct CliVersion {
    state: Mutex<State>,
    wait: Duration,
}

impl Default for CliVersion {
    fn default() -> Self {
        Self::with_wait(WAIT)
    }
}

#[derive(Debug, Default)]
struct State {
    /// 最後に読み終えた実行ファイルと、その版。
    seen: Option<(Key, Option<String>)>,
    /// いま別のスレッドで読んでいる実行ファイル。
    reading: Option<Key>,
}

/// 実行ファイルを見分ける鍵。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    /// Unix の (dev, inode, ctime の秒, ctime のナノ秒)。npm のように更新時刻をそろえて入れ替えても、
    /// inode か ctime は変わる。
    #[cfg(unix)]
    node: (u64, u64, i64, i64),
}

/// 版を読むための、起動の条件。
#[derive(Debug, Clone, Copy)]
pub struct Probe<'a> {
    /// 起動するプログラム（名前だけなら PATH から探す）。
    pub program: &'a Path,
    /// 起動に渡す PATH（なければサービスの PATH）。
    pub path_var: Option<&'a OsStr>,
    /// 起動の作業フォルダ（`/` を含む相対パスのプログラムは、ここから探す）。
    pub cwd: &'a Path,
    /// 版を聞く引数（`--version`）。
    pub args: &'static [&'static str],
}

/// 読み取りの結果。
enum Answer {
    /// 動いた。版か、版に見えない答え（`None`）。覚える。
    Ran(Option<String>),
    /// 動かせなかったか、答えなかった。覚えない。
    Retry,
}

impl CliVersion {
    /// 答えを待つ長さを変える（試験用）。
    pub fn with_wait(wait: Duration) -> Self {
        Self {
            state: Mutex::default(),
            wait,
        }
    }

    /// `probe` の実行ファイルの版。覚えた版がその実行ファイルのものならすぐ返す。そうでなければ別の
    /// スレッドで読み始めて、読み終わるまで `None` を返す。`remove` の環境変数は、聞くときに外す。
    pub fn of(self: &Arc<Self>, probe: Probe<'_>, remove: Vec<OsString>) -> Option<String> {
        let key = key_of(&resolve(probe)?)?;
        let mut state = self.lock();
        if let Some((seen, version)) = &state.seen
            && *seen == key
        {
            return version.clone();
        }
        if state.reading.as_ref() != Some(&key) {
            state.reading = Some(key.clone());
            let this = Arc::clone(self);
            let args = probe.args;
            let spawned = std::thread::Builder::new()
                .name("deck-cli-version".into())
                .spawn(move || this.read(key, args, &remove));
            if spawned.is_err() {
                state.reading = None;
            }
        }
        None
    }

    /// 読み終わるまで待つ（試験用）。
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        let deadline = std::time::Instant::now() + self.wait + Duration::from_secs(5);
        while self.lock().reading.is_some() {
            assert!(std::time::Instant::now() < deadline, "版を読み終わらない");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn read(&self, key: Key, args: &[&str], remove: &[OsString]) {
        let answer = ask(&key.path, args, remove, self.wait);
        let mut state = self.lock();
        if state.reading.as_ref() == Some(&key) {
            state.reading = None;
        }
        if let Answer::Ran(version) = answer {
            state.seen = Some((key, version));
        }
    }
}

/// 起動するプログラムの実行ファイル。名前だけなら起動と同じ PATH から探す。リンクは辿った先にする
/// （CLI の更新でリンクの先が変わったら、別のファイルとして読み直すため）。
pub(crate) fn resolve(probe: Probe<'_>) -> Option<PathBuf> {
    let program = probe.program;
    let found = if program.is_absolute() {
        program.is_file().then(|| program.to_path_buf())
    } else if program.components().count() > 1 {
        let path = probe.cwd.join(program);
        path.is_file().then_some(path)
    } else {
        let paths = match probe.path_var {
            Some(paths) => paths.to_os_string(),
            None => std::env::var_os("PATH")?,
        };
        std::env::split_paths(&paths)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
    }?;
    Some(std::fs::canonicalize(&found).unwrap_or(found))
}

fn key_of(path: &Path) -> Option<Key> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Key {
        path: path.to_path_buf(),
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        node: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        },
    })
}

/// `path <args>` を呼び、版を読む。
fn ask(path: &Path, args: &[&str], remove: &[OsString], wait: Duration) -> Answer {
    let mut command = Command::new(path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in remove {
        command.env_remove(key);
    }
    let Ok(mut child) = command.spawn() else {
        return Answer::Retry;
    };
    let stop = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
        Answer::Retry
    };
    let Some(stdout) = child.stdout.take() else {
        return stop(&mut child);
    };
    // 孫のプロセスが stdout を持ったまま残ると読み終わらないので、読むのも別のスレッドで待つ。
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("deck-cli-version-read".into())
        .spawn(move || {
            let mut text = String::new();
            let read = stdout.take(MAX_READ).read_to_string(&mut text);
            let _ = sender.send(read.map(|_| text));
        });
    if reader.is_err() {
        return stop(&mut child);
    }
    let text = match receiver.recv_timeout(wait) {
        Ok(Ok(text)) => Some(text),
        Ok(Err(_)) => None,
        Err(_) => return stop(&mut child),
    };
    // 出力を閉じたあとは、すぐ終わるはず。終わらなければ止めて読み直しにする。
    let deadline = std::time::Instant::now() + wait;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => return stop(&mut child),
        }
    };
    Answer::Ran(
        text.filter(|_| status.success())
            .and_then(|text| parse(&text)),
    )
}

/// `--version` の答えから版を取り出す。Claude Code は `2.1.33 (Claude Code)` のように答えるので、
/// 最初の行の、数字で始まる最初の語を版とする。
pub(crate) fn parse(text: &str) -> Option<String> {
    let word = text
        .lines()
        .next()?
        .split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))?;
    let version = word.trim_end_matches([',', ';', ')']);
    let plain = version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'));
    (plain && version.len() <= MAX_LEN).then(|| version.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testing::TempDir;

    const VERSION: &[&str] = &["--version"];

    /// 呼ばれた回数を数え、`--version` に `answer` を返す偽の `claude` を `path` に置く。書いてから
    /// 一度動かせるまで待つ（書いた直後は、ほかの試験が fork した子に書き込みの fd が残っていて、
    /// `Text file busy` で落ちることがある。process.rs の `script` と同じ）。置き換えるときも別の名前で
    /// 書いてから名前を変える（動かすファイルに書き込まない）。
    fn put_claude(path: &Path, answer: &str) {
        let count = path.with_extension("count");
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\necho x >> '{}'\n\
             if [ \"$1\" = --version ]; then {answer}; fi\n",
            count.display()
        );
        let staged = path.with_extension("new");
        std::fs::write(&staged, script).unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..200 {
            let probe = Command::new(&staged)
                .arg("--probe")
                .stdin(Stdio::null())
                .status();
            if probe.is_ok_and(|status| status.success()) {
                std::fs::rename(&staged, path).unwrap();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{} を動かせない", staged.display());
    }

    fn calls(path: &Path) -> usize {
        std::fs::read_to_string(path.with_extension("count"))
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn probe<'a>(program: &'a Path, cwd: &'a Path) -> Probe<'a> {
        Probe {
            program,
            path_var: None,
            cwd,
            args: VERSION,
        }
    }

    /// 読み終わるのを待ってから、もう一度聞く。
    fn settled(versions: &Arc<CliVersion>, probe: Probe<'_>) -> Option<String> {
        if let Some(version) = versions.of(probe, Vec::new()) {
            return Some(version);
        }
        versions.settle();
        versions.of(probe, Vec::new())
    }

    #[test]
    fn the_version_is_read_once_until_the_file_changes() {
        let dir = TempDir::new();
        let claude = dir.path().join("claude");
        put_claude(&claude, "echo '2.1.33 (Claude Code)'");
        let versions = Arc::new(CliVersion::default());
        // 初めては待たずに「不明」を返し、裏で読む。
        assert_eq!(versions.of(probe(&claude, dir.path()), Vec::new()), None);
        versions.settle();
        assert_eq!(
            versions
                .of(probe(&claude, dir.path()), Vec::new())
                .as_deref(),
            Some("2.1.33")
        );
        assert_eq!(calls(&claude), 1, "同じファイルなら呼び直さない");

        // 中身を入れ替えたら（更新時刻をそろえても）読み直す。
        let modified = std::fs::metadata(&claude).unwrap().modified().unwrap();
        put_claude(&claude, "echo '2.1.40 (Claude Code)'");
        std::fs::File::open(&claude)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(
            settled(&versions, probe(&claude, dir.path())).as_deref(),
            Some("2.1.40")
        );
        assert_eq!(calls(&claude), 2);
    }

    #[test]
    fn a_link_moved_to_another_file_is_read_again() {
        let dir = TempDir::new();
        let old = dir.path().join("claude-old");
        let new = dir.path().join("claude-new");
        put_claude(&old, "echo 2.1.33");
        put_claude(&new, "echo 2.1.40");
        let link = dir.path().join("claude");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        let versions = Arc::new(CliVersion::default());
        let at = probe(&link, dir.path());
        assert_eq!(settled(&versions, at).as_deref(), Some("2.1.33"));
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&new, &link).unwrap();
        assert_eq!(settled(&versions, at).as_deref(), Some("2.1.40"));
        assert_eq!(versions.of(at, Vec::new()).as_deref(), Some("2.1.40"));
        assert_eq!(calls(&new), 1);
    }

    /// 名前だけのプログラムは、起動に渡す PATH から探す（サービスの PATH でなく）。
    #[test]
    fn a_bare_name_is_found_on_the_launch_path() {
        let dir = TempDir::new();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        put_claude(&bin.join("deck-test-claude"), "echo 3.0.0");
        let versions = Arc::new(CliVersion::default());
        let name = Path::new("deck-test-claude");
        assert_eq!(settled(&versions, probe(name, dir.path())), None);
        let path_var = std::env::join_paths([Path::new("/nonexistent"), &bin]).unwrap();
        let on_path = Probe {
            path_var: Some(&path_var),
            ..probe(name, dir.path())
        };
        assert_eq!(settled(&versions, on_path).as_deref(), Some("3.0.0"));
    }

    #[test]
    fn an_unreadable_version_is_unknown() {
        let dir = TempDir::new();
        let versions = Arc::new(CliVersion::default());
        let missing = dir.path().join("missing");
        assert_eq!(settled(&versions, probe(&missing, dir.path())), None);
        let failing = dir.path().join("failing");
        put_claude(&failing, "exit 3");
        assert_eq!(settled(&versions, probe(&failing, dir.path())), None);
        let silent = dir.path().join("silent");
        put_claude(&silent, "echo 'Claude Code'");
        assert_eq!(settled(&versions, probe(&silent, dir.path())), None);
        // 動いて版に見えない答えだったことは覚え、同じファイルなら呼び直さない。
        assert_eq!(versions.of(probe(&silent, dir.path()), Vec::new()), None);
        versions.settle();
        assert_eq!(calls(&silent), 1);
    }

    /// 答えないときは止めて「不明」にし、覚えずに次で読み直す。
    ///
    /// 回数は、台本が起動してから回数のファイルに1行足した数で数える。待つ長さが短いと、並列で重い
    /// ときに台本がその1行を書く前に止められ、数が足りなくなる（#760）。止めることだけを確かめれば
    /// よいので、試験では2秒待つ（`sleep 30` よりずっと短く、起動には十分長い）。
    #[test]
    fn a_hanging_cli_is_stopped_and_read_again_next_time() {
        let dir = TempDir::new();
        let slow = dir.path().join("slow");
        put_claude(&slow, "exec sleep 30");
        let versions = Arc::new(CliVersion::with_wait(Duration::from_secs(2)));
        let started = std::time::Instant::now();
        assert_eq!(settled(&versions, probe(&slow, dir.path())), None);
        assert!(started.elapsed() < Duration::from_secs(10));
        versions.settle();
        assert_eq!(calls(&slow), 2, "答えなかったことは覚えない");
    }

    /// 聞くときは、外すと決めた環境変数を渡さない（サービスの環境にある `HOME` で確かめる）。
    #[test]
    fn the_probe_drops_the_given_env() {
        if std::env::var_os("HOME").is_none() {
            return;
        }
        let dir = TempDir::new();
        let claude = dir.path().join("claude");
        put_claude(
            &claude,
            "if [ -n \"$HOME\" ]; then echo 1.0.kept; else echo 1.0.clean; fi",
        );
        let versions = Arc::new(CliVersion::default());
        let at = probe(&claude, dir.path());
        assert_eq!(versions.of(at, vec!["HOME".into()]), None);
        versions.settle();
        assert_eq!(versions.of(at, Vec::new()).as_deref(), Some("1.0.clean"));
    }

    #[test]
    fn the_first_number_on_the_first_line_is_the_version() {
        assert_eq!(parse("2.1.33 (Claude Code)\n").as_deref(), Some("2.1.33"));
        assert_eq!(parse("codex-cli 0.46.0\n").as_deref(), Some("0.46.0"));
        assert_eq!(parse("v2\n"), None);
        assert_eq!(parse("1.0; rm -rf /\n").as_deref(), Some("1.0"));
        assert_eq!(parse("2.1.33/../x\n"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse(&format!("{}\n", "9".repeat(65))), None);
    }
}
