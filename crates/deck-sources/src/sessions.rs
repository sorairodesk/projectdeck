//! 起動中のセッション（`claude agents --json`）と、最近書かれた会話の記録を合わせた一覧。
//!
//! どちらも Claude のアカウントのフォルダごとに読める（[`crate::ClaudeAgentsSource::with_accounts`]、
//! [`TranscriptReader::with_accounts`]）。見つけたアカウントは [`AgentSource::account_of`] で引く。

use std::collections::BTreeMap;
use std::sync::Arc;

use deck_api::{
    AgentSession, ExternalSession, ExternalSource, Freshness, HostId, ObservationSource, Ownership,
    Provider, SessionId, SessionObservation, SessionState, Timestamp,
};

use crate::{AgentSource, Fetched, SourceError, TranscriptReader, TranscriptSummary};

/// 一覧に出す記録の古さの上限（秒）。
const RECENT_SECS: i64 = 7 * 24 * 60 * 60;
/// 一覧に出す記録の数の上限。
const RECENT_LIMIT: usize = 200;

/// `agents` の一覧に、最近の会話の記録を足す [`AgentSource`]。
///
/// 起動中のセッションは `agents` の状態を使い、記録から表示名と最後の発言を補う。記録だけのセッションは
/// 状態を [`SessionState::Unknown`] にし、記録を書いた時刻を観測の時刻にする。
#[derive(Debug)]
pub struct ClaudeSessions<A> {
    host: HostId,
    agents: A,
    transcripts: Arc<TranscriptReader>,
}

impl<A: AgentSource> ClaudeSessions<A> {
    pub fn new(host: HostId, agents: A, transcripts: Arc<TranscriptReader>) -> Self {
        Self {
            host,
            agents,
            transcripts,
        }
    }

    fn recorded(&self, summary: TranscriptSummary, now: Timestamp) -> AgentSession {
        // 取得を始めたあとに書かれた記録は、時計のずれと区別できないので `now` にそろえる。
        let at = summary.modified.min(now);
        AgentSession {
            id: summary.id,
            provider: Provider::ClaudeCode,
            role: None,
            ownership: Ownership::External(ExternalSession {
                source: ExternalSource::Transcript,
            }),
            state: SessionState::Unknown,
            observed: Some(SessionObservation {
                at,
                source: ObservationSource::Transcript,
            }),
            freshness: Freshness::classify(Some(at), now),
            host: self.host.clone(),
            cwd: Some(summary.cwd),
            name: Some(summary.name),
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: summary.preview,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        }
    }
}

impl<A: AgentSource> AgentSource for ClaudeSessions<A> {
    fn fetch_sessions(&self, now: Timestamp) -> Result<Fetched<AgentSession>, SourceError> {
        let live = self.agents.fetch_sessions(now)?;
        let since = Timestamp::from_unix_secs(now.unix_secs() - RECENT_SECS).unwrap_or(now);
        let mut recent: BTreeMap<SessionId, TranscriptSummary> = self
            .transcripts
            .recent(since, RECENT_LIMIT)?
            .into_iter()
            .map(|summary| (summary.id.clone(), summary))
            .collect();

        let mut items = Vec::new();
        for mut session in live.items {
            // 除く範囲のセッションは、一覧にも件数にも出さない。
            if self.transcripts.hides(&session.id, session.cwd.as_deref()) {
                recent.remove(&session.id);
                continue;
            }
            // 起動中でも、記録は7日より前のことがある。
            let summary = match recent.remove(&session.id) {
                Some(summary) => Some(summary),
                None => self.transcripts.summary(&session.id)?,
            };
            if let Some(summary) = summary {
                session.name = Some(summary.name);
                session.cwd = session.cwd.or(Some(summary.cwd));
                session.last_message_preview = summary.preview;
            }
            items.push(session);
        }
        items.extend(recent.into_values().map(|s| self.recorded(s, now)));
        Ok(Fetched {
            at: live.at,
            items,
            // 一部のアカウントの一覧を取れなかったことは、そのまま伝える。
            problem: live.problem,
        })
    }

    /// 起動中の一覧で見つけたアカウントを先に、なければ記録を見つけたアカウント。
    fn account_of(&self, id: &SessionId) -> Option<String> {
        self.agents
            .account_of(id)
            .or_else(|| self.transcripts.account_of(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClaudeAgentsSource;
    use crate::conformance::check_agent_source;
    use crate::fake::FakeAgentSource;

    const LIVE: &str = "11111111-1111-4111-8111-111111111111";
    const OLD: &str = "22222222-2222-4222-8222-222222222222";

    fn now() -> Timestamp {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        Timestamp::from_unix_secs(secs as i64).unwrap()
    }

    fn write(home: &std::path::Path, id: &str, cwd: &str) {
        let dir = home.join(".claude/projects/x");
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({
            "type": "user", "cwd": cwd, "entrypoint": "orca",
            "timestamp": "2026-12-01T00:00:00Z",
            "message": {"role": "user", "content": "見本の指示"},
        });
        std::fs::write(dir.join(format!("{id}.jsonl")), format!("{line}\n")).unwrap();
    }

    fn live_session(id: &str) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: None,
            ownership: Ownership::External(ExternalSession {
                source: ExternalSource::AgentsCli,
            }),
            state: SessionState::Working,
            observed: Some(SessionObservation {
                at: now(),
                source: ObservationSource::AgentsCli,
            }),
            freshness: Freshness::Fresh,
            host: HostId("h".into()),
            cwd: None,
            name: Some("cli-name".into()),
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
        }
    }

    #[test]
    fn excluded_sessions_are_not_listed_even_while_running() {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().join("company/repo");
        write(home.path(), OLD, work.to_str().unwrap());
        let mut running = live_session(LIVE);
        running.cwd = Some(work.to_str().unwrap().into());
        // 起動中の作業フォルダは外でも、記録が業務のフォルダのもの。
        let mut moved = live_session(OLD);
        moved.cwd = Some("/w/elsewhere".into());
        let source = ClaudeSessions::new(
            HostId("h".into()),
            FakeAgentSource {
                sessions: vec![running, moved],
                ..Default::default()
            },
            Arc::new(TranscriptReader::for_home(home.path()).with_exclusions(
                crate::Exclusions::for_home(home.path()).with_dirs([home.path().join("company")]),
            )),
        );
        assert!(source.fetch_sessions(now()).unwrap().items.is_empty());
    }

    #[test]
    fn merges_live_sessions_and_recent_records() {
        let home = tempfile::tempdir().unwrap();
        write(home.path(), LIVE, "/w/live");
        write(home.path(), OLD, "/w/old");
        let source = ClaudeSessions::new(
            HostId("h".into()),
            FakeAgentSource {
                sessions: vec![live_session(LIVE)],
                ..Default::default()
            },
            Arc::new(TranscriptReader::for_home(home.path())),
        );
        assert_eq!(check_agent_source(&source, now()), Ok(()));

        let items = source.fetch_sessions(now()).unwrap().items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id.0, LIVE);
        assert_eq!(items[0].state, SessionState::Working);
        assert_eq!(items[0].name.as_deref(), Some("Orca（live）"));
        assert_eq!(items[0].cwd.as_deref(), Some("/w/live"));
        assert_eq!(items[0].last_message_preview.as_deref(), Some("見本の指示"));
        assert_eq!(items[1].id.0, OLD);
        assert_eq!(items[1].state, SessionState::Unknown);
        assert_eq!(
            items[1].ownership,
            Ownership::External(ExternalSession {
                source: ExternalSource::Transcript
            })
        );

        // 8日後には、起動していない記録は一覧に出ない。
        let later = Timestamp::from_unix_secs(now().unix_secs() + 8 * 24 * 60 * 60).unwrap();
        assert_eq!(source.fetch_sessions(later).unwrap().items.len(), 1);
    }

    #[test]
    fn reads_account_folders_and_keeps_where_each_session_was_found() {
        use crate::CommandOutput;
        use crate::testing::FakeRunner;
        let home = tempfile::tempdir().unwrap();
        // 記録だけのセッションは、アカウントのフォルダにある。
        let lab = home.path().join(".claude-lab");
        let dir = lab.join("projects/x");
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({
            "type": "user", "cwd": "/w/lab", "timestamp": "2026-12-01T00:00:00Z",
            "message": {"role": "user", "content": "アカウントの指示"},
        });
        std::fs::write(dir.join(format!("{OLD}.jsonl")), format!("{line}\n")).unwrap();
        let team = home.path().join(".claude-team");
        let agents = ClaudeAgentsSource::with_runner(
            HostId("h".into()),
            FakeRunner::default()
                .ok("claude agents --json", "[]")
                .respond_in(
                    "claude agents --json",
                    Some(lab.to_str().unwrap()),
                    Ok(CommandOutput {
                        code: Some(0),
                        stdout: format!(
                            r#"[{{"sessionId":"{LIVE}","cwd":"/w/live","status":"busy"}}]"#
                        ),
                        stderr: String::new(),
                    }),
                )
                .respond_in(
                    "claude agents --json",
                    Some(team.to_str().unwrap()),
                    Ok(CommandOutput {
                        code: Some(1),
                        stderr: "boom".into(),
                        ..Default::default()
                    }),
                ),
        )
        .with_accounts([
            ("lab".to_string(), lab.clone()),
            ("team".to_string(), team.clone()),
        ]);
        let transcripts = TranscriptReader::for_home(home.path())
            .with_accounts([("lab".to_string(), lab), ("team".to_string(), team)]);
        let source = ClaudeSessions::new(HostId("h".into()), agents, Arc::new(transcripts));

        let fetched = source.fetch_sessions(now()).unwrap();
        let ids: Vec<&str> = fetched.items.iter().map(|s| s.id.0.as_str()).collect();
        assert_eq!(ids, [LIVE, OLD]);
        assert_eq!(fetched.items[1].cwd.as_deref(), Some("/w/lab"));
        // 失敗したアカウントの分だけを伝える。
        assert!(matches!(&fetched.problem, Some(SourceError::Failed(m)) if m.contains("team")));
        assert_eq!(
            source.account_of(&SessionId(LIVE.into())).as_deref(),
            Some("lab")
        );
        assert_eq!(
            source.account_of(&SessionId(OLD.into())).as_deref(),
            Some("lab")
        );
    }
}
