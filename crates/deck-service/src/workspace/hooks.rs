//! 作業用の worktree のフック（#94）。
//!
//! リポジトリの [`HOOKS_FILE`]（`.deck/hooks.json`）に、worktree を作った直後（`setup`）と、片付けで
//! 外す前（`remove`）に動かすシェルのコマンドを書く。
//!
//! ```json
//! {
//!   "setup": ["npm ci", "cp .env.example .env"],
//!   "remove": ["docker compose down"],
//!   "pre-commit": ["cargo fmt --check"],
//!   "post-commit": ["./scripts/notify.sh"],
//!   "preview": "npm run dev -- --port \"$PORT\""
//! }
//! ```
//!
//! - コマンドは worktree のフォルダで `sh -c` で順に動かす。1つが失敗するか時間切れになったら、
//!   残りは動かさない。時間切れのコマンドは、そのプロセスのまとまり（process group）ごと止める。
//! - 環境変数：worktree のポートの帯と DB 名（[`super::slots::Slot::env`]）、`DECK_WORKTREE`（worktree の
//!   フォルダ）、`DECK_HOOK_EVENT`（`setup`・`remove`・`preview` など）。`preview` には `PORT` も渡す。
//!   サービスの環境の GitHub のトークンは渡さない。
//! - 出力は worktree の git のフォルダの [`LOG_FILE`] に足していく（作業フォルダを汚さない）。
//!
//! フックは任意のコマンドの実行なので、リポジトリから来た中身は、利用者が承認したものだけを動かす。
//! 承認はファイルの中身の SHA-256 で、clone の共通の git のフォルダの [`APPROVALS_FILE`] に記録する
//! （PC ごと、リポジトリには入れない）。中身が1文字でも変われば、承認し直すまで動かさない。
//! `setup` は worktree ごとに、承認した中身で1回だけ動かし、動かした中身のハッシュを worktree の git の
//! フォルダの [`SETUP_FILE`] に残す（中身が変わって承認し直したら、もう一度動く）。
//!
//! `pre-commit`・`post-commit` は、作業用のセッションの中の `git commit` で動く。承認した中身のコマンドを
//! 埋め込んだ小さな sh の shim を worktree の git のフォルダの [`SHIM_DIR`] に書き、作業用のセッションに
//! だけ `GIT_CONFIG_COUNT`・`GIT_CONFIG_KEY_n`・`GIT_CONFIG_VALUE_n` で `core.hooksPath` をそこへ向けて渡す
//! （[`super::slots::Slot::env`]。`includeIf.gitdir:` で、その worktree の git にだけ効かせる。clone の
//! 設定ファイルは書き換えない。Deck 自身の git には渡さない）。shim は、動くときにもともとのフック
//! （`core.hooksPath` か、共通の git のフォルダの `hooks/` の同じ名前の実行できるファイル）を探して呼び、
//! そのあと Deck のコマンドを順に動かす。`pre-commit` の失敗はコミットを止め、`post-commit` は止めない。
//! ほかの名前のもともとのフックには、そのまま渡す shim を置く。
//! 承認していない中身の shim は書かない（中身が変わったら、承認し直すまで前に承認した中身のまま）。
//!
//! `preview` は作っているアプリの dev server の1つのコマンドで、[`super::preview`] が起動・停止する
//! （#102）。ほかの時機と同じく、承認した中身だけを動かす。
//!
//! 知らない名前（Worktrunk の `pre-merge` など）は動かさず、[`unknown_lines`] で知らせる。
//!
//! 似た仕組み：Worktrunk のフック（リポジトリの `.config/wt.toml` は初回に承認が要り、承認したコマンドを
//! PC の `approvals.toml` に記録し、変われば承認し直す。`pre-start` で依存の導入や `.env` を作り、
//! `pre-remove` で片付ける）、Conductor の setup・archive スクリプト（作業場所を作った直後と、しまう前）。

use std::collections::BTreeMap;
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

/// `pre-commit`・`post-commit` の shim を置く、worktree の git のフォルダの中のフォルダ。作業用のセッションの
/// `core.hooksPath` がここを指す。
pub const SHIM_DIR: &str = "deck-hooks";
/// shim が Deck のコマンドを動かしているしるし（中身は承認した中身のハッシュ）。worktree の git のフォルダの
/// 中のファイル。これがあるときだけ、作業用のセッションの `core.hooksPath` を [`SHIM_DIR`] に向ける。
pub const COMMIT_FILE: &str = "deck-hooks-commit";
/// `core.hooksPath` を [`SHIM_DIR`] に向ける git の設定ファイル（worktree の git のフォルダの中）。作業用の
/// セッションに `includeIf.gitdir:` で読ませるので、その worktree の git にだけ効く。
pub const INCLUDE_FILE: &str = "deck-hooks.config";
/// コミットのフックの1つのコマンドを待つ秒数（setup と同じ）。
const COMMIT_TIMEOUT_SECS: u64 = 15 * 60;

/// フックのファイルの大きさの上限。
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// 1つの時機に書けるコマンドの数の上限。
const MAX_COMMANDS: usize = 20;
/// `setup` の1つのコマンドを待つ時間（依存の導入を見込む）。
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
    /// 作業用のセッションの中の `git commit` の前（失敗したらコミットを止める）。
    PreCommit,
    /// 作業用のセッションの中の `git commit` の後（コミットは止めない）。
    PostCommit,
    /// 作っているアプリの dev server（[`super::preview`]。止めるまで動かす。#102）。
    Preview,
}

impl Event {
    pub const ALL: [Event; 5] = [
        Event::Setup,
        Event::Remove,
        Event::PreCommit,
        Event::PostCommit,
        Event::Preview,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Event::Setup => "setup",
            Event::Remove => "remove",
            Event::PreCommit => "pre-commit",
            Event::PostCommit => "post-commit",
            Event::Preview => "preview",
        }
    }

    /// 動かした中身のハッシュを残すファイル。コミットのフックはコミットのたびに動くので残さない。
    fn ran_file(self) -> Option<&'static str> {
        match self {
            Event::Setup => Some(SETUP_FILE),
            Event::Remove => Some(REMOVE_FILE),
            Event::PreCommit | Event::PostCommit | Event::Preview => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Hooks {
    #[serde(default)]
    pub setup: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
    #[serde(default, rename = "pre-commit")]
    pub pre_commit: Vec<String>,
    #[serde(default, rename = "post-commit")]
    pub post_commit: Vec<String>,
    /// 作っているアプリの dev server のコマンド（1つ。[`super::preview`]）。
    #[serde(default)]
    pub preview: Option<String>,
    /// Deck の知らない名前。動かさない（中身のハッシュには入るので、承認の対象ではある）。
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

impl Hooks {
    pub fn commands(&self, event: Event) -> &[String] {
        match event {
            Event::Setup => &self.setup,
            Event::Remove => &self.remove,
            Event::PreCommit => &self.pre_commit,
            Event::PostCommit => &self.post_commit,
            Event::Preview => self.preview.as_slice(),
        }
    }

    /// コミットの前後のフックが書いてあるか。
    pub fn has_commit_hooks(&self) -> bool {
        !self.pre_commit.is_empty() || !self.post_commit.is_empty()
    }
}

/// 知らない名前ごとの1行（Deck では何がその役かの手がかりを付ける）。名前がなければ空。
pub fn unknown_lines(hooks: &Hooks) -> Vec<String> {
    hooks
        .unknown
        .keys()
        .map(|name| {
            let shown: String = name
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(60)
                .collect();
            let hint = match name.as_str() {
                "switch" | "pre-switch" | "post-switch" => {
                    "Deck は worktree を切り替えない（作業ごとに worktree を作る）。始めるときのコマンドは setup に書く"
                }
                "pre-merge" => "Deck ではマージの前の確かめは CI の必須のチェックが受け持つ。CI に書く",
                "post-merge" => "Deck ではマージのあとの片付けは remove（worktree を外す前）が受け持つ",
                _ => "Deck の知らない時機",
            };
            format!("{HOOKS_FILE} の「{shown}」は動かさない：{hint}")
        })
        .collect()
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
    // serde の文には、書いてあった値（コマンドの中の鍵など）がそのまま入るので、場所だけを出す。
    let hooks: Hooks = serde_json::from_slice(bytes).map_err(|error| {
        format!(
            "{HOOKS_FILE} の形が違う（{} 行 {} 列）",
            error.line(),
            error.column()
        )
    })?;
    for event in Event::ALL {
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

pub(crate) fn hex(bytes: &[u8]) -> String {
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
    let Some(ran_file) = event.ran_file() else {
        return Ok(Some(declared));
    };
    let done = deck_agent::git_dir(worktree)
        .and_then(|dir| fs::read_to_string(dir.join(ran_file)).ok())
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
    if let (Some(dir), Some(ran_file)) = (deck_agent::git_dir(worktree), event.ran_file()) {
        let line = format!("{} {}\n", declared.digest, now());
        if let Err(error) = fs::write(dir.join(ran_file), line) {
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

/// Deck が動かすフックの環境変数。`core.hooksPath` の向け先（作業用のセッションにだけ渡す）は入れない。
pub(super) fn hook_env(worktree: &Path, event: Event) -> Vec<(String, String)> {
    let mut env = slots::slot_of(worktree)
        .map(|mut slot| {
            slot.hooks_path = None;
            slot.env()
        })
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

/// `text` を sh の1つの引数として書く（`'` で囲む）。
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// shim を置くフォルダに、いつも置くフックの名前（githooks(5)）。もともとのフックがなければ何もしない。
const SHIM_NAMES: [&str; 22] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "p4-pre-submit",
];

/// 何度も呼ばれる名前。もともとのフックがあるときだけ shim を置く（ないのに毎回 sh を起こさない）。
const FREQUENT_NAMES: [&str; 2] = ["reference-transaction", "post-index-change"];

/// shim を書くのを1つずつにする（承認と起動が同時に来ても、書きかけを置かない）。
fn shim_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(Default::default)
}

/// worktree `worktree` のもともとのフックのフォルダ（今の時点）。`core.hooksPath` があればそれ（相対なら
/// worktree から）、なければ共通の git のフォルダの `hooks/`。Deck 自身の git で読む。shim は動くときに
/// もう一度探すので、ここでは [`FREQUENT_NAMES`] の shim を置くかを決めるだけに使う。
fn original_hooks_dir(worktree: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["config", "--type=path", "--get", "core.hooksPath"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let configured = String::from_utf8(out.stdout).ok()?;
    let configured = configured.trim_end_matches('\n');
    if out.status.success() && !configured.is_empty() {
        let path = Path::new(configured);
        return Some(if path.is_absolute() {
            path.to_path_buf()
        } else {
            worktree.join(path)
        });
    }
    Some(slots::common_git_dir(worktree)?.join("hooks"))
}

/// 作業用のセッションの `core.hooksPath` を向ける先。worktree の git のフォルダ `git_dir` に、Deck の
/// コマンドを動かす shim（[`COMMIT_FILE`] のしるし）と、向け先を書いた [`INCLUDE_FILE`] があるときだけ。
pub(super) fn active_shim_dir(git_dir: &Path) -> Option<PathBuf> {
    let dir = git_dir.join(SHIM_DIR);
    (git_dir.join(COMMIT_FILE).is_file()
        && git_dir.join(INCLUDE_FILE).is_file()
        && dir.join(Event::PreCommit.name()).is_file())
    .then(|| fs::canonicalize(&dir).unwrap_or(dir))
}

/// git の設定ファイルの値として書く（`"` で囲む）。
fn config_quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// worktree `worktree` の `pre-commit`・`post-commit` の shim を、今の [`HOOKS_FILE`] に合わせる。
///
/// - 承認された中身：その中身のコマンドで shim を書く。コミットのフックがなければ、もともとのフックへ
///   渡すだけの shim にして、しるしを消す（次に起こすセッションからは向けない）。
/// - ファイルがない、承認されていない中身にコミットのフックがない：前に書いた shim があれば、渡すだけ
///   にしてしるしを消す（動かすコマンドが減るだけなので、承認は要らない）。
/// - 承認されていない中身にコミットのフックがある、読めない中身：何も変えない（前に承認した中身のまま）。
///
/// 動いているセッションが向けているかもしれないので、shim のフォルダは消さない（消すと、そのセッションで
/// もともとのフックまで動かなくなる）。作業用の worktree を渡すときと、承認したときに呼ぶ。
pub fn sync_commit_shims(worktree: &Path) -> Result<(), String> {
    let Some(git_dir) = deck_agent::git_dir(worktree) else {
        return Ok(());
    };
    let declared = match declared(worktree) {
        Ok(Some(declared)) => declared,
        Ok(None) => return write_shims(worktree, &git_dir, None),
        Err(_) => return Ok(()),
    };
    if !is_approved(worktree, &declared.digest) {
        if declared.hooks.has_commit_hooks() {
            return Ok(());
        }
        return write_shims(worktree, &git_dir, None);
    }
    write_shims(worktree, &git_dir, Some(&declared))
}

fn write_shims(worktree: &Path, git_dir: &Path, declared: Option<&Declared>) -> Result<(), String> {
    let _guard = shim_lock().lock().unwrap_or_else(|e| e.into_inner());
    let active = declared.filter(|declared| declared.hooks.has_commit_hooks());
    let dir = git_dir.join(SHIM_DIR);
    let marker = git_dir.join(COMMIT_FILE);
    if active.is_none() && !dir.exists() {
        return remove_if_exists(&marker);
    }
    // しるしを先に消してから書き、書き終えてからしるしを置く（書きかけの shim に向けない）。
    if active.is_none() {
        remove_if_exists(&marker)?;
    }
    let worktree_text = worktree.to_str().ok_or("worktree のパスが UTF-8 でない")?;
    let log = git_dir.join(LOG_FILE);
    let log_text = log.to_str().ok_or("git のフォルダのパスが UTF-8 でない")?;
    fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let dir = fs::canonicalize(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let dir_text = dir
        .to_str()
        .ok_or("git のフォルダのパスが UTF-8 でない")?
        .to_owned();

    let mut names: Vec<&str> = SHIM_NAMES.to_vec();
    if let Some(orig) = original_hooks_dir(worktree) {
        for name in FREQUENT_NAMES {
            if is_executable(&orig.join(name)) {
                names.push(name);
            }
        }
    }
    let env = slots::slot_of(worktree)
        .map(|mut slot| {
            slot.hooks_path = None;
            slot.env()
        })
        .unwrap_or_default();
    for name in &names {
        let commands = match active {
            Some(declared) if *name == Event::PreCommit.name() => Some((
                Event::PreCommit,
                declared.hooks.commands(Event::PreCommit),
                declared.digest.as_str(),
            )),
            Some(declared) if *name == Event::PostCommit.name() => Some((
                Event::PostCommit,
                declared.hooks.commands(Event::PostCommit),
                declared.digest.as_str(),
            )),
            _ => None,
        };
        let script = shim_script(name, &dir_text, commands, worktree_text, log_text, &env);
        write_executable(&dir.join(name), &script)?;
    }
    // ほかの名前のファイル（前に置いた shim や書きかけ）は消す（このフォルダは Deck のもの）。
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !names.contains(&name.as_str()) {
            let _ = fs::remove_file(entry.path());
        }
    }
    if let Some(declared) = active {
        // この worktree の git のフォルダのときだけ `core.hooksPath` を向ける設定（Slot::env が
        // `includeIf.gitdir:` で読ませる）。ほかのリポジトリの git には効かない。
        let include = git_dir.join(INCLUDE_FILE);
        let text = format!("[core]\n\thooksPath = {}\n", config_quote(&dir_text));
        let tmp = include.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&tmp, text).map_err(|error| format!("{}: {error}", tmp.display()))?;
        fs::rename(&tmp, &include).map_err(|error| format!("{}: {error}", include.display()))?;
        fs::write(&marker, format!("{}\n", declared.digest))
            .map_err(|error| format!("{}: {error}", marker.display()))?;
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// 書きかけを読ませないよう、別の名前に書いてから置き換える。
fn write_executable(path: &Path, text: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension(format!("deck-tmp{}", std::process::id()));
    fs::write(&tmp, text).map_err(|error| format!("{}: {error}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("{}: {error}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|error| format!("{}: {error}", path.display()))
}

/// shim の中身。動くときにもともとのフックのフォルダを探して `name` を呼び、そのあと `commands`（承認した
/// 中身のコミットのフック）を順に動かす。もともとのフォルダは、`core.hooksPath` の値のうち、この shim の
/// フォルダ（`shims`）でない最後のもの。なければ共通の git のフォルダの `hooks/`。
fn shim_script(
    name: &str,
    shims: &str,
    commands: Option<(Event, &[String], &str)>,
    worktree: &str,
    log: &str,
    env: &[(String, String)],
) -> String {
    let mut s = String::from("#!/bin/sh\n");
    s.push_str(&format!(
        "# Deck が書いた shim（{HOOKS_FILE}、#94）。Deck が書き直すので、手で変えない。\n"
    ));
    s.push_str(&format!("shims={}\n", sh_quote(shims)));
    s.push_str(
        r#"orig=$(git config --type=path --get-all core.hooksPath 2>/dev/null | grep -vxF -- "$shims" | tail -n 1)
if [ -z "$orig" ]; then
	orig="$(git rev-parse --git-common-dir 2>/dev/null)/hooks"
fi
if [ "$orig" = "$shims" ]; then
	orig=/nonexistent
fi
"#,
    );
    let call = format!("\"$orig/{name}\" \"$@\"");
    let Some((event, commands, digest)) = commands.filter(|(_, c, _)| !c.is_empty()) else {
        // Deck のコマンドがなければ、もともとのフックにそのまま渡す。
        s.push_str(&format!("[ -x \"$orig/{name}\" ] || exit 0\nexec {call}\n"));
        return s;
    };
    let stops = event == Event::PreCommit;
    s.push_str(&format!("# 承認した中身：{digest}\n"));
    if stops {
        s.push_str(&format!(
            "if [ -x \"$orig/{name}\" ]; then\n\t{call} || exit $?\nfi\n"
        ));
    } else {
        s.push_str(&format!("if [ -x \"$orig/{name}\" ]; then\n\t{call}\nfi\n"));
    }
    s.push_str(&format!("log={}\n", sh_quote(log)));
    s.push_str(&format!(
        "export DECK_HOOK_EVENT={}\n",
        sh_quote(event.name())
    ));
    s.push_str(&format!("export DECK_WORKTREE={}\n", sh_quote(worktree)));
    for (key, value) in env {
        if key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            s.push_str(&format!("export {key}={}\n", sh_quote(value)));
        }
    }
    s.push_str("unset GH_TOKEN GITHUB_TOKEN\n");
    s.push_str(&format!(
        r#"deck_now() {{ date +%s 2>/dev/null || echo 0; }}
deck_say() {{ printf '[deck %s %s] %s\n' "$(deck_now)" "$DECK_HOOK_EVENT" "$1" >>"$log"; }}
if timeout -k 1 1 true >/dev/null 2>&1; then deck_timeout=1; else deck_timeout=0; fi
deck_run() {{
	deck_say "\$ $1"
	if [ "$deck_timeout" = 1 ]; then
		timeout -k 10 {COMMIT_TIMEOUT_SECS} sh -c "$1" </dev/null >>"$log" 2>&1
	else
		sh -c "$1" </dev/null >>"$log" 2>&1
	fi
}}
deck_fail() {{
	if [ "$deck_timeout" = 1 ] && {{ [ "$2" = 124 ] || [ "$2" = 137 ]; }}; then
		deck_msg="$1 番目のコマンドが時間切れ（終了コード $2）"
	else
		deck_msg="$1 番目のコマンドが終了コード $2 で失敗"
	fi
	deck_say "結果：$deck_msg"
"#
    ));
    if stops {
        s.push_str(&format!(
            "\tprintf 'deck: {HOOKS_FILE} の pre-commit の%sので、コミットを止めた（出力は %s）\\n' \"$deck_msg\" \"$log\" >&2\n\texit 1\n}}\n"
        ));
    } else {
        s.push_str("\texit 0\n}\n");
    }
    for (index, command) in commands.iter().enumerate() {
        s.push_str(&format!(
            "deck_run {} || deck_fail {} \"$?\"\n",
            sh_quote(command),
            index + 1
        ));
    }
    s.push_str("deck_say \"結果：すべて終わった\"\nexit 0\n");
    s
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
        // 知らない名前は読める（動かさない）。
        let unknown = parse(br#"{"pre-merge": ["a"], "post-merge": 1, "setup": ["b"]}"#).unwrap();
        assert_eq!(unknown.hooks.setup, vec!["b".to_string()]);
        let lines = unknown_lines(&unknown.hooks);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains("post-merge") && lines[0].contains("remove"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("pre-merge") && lines[1].contains("CI"),
            "{lines:?}"
        );
        assert!(
            unknown_lines(&parse(br#"{"switch": []}"#).unwrap().hooks)[0].contains("切り替えない")
        );
        assert!(unknown_lines(&parse(br#"{"setup": []}"#).unwrap().hooks).is_empty());
        assert!(parse(br#"{"pre-commit": [""]}"#).is_err(), "空のコマンド");
        assert!(parse(br#"[]"#).is_err(), "オブジェクトでない");
        assert!(parse(br#"{"setup": [" "]}"#).is_err(), "空のコマンド");
        assert!(parse(br#"{"setup": "a"}"#).is_err(), "配列でない");
        // preview は1つのコマンド（文字列）。知らない名前ではない。
        let preview = parse(br#"{"preview": "npm run dev"}"#).unwrap();
        assert_eq!(preview.hooks.preview.as_deref(), Some("npm run dev"));
        assert_eq!(preview.hooks.commands(Event::Preview), ["npm run dev"]);
        assert!(unknown_lines(&preview.hooks).is_empty());
        assert!(parse(br#"{"preview": ["a"]}"#).is_err(), "文字列でない");
        // 書いてあった値（コマンドの中の鍵など）は、わけに出さない。
        let error = parse(b"{\n\"setup\": \"curl -H secret\"}").unwrap_err();
        assert!(
            error.contains("形が違う（2 行") && !error.contains("secret"),
            "{error}"
        );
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

    /// worktree にポートの帯を記録する（作業用のセッションの環境変数は、この記録から作る）。
    fn record_slot(worktree: &Path) {
        fs::write(
            deck_agent::git_dir(worktree)
                .unwrap()
                .join(slots::SLOT_FILE),
            "port=12340\ndb=feature_a_x1y2\n",
        )
        .unwrap();
    }

    /// 作業用のセッションと同じ環境変数（[`slots::slot_of`] の `env`）で `git commit` する。
    fn session_commit(worktree: &Path, file: &str) -> bool {
        fs::write(worktree.join(file), file).unwrap();
        git(worktree, &["add", file]);
        let env = slots::slot_of(worktree)
            .map(|s| s.env())
            .unwrap_or_default();
        Command::new("git")
            .arg("-C")
            .arg(worktree)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "-m",
                file,
            ])
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    fn commit_count(worktree: &Path) -> usize {
        let out = Command::new("git")
            .arg("-C")
            .arg(worktree)
            .args(["rev-list", "--count", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn write_executable_hook(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_executable(path, &format!("#!/bin/sh\n{body}\n")).unwrap();
    }

    #[test]
    fn approved_pre_commit_failure_stops_the_commit_and_post_commit_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        record_slot(&wt);
        let marks = dir.path().join("marks");
        let json = serde_json::json!({
            "pre-commit": [format!(
                "echo \"pre $DECK_HOOK_EVENT $DECK_PORT ${{GH_TOKEN:-none}}\" >> {}; test -f allow",
                marks.display()
            )],
            "post-commit": [format!("echo post >> {}; exit 5", marks.display()), "touch never"],
        });
        let declared = write_hooks(&wt, &json.to_string());
        approve(&wt, &declared.digest).unwrap();
        sync_commit_shims(&wt).unwrap();
        let shims = slots::slot_of(&wt).unwrap().hooks_path.unwrap();
        assert!(shims.ends_with(SHIM_DIR));

        let before = commit_count(&wt);
        assert!(!session_commit(&wt, "a.txt"), "pre-commit の失敗で止まる");
        assert_eq!(commit_count(&wt), before);
        assert!(log_text(&wt).contains("1 番目のコマンドが終了コード 1 で失敗"));

        fs::write(wt.join("allow"), "").unwrap();
        assert!(
            session_commit(&wt, "a.txt"),
            "post-commit の失敗では止まらない"
        );
        assert_eq!(commit_count(&wt), before + 1);
        assert_eq!(
            fs::read_to_string(&marks).unwrap(),
            "pre pre-commit 12340 none\npre pre-commit 12340 none\npost\n"
        );
        assert!(!wt.join("never").exists(), "失敗したら残りは動かさない");
        let log = log_text(&wt);
        assert!(
            log.contains("[deck") && log.contains("post-commit"),
            "{log}"
        );
        assert!(log.contains("終了コード 5"), "{log}");
    }

    #[test]
    fn the_original_hook_runs_first_from_the_hooks_folder_and_from_core_hooks_path() {
        for configured in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let wt = worktree(dir.path());
            record_slot(&wt);
            let marks = dir.path().join("marks");
            let originals = if configured {
                git(&wt, &["config", "core.hooksPath", ".githooks"]);
                wt.join(".githooks")
            } else {
                dir.path().join("repo/.git/hooks")
            };
            write_executable_hook(
                &originals.join("pre-commit"),
                &format!(
                    "echo orig >> {}; [ ! -f {}/stop ]",
                    marks.display(),
                    dir.path().display()
                ),
            );
            write_executable_hook(
                &originals.join("commit-msg"),
                &format!("echo msg >> {}", marks.display()),
            );
            let declared = write_hooks(
                &wt,
                &serde_json::json!({ "pre-commit": [format!("echo deck >> {}", marks.display())] })
                    .to_string(),
            );
            approve(&wt, &declared.digest).unwrap();
            sync_commit_shims(&wt).unwrap();
            if configured {
                git(&wt, &["add", ".githooks"]);
            }

            assert!(session_commit(&wt, "a.txt"), "configured={configured}");
            assert_eq!(
                fs::read_to_string(&marks).unwrap(),
                "orig\ndeck\nmsg\n",
                "もともとの pre-commit、Deck、ほかのフック（configured={configured}）"
            );
            // もともとのフックの失敗でも止まり、Deck のコマンドは動かさない。
            fs::write(dir.path().join("stop"), "").unwrap();
            assert!(!session_commit(&wt, "b.txt"));
            assert_eq!(
                fs::read_to_string(&marks).unwrap(),
                "orig\ndeck\nmsg\norig\n"
            );
        }
    }

    #[test]
    fn unapproved_or_changed_content_keeps_the_last_approved_shims() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        record_slot(&wt);
        let marks = dir.path().join("marks");
        let hooks_for = |word: &str| {
            serde_json::json!({ "pre-commit": [format!("echo {word} >> {}", marks.display())] })
                .to_string()
        };
        let git_dir = deck_agent::git_dir(&wt).unwrap();

        // 承認していない中身の shim は書かない。
        let first = write_hooks(&wt, &hooks_for("one"));
        sync_commit_shims(&wt).unwrap();
        assert!(!git_dir.join(SHIM_DIR).exists());
        assert_eq!(slots::slot_of(&wt).unwrap().hooks_path, None);
        assert!(session_commit(&wt, "a.txt"));
        assert!(!marks.exists());

        approve(&wt, &first.digest).unwrap();
        sync_commit_shims(&wt).unwrap();
        assert!(slots::slot_of(&wt).unwrap().hooks_path.is_some());

        // 中身が変わっても、承認し直すまでは前に承認した中身のまま。
        let second = write_hooks(&wt, &hooks_for("two"));
        sync_commit_shims(&wt).unwrap();
        assert!(session_commit(&wt, "b.txt"));
        assert_eq!(fs::read_to_string(&marks).unwrap(), "one\n");
        assert_eq!(
            fs::read_to_string(git_dir.join(COMMIT_FILE))
                .unwrap()
                .trim(),
            first.digest
        );
        approve(&wt, &second.digest).unwrap();
        sync_commit_shims(&wt).unwrap();
        assert!(session_commit(&wt, "c.txt"));
        assert_eq!(fs::read_to_string(&marks).unwrap(), "one\ntwo\n");

        // ファイルを消したら、shim はもともとのフックへ渡すだけになり、次のセッションからは向けない。
        fs::remove_file(wt.join(HOOKS_FILE)).unwrap();
        sync_commit_shims(&wt).unwrap();
        assert_eq!(slots::slot_of(&wt).unwrap().hooks_path, None);
        assert!(!git_dir.join(COMMIT_FILE).exists());
        let shim = fs::read_to_string(git_dir.join(SHIM_DIR).join("pre-commit")).unwrap();
        assert!(!shim.contains("two") && shim.contains("exec"), "{shim}");
    }

    #[test]
    fn deck_own_git_and_hooks_get_no_hooks_path() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        record_slot(&wt);
        let declared = write_hooks(
            &wt,
            r#"{"pre-commit": ["true"], "setup": ["env > env.txt"]}"#,
        );
        approve(&wt, &declared.digest).unwrap();
        sync_commit_shims(&wt).unwrap();
        let shims = slots::slot_of(&wt).unwrap().hooks_path.unwrap();
        // 作業用のセッションの環境だけに入る。
        let env = slots::slot_of(&wt).unwrap().env();
        assert!(
            env.iter().any(
                |(k, v)| k.starts_with("GIT_CONFIG_KEY_") && v.starts_with("includeIf.gitdir:")
            )
        );
        let include = deck_agent::git_dir(&wt).unwrap().join(INCLUDE_FILE);
        assert!(
            fs::read_to_string(include)
                .unwrap()
                .contains(shims.to_str().unwrap())
        );
        // Deck が動かすフックの環境には入らない。
        assert!(
            !hook_env(&wt, Event::Setup)
                .iter()
                .any(|(k, _)| k.starts_with("GIT_CONFIG"))
        );
        assert_eq!(
            run(&wt, &declared, Event::Setup, SETUP_TIMEOUT),
            Outcome::Done
        );
        let seen = fs::read_to_string(wt.join("env.txt")).unwrap();
        assert!(!seen.contains(SHIM_DIR), "{seen}");
        // clone の設定ファイルは書き換えない（Deck 自身の git は、もともとの向け先のまま）。
        let out = Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["config", "--get", "core.hooksPath"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
    }

    /// 作業用のセッションの向け先は、その worktree の git にだけ効く。同じセッションで別のリポジトリ
    /// （clone 本体、テストの一時のリポジトリ）でコミットしても、Deck のコマンドは動かず、そのリポジトリ
    /// のフックが動く。
    #[test]
    fn the_session_override_reaches_only_its_own_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        record_slot(&wt);
        let marks = dir.path().join("marks");
        let declared = write_hooks(
            &wt,
            &serde_json::json!({ "pre-commit": [format!("echo deck >> {}", marks.display())] })
                .to_string(),
        );
        approve(&wt, &declared.digest).unwrap();
        sync_commit_shims(&wt).unwrap();
        let env = slots::slot_of(&wt).unwrap().env();

        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        git(&other, &["init", "--quiet"]);
        write_executable_hook(
            &other.join(".git/hooks/pre-commit"),
            &format!("echo other >> {}", marks.display()),
        );
        for repo in [other.clone(), dir.path().join("repo")] {
            fs::write(repo.join("x.txt"), "x").unwrap();
            git(&repo, &["add", "x.txt"]);
            let status = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(["commit", "--quiet", "-m", "x"])
                .envs(env.iter().cloned())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "{}", repo.display());
        }
        assert_eq!(fs::read_to_string(&marks).unwrap(), "other\n");
        assert!(session_commit(&wt, "a.txt"));
        assert_eq!(fs::read_to_string(&marks).unwrap(), "other\ndeck\n");
    }

    /// 承認していない中身でも、コミットのフックを消しただけなら、前の pre-commit はもう動かさない
    /// （動かすコマンドが減るだけ）。shim を書いたあとに足したもともとのフックも動く。
    #[test]
    fn dropping_commit_hooks_needs_no_approval_and_new_originals_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree(dir.path());
        record_slot(&wt);
        let marks = dir.path().join("marks");
        let declared = write_hooks(
            &wt,
            &serde_json::json!({ "pre-commit": [format!("echo deck >> {}", marks.display())] })
                .to_string(),
        );
        approve(&wt, &declared.digest).unwrap();
        sync_commit_shims(&wt).unwrap();
        // 書いたあとで、もともとのフックを足す。
        write_executable_hook(
            &dir.path().join("repo/.git/hooks/commit-msg"),
            &format!("echo msg >> {}", marks.display()),
        );
        assert!(session_commit(&wt, "a.txt"));
        assert_eq!(fs::read_to_string(&marks).unwrap(), "deck\nmsg\n");

        // 前に起こしたセッションの環境（まだ shim に向けている）を取っておく。
        let old_env = slots::slot_of(&wt).unwrap().env();
        write_hooks(&wt, r#"{"remove": ["true"]}"#);
        sync_commit_shims(&wt).unwrap();
        assert_eq!(slots::slot_of(&wt).unwrap().hooks_path, None);
        // まだ向けているセッションでも、Deck のコマンドは動かず、もともとのフックは動く。
        fs::write(wt.join("b.txt"), "b").unwrap();
        git(&wt, &["add", "b.txt"]);
        let status = Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["commit", "--quiet", "-m", "b"])
            .envs(old_env)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read_to_string(&marks).unwrap(), "deck\nmsg\nmsg\n");
    }
}
