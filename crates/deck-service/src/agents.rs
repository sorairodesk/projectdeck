//! 企画をまたいだ Agent の一覧（`GET /v2/agents`）。区分、並び、表示する状態をここで決める。

use deck_api::{
    AgentList, AgentRow, AgentSection, AgentSectionKind, AgentSession, ApiError, BindingTarget,
    Ownership, ProjectId, SessionRole, SessionState, StateSnapshot, Timestamp, WorkRef,
    is_held_permission,
};

use crate::service::Service;

/// Deck の外のセッションは、観測がこれより古ければ一覧に出さない（判断待ちがあるものは出す）。
const OUTSIDE_KEPT_SECS: i64 = 7 * 24 * 60 * 60;

/// 区分を返す順。
const ORDER: [AgentSectionKind; 5] = [
    AgentSectionKind::NeedsAction,
    AgentSectionKind::Active,
    AgentSectionKind::Others,
    AgentSectionKind::Outside,
    AgentSectionKind::Finished,
];

impl Service {
    pub fn agents(&self) -> Result<AgentList, ApiError> {
        Ok(agent_list(&self.snapshot()?))
    }
}

/// `state` の `freshness` は、サービスが判定し直したものであること。
fn agent_list(state: &StateSnapshot) -> AgentList {
    let mut rows: Vec<(AgentSectionKind, AgentRow)> = state
        .sessions
        .iter()
        .filter_map(|session| row(state, session))
        .collect();
    // 観測がないもの（`None`）は末尾。同じ時刻は ID の順にして、取り直しで入れ替わらないようにする。
    rows.sort_by(|(_, a), (_, b)| {
        b.observed_at
            .cmp(&a.observed_at)
            .then_with(|| a.session.0.cmp(&b.session.0))
    });
    let sections = ORDER
        .into_iter()
        .filter_map(|kind| {
            let rows: Vec<AgentRow> = rows
                .iter()
                .filter(|(k, _)| *k == kind)
                .map(|(_, row)| row.clone())
                .collect();
            (!rows.is_empty()).then_some(AgentSection { kind, rows })
        })
        .collect();
    AgentList { sections }
}

/// 一覧に出すセッションの区分と行。出さないものは `None`。
fn row(state: &StateSnapshot, session: &AgentSession) -> Option<(AgentSectionKind, AgentRow)> {
    // 統括 dot は専用の画面で扱う。
    if session.role == Some(SessionRole::Coordinator) {
        return None;
    }
    let waiting = state
        .attention
        .iter()
        // 保留の確認（#841）では、会話は止まらない。
        .any(|item| item.session.as_ref() == Some(&session.id) && !is_held_permission(&item.id));
    let outside = match &session.ownership {
        Ownership::External(external) => Some(external.source),
        Ownership::Owned(_) => None,
    };
    let observed_at = session.observed.as_ref().map(|observed| observed.at);
    if outside.is_some() && !waiting && is_long_gone(observed_at, state.generated_at) {
        return None;
    }
    // 観測がない・古い状態は未確認にする。終了を確かめられないものを「終了」に入れない。
    let shown = if session.freshness.is_fresh() {
        session.state
    } else {
        SessionState::Unknown
    };
    let kind = if waiting {
        AgentSectionKind::NeedsAction
    } else if outside.is_some() {
        AgentSectionKind::Outside
    } else {
        match shown {
            SessionState::WaitingPermission | SessionState::WaitingInput | SessionState::Failed => {
                AgentSectionKind::NeedsAction
            }
            SessionState::Queued
            | SessionState::Working
            | SessionState::Idle
            | SessionState::Interrupted => AgentSectionKind::Active,
            SessionState::Unknown => AgentSectionKind::Others,
            SessionState::Done => AgentSectionKind::Finished,
        }
    };

    let target = target_of(state, session);
    let project = target.and_then(|t| project_of(state, t)).and_then(|id| {
        state
            .projects
            .iter()
            .find(|p| &p.id == id)
            .map(|p| p.name.clone())
    });
    let work: Option<WorkRef> = match target {
        Some(BindingTarget::Work(work)) => Some(work.clone()),
        _ => None,
    };
    let bound_title = match target {
        Some(BindingTarget::Work(work)) => state
            .works
            .iter()
            .find(|w| &w.work == work)
            .map(|w| w.title.clone()),
        Some(BindingTarget::Track(id)) => state
            .tracks
            .iter()
            .find(|card| &card.track.id == id)
            .map(|card| card.track.title.clone()),
        Some(BindingTarget::Project(_)) | None => None,
    };
    let title = bound_title.unwrap_or_else(|| session_title(session));

    let row = AgentRow {
        session: session.id.clone(),
        project,
        work,
        title,
        preview: session.last_message_preview.clone(),
        state: shown,
        observed_at,
        model: session.model.clone(),
        effort: session.effort,
        role: session.role,
        outside,
    };
    Some((kind, row))
}

fn is_long_gone(observed_at: Option<Timestamp>, now: Timestamp) -> bool {
    observed_at.is_some_and(|at| at.secs_until(now) > OUTSIDE_KEPT_SECS)
}

/// 行に出す紐づけ先。作業への紐づけを優先し、なければ最初の紐づけ。
fn target_of<'a>(state: &'a StateSnapshot, session: &AgentSession) -> Option<&'a BindingTarget> {
    let mut targets = state
        .bindings
        .iter()
        .filter(|b| b.session == session.id)
        .map(|b| &b.target);
    let first = targets.next()?;
    std::iter::once(first)
        .chain(targets)
        .find(|t| matches!(t, BindingTarget::Work(_)))
        .or(Some(first))
}

fn project_of<'a>(state: &'a StateSnapshot, target: &'a BindingTarget) -> Option<&'a ProjectId> {
    match target {
        BindingTarget::Project(id) => Some(id),
        BindingTarget::Work(work) => Some(&work.project),
        BindingTarget::Track(id) => state
            .tracks
            .iter()
            .find(|card| &card.track.id == id)
            .map(|card| &card.track.project),
    }
}

/// 作業に紐づかないセッションの名前。
fn session_title(session: &AgentSession) -> String {
    match session.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ if matches!(session.ownership, Ownership::External(_)) => {
            format!("{} の端末", session.host.0)
        }
        _ => "名前のないセッション".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionId, AttentionItem, AttentionKind, AttentionStatus, Column, ExternalSession,
        ExternalSource, Freshness, HostId, IssueNumber, ObservationSource, OwnedProcess,
        ProjectSummary, Provider, RepoRef, Rev, SessionId, SessionObservation, WorkBinding,
        WorkSummary,
    };

    use super::*;

    const NOW: i64 = 10_000_000;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    /// Deck が持つ、観測したばかりのセッション。
    fn session(id: &str, state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: Some(SessionObservation {
                at: at(NOW),
                source: ObservationSource::StreamJson,
            }),
            freshness: Freshness::Fresh,
            host: HostId("host".into()),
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

    fn external(id: &str, state: SessionState) -> AgentSession {
        AgentSession {
            role: None,
            ownership: Ownership::External(ExternalSession {
                source: ExternalSource::Hook,
            }),
            ..session(id, state)
        }
    }

    /// `at_secs` に観測した、古いセッション。
    fn stale(mut session: AgentSession, at_secs: i64) -> AgentSession {
        session.observed = Some(SessionObservation {
            at: at(at_secs),
            source: ObservationSource::StreamJson,
        });
        session.freshness = Freshness::Stale;
        session
    }

    fn snapshot(sessions: Vec<AgentSession>) -> StateSnapshot {
        StateSnapshot {
            rev: Rev(1),
            generated_at: at(NOW),
            projects: vec![],
            works: vec![],
            sessions,
            bindings: vec![],
            attention: vec![],
            sources: vec![],
            agent_settings: vec![],
            dot_approvals: vec![],
            idea_issue_settings: vec![],
            tracks: vec![],
            merge_queue: vec![],
            pr_reviews: vec![],
            said: vec![],
            steps: vec![],
            limit_waits: vec![],
            idle_projects: vec![],
            codex: None,
        }
    }

    fn attention_for(session: &str) -> AttentionItem {
        AttentionItem {
            id: AttentionId(format!("attention-{session}")),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どちらにするか".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: None,
            session: Some(SessionId(session.into())),
            permission: None,
            answer: None,
            created_at: at(NOW),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    /// 区分ごとの ID の並び。
    fn ids(list: &AgentList) -> Vec<(AgentSectionKind, Vec<&str>)> {
        list.sections
            .iter()
            .map(|section| {
                (
                    section.kind,
                    section.rows.iter().map(|r| r.session.0.as_str()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn splits_sessions_into_sections_in_a_fixed_order() {
        use AgentSectionKind::*;
        let mut state = snapshot(vec![
            session("done", SessionState::Done),
            external("outside", SessionState::Working),
            session("unknown", SessionState::Unknown),
            session("idle", SessionState::Idle),
            session("working", SessionState::Working),
            session("queued", SessionState::Queued),
            session("interrupted", SessionState::Interrupted),
            session("permission", SessionState::WaitingPermission),
            session("input", SessionState::WaitingInput),
            session("failed", SessionState::Failed),
            external("asking", SessionState::Idle),
        ]);
        state.attention = vec![attention_for("asking")];
        assert_eq!(
            ids(&agent_list(&state)),
            vec![
                (NeedsAction, vec!["asking", "failed", "input", "permission"]),
                (Active, vec!["idle", "interrupted", "queued", "working"]),
                (Others, vec!["unknown"]),
                (Outside, vec!["outside"]),
                (Finished, vec!["done"]),
            ]
        );
    }

    #[test]
    fn omits_empty_sections_and_the_coordinator() {
        let mut dot = session("dot", SessionState::Working);
        dot.role = Some(SessionRole::Coordinator);
        assert!(agent_list(&snapshot(vec![dot])).sections.is_empty());
    }

    #[test]
    fn an_old_or_missing_observation_is_unknown_and_never_finished() {
        let mut never = session("never", SessionState::Done);
        never.observed = None;
        never.freshness = Freshness::Unobserved;
        let state = snapshot(vec![
            never,
            stale(session("done", SessionState::Done), NOW - 300),
            stale(session("idle", SessionState::Idle), NOW - 600),
        ]);
        let list = agent_list(&state);
        assert_eq!(
            ids(&list),
            vec![(AgentSectionKind::Others, vec!["done", "idle", "never"])]
        );
        assert!(
            list.sections[0]
                .rows
                .iter()
                .all(|row| row.state == SessionState::Unknown)
        );
    }

    #[test]
    fn sorts_newest_observation_first() {
        let mut older = session("a-older", SessionState::Working);
        older.observed = Some(SessionObservation {
            at: at(NOW - 100),
            source: ObservationSource::StreamJson,
        });
        let state = snapshot(vec![older, session("b-newer", SessionState::Working)]);
        assert_eq!(
            ids(&agent_list(&state)),
            vec![(AgentSectionKind::Active, vec!["b-newer", "a-older"])]
        );
    }

    #[test]
    fn drops_outside_sessions_older_than_seven_days_unless_waiting() {
        let long_ago = NOW - OUTSIDE_KEPT_SECS - 1;
        let mut state = snapshot(vec![
            stale(external("gone", SessionState::Idle), long_ago),
            stale(external("waiting", SessionState::Idle), long_ago),
            stale(
                external("week", SessionState::Idle),
                NOW - OUTSIDE_KEPT_SECS,
            ),
            stale(session("owned", SessionState::Idle), long_ago),
        ]);
        state.attention = vec![attention_for("waiting")];
        assert_eq!(
            ids(&agent_list(&state)),
            vec![
                (AgentSectionKind::NeedsAction, vec!["waiting"]),
                (AgentSectionKind::Others, vec!["owned"]),
                (AgentSectionKind::Outside, vec!["week"]),
            ]
        );
    }

    #[test]
    fn a_row_names_the_project_and_the_work() {
        let work = WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(139),
        };
        let mut bound = session("bound", SessionState::Working);
        bound.name = Some("セッション名".into());
        bound.last_message_preview = Some("直しました。".into());
        let mut named = session("named", SessionState::Working);
        named.name = Some("相談".into());
        let mut state = snapshot(vec![bound, named, external("terminal", SessionState::Idle)]);
        state.projects = vec![ProjectSummary {
            id: ProjectId("p".into()),
            name: "企画".into(),
            column: Column::InProgress,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        }];
        state.works = vec![WorkSummary {
            outside_author: None,
            triage: None,
            work: work.clone(),
            title: "作業名".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: None,
            updated_at: None,
        }];
        // 企画への紐づけが先にあっても、作業への紐づけを使う。
        state.bindings = vec![
            WorkBinding {
                target: BindingTarget::Project(ProjectId("p".into())),
                session: SessionId("bound".into()),
            },
            WorkBinding {
                target: BindingTarget::Work(work.clone()),
                session: SessionId("bound".into()),
            },
        ];
        let list = agent_list(&state);
        let find = |id: &str| {
            list.sections
                .iter()
                .flat_map(|s| &s.rows)
                .find(|r| r.session.0 == id)
                .unwrap()
        };
        let row = find("bound");
        assert_eq!(row.project.as_deref(), Some("企画"));
        assert_eq!(row.work, Some(work));
        assert_eq!(row.title, "作業名");
        assert_eq!(row.preview.as_deref(), Some("直しました。"));
        assert_eq!(row.outside, None);
        assert_eq!(find("named").title, "相談");
        assert_eq!(find("terminal").title, "host の端末");
        assert_eq!(find("terminal").outside, Some(ExternalSource::Hook));
    }
}
