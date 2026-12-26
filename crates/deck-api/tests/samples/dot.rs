//! dot の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, NOW, at, case, dot_approval, envelope, permission_attention, schema};

fn coordinator() -> Coordinator {
    Coordinator {
        id: CoordinatorId("projectdeck-dot".into()),
        name: "Project Deck の dot".into(),
        scope: vec![ProjectId("project-deck".into())],
        session: Some(SessionId("c0ffee00-1111-4222-8333-444455556666".into())),
        generation: 3,
        context_tokens: Some(42000),
        handing_off: false,
        last_error: None,
        idle_shutdown_after_secs: Some(1800),
        housekeeping: Housekeeping {
            every_secs: 86400,
            on_tokens: 150000,
        },
        last_handoff_at: Some(at("2026-12-01T06:00:00Z")),
    }
}

fn handoff() -> Handoff {
    Handoff {
        at: at("2026-12-01T06:00:00Z"),
        purpose: vec!["段1 を作る".into()],
        decided: vec!["段0 を先に入れる".into()],
        done: vec!["Issue #44 を作った".into()],
        open: vec!["段1 の担当を決める".into()],
        changes: vec!["docs/architecture.md を足した".into()],
        verification: vec!["cargo test は通った".into()],
        policies: vec!["develop へは squash merge".into()],
        unknowns: vec!["swift test を CI で回せるか".into()],
        rejected: vec!["型を画面ごとに書く：直すたびに食い違う".into()],
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        case(
            "event_dot_approval_updated",
            envelope(1224, DeckEvent::DotApprovalUpdated(dot_approval())),
        ),
        case(
            "set_dot_approval_request",
            SetDotApprovalRequest {
                project: ProjectId("project-deck".into()),
                kind: DotWriteKind::StartSession,
                mode: ApprovalMode::Manual,
                idempotency_key: IdempotencyKey("9b2d6c1e-dot-approval-0001".into()),
            },
        ),
        case("dot_approval", dot_approval()),
        case(
            "coordinator_list",
            CoordinatorList {
                coordinators: vec![coordinator()],
            },
        ),
        case(
            "coordinator_detail",
            CoordinatorDetail {
                coordinator: coordinator(),
                memory: vec![MemoryEntry {
                    at: at("2026-12-01T05:00:00Z"),
                    kind: MemoryKind::Decision,
                    text: "deck-api の整数は u32 と i64 にそろえる".into(),
                    source: Some("Issue #44".into()),
                }],
                last_handoff: Some(handoff()),
                sessions: vec![
                    CoordinatorSession {
                        generation: 3,
                        session: SessionId("c0ffee00-1111-4222-8333-444455556666".into()),
                        started_at: at("2026-12-01T06:00:00Z"),
                        ended_at: None,
                        reason: None,
                        handoff: None,
                    },
                    CoordinatorSession {
                        generation: 2,
                        session: SessionId("beefbeef-1111-4222-8333-444455556666".into()),
                        started_at: at("2026-11-30T06:00:00Z"),
                        ended_at: Some(at("2026-12-01T06:00:00Z")),
                        reason: Some(HandoffReason::Daily),
                        handoff: Some(handoff()),
                    },
                ],
            },
        ),
        case(
            "create_coordinator_request",
            CreateCoordinatorRequest {
                project: ProjectId("project-deck".into()),
            },
        ),
        case(
            "coordinator_send_outcome",
            CoordinatorSendOutcome {
                session: SessionId("c0ffee00-1111-4222-8333-444455556666".into()),
                outcome: SendOutcome {
                    turn_id: Some(TurnId("turn-9".into())),
                    queued: false,
                    duplicate: false,
                },
            },
        ),
        case("coordinator", coordinator()),
        case(
            "dot_report",
            DotReport {
                generated_at: at(NOW),
                project: ProjectId("project-deck".into()),
                progress: Some(DotProgress {
                    at: at("2026-12-01T08:00:00Z"),
                    lines: vec![
                        DotProgressLine {
                            kind: DotProgressKind::Done,
                            text: "段0の骨組みを develop に入れた".into(),
                        },
                        DotProgressLine {
                            kind: DotProgressKind::Open,
                            text: "deck-store の準拠テストを足す".into(),
                        },
                    ],
                }),
                attention: vec![permission_attention()],
                attention_total: 4,
            },
        ),
        case(
            "dot_report_empty",
            DotReport {
                generated_at: at(NOW),
                project: ProjectId("project-deck".into()),
                progress: None,
                attention: vec![],
                attention_total: 0,
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<SetDotApprovalRequest>(),
        schema::<DotApproval>(),
        schema::<CoordinatorList>(),
        schema::<CoordinatorDetail>(),
        schema::<Coordinator>(),
        schema::<CreateCoordinatorRequest>(),
        schema::<CoordinatorSendOutcome>(),
        schema::<DotReport>(),
    ]
}
