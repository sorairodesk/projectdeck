//! 作業用の worktree のフック（#94）。
//!
//! リポジトリの [`HOOKS_FILE`]（`.deck/hooks.json`）に、worktree を作った直後（`setup`）と、片付けで
//! 外す前（`remove`）に動かすシェルのコマンドを書く。
//!
//! ```json
//! {
//!   "setup": ["npm ci", "cp .env.example .env"],
//!   "remove": ["docker compose down"]
//! }
//! ```
//!
//! - コマンドは worktree のフォルダで `sh -c` で順に動かす。1つが失敗するか時間切れになったら、
//!   残りは動かさない。時間切れのコマンドは、そのプロセスのまとまり（process group）ごと止める。
//! - 環境変数：worktree のポートの帯と DB 名（[`super::slots::Slot::env`]）、`DECK_WORKTREE`（worktree の
//!   フォルダ）、`DECK_HOOK_EVENT`（`setup` か `remove`）。サービスの環境の GitHub のトークンは渡さない。
//! - 出力は worktree の git のフォルダの [`LOG_FILE`] に足していく（作業フォルダを汚さない）。
//!
//! フックは任意のコマンドの実行なので、リポジトリから来た中身は、利用者が承認したものだけを動かす。
//! 承認はファイルの中身の SHA-256 で、clone の共通の git のフォルダの [`APPROVALS_FILE`] に記録する
//! （PC ごと、リポジトリには入れない）。中身が1文字でも変われば、承認し直すまで動かさない。
//! `setup` は worktree ごとに、承認した中身で1回だけ動かし、動かした中身のハッシュを worktree の git の
//! フォルダの [`SETUP_FILE`] に残す（中身が変わって承認し直したら、もう一度動く）。
//!
//! 似た仕組み：Worktrunk のフック（リポジトリの `.config/wt.toml` は初回に承認が要り、承認したコマンドを
//! PC の `approvals.toml` に記録し、変われば承認し直す。`pre-start` で依存の導入や `.env` を作り、
//! `pre-remove` で片付ける）、Conductor の setup・archive スクリプト（作業場所を作った直後と、しまう前）。

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::slots;

/// フックを書く、リポジトリの中のファイル。
pub const HOOKS_FILE: &str = ".deck/hooks.json";
/// 承認したフックのファイルの中身のハッシュを並べる、clone の共通の git のフォルダの中のファイル。
pub const APPROVALS_FILE: &str = "deck-hooks-approved";
/// フックの出力を足していく、worktree の git のフォルダの中のファイル。
pub const LOG_FILE: &str = "deck-hooks.log";
/// `setup` を動かした中身のハッシュを残す、worktree の git のフォルダの中のファイル。
pub const SETUP_FILE: &str = "deck-hooks-setup";
/// `remove` を動かした中身のハッシュを残す、worktree の git のフォルダの中のファイル。
pub const REMOVE_FILE: &str = "deck-hooks-remove";

/// フックのファイルの大きさの上限。
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// 1つの時機に書けるコマンドの数の上限。
const MAX_COMMANDS: usize = 20;
/// `setup` の1つのコマンドを待つ時間（依存の導入を見込む）。
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "判断待ちで承認して setup を動かす所（#94 の次の PR）から使う"
    )
)]
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// `remove` の1つのコマンドを待つ時間（片付けを長く止めない）。
pub const REMOVE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// フックを動かす時機。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// worktree を作った直後。
    Setup,
    /// 片付けで worktree を外す前。
    Remove,
}

impl Event {
    pub fn name(self) -> &'static str {
        match self {
            Event::Setup => "setup",
            Event::Remove => "remove",
        }
    }

    /// 動かした中身のハッシュを残すファイル。
    fn ran_file(self) -> &'static str {
        match self {
            Event::Setup => SETUP_FILE,
            Event::Remove => REMOVE_FILE,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hooks {
    #[serde(default)]
    pub setup: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

impl Hooks {
    pub fn commands(&self, event: Event) -> &[String] {
        match event {
            Event::Setup => &self.setup,
            Event::Remove => &self.remove,
        }
    }
}

/// worktree に書いてあったフックと、そのファイルの中身のハッシュ（承認の単位）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// ファイルの中身の SHA-256（16進の小文字）。
    pub digest: String,
    pub hooks: Hooks,
}

/// worktree `worktree` の [`HOOKS_FILE`]。ファイルがなければ `None`。読めないとき、形が違うときは
/// 理由を返す（動かさない）。
pub fn declared(worktree: &Path) -> Result<Option<Declared>, String> {
    let path = worktree.join(HOOKS_FILE);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{HOOKS_FILE} を読めない: {error}")),
    };
    // リンクの先（リポジトリの外のファイル）は読まない。
    if !metadata.is_file() {
        return Err(format!("{HOOKS_FILE} が普通のファイルでない"));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{HOOKS_FILE} が大きすぎる（{MAX_FILE_BYTES} バイトまで）"
        ));
    }
    let bytes = fs::read(&path).map_err(|error| format!("{HOOKS_FILE} を読めない: {error}"))?;
    parse(&bytes).map(Some)
}

fn parse(bytes: &[u8]) -> Result<Declared, String> {
    let hooks: Hooks = serde_json::from_slice(bytes)
        .map_err(|error| format!("{HOOKS_FILE} の形が違う: {error}"))?;
    for event in [Event::Setup, Event::Remove] {
        let commands = hooks.commands(event);
        if commands.len() > MAX_COMMANDS {
            return Err(format!(
                "{HOOKS_FILE} の {} のコマンドが多すぎる（{MAX_COMMANDS} 個まで）",
                event.name()
            ));
        }
        if commands
            .iter()
            .any(|command| command.trim().is_empty() || command.contains('\0'))
        {
            return Err(format!(
                "{HOOKS_FILE} の {} に空か使えない文字のコマンドがある",
                event.name()
            ));
        }
    }
    Ok(Declared {
        digest: hex(&Sha256::digest(bytes)),
        hooks,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `path`（clone か、その worktree）の [`APPROVALS_FILE`] の場所。
fn approvals_file(path: &Path) -> Option<PathBuf> {
    Some(slots::common_git_dir(path)?.join(APPROVALS_FILE))
}

/// 中身のハッシュ `digest` のフックが、`path`（clone か、その worktree）の clone で承認されているか。
pub fn is_approved(path: &Path, digest: &str) -> bool {
    approvals_file(path)
        .and_then(|file| fs::read_to_string(file).ok())
        .is_some_and(|text| text.lines().any(|line| line.trim() == digest))
}

/// 中身のハッシュ `digest` のフックを、`path`（clone か、その worktree）の clone で承認したと記録する。
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "判断待ちで承認して setup を動かす所（#94 の次の PR）から使う"
    )
)]
pub fn approve(path: &Path, digest: &str) -> Result<(), String> {
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("フックのハッシュの形が違う".into());
    }
    if is_approved(path, digest) {
        return Ok(());
    }
    let file = approvals_file(path).ok_or("git のフォルダが分からない")?;
    let mut out = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .map_err(|error| format!("{}: {error}", file.display()))?;
    writeln!(out, "{}", digest.to_ascii_lowercase())
        .map_err(|error| format!("{}: {error}", file.display()))
}

/// worktree `worktree` で、まだ動かしていない `event` のフック。書いてあり、コマンドがあり、同じ中身で
/// 動かした記録（[`SETUP_FILE`]・[`REMOVE_FILE`]）がないもの。承認されているかは見ない（呼ぶ側が
/// [`is_approved`] で分ける）。
pub fn pending(worktree: &Path, event: Event) -> Result<Option<Declared>, String> {
    let Some(declared) = declared(worktree)? else {
        return Ok(None);
    };
    if declared.hooks.commands(event).is_empty() {
        return Ok(None);
    }
    let done = deck_agent::git_dir(worktree)
        .and_then(|dir| fs::read_to_string(dir.join(event.ran_file())).ok())
        .is_some_and(|text| text.split_whitespace().next() == Some(declared.digest.as_str()));
    Ok((!done).then_some(declared))
}

/// フックを動かした結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// コマンドがなかった。
    Nothing,
    /// すべて終了コード 0 で終わった。
    Done,
    /// 承認されていないので動かさなかった。
    NotApproved,
    /// `index` 番目（0 から）のコマンドが失敗した（`code` は終了コード。シグナルで終わったら `None`）。
    Failed { index: usize, code: Option<i32> },
    /// `index` 番目のコマンドが時間切れで止めた。
    TimedOut { index: usize },
    /// 動かせなかった（ログを開けない、`sh` を起動できないなど）。
    Error(String),
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Nothing => write!(f, "コマンドなし"),
            Outcome::Done => write!(f, "すべて終わった"),
            Outcome::NotApproved => write!(f, "承認されていないので動かさなかった"),
            Outcome::Failed { index, code } => match code {
                Some(code) => write!(f, "{} 番目のコマンドが終了コード {code} で失敗", index + 1),
                None => write!(f, "{} 番目のコマンドがシグナルで終わった", index + 1),
            },
            Outcome::TimedOut { index } => write!(f, "{} 番目のコマンドが時間切れ", index + 1),
            Outcome::Error(reason) => write!(f, "動かせなかった: {reason}"),
        }
    }
}

/// worktree `worktree` で、承認された `declared` の `event` のコマンドを順に動かす。終わるまで待つ。
/// 動かしたら、結果にかかわらず動かした中身を残す（[`pending`] が同じ中身をもう返さない。失敗しても
/// 起動や片付けのたびに動かし直さない。直すには中身を変えて承認し直す）。
pub fn run(worktree: &Path, declared: &Declared, event: Event, timeout: Duration) -> Outcome {
    if !is_approved(worktree, &declared.digest) {
        log(worktree, event, "承認されていないので動かさない");
        return Outcome::NotApproved;
    }
    let commands = declared.hooks.commands(event);
    if commands.is_empty() {
        return Outcome::Nothing;
    }
    let outcome = run_commands(worktree, commands, event, timeout);
    log(worktree, event, &format!("結果：{outcome}"));
    if let Some(dir) = deck_agent::git_dir(worktree) {
        let line = format!("{} {}\n", declared.digest, now());
        if let Err(error) = fs::write(dir.join(event.ran_file()), line) {
            eprintln!(
                "deck-service: {} に {} の記録を書けない: {error}",
                dir.display(),
                event.name()
            );
        }
    }
    outcome
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// ログの1行を足す。書けなくても続ける。
fn log(worktree: &Path, event: Event, text: &str) {
    if let Some(mut file) = open_log(worktree) {
        let _ = writeln!(file, "[deck {} {}] {text}", now(), event.name());
    }
}

fn open_log(worktree: &Path) -> Option<File> {
    let dir = deck_agent::git_dir(worktree)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LOG_FILE))
        .ok()
}

fn hook_env(worktree: &Path, event: Event) -> Vec<(String, String)> {
    let mut env = slots::slot_of(worktree)
        .map(|slot| slot.env())
        .unwrap_or_default();
    env.push((
        "DECK_WORKTREE".into(),
        worktree.to_string_lossy().into_owned(),
    ));
    env.push(("DECK_HOOK_EVENT".into(), event.name().into()));
    env
}

fn run_commands(worktree: &Path, commands: &[String], event: Event, timeout: Duration) -> Outcome {
    let env = hook_env(worktree, event);
    for (index, command) in commands.iter().enumerate() {
        let Some(mut log_file) = open_log(worktree) else {
            return Outcome::Error("ログを開けない".into());
        };
        let _ = writeln!(log_file, "[deck {} {}] $ {command}", now(), event.name());
        let (Ok(stdout), Ok(stderr)) = (log_file.try_clone(), log_file.try_clone()) else {
            return Outcome::Error("ログを開けない".into());
        };
        let mut child = match Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(worktree)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            // 時間切れで、子と孫をまとめて止めるため。
            .process_group(0)
            .spawn()
        {
            Ok(child) => child,
            Err(error) => return Outcome::Error(format!("sh を起動できない: {error}")),
        };
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    kill_group(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Outcome::TimedOut { index };
                }
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(error) => return Outcome::Error(error.to_string()),
            }
        };
        if !status.success() {
            return Outcome::Failed {
                index,
                code: status.code(),
            };
        }
    }
    Outcome::Done
}

/// プロセスのまとまり `pgid` を止める。`kill` が使えなくても続ける（子は呼ぶ側が止める）。
fn kill_group(pgid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// clone と、その worktree を1つ作る。
    fn worktree(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "develop"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let path = dir.join("wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "feature/a",
                path.to_str().unwrap(),
            ],
        );
        path
    }

    fn write_hooks(worktree: &Path, json: &str) -> Declared {
        fs::create_dir_all(worktree.join(".deck")).unwrap();
        fs::write(worktree.join(HOOKS_FILE), json).unwrap();
        declared(worktree).unwrap().unwrap()
    }

    fn log_text(worktree: &Path) -> String {
        fs::read_to_string(deck_agent::git_dir(worktree).unwrap().join(LOG_FILE))
            .unwrap_or_default()
    }

    #[test]
    fn parse_checks_the_shape() {
        assert!(parse(br#"{"setup": ["a"], "remove": []}"#).is_ok());
        assert!(parse(br#"{}"#).is_ok());
        assert!(parse(br#"{"start": ["a"]}"#).is_err(), "知らない時機");
        assert!(parse(br#"{"setup": [" "]}"#).is_err(), "空のコマンド");
        assert!(parse(br#"{"setup": "a"}"#).is_err(), "配列でない");
        let many = format!(r#"{{"setup": [{}]}}"#, vec![r#""a""#; 21].join(","));
        assert!(parse(many.as_bytes()).is_err(), "多すぎる");
        // 中身が1文字でも変わればハッシュが変わる。
        assert_ne!(
            parse(br#"{"setup": ["a"]}"#).unwrap().digest,
            parse(br#"{"setup": ["a"] }"#).unwrap().digest
        );
    }

    #[test]
    fn no_file_means_no_hooks_and_links_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        assert_eq!(declared(&wt), Ok(None));
        fs::create_dir_all(wt.join(".deck")).unwrap();
        fs::write(dir.path().join("outside.json"), r#"{"setup": ["a"]}"#).unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside.json"), wt.join(HOOKS_FILE)).unwrap();
        assert!(declared(&wt).is_err());
    }

    #[test]
    fn unapproved_hooks_do_not_run_and_approval_is_per_content() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        let declared = write_hooks(&wt, r#"{"setup": ["touch ran"]}"#);
        assert_eq!(
            run(&wt, &declared, Event::Setup, SETUP_TIMEOUT),
            Outcome::NotApproved
        );
        assert!(!wt.join("ran").exists());
        assert!(pending(&wt, Event::Setup).unwrap().is_some());

        // 承認は clone の共通の git のフォルダに残り、ほかの worktree からも見える。
        approve(&wt, &declared.digest).unwrap();
        approve(&wt, &declared.digest).unwrap();
        assert!(is_approved(&dir.path().join("repo"), &declared.digest));
        let approvals =
            fs::read_to_string(dir.path().join("repo/.git").join(APPROVALS_FILE)).unwrap();
        assert_eq!(approvals.lines().count(), 1);

        assert_eq!(
            run(&wt, &declared, Event::Setup, SETUP_TIMEOUT),
            Outcome::Done
        );
        assert!(wt.join("ran").exists());
        // 同じ中身の setup は、もう待っていない。中身が変われば、承認し直すまで動かない。
        assert_eq!(pending(&wt, Event::Setup), Ok(None));
        let changed = write_hooks(&wt, r#"{"setup": ["touch ran2"]}"#);
        assert_eq!(pending(&wt, Event::Setup), Ok(Some(changed.clone())));
        assert!(!is_approved(&wt, &changed.digest));
        assert!(approve(&wt, "not-a-digest").is_err());
    }

    #[test]
    fn commands_get_the_slot_and_stop_at_the_first_failure() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        let git_dir = deck_agent::git_dir(&wt).unwrap();
        fs::write(
            git_dir.join(slots::SLOT_FILE),
            "port=12340\ndb=feature_a_x1y2\n",
        )
        .unwrap();
        let declared = write_hooks(
            &wt,
            r#"{"setup": [
                "echo \"$DECK_PORT $DECK_DB_NAME $DECK_HOOK_EVENT ${GH_TOKEN:-none}\" > env.txt",
                "exit 3",
                "touch never"
            ]}"#,
        );
        approve(&wt, &declared.digest).unwrap();
        assert_eq!(
            run(&wt, &declared, Event::Setup, SETUP_TIMEOUT),
            Outcome::Failed {
                index: 1,
                code: Some(3)
            }
        );
        assert_eq!(
            fs::read_to_string(wt.join("env.txt")).unwrap(),
            "12340 feature_a_x1y2 setup none\n"
        );
        assert!(!wt.join("never").exists());
        let log = log_text(&wt);
        assert!(log.contains("$ exit 3"), "{log}");
        assert!(
            log.contains("2 番目のコマンドが終了コード 3 で失敗"),
            "{log}"
        );
        // 失敗しても、同じ中身では動かし直さない。
        assert_eq!(pending(&wt, Event::Setup), Ok(None));
        // ログは作業フォルダを汚さない。
        assert!(!wt.join(LOG_FILE).exists());
    }

    #[test]
    fn a_command_past_its_time_is_stopped_with_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        let declared = write_hooks(&wt, r#"{"remove": ["(sleep 30; touch late) & sleep 30"]}"#);
        approve(&wt, &declared.digest).unwrap();
        let started = Instant::now();
        assert_eq!(
            run(&wt, &declared, Event::Remove, Duration::from_millis(300)),
            Outcome::TimedOut { index: 0 }
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        // remove は remove の記録だけを書く。
        assert!(!deck_agent::git_dir(&wt).unwrap().join(SETUP_FILE).exists());
        assert_eq!(pending(&wt, Event::Remove), Ok(None));
    }
}
