//! 実行役の CLI の版（#225 の③）：作業セッションを起動する `claude` が、どの版だったか。
//!
//! `<プログラム> --version` を読む。起動のたびには呼ばず、実行ファイル（PATH から探したもの。リンクは
//! 辿った先）のパスか更新時刻が変わったときだけ読み直す。CLI を更新すると、リンクの先か中身が変わる
//! ので読み直しになる。読めないときは「不明」（`None`）にして、起動は止めない。
//!
//! セッションの記録では、起動したときにこの版を入れておき、CLI が最初に知らせる版
//! （stream-json の `init` の `claude_code_version`）が届いたら、そちらで置き換える。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// `--version` の答えを待つ長さ。これを過ぎたら止めて「不明」にする。
const WAIT: Duration = Duration::from_secs(5);

/// 版として受け取る長さの上限（それより長い答えは版と見なさない）。
const MAX_LEN: usize = 64;

/// 実行ファイルごとに、最後に読んだ版を覚えておく。
#[derive(Debug, Default)]
pub struct CliVersion {
    last: Mutex<Option<Seen>>,
}

/// 最後に読んだ実行ファイルと、その版。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    path: PathBuf,
    modified: Option<SystemTime>,
    version: Option<String>,
}

impl CliVersion {
    /// `program` の版。前に読んだときと実行ファイルのパスも更新時刻も同じなら、覚えた版を返す。
    /// 実行ファイルが見つからない・答えない・版に見えない答えなら `None`。
    pub fn of(&self, program: &Path) -> Option<String> {
        let path = resolve(program)?;
        let modified = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok();
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(seen) = last.as_ref()
            && seen.path == path
            && seen.modified == modified
        {
            return seen.version.clone();
        }
        // 動かせなかった（起動に失敗した）ときは覚えない。次の起動で読み直す。
        let version = ask(&path)?;
        *last = Some(Seen {
            path,
            modified,
            version: version.clone(),
        });
        version
    }
}

/// 起動するプログラムの実行ファイル。名前だけなら PATH から探す。リンクは辿った先にする（CLI の更新で
/// リンクの先が変わったら、別のファイルとして読み直すため）。
fn resolve(program: &Path) -> Option<PathBuf> {
    let found = if program.components().count() > 1 || program.is_absolute() {
        program.is_file().then(|| program.to_path_buf())
    } else {
        let paths = std::env::var_os("PATH")?;
        std::env::split_paths(&paths)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
    }?;
    Some(std::fs::canonicalize(&found).unwrap_or(found))
}

/// `path --version` を呼び、版を読む。動かせなかったら外側が `None`、動いたが版が分からなければ
/// `Some(None)`。
fn ask(path: &Path) -> Option<Option<String>> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < WAIT => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Some(None);
            }
        }
    };
    if !status.success() {
        return Some(None);
    }
    let mut text = String::new();
    let read = child
        .stdout
        .take()
        .is_some_and(|mut out| out.read_to_string(&mut text).is_ok());
    Some(if read { parse(&text) } else { None })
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

    /// 呼ばれた回数を `count` に1行ずつ足し、版を答える偽の `claude`。
    fn fake_claude(dir: &Path, name: &str, answer: &str) -> PathBuf {
        let path = dir.join(name);
        let count = dir.join(format!("{name}.count"));
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\necho x >> '{}'\n\
             if [ \"$1\" = --version ]; then {answer}; fi\n",
            count.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        // 書いた直後は、ほかのテストが fork した子に書き込みの fd が残っていて、すぐ動かすと
        // `Text file busy` で落ちることがある。一度動かせるまで待つ（process.rs の `script` と同じ）。
        for _ in 0..200 {
            let probe = Command::new(&path)
                .arg("--probe")
                .stdin(Stdio::null())
                .status();
            if probe.is_ok_and(|status| status.success()) {
                return path;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{} を動かせない", path.display());
    }

    fn calls(dir: &Path, name: &str) -> usize {
        std::fs::read_to_string(dir.join(format!("{name}.count")))
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    #[test]
    fn the_version_is_read_once_until_the_file_changes() {
        let dir = TempDir::new();
        let claude = fake_claude(dir.path(), "claude", "echo '2.1.33 (Claude Code)'");
        let versions = CliVersion::default();
        assert_eq!(versions.of(&claude).as_deref(), Some("2.1.33"));
        assert_eq!(versions.of(&claude).as_deref(), Some("2.1.33"));
        assert_eq!(
            calls(dir.path(), "claude"),
            1,
            "同じファイルなら呼び直さない"
        );

        // 更新時刻が変わったら読み直す（CLI の中身を入れ替えたとき）。
        std::fs::write(
            &claude,
            std::fs::read_to_string(&claude)
                .unwrap()
                .replace("2.1.33", "2.1.40"),
        )
        .unwrap();
        let later = SystemTime::now() + Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(&claude)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(versions.of(&claude).as_deref(), Some("2.1.40"));
        assert_eq!(calls(dir.path(), "claude"), 2);
    }

    #[test]
    fn a_link_moved_to_another_file_is_read_again() {
        let dir = TempDir::new();
        let old = fake_claude(dir.path(), "claude-2.1.33", "echo 2.1.33");
        let new = fake_claude(dir.path(), "claude-2.1.40", "echo 2.1.40");
        let link = dir.path().join("claude");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        let versions = CliVersion::default();
        assert_eq!(versions.of(&link).as_deref(), Some("2.1.33"));
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&new, &link).unwrap();
        assert_eq!(versions.of(&link).as_deref(), Some("2.1.40"));
        assert_eq!(versions.of(&link).as_deref(), Some("2.1.40"));
        assert_eq!(calls(dir.path(), "claude-2.1.40"), 1);
    }

    #[test]
    fn an_unreadable_version_is_unknown() {
        let dir = TempDir::new();
        let versions = CliVersion::default();
        assert_eq!(versions.of(&dir.path().join("missing")), None);
        let failing = fake_claude(dir.path(), "failing", "exit 3");
        assert_eq!(versions.of(&failing), None);
        let silent = fake_claude(dir.path(), "silent", "echo 'Claude Code'");
        assert_eq!(versions.of(&silent), None);
        // 読めなかったことも覚え、同じファイルなら呼び直さない。
        assert_eq!(versions.of(&silent), None);
        assert_eq!(calls(dir.path(), "silent"), 1);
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
