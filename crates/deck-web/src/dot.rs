//! 企画の dot の会話が、どのセッションにあるかを決める。ブラウザに触れないので、そのまま試験できる。

pub mod ask;

use crate::sort::SmallSort;
use deck_api::{AttentionItem, CoordinatorDetail, SessionId};

/// 会話を読むセッションの数の上限。dot は定期整理でセッションを替えるので、新しい順にこの数だけ読む。
pub const SESSIONS: usize = 3;

/// dot の会話が入っているセッションを、古い順に返す。今のセッションは必ず末尾に含める。
pub fn sessions(detail: &CoordinatorDetail) -> Vec<SessionId> {
    let mut history: Vec<_> = detail.sessions.iter().collect();
    history.small_sort_by_key(|s| s.generation);
    let mut ids: Vec<SessionId> = history.iter().map(|s| s.session.clone()).collect();
    if let Some(current) = &detail.coordinator.session {
        ids.retain(|id| id != current);
        ids.push(current.clone());
    }
    ids.split_off(ids.len().saturating_sub(SESSIONS))
}

/// dot の判断待ちを古い順に返す。dot のセッション（定期整理より前のものと、`sent_to` の送った先を含む）が
/// 聞いているものを拾う。ほかのセッションの判断待ちは、同じ企画でも含めない。
pub fn asks(
    detail: &CoordinatorDetail,
    sent_to: Option<&SessionId>,
    open: &[AttentionItem],
) -> Vec<AttentionItem> {
    let ours = |session: &SessionId| {
        sent_to == Some(session)
            || detail.coordinator.session.as_ref() == Some(session)
            || detail.sessions.iter().any(|s| &s.session == session)
    };
    let mut items: Vec<AttentionItem> = open
        .iter()
        .filter(|item| item.session.as_ref().is_some_and(ours))
        .cloned()
        .collect();
    items.small_sort_by_key(|item| item.created_at);
    items
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionId, AttentionKind, AttentionStatus, Coordinator, CoordinatorId,
        CoordinatorSession, Housekeeping, ProjectId, Timestamp,
    };

    use super::*;

    fn detail(current: Option<&str>, history: &[(&str, u32)]) -> CoordinatorDetail {
        let at = Timestamp::from_unix_secs(1_000).unwrap();
        CoordinatorDetail {
            coordinator: Coordinator {
                id: CoordinatorId("project-p".into()),
                name: "dot".into(),
                scope: vec![ProjectId("p".into())],
                session: current.map(|id| SessionId(id.into())),
                generation: 0,
                context_tokens: None,
                handing_off: false,
                last_error: None,
                idle_shutdown_after_secs: None,
                housekeeping: Housekeeping {
                    every_secs: 0,
                    on_tokens: 0,
                },
                last_handoff_at: None,
            },
            memory: Vec::new(),
            last_handoff: None,
            sessions: history
                .iter()
                .map(|(id, generation)| CoordinatorSession {
                    session: SessionId((*id).into()),
                    generation: *generation,
                    started_at: at,
                    ended_at: None,
                    reason: None,
                    handoff: None,
                })
                .collect(),
        }
    }

    #[test]
    fn keeps_the_newest_sessions_with_the_current_one_last() {
        let ids = |d: &CoordinatorDetail| sessions(d).into_iter().map(|s| s.0).collect::<Vec<_>>();
        let long = detail(Some("d"), &[("c", 3), ("a", 1), ("d", 4), ("b", 2)]);
        assert_eq!(ids(&long), ["b", "c", "d"]);
        assert_eq!(ids(&detail(Some("x"), &[("a", 1)])), ["a", "x"]);
        assert!(ids(&detail(None, &[])).is_empty());
    }

    fn ask(id: &str, session: Option<&str>, secs: i64) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Question,
            status: AttentionStatus::Open,
            ask: id.into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: session.map(|s| SessionId(s.into())),
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(secs).unwrap(),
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

    #[test]
    fn asks_only_from_the_dot_sessions_oldest_first() {
        let dot = detail(Some("b"), &[("a", 1)]);
        let open = [
            ask("current", Some("b"), 3),
            ask("other", Some("x"), 1),
            ask("none", None, 1),
            ask("past", Some("a"), 2),
            ask("sent", Some("c"), 4),
        ];
        let sent_to = SessionId("c".into());
        let ids = |sent: Option<&SessionId>| {
            asks(&dot, sent, &open)
                .into_iter()
                .map(|item| item.id.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(None), ["past", "current"]);
        assert_eq!(ids(Some(&sent_to)), ["past", "current", "sent"]);
    }
}
