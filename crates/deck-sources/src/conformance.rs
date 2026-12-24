//! 取得の adapter の準拠テスト。各実装のテストから呼ぶ。

use deck_api::{Freshness, Ownership, Timestamp};

use crate::AgentSource;

/// [`AgentSource`] の取り決めを守っているかを確かめる。破っていれば理由を返す。
///
/// - 返すセッションは `Ownership::External`（送信してよいのは deck-agent が持つものだけ）。
/// - `freshness` は `Freshness::classify(observed.at, now)` と同じ。
///
/// 観測の時刻が未来（時計のずれ）でも断らない。その場合は `classify` が `Unobserved` にする。
pub fn check_agent_source(source: &impl AgentSource, now: Timestamp) -> Result<(), String> {
    let fetched = source
        .fetch_sessions(now)
        .map_err(|error| format!("取得に失敗した: {error}"))?;
    for session in &fetched.items {
        if !matches!(session.ownership, Ownership::External(_)) {
            return Err(format!("{} を Owned として返した", session.id));
        }
        let observed_at = session.observed.as_ref().map(|observation| observation.at);
        let expected = Freshness::classify(observed_at, now);
        if session.freshness != expected {
            return Err(format!(
                "{} の freshness が {:?}（classify では {:?}）",
                session.id, session.freshness, expected
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AgentSession, ExternalSession, ExternalSource, HostId, ObservationSource, OwnedProcess,
        Provider, SessionId, SessionObservation, SessionState,
    };

    use super::*;
    use crate::{Fetched, SourceError};

    struct FakeSource(Vec<AgentSession>);

    impl AgentSource for FakeSource {
        fn fetch_sessions(&self, now: Timestamp) -> Result<Fetched<AgentSession>, SourceError> {
            Ok(Fetched {
                at: now,
                items: self.0.clone(),
                problem: None,
            })
        }
    }

    fn at(unix_secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(unix_secs).unwrap()
    }

    fn session(observed_secs_ago: Option<i64>, now: Timestamp) -> AgentSession {
        let observed = observed_secs_ago.map(|ago| SessionObservation {
            at: at(now.unix_secs() - ago),
            source: ObservationSource::AgentsCli,
        });
        let freshness = Freshness::classify(observed.as_ref().map(|o| o.at), now);
        AgentSession {
            id: SessionId("s".into()),
            provider: Provider::ClaudeCode,
            role: None,
            ownership: Ownership::External(ExternalSession {
                source: ExternalSource::AgentsCli,
            }),
            state: SessionState::Idle,
            observed,
            freshness,
            host: HostId("h".into()),
            cwd: None,
            name: None,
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
    fn accepts_conforming_source() {
        let now = at(1_796_117_400);
        let source = FakeSource(vec![
            session(Some(10), now),
            session(Some(300), now),
            session(Some(-5), now),
            session(None, now),
        ]);
        assert_eq!(check_agent_source(&source, now), Ok(()));
    }

    #[test]
    fn rejects_owned_session() {
        let now = at(1_796_117_400);
        let mut owned = session(Some(10), now);
        owned.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        assert!(check_agent_source(&FakeSource(vec![owned]), now).is_err());
    }

    #[test]
    fn rejects_freshness_that_disagrees_with_classify() {
        let now = at(1_796_117_400);
        let mut stale_as_fresh = session(Some(300), now);
        stale_as_fresh.freshness = Freshness::Fresh;
        assert!(check_agent_source(&FakeSource(vec![stale_as_fresh]), now).is_err());
    }
}

#[cfg(test)]
mod fake_tests {
    use deck_api::{
        AgentSession, ExternalSession, ExternalSource, Freshness, HostId, ObservationSource,
        Ownership, Provider, SessionId, SessionObservation, SessionState, Timestamp,
    };

    use super::check_agent_source;
    use crate::fake::FakeAgentSource;

    #[test]
    fn fake_agent_source_conforms() {
        let now = Timestamp::from_unix_secs(1_796_117_400).unwrap();
        let source = FakeAgentSource {
            sessions: vec![AgentSession {
                id: SessionId("s".into()),
                provider: Provider::ClaudeCode,
                role: None,
                ownership: Ownership::External(ExternalSession {
                    source: ExternalSource::Hook,
                }),
                state: SessionState::Working,
                observed: Some(SessionObservation {
                    at: Timestamp::from_unix_secs(now.unix_secs() - 400).unwrap(),
                    source: ObservationSource::Hook,
                }),
                // 古い値のまま渡しても、fake が now で判定し直す。
                freshness: Freshness::Fresh,
                host: HostId("h".into()),
                cwd: None,
                name: None,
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
            }],
            ..Default::default()
        };
        assert_eq!(check_agent_source(&source, now), Ok(()));
    }
}
