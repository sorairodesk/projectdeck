//! Claude Code のセッションの観測（`claude agents --json`）。
//!
//! 起動中のセッションをすべて「観測しているだけ」（`Ownership::External`）として返す。Deck が
//! 起動したセッションも一覧に載るので、deck-agent が持つ分との突き合わせは呼ぶ側が行う。
//!
//! Claude のアカウントのフォルダ（`CLAUDE_CONFIG_DIR`）を渡せば、既定の一覧のあとに、フォルダごとに
//! `CLAUDE_CONFIG_DIR` を付けて呼んだ一覧を足す。アカウントをまたいでセッション ID で重ねることはしない。
//! 1つのアカウントで失敗しても、既定とほかのアカウントの一覧は返し、失敗は `problem` に残す。
//!
//! `~/.claude/sessions/` は秘密の値（`.key`）が同じ場所にあるので読まない。

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Mutex;

use deck_api::{
    AgentSession, ExternalSession, ExternalSource, Freshness, HostId, ObservationSource, Ownership,
    Provider, SessionId, SessionObservation, SessionState, Timestamp,
};
use serde::Deserialize;

use crate::command::{SystemRunner, stderr_excerpt};
use crate::{AgentSource, CommandRunner, Fetched, SourceError};

/// `claude` に読ませるアカウントのフォルダを渡す環境変数。
pub const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";
/// フォルダのログインより先に使われてしまうトークン。[`CLAUDE_CONFIG_DIR`] を渡すときは外す
/// （deck-agent が作業セッションを起こすときと同じ）。
pub const CLAUDE_TOKEN_VARS: [&str; 3] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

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
#[derive(Debug)]
pub struct ClaudeAgentsSource<R = SystemRunner> {
    /// このサービスが動いているホスト。一覧はこのホストのセッションだけになる。
    host: HostId,
    runner: R,
    /// 既定のほかに見る、アカウントの名前とフォルダ（`CLAUDE_CONFIG_DIR`）。
    accounts: Vec<(String, PathBuf)>,
    /// 最後の取得で、アカウントのフォルダの一覧で見つけたセッションとそのアカウント。既定の一覧の
    /// セッションは持たない。取れなかったアカウントの分は前回のまま残す。
    found_in: Mutex<HashMap<SessionId, String>>,
}

impl ClaudeAgentsSource {
    pub fn new(host: HostId) -> Self {
        Self::with_runner(host, SystemRunner::reads())
    }
}

impl<R: CommandRunner> ClaudeAgentsSource<R> {
    pub fn with_runner(host: HostId, runner: R) -> Self {
        Self {
            host,
            runner,
            accounts: Vec::new(),
            found_in: Mutex::new(HashMap::new()),
        }
    }

    /// 既定の一覧に、アカウントのフォルダ（名前と `CLAUDE_CONFIG_DIR`）ごとの一覧も足す。
    pub fn with_accounts(mut self, accounts: impl IntoIterator<Item = (String, PathBuf)>) -> Self {
        self.accounts.extend(accounts);
        self
    }

    /// 1つの一覧。`dir` がなければ既定（環境のまま）、あればそのフォルダを `CLAUDE_CONFIG_DIR` で渡す。
    fn list(&self, dir: Option<&OsStr>, now: Timestamp) -> Result<Vec<AgentSession>, SourceError> {
        let args = ["agents", "--json"];
        let output = match dir {
            None => self.runner.run("claude", &args)?,
            Some(dir) => self
                .runner
                .run_env("claude", &args, &[(CLAUDE_CONFIG_DIR, dir)])?,
        };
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
                paused_for_update: None,
                paused_hold: None,
            };
            sessions.insert(row.session_id, session);
        }
        Ok(sessions.into_values().collect())
    }
}

impl<R: CommandRunner> AgentSource for ClaudeAgentsSource<R> {
    fn fetch_sessions(&self, now: Timestamp) -> Result<Fetched<AgentSession>, SourceError> {
        // 既定の一覧が取れなければ、今までどおり全体を失敗にする。
        let mut items = self.list(None, now)?;
        let mut failed = Vec::new();
        let mut found_in: HashMap<SessionId, String> = HashMap::new();
        for (name, dir) in &self.accounts {
            match self.list(Some(dir.as_os_str()), now) {
                Ok(sessions) => {
                    found_in.extend(sessions.iter().map(|s| (s.id.clone(), name.clone())));
                    items.extend(sessions);
                }
                Err(error) => failed.push((name.clone(), error)),
            }
        }
        let mut kept = self.found_in.lock().unwrap_or_else(|p| p.into_inner());
        // 取れなかったアカウントで前に見つけたものは、そのまま覚えておく。
        for (id, name) in kept.drain() {
            if failed.iter().any(|(failed, _)| failed == &name) {
                found_in.entry(id).or_insert(name);
            }
        }
        *kept = found_in;
        let problem = (!failed.is_empty()).then(|| {
            let each: Vec<String> = failed
                .iter()
                .map(|(name, error)| format!("{name}: {error}"))
                .collect();
            SourceError::Failed(format!(
                "Claude のアカウントの一覧を取れない（{}）",
                each.join("、")
            ))
        });
        Ok(Fetched {
            at: now,
            items,
            problem,
        })
    }

    fn account_of(&self, id: &SessionId) -> Option<String> {
        let found_in = self.found_in.lock().unwrap_or_else(|p| p.into_inner());
        found_in.get(id).cloned()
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

    fn output(code: i32, stdout: &str, stderr: &str) -> Result<CommandOutput, SourceError> {
        Ok(CommandOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        })
    }

    #[test]
    fn lists_each_account_folder_with_its_config_dir() {
        let runner = std::sync::Arc::new(
            FakeRunner::default()
                .ok(COMMAND, r#"[{"sessionId":"d","status":"busy"}]"#)
                .respond_in(
                    COMMAND,
                    Some("/h/.claude-lab"),
                    output(0, r#"[{"sessionId":"l","status":"waiting"}]"#, ""),
                )
                .respond_in(
                    COMMAND,
                    Some("/h/.claude-team"),
                    output(0, r#"[{"sessionId":"t","status":"idle"}]"#, ""),
                ),
        );
        let source = ClaudeAgentsSource::with_runner(HostId("h".into()), runner.clone())
            .with_accounts([
                ("lab".to_string(), PathBuf::from("/h/.claude-lab")),
                ("team".to_string(), PathBuf::from("/h/.claude-team")),
            ]);
        assert_eq!(check_agent_source(&source, now()), Ok(()));
        let fetched = source.fetch_sessions(now()).unwrap();
        let ids: Vec<&str> = fetched.items.iter().map(|s| s.id.0.as_str()).collect();
        assert_eq!(ids, ["d", "l", "t"]);
        assert_eq!(fetched.problem, None);
        // 既定は環境のまま、アカウントはそのフォルダを `CLAUDE_CONFIG_DIR` で渡す。
        let dirs = runner.dirs.lock().unwrap().clone();
        assert_eq!(
            dirs[dirs.len() - 3..],
            [
                None,
                Some("/h/.claude-lab".to_string()),
                Some("/h/.claude-team".to_string())
            ]
        );
        assert_eq!(
            source.account_of(&SessionId("l".into())).as_deref(),
            Some("lab")
        );
        assert_eq!(
            source.account_of(&SessionId("t".into())).as_deref(),
            Some("team")
        );
        assert_eq!(source.account_of(&SessionId("d".into())), None);
    }

    #[test]
    fn one_failing_account_still_returns_the_rest() {
        let source = ClaudeAgentsSource::with_runner(
            HostId("h".into()),
            FakeRunner::default()
                .ok(COMMAND, r#"[{"sessionId":"d","status":"busy"}]"#)
                .respond_in(
                    COMMAND,
                    Some("/h/.claude-lab"),
                    output(1, "", "not logged in"),
                )
                .respond_in(
                    COMMAND,
                    Some("/h/.claude-team"),
                    output(0, r#"[{"sessionId":"t","status":"idle"}]"#, ""),
                ),
        )
        .with_accounts([
            ("lab".to_string(), PathBuf::from("/h/.claude-lab")),
            ("team".to_string(), PathBuf::from("/h/.claude-team")),
        ]);
        let fetched = source.fetch_sessions(now()).unwrap();
        let ids: Vec<&str> = fetched.items.iter().map(|s| s.id.0.as_str()).collect();
        assert_eq!(ids, ["d", "t"]);
        assert!(matches!(
            &fetched.problem,
            Some(SourceError::Failed(message))
                if message.contains("lab") && message.contains("not logged in") && !message.contains("team")
        ));

        // 既定の一覧を取れなければ、今までどおり全体を失敗にする。
        let source = ClaudeAgentsSource::with_runner(
            HostId("h".into()),
            FakeRunner::default().respond(COMMAND, output(1, "", "boom")),
        )
        .with_accounts([("lab".to_string(), PathBuf::from("/h/.claude-lab"))]);
        assert!(source.fetch_sessions(now()).is_err());
    }

    #[test]
    fn remembers_where_sessions_were_found_while_an_account_fails() {
        let lab = || output(0, r#"[{"sessionId":"l","status":"busy"}]"#, "");
        let ok = ClaudeAgentsSource::with_runner(
            HostId("h".into()),
            FakeRunner::default().ok(COMMAND, "[]").respond_in(
                COMMAND,
                Some("/h/.claude-lab"),
                lab(),
            ),
        )
        .with_accounts([("lab".to_string(), PathBuf::from("/h/.claude-lab"))]);
        ok.fetch_sessions(now()).unwrap();
        // 同じ覚えを持ったまま、次の取得でそのアカウントが失敗した場合。
        let failing = ClaudeAgentsSource {
            runner: FakeRunner::default().ok(COMMAND, "[]").respond_in(
                COMMAND,
                Some("/h/.claude-lab"),
                output(1, "", "x"),
            ),
            host: ok.host.clone(),
            accounts: ok.accounts.clone(),
            found_in: Mutex::new(ok.found_in.lock().unwrap().clone()),
        };
        failing.fetch_sessions(now()).unwrap();
        assert_eq!(
            failing.account_of(&SessionId("l".into())).as_deref(),
            Some("lab")
        );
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
