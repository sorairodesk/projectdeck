//! 外のコマンド（`gh`、`claude`）の実行。

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::claude::{CLAUDE_CONFIG_DIR, CLAUDE_TOKEN_VARS};
use crate::{CommandOutput, CommandRunner, GH_CONFIG_DIR, GH_TOKEN_VARS, SourceError};

/// 子プロセスを起動する [`CommandRunner`]。`timeout` を過ぎたら子プロセスを止めて失敗にする
/// （`gh` が認証の問題で応答しなくなったことがあるため）。
#[derive(Debug, Clone, Copy)]
pub struct SystemRunner {
    pub timeout: Duration,
    /// [`stop_commands`] のあと、実行中のコマンドも止めるか。読むだけの取得（`gh` の一覧など）だけを
    /// `true` にする。書き込み（Issue の作成、ラベル、git の worktree など）を途中で止めると、半端な
    /// 状態が残ったり、やり直しで二重になったりするので、`false` のまま終わるまで待つ。
    pub stop_running: bool,
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
            stop_running: false,
        }
    }
}

impl SystemRunner {
    /// 読むだけの取得に使う runner。止めるときは実行中でも打ち切る。
    pub fn reads() -> Self {
        Self {
            stop_running: true,
            ..Self::default()
        }
    }
}

/// サービスを止めるところか。立てたら [`SystemRunner`] は新しいコマンドを起動せず、
/// [`SystemRunner::stop_running`] なら実行中のコマンドも止める。
static STOPPING: AtomicBool = AtomicBool::new(false);

/// 外のコマンドの実行を打ち切る。サービスを止めるときに呼ぶ。
///
/// 取得は `spawn_blocking` の中で走り、tokio は終わるときにそれを待つ。`gh` が応答しないと
/// 実行の上限（既定で60秒）まで終われないので、止めるときは待たずに打ち切る（#37）。
pub fn stop_commands() {
    STOPPING.store(true, Ordering::SeqCst);
}

/// [`stop_commands`] を呼んだか。打ち切られたための失敗を、コマンドの失敗と見分けるのに使う。
pub fn stopping_commands() -> bool {
    STOPPING.load(Ordering::SeqCst)
}

/// パイプを別スレッドで読み切る。読まないと、出力が多いコマンドはパイプが詰まって終わらない。
fn drain(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe.read_to_end(&mut bytes).map(|_| bytes);
        // 受け手がいないのは、時間切れで先に戻った場合だけ。
        let _ = sender.send(result);
    });
    receiver
}

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        self.run_until(program, args, &[], None, &STOPPING)
    }

    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
    ) -> Result<CommandOutput, SourceError> {
        self.run_until(program, args, env, None, &STOPPING)
    }

    fn run_input(
        &self,
        program: &str,
        args: &[&str],
        input: &[u8],
    ) -> Result<CommandOutput, SourceError> {
        self.run_until(program, args, &[], Some(input), &STOPPING)
    }
}

/// `env` を足した子プロセスのコマンド。`gh` のアカウントのフォルダ（`GH_CONFIG_DIR`）を渡すときは、
/// サービスの環境の `GH_TOKEN`・`GITHUB_TOKEN` を外す。あると `gh` はフォルダのログインでなく
/// トークンのアカウントを使うため。
fn command(program: &str, args: &[&str], env: &[(&str, &OsStr)]) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        // 対話の入力を求められても待たないようにする。
        .env("GH_PROMPT_DISABLED", "1");
    if env.iter().any(|(key, _)| *key == GH_CONFIG_DIR) {
        for key in GH_TOKEN_VARS {
            command.env_remove(key);
        }
    }
    // Claude のアカウントのフォルダを渡すときも同じく、フォルダのログインより先に使われるトークンを外す。
    if env.iter().any(|(key, _)| *key == CLAUDE_CONFIG_DIR) {
        for key in CLAUDE_TOKEN_VARS {
            command.env_remove(key);
        }
    }
    command.envs(env.iter().copied());
    command
}

impl SystemRunner {
    /// `env` を子プロセスの環境に足して実行する。`input` があれば標準入力に流し、なければ標準入力は
    /// 空にする。`stop` が立ったら、実行中でも子プロセスを止めて失敗にする。テストは自分の `stop` を渡す。
    fn run_until(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
        input: Option<&[u8]>,
        stop: &AtomicBool,
    ) -> Result<CommandOutput, SourceError> {
        let stopped = || SourceError::Failed(format!("止めるので {program} を打ち切った"));
        if stop.load(Ordering::SeqCst) {
            // 起動していないので、何も届いていない。
            return Err(SourceError::Unavailable(format!(
                "止めるので {program} を起動しない"
            )));
        }
        let mut child = command(program, args, env)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                SourceError::Unavailable(format!("{program} を起動できない: {error}"))
            })?;
        let stdout = drain(child.stdout.take().expect("stdout は piped で起動した"));
        let stderr = drain(child.stderr.take().expect("stderr は piped で起動した"));
        if let Some(input) = input {
            // 読まないコマンドでパイプが詰まっても待たないよう、別スレッドで書いて閉じる。書けないのは
            // 子プロセスが先に終わったときで、結果は終了コードで分かる。
            let mut stdin = child.stdin.take().expect("stdin は piped で起動した");
            let input = input.to_vec();
            thread::spawn(move || {
                let _ = stdin.write_all(&input);
            });
        }

        let deadline = Instant::now() + self.timeout;
        let timed_out = || {
            SourceError::Failed(format!(
                "{program} が {} 秒以内に終わらなかった",
                self.timeout.as_secs()
            ))
        };
        let failed =
            |error: std::io::Error| SourceError::Failed(format!("{program} の実行: {error}"));
        let status = loop {
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status;
            }
            let stopping = self.stop_running && stop.load(Ordering::SeqCst);
            if stopping || Instant::now() >= deadline {
                child.kill().map_err(failed)?;
                child.wait().map_err(failed)?;
                return Err(if stopping { stopped() } else { timed_out() });
            }
            thread::sleep(Duration::from_millis(20));
        };
        // 孫プロセスがパイプを持ったまま残ると読み終わらないので、ここも期限で打ち切る。
        let read = |receiver: mpsc::Receiver<std::io::Result<Vec<u8>>>| {
            let bytes = receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| timed_out())?
                .map_err(failed)?;
            String::from_utf8(bytes)
                .map_err(|_| SourceError::Failed(format!("{program} の出力が UTF-8 でない")))
        };
        Ok(CommandOutput {
            code: status.code(),
            stdout: read(stdout)?,
            stderr: read(stderr)?,
        })
    }
}

/// エラーの文に入れる stderr の長さ。
const STDERR_CHARS: usize = 300;

/// `stderr` の頭。`gh` は HTTP の番号を文の終わりに書くので、切り落としたら足す（利用制限の文は長く、番号が
/// なくなると、受け取る側で見分けられない）。
pub(crate) fn stderr_excerpt(output: &CommandOutput) -> String {
    let text = output.stderr.trim();
    let head: String = text.chars().take(STDERR_CHARS).collect();
    match http_status(text) {
        Some(status) if http_status(&head) != Some(status) => format!("{head}…（HTTP {status}）"),
        _ => head,
    }
}

/// 書き込みに使った `gh` の失敗を、反映されないと分かるものと、結果の分からないものに分ける。`what` は
/// 何をしようとしたか。分からないもの（時間切れ、408、5xx、種類の分からない GraphQL のエラーなど）は
/// [`SourceError::Failed`] にする。
pub(crate) fn write_failure(output: &CommandOutput, what: &str) -> SourceError {
    let message = format!("{what}: {}", stderr_excerpt(output));
    if output.stderr.contains("HTTP 401") || output.stderr.contains("gh auth login") {
        return SourceError::Unauthorized(message);
    }
    match http_status(&output.stderr) {
        // 短い間の使いすぎは、HTTP 200 の応答で断られることもある。
        None | Some(200)
            if graphql_errors(&output.stdout).is_empty() && rate_limit_said(&output.stderr) =>
        {
            SourceError::Refused(message)
        }
        Some(408) => SourceError::Failed(message),
        Some(400..=499) => SourceError::Refused(message),
        Some(_) => SourceError::Failed(message),
        None if NOT_CONNECTED.iter().any(|t| output.stderr.contains(t)) => {
            SourceError::Unavailable(message)
        }
        None if graphql_refused(&output.stdout) => SourceError::Refused(message),
        None => SourceError::Failed(message),
    }
}

/// 接続の前に失敗したと分かる `gh` の文（要求は送られていない）。
const NOT_CONNECTED: [&str; 3] = [
    "error connecting to",
    "dial tcp",
    "net/http: TLS handshake timeout",
];

/// `gh` のエラーの文にある `HTTP 422` などの番号。
pub(crate) fn http_status(stderr: &str) -> Option<u16> {
    let at = stderr.find("HTTP ")?;
    stderr[at + 5..].get(..3)?.parse().ok()
}

/// GitHub が利用制限で断ったときの文か（1時間の上限と、短い間の使いすぎ）。GraphQL では、HTTP の番号が付かないか 200 になる。
/// GitHub は要求を受け付ける前に断るので、書き込みは反映されない。`rate limit` と書いてあるだけの文は含めない。
fn rate_limit_said(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "rate limit exceeded",
        "rate limit already exceeded",
        "exceeded a secondary rate limit",
    ]
    .iter()
    .any(|said| text.contains(said))
}

fn graphql_errors(body: &str) -> Vec<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|reply| reply["errors"].as_array().cloned())
        .unwrap_or_default()
}

/// GraphQL の応答が、反映されないと分かる種類（権限・対象なし・条件の不成立・利用制限）のエラーだけか。
pub(crate) fn graphql_refused(body: &str) -> bool {
    let known = |error: &serde_json::Value| {
        matches!(
            error["type"].as_str(),
            Some(
                "FORBIDDEN"
                    | "INSUFFICIENT_SCOPES"
                    | "NOT_FOUND"
                    | "UNPROCESSABLE"
                    | "RATE_LIMITED"
            )
        ) || error["message"].as_str().is_some_and(rate_limit_said)
    };
    let errors = graphql_errors(body);
    !errors.is_empty() && errors.iter().all(known)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner(millis: u64) -> SystemRunner {
        SystemRunner {
            timeout: Duration::from_millis(millis),
            stop_running: true,
        }
    }

    #[test]
    fn collects_output_and_exit_code() {
        let output = runner(10_000)
            .run("sh", &["-c", "echo out; echo err >&2; exit 3"])
            .unwrap();
        assert_eq!(output.code, Some(3));
        assert_eq!(output.stdout, "out\n");
        assert_eq!(output.stderr, "err\n");
    }

    #[test]
    fn passes_input_on_stdin_not_in_the_arguments() {
        let output = runner(10_000)
            .run_input("sh", &["-c", "cat; echo \" $#\""], b"secret body")
            .unwrap();
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout, "secret body 0\n");
        // 読まないコマンドに大きい入力を渡しても、詰まらずに終わる。
        let big = vec![b'a'; 1_000_000];
        let output = runner(10_000)
            .run_input("sh", &["-c", "exit 0"], &big)
            .unwrap();
        assert_eq!(output.code, Some(0));
    }

    #[test]
    fn reads_output_larger_than_pipe_buffer() {
        let output = runner(10_000)
            .run("sh", &["-c", "head -c 1000000 /dev/zero | tr '\\0' a"])
            .unwrap();
        assert_eq!(output.stdout.len(), 1_000_000);
    }

    #[test]
    fn kills_command_that_does_not_finish() {
        let started = Instant::now();
        let result = runner(100).run("sleep", &["30"]);
        assert!(matches!(result, Err(SourceError::Failed(_))));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn stop_ends_running_command_and_refuses_new_ones() {
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let result = thread::scope(|scope| {
            let running =
                scope.spawn(|| runner(30_000).run_until("sleep", &["30"], &[], None, &stop));
            thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::SeqCst);
            running.join().unwrap()
        });
        assert!(matches!(result, Err(SourceError::Failed(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        // 止めたあとは起動もしない。
        let refused = runner(30_000).run_until("sh", &["-c", "exit 0"], &[], None, &stop);
        assert!(
            matches!(refused, Err(SourceError::Unavailable(_))),
            "{refused:?}"
        );
    }

    #[test]
    fn exports_extra_env_to_the_child() {
        let script = ["-c", "printf %s \"$GH_CONFIG_DIR\""];
        let dir = OsStr::new("/home/u/.config/deck-gh");
        let output = runner(10_000)
            .run_env("sh", &script, &[(crate::GH_CONFIG_DIR, dir)])
            .unwrap();
        assert_eq!(output.stdout, "/home/u/.config/deck-gh");
        // アカウントを通しても同じ。決めていない owner には渡さない。
        let accounts = crate::GhAccounts::new([("o".to_string(), dir.into())]);
        let output = accounts
            .runner(runner(10_000), "O")
            .run("sh", &script)
            .unwrap();
        assert_eq!(output.stdout, "/home/u/.config/deck-gh");
        let output = accounts
            .runner(runner(10_000), "someone")
            .run("sh", &["-c", "printf %s \"${GH_CONFIG_DIR-unset}\""])
            .unwrap();
        // サービスの環境にあればそのまま見える。テストの環境にはない前提で、なければ unset。
        let inherited = std::env::var("GH_CONFIG_DIR").unwrap_or_else(|_| "unset".into());
        assert_eq!(output.stdout, inherited);
    }

    #[test]
    fn account_dir_drops_gh_tokens_from_the_env() {
        let removed = |env: &[(&str, &OsStr)]| -> Vec<String> {
            command("gh", &[], env)
                .get_envs()
                .filter(|(_, value)| value.is_none())
                .map(|(key, _)| key.to_string_lossy().into_owned())
                .collect()
        };
        let dir = OsStr::new("/home/u/.config/deck-gh");
        // フォルダを渡すときは、トークンがあっても使わせない。
        assert_eq!(
            removed(&[(GH_CONFIG_DIR, dir)]),
            ["GH_TOKEN", "GITHUB_TOKEN"]
        );
        // Claude のアカウントのフォルダを渡すときは、Claude のトークンを外す。
        let mut claude = removed(&[(CLAUDE_CONFIG_DIR, dir)]);
        claude.sort();
        assert_eq!(
            claude,
            [
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN"
            ]
        );
        // 渡さないときは、サービスの環境のまま。
        assert!(removed(&[]).is_empty());
        assert!(removed(&[("OTHER", dir)]).is_empty());
    }

    /// 止めたあとは、`env` を渡すコマンドも起動しない。実行中のコマンドを止めるほうは、
    /// グローバルの印を立てるので別のテストのバイナリ（`tests/stop_commands.rs`）で確かめる。
    #[test]
    fn stop_refuses_to_start_commands_with_env() {
        let stop = AtomicBool::new(true);
        let dir = OsStr::new("/tmp");
        let refused = runner(30_000).run_until(
            "sh",
            &["-c", "exit 0"],
            &[(crate::GH_CONFIG_DIR, dir)],
            None,
            &stop,
        );
        assert!(
            matches!(refused, Err(SourceError::Unavailable(_))),
            "{refused:?}"
        );
    }

    #[test]
    fn stop_lets_a_write_runner_finish_what_it_started() {
        let stop = AtomicBool::new(false);
        let writer = SystemRunner {
            stop_running: false,
            ..runner(30_000)
        };
        let result = thread::scope(|scope| {
            let running = scope.spawn(|| {
                writer.run_until("sh", &["-c", "sleep 0.3; echo done"], &[], None, &stop)
            });
            thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::SeqCst);
            running.join().unwrap()
        });
        assert_eq!(result.unwrap().stdout, "done\n");
        // 新しいコマンドは起動しない。
        assert!(
            writer
                .run_until("sh", &["-c", "exit 0"], &[], None, &stop)
                .is_err()
        );
    }

    #[test]
    fn missing_program_is_unavailable() {
        let result = runner(100).run("project-deck-no-such-command", &[]);
        assert!(matches!(result, Err(SourceError::Unavailable(_))));
    }
}
