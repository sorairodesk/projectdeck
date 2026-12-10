//! 外のコマンド（`gh`、`claude`）の実行。

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::{CommandOutput, CommandRunner, SourceError};

/// 子プロセスを起動する [`CommandRunner`]。`timeout` を過ぎたら子プロセスを止めて失敗にする
/// （`gh` が認証の問題で応答しなくなったことがあるため）。
#[derive(Debug, Clone, Copy)]
pub struct SystemRunner {
    pub timeout: Duration,
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
        }
    }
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
        let mut child = Command::new(program)
            .args(args)
            // 対話の入力を求められても待たないようにする。
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                SourceError::Unavailable(format!("{program} を起動できない: {error}"))
            })?;
        let stdout = drain(child.stdout.take().expect("stdout は piped で起動した"));
        let stderr = drain(child.stderr.take().expect("stderr は piped で起動した"));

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
            if Instant::now() >= deadline {
                child.kill().map_err(failed)?;
                child.wait().map_err(failed)?;
                return Err(timed_out());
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

pub(crate) fn stderr_excerpt(output: &CommandOutput) -> String {
    output.stderr.trim().chars().take(STDERR_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner(millis: u64) -> SystemRunner {
        SystemRunner {
            timeout: Duration::from_millis(millis),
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
    fn missing_program_is_unavailable() {
        let result = runner(100).run("project-deck-no-such-command", &[]);
        assert!(matches!(result, Err(SourceError::Unavailable(_))));
    }
}
