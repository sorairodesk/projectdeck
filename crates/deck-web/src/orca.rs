//! Orca の窓（読み取り専用）の分け方、状態の文言、API のパス。ブラウザなしで試験できる。
//! 分け方と文言は Swift のアプリの `OrcaPresentation` に合わせる。

use deck_api::{
    Detail, OrcaAgent, OrcaAgentRole, OrcaAgentState, OrcaBot, OrcaOverview, OrcaRole, OrcaRoute,
    OrcaSessionId, OrcaToolState, STALE_AFTER_SECS, Timestamp,
};

/// bot 1つ分の一覧。`bot` が `None` なら、どの bot の下でもないもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrcaGroup {
    pub bot: Option<OrcaBot>,
    /// 開いている bot のチャット。
    pub chats: Vec<OrcaAgent>,
    /// 開いている、bot のチャット以外のもの。
    pub others: Vec<OrcaAgent>,
    /// 閉じたチャット。
    pub closed: Vec<OrcaAgent>,
}

fn group(bot: Option<OrcaBot>, agents: impl Iterator<Item = OrcaAgent>) -> OrcaGroup {
    let mut group = OrcaGroup {
        bot,
        chats: Vec::new(),
        others: Vec::new(),
        closed: Vec::new(),
    };
    for agent in agents {
        if !agent.open {
            group.closed.push(agent);
        } else if agent.role == OrcaAgentRole::BotChat {
            group.chats.push(agent);
        } else {
            group.others.push(agent);
        }
    }
    group
}

/// bot ごとのまとまり。bot の順は一覧の順、中の順はサービスが返した順。
/// どの bot の下でもないものは、最後のまとまりにする。
pub fn groups(overview: &OrcaOverview) -> Vec<OrcaGroup> {
    let mut groups: Vec<OrcaGroup> = overview
        .bots
        .iter()
        .map(|bot| {
            let own = overview
                .agents
                .iter()
                .filter(|a| a.bot.as_ref() == Some(&bot.name));
            group(Some(bot.clone()), own.cloned())
        })
        .collect();
    let mut rest = overview
        .agents
        .iter()
        .filter(|a| {
            !a.bot
                .as_ref()
                .is_some_and(|name| overview.bots.iter().any(|bot| &bot.name == name))
        })
        .peekable();
    if rest.peek().is_some() {
        groups.push(group(None, rest.cloned()));
    }
    groups
}

/// 取得から時間がたった値。状態を事実として出さない。
pub fn is_stale(fetched_at: Timestamp, now: Timestamp) -> bool {
    fetched_at.secs_until(now) >= STALE_AFTER_SECS
}

/// 状態の文言と、色を選ぶクラス。`stale` は、値が古いか、直前の取得に失敗したとき。
/// Orca の `done` はターンの終了で作業の完了ではないので、「待機中」と出す。
pub fn status(agent: &OrcaAgent, stale: bool) -> (&'static str, &'static str) {
    if !agent.open {
        return ("閉じた", "ses-unknown");
    }
    if stale {
        return ("未確認", "ses-unknown");
    }
    match agent.state {
        OrcaAgentState::Working => ("作業中", "ses-working"),
        OrcaAgentState::Blocked | OrcaAgentState::Waiting => ("対応待ち", "ses-waiting"),
        OrcaAgentState::Done => ("待機中", "ses-idle"),
        OrcaAgentState::Unknown => ("未確認", "ses-unknown"),
    }
}

/// 一覧と会話の題名。題名がなければ workspace の名前。
pub fn title(agent: &OrcaAgent) -> &str {
    if agent.title.is_empty() {
        &agent.workspace.name
    } else {
        &agent.title
    }
}

/// 題名の下に出す場所。bot のチャットは Home Chat の印だけにする。
pub fn place(agent: &OrcaAgent) -> Vec<String> {
    let mut parts = Vec::new();
    if agent.home {
        parts.push("Home Chat".to_owned());
    }
    if agent.role != OrcaAgentRole::BotChat {
        if agent.role == OrcaAgentRole::Worker {
            parts.push("worker".to_owned());
        }
        if let Some(repo) = &agent.workspace.repo {
            parts.push(repo.clone());
        }
        parts.push(agent.workspace.name.clone());
    }
    parts
}

pub fn role_name(role: OrcaRole) -> &'static str {
    match role {
        OrcaRole::User => "利用者",
        OrcaRole::Assistant => "Agent",
        OrcaRole::System => "システム",
        OrcaRole::Unknown => "不明",
    }
}

pub fn tool_state(state: OrcaToolState) -> &'static str {
    match state {
        OrcaToolState::Running => "実行中",
        OrcaToolState::Completed => "完了",
        OrcaToolState::Failed => "失敗",
        OrcaToolState::Unknown => "未確認",
    }
}

pub fn mail_type(kind: &str) -> &str {
    match kind {
        "status" => "状況",
        "question" => "質問",
        "handoff" => "依頼",
        "worker_done" => "完了の報告",
        "escalation" => "相談",
        other => other,
    }
}

/// `?detail=` を付けたパス。`{agent}` は ID で置き換える。ID は UUID の形だけなので、符号にしない。
pub fn api_path(route: OrcaRoute, agent: Option<&OrcaSessionId>, detail: Detail) -> String {
    let detail = match detail {
        Detail::Summary => "summary",
        Detail::Full => "full",
    };
    let path = match agent {
        Some(agent) => route.path().replace("{agent}", &agent.0),
        None => route.path().to_owned(),
    };
    format!("{path}?detail={detail}")
}

#[cfg(test)]
mod tests {
    use deck_api::{OrcaAgentKind, OrcaWorkspace};

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn agent(id: &str, bot: Option<&str>, role: OrcaAgentRole, open: bool) -> OrcaAgent {
        OrcaAgent {
            id: OrcaSessionId(id.into()),
            kind: OrcaAgentKind::Chat,
            role,
            state: OrcaAgentState::Done,
            open,
            home: false,
            bot: bot.map(str::to_owned),
            workspace: OrcaWorkspace {
                name: "demo-work".into(),
                path: "/home/demo/demo-work".into(),
                repo: Some("demo".into()),
            },
            parent: None,
            title: String::new(),
            last_message_preview: None,
            updated_at: None,
        }
    }

    fn overview(bots: &[&str], agents: Vec<OrcaAgent>) -> OrcaOverview {
        OrcaOverview {
            generated_at: at(0),
            fetched_at: at(0),
            bots: bots
                .iter()
                .map(|name| OrcaBot {
                    name: (*name).into(),
                    specialty: None,
                    paused: false,
                })
                .collect(),
            agents,
        }
    }

    fn ids(agents: &[OrcaAgent]) -> Vec<&str> {
        agents.iter().map(|a| a.id.0.as_str()).collect()
    }

    #[test]
    fn groups_by_bot_and_keeps_the_rest_last() {
        let groups = groups(&overview(
            &["planner", "empty"],
            vec![
                agent("w", Some("planner"), OrcaAgentRole::Worker, true),
                agent("c", Some("planner"), OrcaAgentRole::BotChat, true),
                agent("x", None, OrcaAgentRole::Other, true),
                agent("old", Some("planner"), OrcaAgentRole::BotChat, false),
                agent("gone", Some("removed"), OrcaAgentRole::Other, true),
            ],
        ));
        assert_eq!(groups.len(), 3);
        assert_eq!(ids(&groups[0].chats), ["c"]);
        assert_eq!(ids(&groups[0].others), ["w"]);
        assert_eq!(ids(&groups[0].closed), ["old"]);
        assert_eq!(groups[1].bot.as_ref().unwrap().name, "empty");
        assert!(groups[2].bot.is_none());
        assert_eq!(ids(&groups[2].others), ["x", "gone"]);
    }

    #[test]
    fn done_is_resting_and_old_values_are_unconfirmed() {
        let mut one = agent("a", None, OrcaAgentRole::Other, true);
        assert_eq!(status(&one, false), ("待機中", "ses-idle"));
        one.state = OrcaAgentState::Blocked;
        assert_eq!(status(&one, false), ("対応待ち", "ses-waiting"));
        assert_eq!(status(&one, true), ("未確認", "ses-unknown"));
        one.open = false;
        assert_eq!(status(&one, true), ("閉じた", "ses-unknown"));
        assert!(!is_stale(at(1000), at(1000 + STALE_AFTER_SECS - 1)));
        assert!(is_stale(at(1000), at(1000 + STALE_AFTER_SECS)));
    }

    #[test]
    fn titles_and_places_fall_back_to_the_workspace() {
        let worker = agent("a", None, OrcaAgentRole::Worker, true);
        assert_eq!(title(&worker), "demo-work");
        assert_eq!(place(&worker), ["worker", "demo", "demo-work"]);
        let mut chat = agent("b", Some("planner"), OrcaAgentRole::BotChat, true);
        chat.home = true;
        assert_eq!(place(&chat), ["Home Chat"]);
        assert_eq!(mail_type("worker_done"), "完了の報告");
        assert_eq!(mail_type("other"), "other");
    }

    #[test]
    fn builds_read_only_paths() {
        let id = OrcaSessionId::parse("00000000-0000-4000-8000-00000000abcd").unwrap();
        assert_eq!(
            api_path(OrcaRoute::Conversation, Some(&id), Detail::Summary),
            "/v2/orca/agents/00000000-0000-4000-8000-00000000abcd/conversation?detail=summary"
        );
        assert_eq!(
            api_path(OrcaRoute::Questions, None, Detail::Full),
            "/v2/orca/questions?detail=full"
        );
    }
}
