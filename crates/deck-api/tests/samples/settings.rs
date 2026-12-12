//! settings の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, envelope, schema, session_settings};

pub fn cases() -> Vec<Case> {
    vec![
        case(
            "event_agent_settings_updated",
            envelope(1214, DeckEvent::AgentSettingsUpdated(session_settings())),
        ),
        case(
            "set_agent_settings_request",
            SetAgentSettingsRequest {
                target: SettingsTarget::Project(ProjectId("project-deck".into())),
                model: Some("opus".into()),
                effort: Some(Effort::Xhigh),
                idempotency_key: IdempotencyKey("9b2d6c1e-settings-0001".into()),
            },
        ),
        case("agent_settings", session_settings()),
        case(
            "harnesses_response",
            HarnessesResponse {
                choices: vec![HarnessChoice {
                    harness: hackathon(),
                    commit: "0123456789abcdef0123456789abcdef01234567".into(),
                    description: Some("ハッカソン用".into()),
                }],
                selected: vec![ProjectHarness {
                    project: ProjectId("project-deck".into()),
                    harness: hackathon(),
                    updated_at: at("2026-12-01T09:30:00Z"),
                }],
            },
        ),
        case(
            "set_project_harness_request",
            SetProjectHarnessRequest {
                project: ProjectId("project-deck".into()),
                harness: Some(hackathon()),
                idempotency_key: IdempotencyKey("9b2d6c1e-harness-0001".into()),
            },
        ),
        case(
            "agent_defaults",
            AgentDefaults {
                chat: RoleDefault {
                    model: "sonnet".into(),
                    effort: None,
                },
                work: RoleDefault {
                    model: "sonnet".into(),
                    effort: None,
                },
                coordinator: RoleDefault {
                    model: "opus".into(),
                    effort: Some(Effort::High),
                },
                models: vec![ModelChoice {
                    model: "opus".into(),
                    efforts: vec![Effort::Low, Effort::Medium, Effort::High],
                }],
                efforts: Effort::ALL.to_vec(),
            },
        ),
    ]
}

fn hackathon() -> HarnessRef {
    HarnessRef {
        repo: "skills".into(),
        name: "hackathon".into(),
    }
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<HarnessesResponse>(),
        schema::<SetProjectHarnessRequest>(),
        schema::<AgentDefaults>(),
        schema::<SetAgentSettingsRequest>(),
        schema::<AgentSettings>(),
    ]
}
