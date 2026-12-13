//! Claude Code のセッションの観測（`claude agents --json`）。
//!
//! 起動中のセッションをすべて「観測しているだけ」（`Ownership::External`）として返す。Deck が
//! 起動したセッションも一覧に載るので、deck-agent が持つ分との突き合わせは呼ぶ側が行う。
//!
//! `~/.claude/sessions/` は秘密の値（`.key`）が同じ場所にあるので読まない。

use std::collections::BTreeMap;

use deck_api::{
    AgentSession, ExternalSession, ExternalSource, Freshness, HostId, ObservationSource, Ownership,
    Provider, SessionId, SessionObservation, SessionState, Timestamp,
};
use serde::Deserialize;

use crate::command::{SystemRunner, stderr_excerpt};
use crate::{AgentSource, CommandRunner, Fetched, SourceError};

/// 一覧の1件のうち使う欄。ほかの欄は読み飛ばす。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    session_id: String,
    cwd: Option<String>,
    name: Option<String>,
    /// プロセスの状態: `busy`、`waiting`、`idle`。
    status: Option<String>,
    /// background のセッションの状態: `working`、`blocked`、`done`、`failed`、`stopped`。
    state: Option<String>,
}

/// 知らない値は `Unknown` にする。`idle` は完了にしない。
fn session_state(status: Option<&str>, state: Option<&str>) -> SessionState {
    match (status, state) {
        (Some("waiting"), _) | (_, Some("blocked")) => SessionState::WaitingInput,
        (Some("busy"), _) => SessionState::Working,
        (_, Some("failed")) => SessionState::Failed,
        (_, Some("done")) => SessionState::Done,
        (Some("idle"), _) => SessionState::Idle,
        (None, Some("working")) => SessionState::Working,
        _ => SessionState::Unknown,
    }
}

/// 同じセッションが複数のプロセスで開かれているときに、残す側を決める順位。
fn rank(state: SessionState) -> u8 {
    match state {
        SessionState::WaitingPermission | SessionState::WaitingInput => 4,
        SessionState::Working => 3,
        SessionState::Idle | SessionState::Queued => 2,
        SessionState::Unknown => 0,
        SessionState::Interrupted | SessionState::Done | SessionState::Failed => 1,
    }
}

/// `claude agents --json` を使う [`AgentSource`]。
#[derive(Debug, Clone)]
pub struct ClaudeAgentsSource<R = SystemRunner> {
    /// このサービスが動いているホスト。一覧はこのホストのセッションだけになる。
    host: HostId,
    runner: R,
}

impl ClaudeAgentsSource {
    pub fn new(host: HostId) -> Self {
        Self::with_runner(host, SystemRunner::reads())
    }
}

impl<R: CommandRunner> ClaudeAgentsSource<R> {
    pub fn with_runner(host: HostId, runner: R) -> Self {
        Self { host, runner }
    }
}

impl<R: CommandRunner> AgentSource for ClaudeAgentsSource<R> {
    fn fetch_sessions(&self, now: Timestamp) -> Result<Fetched<AgentSession>, SourceError> {
        let output = self.runner.run("claude", &["agents", "--json"])?;
        if output.code != Some(0) {
            return Err(SourceError::Failed(format!(
                "claude agents --json: {}",
                stderr_excerpt(&output)
            )));
        }
        let rows: Vec<Row> = serde_json::from_str(&output.stdout).map_err(|error| {
            SourceError::Failed(format!("claude agents --json の形が想定と違う: {error}"))
        })?;

        let mut sessions: BTreeMap<String, AgentSession> = BTreeMap::new();
        for row in rows {
            let state = session_state(row.status.as_deref(), row.state.as_deref());
            if let Some(kept) = sessions.get(&row.session_id)
                && rank(kept.state) >= rank(state)
            {
                continue;
            }
            let session = AgentSession {
                id: SessionId(row.session_id.clone()),
                provider: Provider::ClaudeCode,
                role: None,
                ownership: Ownership::External(ExternalSession {
                    source: ExternalSource::AgentsCli,
                }),
                state,
                observed: Some(SessionObservation {
                    at: now,
                    source: ObservationSource::AgentsCli,
                }),
                freshness: Freshness::classify(Some(now), now),
                host: self.host.clone(),
                cwd: row.cwd,
                name: row.name,
                model: None,
                effort: None,
                permission_mode: None,
                cli_version: None,
                parent: None,
                usage: None,
                context_tokens: None,
                last_message_preview: None,
                started_at: None,
                restart_handling: None,
            };
            sessions.insert(row.session_id, session);
        }
        Ok(Fetched {
            at: now,
            items: sessions.into_values().collect(),
            problem: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommandOutput;
    use crate::conformance::check_agent_source;
    use crate::testing::FakeRunner;

    const COMMAND: &str = "claude agents --json";

    fn now() -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400).unwrap()
    }

    fn source(stdout: &str) -> ClaudeAgentsSource<FakeRunner> {
        ClaudeAgentsSource::with_runner(
            HostId("h".into()),
            FakeRunner::default().ok(COMMAND, stdout),
        )
    }

    const LIST: &str = r#"[
        {"pid":1,"cwd":"/w/a","kind":"interactive","startedAt":1796011123682,
         "sessionId":"a","name":"a-1","status":"busy"},
        {"pid":2,"cwd":"/w/b","kind":"interactive","startedAt":1,"sessionId":"b","status":"idle"},
        {"id":"c1","cwd":"/w/c","kind":"background","startedAt":1,"sessionId":"c","state":"blocked"},
        {"pid":4,"kind":"interactive","startedAt":1,"sessionId":"d","status":"waiting",
         "waitingFor":"input needed"}
    ]"#;

    #[test]
    fn conforms() {
        assert_eq!(check_agent_source(&source(LIST), now()), Ok(()));
    }

    #[test]
    fn maps_rows_to_external_observations() {
        let fetched = source(LIST).fetch_sessions(now()).unwrap();
        let states: Vec<_> = fetched
            .items
            .iter()
            .map(|s| (s.id.0.as_str(), s.state))
            .collect();
        assert_eq!(
            states,
            [
                ("a", SessionState::Working),
                ("b", SessionState::Idle),
                ("c", SessionState::WaitingInput),
                ("d", SessionState::WaitingInput),
            ]
        );
        let first = &fetched.items[0];
        assert_eq!(first.cwd.as_deref(), Some("/w/a"));
        assert_eq!(first.name.as_deref(), Some("a-1"));
        assert_eq!(first.host, HostId("h".into()));
        assert!(!first.ownership.accepts_send());
        assert_eq!(first.freshness, Freshness::Fresh);
        assert_eq!(first.observed.as_ref().map(|o| o.at), Some(now()));
    }

    #[test]
    fn state_boundaries() {
        let cases = [
            (Some("idle"), Some("done"), SessionState::Done),
            (Some("idle"), Some("failed"), SessionState::Failed),
            (Some("busy"), Some("blocked"), SessionState::WaitingInput),
            (None, Some("working"), SessionState::Working),
            (Some("idle"), Some("working"), SessionState::Idle),
            (None, Some("stopped"), SessionState::Unknown),
            (Some("something-new"), None, SessionState::Unknown),
            (None, None, SessionState::Unknown),
        ];
        for (status, state, expected) in cases {
            assert_eq!(
                session_state(status, state),
                expected,
                "{status:?} {state:?}"
            );
        }
    }

    #[test]
    fn merges_same_session_opened_twice() {
        let list = r#"[{"sessionId":"a","status":"idle"},{"sessionId":"a","status":"busy"},
                       {"sessionId":"a","status":"idle"}]"#;
        let items = source(list).fetch_sessions(now()).unwrap().items;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].state, SessionState::Working);
    }

    #[test]
    fn empty_list_is_ok() {
        assert!(source("[]").fetch_sessions(now()).unwrap().items.is_empty());
    }

    #[test]
    fn broken_output_and_exit_code_fail() {
        assert!(matches!(
            source("not json").fetch_sessions(now()),
            Err(SourceError::Failed(_))
        ));
        let failing = ClaudeAgentsSource::with_runner(
            HostId("h".into()),
            FakeRunner::default().respond(
                COMMAND,
                Ok(CommandOutput {
                    code: Some(1),
                    stderr: "boom".into(),
                    ..Default::default()
                }),
            ),
        );
        assert!(matches!(
            failing.fetch_sessions(now()),
            Err(SourceError::Failed(message)) if message.contains("boom")
        ));
    }

    /// 本物の `claude` を呼ぶ。手で `cargo test -p deck-sources -- --ignored` を流して確かめる。
    #[test]
    #[ignore = "本物の claude を呼ぶ"]
    fn real_claude_conforms() {
        let source = ClaudeAgentsSource::new(HostId("local".into()));
        let now = Timestamp::from_unix_secs(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64,
        )
        .unwrap();
        assert_eq!(check_agent_source(&source, now), Ok(()));
        let items = source.fetch_sessions(now).unwrap().items;
        let unknown = items
            .iter()
            .filter(|s| s.state == SessionState::Unknown)
            .count();
        println!("sessions: {}, unknown: {unknown}", items.len());
        assert!(!items.is_empty());
    }
}
