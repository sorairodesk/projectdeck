//! 作業のセッションを動かす Claude のアカウント（#646 の①②⑤）。
//!
//! Claude Code は `CLAUDE_CONFIG_DIR` のフォルダごとに、ログイン・設定・会話の記録を分けて持つ（公式の
//! 「Log in with multiple accounts」）。企画ごとにそのフォルダを決めておき、作業のセッションの起動に
//! 渡す。Deck が持つのはアカウントの名前とフォルダの道のりだけで、トークンの値は持たない。
//!
//! 環境に `CLAUDE_CODE_OAUTH_TOKEN`・`ANTHROPIC_API_KEY`・`ANTHROPIC_AUTH_TOKEN` があると、フォルダの
//! ログインより先にそちらが使われる（公式の認証の優先順で、`/login` のログインは最後）。なので
//! フォルダを渡すときは、この3つを外す（サービスの PC では子の環境から、別の端末では
//! `~/.config/deck/env` を読んだあとに `unset`）。
//!
//! 起こす前には、その端末でフォルダがあり、ログインできているかを確かめる（[`LoginCheck`]）。だめなら
//! 既定のアカウントへ黙って回さず、呼ぶ側がその作業を始めない。

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{RemoteHost, shell_quote, ssh_args_with};

/// Claude Code の設定のフォルダを渡す環境変数。
pub const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

/// `CLAUDE_CONFIG_DIR` のログインより先に使われる、環境の資格情報（公式の認証の優先順の2・3・5番目）。
/// アカウントのフォルダを渡すときは外す。
pub const CLAUDE_TOKEN_VARS: [&str; 3] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
];

/// 端末でフォルダがないときに、確かめのシェルが返す終了コード（`claude auth status` は 0 か 1 を返す）。
const NO_FOLDER_CODE: i32 = 97;

/// 確かめを待つ時間の既定。
pub const DEFAULT_LOGIN_CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// 作業のセッションを動かすアカウント。`config_dir` は、そのセッションが動く端末の上の道のり（絶対の
/// 道か、`~/` で始まる道。`~/` はその端末の `$HOME` として読む）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeAccount {
    /// 設定に書いた名前（起動の記録のハッシュにはこれだけを入れる）。
    pub name: String,
    pub config_dir: String,
}

impl ClaudeAccount {
    /// 道のりが渡せる形か（絶対の道か `~/` で始まる道で、制御文字がない）。設定を読む側と同じ決まりを、
    /// 起動する側でも守る。
    pub fn check_dir(dir: &str) -> Result<(), String> {
        let rest = dir.strip_prefix("~/").unwrap_or(dir);
        let ok = (dir.starts_with('/') || dir.starts_with("~/"))
            && !rest.trim_matches('/').is_empty()
            && !dir.chars().any(char::is_control);
        if ok {
            Ok(())
        } else {
            Err(format!(
                "Claude のアカウントのフォルダは、制御文字のない絶対の道か ~/ で始まる道で書く: {dir:?}"
            ))
        }
    }

    /// サービスの PC での道のり。`~/` は `home`（サービスの `$HOME`）で読む。
    pub fn local_dir(&self, home: Option<&OsStr>) -> Result<PathBuf, String> {
        Self::check_dir(&self.config_dir)?;
        match self.config_dir.strip_prefix("~/") {
            Some(rest) => {
                let home = home
                    .filter(|home| !home.is_empty())
                    .ok_or("HOME がないので ~/ のフォルダを読めない")?;
                Ok(Path::new(home).join(rest))
            }
            None => Ok(PathBuf::from(&self.config_dir)),
        }
    }

    /// 別の端末で打つコマンドの頭に付ける文。`~/.config/deck/env` を読んだあと（[`crate::REMOTE_PRELUDE`]
    /// のあと）に置くので、そこにあるトークンも外れる。
    pub fn remote_prefix(&self) -> Result<String, String> {
        Self::check_dir(&self.config_dir)?;
        let value = match self.config_dir.strip_prefix("~/") {
            Some(rest) => format!("\"$HOME\"/{}", shell_quote(rest)),
            None => shell_quote(&self.config_dir),
        };
        Ok(format!(
            "unset {}; {CLAUDE_CONFIG_DIR}={value}; export {CLAUDE_CONFIG_DIR}; ",
            CLAUDE_TOKEN_VARS.join(" ")
        ))
    }
}

/// 起こす前の確かめの結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginState {
    /// `claude auth status` がログインできていると答えた。
    Ready,
    /// フォルダはあるが、この版の CLI では `claude auth status` で確かめられなかった。起動に任せ、起動の
    /// 失敗はそのまま断りとして扱う。
    FolderOnly,
    /// その端末にフォルダがない。
    NoFolder,
    /// フォルダはあるが、ログインしていない（`claude auth status` が 1 で、認証の方法が `none`）。
    NotLoggedIn,
    /// 確かめられなかった（端末に入れない、時間切れなど）。理由はログに出す文。
    Unchecked(String),
}

impl LoginState {
    /// このアカウントで起こしてよいか。
    pub fn startable(&self) -> bool {
        matches!(self, Self::Ready | Self::FolderOnly)
    }
}

/// アカウントのフォルダのログインを確かめる。試験では偽物に差し替える。
pub trait LoginCheck: Send + Sync {
    /// `remote` が `None` ならサービスの PC で、あればその端末で、`account` のフォルダを確かめる。
    fn check(&self, remote: Option<&RemoteHost>, account: &ClaudeAccount) -> LoginState;
}

/// `claude auth status` を、アカウントのフォルダを渡して動かして確かめる。終了コードは 0 がログイン
/// できている、1 がしていない（公式の CLI reference）。それ以外と、1 でも JSON を返さないとき（古い版で
/// `auth` を知らない）は、フォルダの有無だけで決める。
#[derive(Debug, Clone)]
pub struct ProcessLoginCheck {
    pub program: PathBuf,
    pub ssh_program: PathBuf,
    pub timeout: Duration,
}

impl Default for ProcessLoginCheck {
    fn default() -> Self {
        Self {
            program: PathBuf::from("claude"),
            ssh_program: PathBuf::from("ssh"),
            timeout: DEFAULT_LOGIN_CHECK_TIMEOUT,
        }
    }
}

impl LoginCheck for ProcessLoginCheck {
    fn check(&self, remote: Option<&RemoteHost>, account: &ClaudeAccount) -> LoginState {
        match remote {
            None => self.check_local(account),
            Some(remote) => self.check_remote(remote, account),
        }
    }
}

impl ProcessLoginCheck {
    fn check_local(&self, account: &ClaudeAccount) -> LoginState {
        let home = std::env::var_os("HOME");
        let dir = match account.local_dir(home.as_deref()) {
            Ok(dir) => dir,
            Err(reason) => return LoginState::Unchecked(reason),
        };
        if !dir.is_dir() {
            return LoginState::NoFolder;
        }
        let mut command = Command::new(&self.program);
        command
            .args(["auth", "status"])
            .current_dir(&dir)
            .env(CLAUDE_CONFIG_DIR, &dir);
        for key in CLAUDE_TOKEN_VARS {
            command.env_remove(key);
        }
        // 親のセッションの変数は、起動と同じく渡さない。
        for key in crate::process::inherited_session_env(std::env::vars_os()) {
            command.env_remove(key);
        }
        match run(command, self.timeout) {
            Ok(done) => read_status(done, true),
            Err(reason) => LoginState::Unchecked(reason),
        }
    }

    fn check_remote(&self, remote: &RemoteHost, account: &ClaudeAccount) -> LoginState {
        let prefix = match account.remote_prefix() {
            Ok(prefix) => prefix,
            Err(reason) => return LoginState::Unchecked(reason),
        };
        if remote.program.is_empty() {
            return LoginState::Unchecked("端末の claude のパスがない".into());
        }
        let script = format!(
            "{prefix}if [ ! -d \"${CLAUDE_CONFIG_DIR}\" ]; then exit {NO_FOLDER_CODE}; fi; \
             exec {} auth status",
            shell_quote(&remote.program)
        );
        let args = match ssh_args_with(&remote.keys, &remote.ssh, &script) {
            Ok(args) => args,
            Err(error) => return LoginState::Unchecked(error.to_string()),
        };
        let mut command = Command::new(&self.ssh_program);
        command.args(args);
        match run(command, self.timeout) {
            Ok(done) if done.code == Some(NO_FOLDER_CODE) => LoginState::NoFolder,
            // ssh 自身の失敗（入れない・切れた）。
            Ok(done) if done.code == Some(255) => {
                LoginState::Unchecked(format!("{} に SSH で入れない", remote.host))
            }
            Ok(done) => read_status(done, true),
            Err(reason) => LoginState::Unchecked(reason),
        }
    }
}

/// 終わったプロセスの終了コードと標準出力。
struct Done {
    code: Option<i32>,
    stdout: String,
}

/// `claude auth status` の答えを読む。`folder` はフォルダがあると分かっているか。
fn read_status(done: Done, folder: bool) -> LoginState {
    match done.code {
        Some(0) => LoginState::Ready,
        Some(1) if says_logged_out(&done.stdout) => LoginState::NotLoggedIn,
        _ if folder => LoginState::FolderOnly,
        _ => LoginState::Unchecked("claude auth status の答えを読めない".into()),
    }
}

/// `claude auth status` の JSON が、ログインしていないと言っているか（`authMethod` が `none`、または
/// `loggedIn` が偽）。JSON でなければ（`auth` を知らない古い版など）偽。
fn says_logged_out(stdout: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
        return false;
    };
    value.get("authMethod").and_then(|v| v.as_str()) == Some("none")
        || value.get("loggedIn").and_then(|v| v.as_bool()) == Some(false)
}

/// `command` を標準入力なしで動かし、`timeout` まで待つ。過ぎたら止める。標準エラーは捨てる（ログイン
/// の状態の文にメールアドレスなどが入るため）。
fn run(mut command: Command, timeout: Duration) -> Result<Done, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("確かめのコマンドを起こせない: {}", error.kind()))?;
    let mut stdout = child.stdout.take().ok_or("標準出力がない")?;
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        // 答えは短い。長すぎる出力は読まない。
        let _ = (&mut stdout).take(64 * 1024).read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{}秒で答えがない", timeout.as_secs()));
            }
            Err(error) => return Err(format!("確かめのコマンドを待てない: {}", error.kind())),
        }
    };
    let stdout = reader.join().unwrap_or_default();
    Ok(Done {
        code: status.code(),
        stdout,
    })
}

/// 子の環境から外すトークンの名前（[`CLAUDE_TOKEN_VARS`]）。
pub(crate) fn token_vars() -> impl Iterator<Item = OsString> {
    CLAUDE_TOKEN_VARS.into_iter().map(OsString::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SshKeys;
    use deck_api::HostId;
    use std::os::unix::fs::PermissionsExt;

    fn account(dir: &str) -> ClaudeAccount {
        ClaudeAccount {
            name: "lab".into(),
            config_dir: dir.into(),
        }
    }

    /// 実行できる偽物のスクリプトを置く。
    /// 試験用のスクリプトを書き、動かせるようになるまで待ってから返す（process.rs の `script` と同じ）。
    ///
    /// 書いている間にほかの試験が子プロセスを作ると、その子が exec するまで書き込みの fd を持ち続け、
    /// すぐ動かすと `Text file busy`（ETXTBSY）で落ちる。引数 `--probe` で一度動かせたら、その fd は
    /// もう残っていない。
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..200 {
            match Command::new(&path)
                .arg("--probe")
                .stdin(std::process::Stdio::null())
                .status()
            {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => {
                    assert!(result.unwrap().success(), "{} を動かせない", path.display());
                    return path;
                }
            }
        }
        panic!("{} が動かせるようにならない", path.display());
    }

    fn check_with(program: PathBuf) -> ProcessLoginCheck {
        ProcessLoginCheck {
            program,
            ssh_program: PathBuf::from("ssh"),
            timeout: Duration::from_secs(10),
        }
    }

    #[test]
    fn only_absolute_or_home_relative_dirs_are_taken() {
        for good in ["/home/u/.claude-lab", "~/.claude-lab", "~/a b/c'd"] {
            assert!(ClaudeAccount::check_dir(good).is_ok(), "{good}");
        }
        for bad in ["", "~", "~/", "/", "rel/dir", "~user/x", "/a\nb"] {
            assert!(ClaudeAccount::check_dir(bad).is_err(), "{bad:?}");
        }
        let home = OsStr::new("/home/u");
        assert_eq!(
            account("~/.claude-lab").local_dir(Some(home)).unwrap(),
            PathBuf::from("/home/u/.claude-lab")
        );
        assert_eq!(
            account("/srv/lab").local_dir(Some(home)).unwrap(),
            PathBuf::from("/srv/lab")
        );
        assert!(account("~/.claude-lab").local_dir(None).is_err());
    }

    /// 別の端末向けの頭の文は、トークンを外してからフォルダを渡す。`~/` はその端末の `$HOME` で読み、
    /// 残りは単引用符で囲む。
    #[test]
    fn the_remote_prefix_unsets_the_tokens_and_exports_the_folder() {
        assert_eq!(
            account("~/.claude-lab").remote_prefix().unwrap(),
            "unset CLAUDE_CODE_OAUTH_TOKEN ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN; \
             CLAUDE_CONFIG_DIR=\"$HOME\"/'.claude-lab'; export CLAUDE_CONFIG_DIR; "
        );
        assert_eq!(
            account("/srv/it's lab").remote_prefix().unwrap(),
            "unset CLAUDE_CODE_OAUTH_TOKEN ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN; \
             CLAUDE_CONFIG_DIR='/srv/it'\\''s lab'; export CLAUDE_CONFIG_DIR; "
        );
        // sh で動かすと、env のトークンが消えて、フォルダだけが残る。
        let output = Command::new("sh")
            .arg("-c")
            .arg(format!(
                "{}echo \"$CLAUDE_CONFIG_DIR:${{ANTHROPIC_API_KEY-unset}}:${{CLAUDE_CODE_OAUTH_TOKEN-unset}}\"",
                account("~/.claude-lab").remote_prefix().unwrap()
            ))
            .env("HOME", "/home/u")
            .env("ANTHROPIC_API_KEY", "secret")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "secret")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "/home/u/.claude-lab:unset:unset"
        );
    }

    #[test]
    fn a_missing_folder_is_not_started_and_the_cli_is_not_asked() {
        let dir = crate::testing::TempDir::new();
        let calls = dir.path().join("calls");
        let claude = script(
            dir.path(),
            "claude",
            &format!("echo x >> '{}'", calls.display()),
        );
        let missing = dir.path().join("no-such");
        let state = check_with(claude).check(None, &account(missing.to_str().unwrap()));
        assert_eq!(state, LoginState::NoFolder);
        assert!(!state.startable());
        assert!(!calls.exists());
    }

    /// 偽物の claude で、終了コードと JSON から状態を読む。トークンは渡さず、フォルダを渡す。
    #[test]
    fn the_status_is_read_from_the_exit_code_and_the_json() {
        let dir = crate::testing::TempDir::new();
        let folder = dir.path().join("lab");
        std::fs::create_dir(&folder).unwrap();
        let seen = dir.path().join("seen");
        let fake = |body: &str| {
            script(
                dir.path(),
                "claude",
                &format!(
                    "printf '%s|%s|%s|%s\\n' \"$*\" \"$CLAUDE_CONFIG_DIR\" \"${{ANTHROPIC_API_KEY-unset}}\" \"${{CLAUDE_CODE_OAUTH_TOKEN-unset}}\" > '{}'\n{body}",
                    seen.display()
                ),
            )
        };
        let lab = account(folder.to_str().unwrap());
        let ready = fake(r#"echo '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0"#);
        assert_eq!(check_with(ready).check(None, &lab), LoginState::Ready);
        assert_eq!(
            std::fs::read_to_string(&seen).unwrap().trim(),
            format!("auth status|{}|unset|unset", folder.display())
        );
        let out = fake(r#"echo '{"loggedIn":false,"authMethod":"none"}'; exit 1"#);
        assert_eq!(check_with(out).check(None, &lab), LoginState::NotLoggedIn);
        // `auth` を知らない古い版：JSON でない失敗は、フォルダがあるので起動に任せる。
        let old = fake("echo 'unknown command auth' >&2; exit 1");
        assert_eq!(check_with(old).check(None, &lab), LoginState::FolderOnly);
        let odd = fake("exit 3");
        assert_eq!(check_with(odd).check(None, &lab), LoginState::FolderOnly);
    }

    #[test]
    fn a_hanging_cli_is_stopped() {
        let dir = crate::testing::TempDir::new();
        let folder = dir.path().join("lab");
        std::fs::create_dir(&folder).unwrap();
        let claude = script(dir.path(), "claude", "sleep 30");
        let check = ProcessLoginCheck {
            timeout: Duration::from_millis(300),
            ..check_with(claude)
        };
        let started = Instant::now();
        assert!(matches!(
            check.check(None, &account(folder.to_str().unwrap())),
            LoginState::Unchecked(_)
        ));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// 別の端末の確かめは、偽物の ssh で「最後の引数をシェルとして動かす」形で試す。前置きのあとで
    /// トークンを外し、フォルダがなければ 97 を返す。
    #[test]
    fn the_remote_check_runs_after_the_prelude_and_reads_the_same_codes() {
        let dir = crate::testing::TempDir::new();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".config/deck")).unwrap();
        let env = home.join(".config/deck/env");
        std::fs::write(&env, "CLAUDE_CODE_OAUTH_TOKEN=from-env-file\n").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        let seen = dir.path().join("seen");
        let claude = script(
            dir.path(),
            "claude",
            &format!(
                "printf '%s|%s\\n' \"$CLAUDE_CONFIG_DIR\" \"${{CLAUDE_CODE_OAUTH_TOKEN-unset}}\" > '{}'\necho '{{\"authMethod\":\"claude.ai\"}}'",
                seen.display()
            ),
        );
        let ssh = script(
            dir.path(),
            "ssh",
            &format!(
                "for last; do :; done\nHOME='{}' exec sh -c \"$last\"",
                home.display()
            ),
        );
        let remote = RemoteHost {
            host: HostId("gpu".into()),
            ssh: "gpu".into(),
            program: claude.display().to_string(),
            keys: SshKeys::default(),
        };
        let check = ProcessLoginCheck {
            program: PathBuf::from("unused"),
            ssh_program: ssh,
            timeout: Duration::from_secs(10),
        };
        assert_eq!(
            check.check(Some(&remote), &account("~/.claude-lab")),
            LoginState::NoFolder
        );
        assert!(!seen.exists());
        std::fs::create_dir(home.join(".claude-lab")).unwrap();
        assert_eq!(
            check.check(Some(&remote), &account("~/.claude-lab")),
            LoginState::Ready
        );
        assert_eq!(
            std::fs::read_to_string(&seen).unwrap().trim(),
            format!("{}/.claude-lab|unset", home.display())
        );
    }
}
