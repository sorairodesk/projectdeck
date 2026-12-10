//! settings の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, case, envelope, schema, session_settings};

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

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<AgentDefaults>(),
        schema::<SetAgentSettingsRequest>(),
        schema::<AgentSettings>(),
    ]
}
