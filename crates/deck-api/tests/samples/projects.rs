//! projects の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, case, envelope, project, schema};

pub fn cases() -> Vec<Case> {
    vec![
        case(
            "event_project_updated",
            envelope(1201, DeckEvent::ProjectUpdated(project())),
        ),
        case(
            "set_project_active_request",
            SetProjectActiveRequest { active: false },
        ),
        case(
            "set_project_kinds_request",
            SetProjectKindsRequest {
                kinds: vec![ProjectKind::Hardware, ProjectKind::Pcb],
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<SetProjectActiveRequest>(),
        schema::<SetProjectKindsRequest>(),
    ]
}
