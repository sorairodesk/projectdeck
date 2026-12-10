//! Orca の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, NOW, at, case, schema};

fn orca_session(tail: u32) -> OrcaSessionId {
    OrcaSessionId(format!("00000000-0000-4000-8000-{tail:012}"))
}

fn orca_agent(tail: u32, role: OrcaAgentRole, state: OrcaAgentState) -> OrcaAgent {
    OrcaAgent {
        id: orca_session(tail),
        kind: OrcaAgentKind::Chat,
        role,
        state,
        open: true,
        home: false,
        bot: Some("example-dot".into()),
        workspace: OrcaWorkspace {
            name: "example".into(),
            path: "/home/example/Projects/example".into(),
            repo: Some("example".into()),
        },
        parent: Some(orca_session(1)),
        title: "架空の作業".into(),
        last_message_preview: Some("架空の返事".into()),
        updated_at: Some(at("2026-12-01T09:29:00Z")),
    }
}

pub fn cases() -> Vec<Case> {
    let closed = OrcaAgent {
        kind: OrcaAgentKind::Unknown,
        open: false,
        home: true,
        parent: None,
        last_message_preview: None,
        updated_at: None,
        ..orca_agent(1, OrcaAgentRole::BotChat, OrcaAgentState::Unknown)
    };
    let worker = orca_agent(2, OrcaAgentRole::Worker, OrcaAgentState::Waiting);
    vec![
        case(
            "orca_overview",
            OrcaOverview {
                generated_at: at(NOW),
                fetched_at: at(NOW),
                bots: vec![OrcaBot {
                    name: "example-dot".into(),
                    specialty: Some("架空の bot".into()),
                    paused: false,
                }],
                agents: vec![closed, worker.clone()],
            },
        ),
        case(
            "orca_conversation",
            OrcaConversation {
                generated_at: at(NOW),
                fetched_at: at(NOW),
                agent: worker,
                entries: vec![
                    OrcaEntry::Message(OrcaMessage {
                        role: OrcaRole::User,
                        text: "架空の依頼".into(),
                        shortened: false,
                    }),
                    OrcaEntry::Mail(OrcaMail {
                        from: "架空の送り主".into(),
                        mail_type: "status".into(),
                        subject: Some("架空の件名".into()),
                        text: "架空の本文".into(),
                        shortened: true,
                    }),
                    OrcaEntry::Tool(OrcaTool {
                        name: "Bash".into(),
                        state: OrcaToolState::Completed,
                    }),
                    OrcaEntry::Failure(OrcaFailure {
                        text: "架空の失敗".into(),
                    }),
                ],
                limited: true,
            },
        ),
        case(
            "orca_question_list",
            OrcaQuestionList {
                generated_at: at(NOW),
                fetched_at: at(NOW),
                questions: vec![OrcaQuestion {
                    item_number: 7,
                    bot: "example-dot".into(),
                    title: "架空の項目".into(),
                    context: Some("架空の背景".into()),
                    chat: Some(orca_session(1)),
                    decisions: vec![OrcaDecision {
                        question: "どちらにしますか".into(),
                        replies: vec![OrcaReply {
                            label: "案1".into(),
                            recommended: true,
                        }],
                    }],
                    updated_at: Some(at("2026-12-01T09:00:00Z")),
                }],
            },
        ),
        case(
            "orca_capabilities",
            OrcaCapabilities {
                can_send: false,
                can_answer: false,
                reason: "Orca の画面で行う".into(),
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<OrcaOverview>(),
        schema::<OrcaConversation>(),
        schema::<OrcaQuestionList>(),
        schema::<OrcaCapabilities>(),
    ]
}
