//! 版の確かめ: その版のハーネス（作業のセッションと同じ起動の設定・stream-json の読み取り・権限の
//! 確認の扱い）で、小さなエージェントを1つ起こし、1ターンを終えられるかを見る
//! （`deck-service --agent-check`。`deploy/deckctl` が切り替えの前とあとに呼ぶ）。
//!
//! 起動の確認（HTTP が答えるか）だけでは、エージェントを起こせない版でも通ってしまう。Deck の bot が
//! Deck 自身のハーネスを直すので、壊れた版に切り替えたままにしないための確かめ。
//!
//! 会話の記録は残さず（`--no-session-persistence`）、保存先にも書かない。ツールは使わせない。

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use deck_api::{ContentBlock, DeckEvent, HostId, MessageRole};

use crate::{AgentRuntime, ClaudeRuntime, CliLauncher, LaunchSpec};

/// 1回の確かめを待つ長さの既定。
pub const DEFAULT_AGENT_CHECK_TIMEOUT: Duration = Duration::from_secs(180);

/// 返事に含めてもらう印。
pub const AGENT_CHECK_TOKEN: &str = "DECK-AGENT-CHECK-OK";

const POLL: Duration = Duration::from_millis(200);

/// 確かめの設定。
#[derive(Debug, Clone)]
pub struct AgentCheck {
    /// 子プロセスの作業フォルダ。なければ作る。
    pub cwd: PathBuf,
    /// `None` は `claude` の既定のモデル。
    pub model: Option<String>,
    pub timeout: Duration,
}

/// 通った確かめ。
#[derive(Debug, Clone, PartialEq)]
pub struct AgentCheckReport {
    pub elapsed: Duration,
    /// エージェントの返事（先頭だけ）。
    pub reply: String,
}

fn prompt() -> String {
    format!(
        "これは Project Deck の版の確かめです。ツールは使わず、「{AGENT_CHECK_TOKEN}」とだけ返してください。"
    )
}

/// 作業のセッションと同じ起動の設定で1ターンを動かす。通らなければ理由を返す。
pub fn run_agent_check<L>(
    launcher: L,
    host: HostId,
    check: &AgentCheck,
) -> Result<AgentCheckReport, String>
where
    L: CliLauncher,
    L::Reader: 'static,
    L::Writer: 'static,
{
    std::fs::create_dir_all(&check.cwd)
        .map_err(|error| format!("{}: {error}", check.cwd.display()))?;
    let started_at = Instant::now();
    let mut runtime = ClaudeRuntime::new(launcher, host);
    let mut spec = LaunchSpec::work(check.cwd.clone());
    spec.model = check.model.clone();
    spec.persist_session = false;
    spec.allowed_tools.clear();
    spec.prompt = Some(prompt());
    let started = runtime
        .start(spec)
        .map_err(|error| format!("エージェントを起こせない: {error}"))?;
    let outcome = wait_turn(&mut runtime, check.timeout);
    // 結果にかかわらず終わらせる（会話の記録は残していない）。
    let _ = runtime.close(&started.id);
    let reply = outcome?;
    if !reply.contains(AGENT_CHECK_TOKEN) {
        return Err(format!(
            "ターンは終わったが、返事に {AGENT_CHECK_TOKEN} がない: {}",
            head(&reply)
        ));
    }
    Ok(AgentCheckReport {
        elapsed: started_at.elapsed(),
        reply: head(&reply),
    })
}

/// 最初のターンの終わりを待ち、エージェントの返事を返す。
fn wait_turn<L>(runtime: &mut ClaudeRuntime<L>, timeout: Duration) -> Result<String, String>
where
    L: CliLauncher,
    L::Reader: 'static,
    L::Writer: 'static,
{
    let deadline = Instant::now() + timeout;
    let mut reply = String::new();
    loop {
        for event in runtime.drain_events() {
            match event {
                DeckEvent::MessageAppended(message) if message.role == MessageRole::Assistant => {
                    for block in &message.blocks {
                        if let ContentBlock::Text(text) = block {
                            reply.push_str(&text.text);
                        }
                    }
                }
                DeckEvent::AttentionOpened(item) => {
                    return Err(format!(
                        "ツールを使わない1ターンなのに、判断待ちが開いた: {}",
                        item.ask
                    ));
                }
                DeckEvent::TurnFinished(turn) if turn.is_error => {
                    return Err(format!(
                        "ターンが失敗した（{}）",
                        turn.stop_reason.as_deref().unwrap_or("理由なし")
                    ));
                }
                DeckEvent::TurnFinished(_) => return Ok(reply),
                _ => {}
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{} 秒たってもターンが終わらない",
                timeout.as_secs()
            ));
        }
        thread::sleep(POLL);
    }
}

fn head(text: &str) -> String {
    text.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use std::sync::Arc;

    use super::*;
    use crate::fake::{FakeCliLauncher, FakeCliReader, FakeCliWriter};
    use crate::testing::TempDir;
    use crate::{AgentError, CliChild};

    /// 起動の記録をあとで見るために、台本の起動役を分け合う。
    struct Shared(Arc<FakeCliLauncher>);

    impl CliLauncher for Shared {
        type Writer = FakeCliWriter;
        type Reader = FakeCliReader;

        fn launch(
            &self,
            spec: &LaunchSpec,
        ) -> Result<CliChild<FakeCliWriter, FakeCliReader>, AgentError> {
            self.0.launch(spec)
        }

        fn executor(&self) -> &dyn crate::Executor {
            self.0.executor()
        }

        fn cli_version(&self, spec: &LaunchSpec) -> Option<String> {
            self.0.cli_version(spec)
        }
    }

    fn shared(scripts: Vec<Vec<String>>) -> Arc<FakeCliLauncher> {
        Arc::new(FakeCliLauncher::with_scripts(scripts))
    }

    fn check(dir: &TempDir) -> AgentCheck {
        AgentCheck {
            cwd: dir.path().join("agent-check"),
            model: Some("haiku".into()),
            timeout: Duration::from_secs(10),
        }
    }

    fn assistant(text: &str) -> String {
        json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] },
        })
        .to_string()
    }

    fn result(is_error: bool) -> String {
        json!({
            "type": "result",
            "subtype": if is_error { "error_during_execution" } else { "success" },
            "is_error": is_error,
        })
        .to_string()
    }

    #[test]
    fn passes_when_the_agent_answers_with_the_token() {
        let dir = TempDir::new();
        let launcher = shared(vec![vec![assistant(AGENT_CHECK_TOKEN), result(false)]]);
        let report = run_agent_check(
            Shared(Arc::clone(&launcher)),
            HostId("h".into()),
            &check(&dir),
        )
        .unwrap();
        assert!(report.reply.contains(AGENT_CHECK_TOKEN));
        // 作業のセッションと同じ役割で、記録を残さず、ツールなしで起こす。
        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched[0].role, deck_api::SessionRole::Work);
        assert!(!launched[0].persist_session);
        assert!(launched[0].allowed_tools.is_empty());
        assert_eq!(launched[0].model.as_deref(), Some("haiku"));
    }

    #[test]
    fn fails_on_an_error_turn_or_a_wrong_answer() {
        let dir = TempDir::new();
        let launcher = shared(vec![
            vec![assistant("途中"), result(true)],
            vec![assistant("OK"), result(false)],
        ]);
        let run = || {
            run_agent_check(
                Shared(Arc::clone(&launcher)),
                HostId("h".into()),
                &check(&dir),
            )
            .unwrap_err()
        };
        let error = run();
        assert!(error.contains("ターンが失敗した"), "{error}");
        let error = run();
        assert!(error.contains(AGENT_CHECK_TOKEN), "{error}");
    }

    #[test]
    fn fails_when_the_agent_cannot_start() {
        let dir = TempDir::new();
        let error = run_agent_check(
            FakeCliLauncher::with_scripts(Vec::new()),
            HostId("h".into()),
            &check(&dir),
        )
        .unwrap_err();
        assert!(error.contains("起こせない"), "{error}");
    }
}
