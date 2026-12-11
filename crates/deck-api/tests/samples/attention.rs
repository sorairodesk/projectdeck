//! attention の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, NOW, at, case, decision_attention, envelope, permission_attention, schema};

pub fn cases() -> Vec<Case> {
    vec![
        case(
            "event_attention_opened",
            envelope(1209, DeckEvent::AttentionOpened(permission_attention())),
        ),
        case(
            "event_attention_resolved",
            envelope(
                1210,
                DeckEvent::AttentionResolved(AttentionResolved {
                    id: AttentionId("att-1".into()),
                    status: AttentionStatus::Answered,
                    answer: Some(AttentionAnswer::Allow(AllowAnswer { remember: false })),
                    resolved_at: at(NOW),
                    resolution: None,
                }),
            ),
        ),
        case(
            "event_attention_expired",
            envelope(
                1211,
                DeckEvent::AttentionResolved(AttentionResolved {
                    id: AttentionId("att-2".into()),
                    status: AttentionStatus::Answered,
                    answer: Some(AttentionAnswer::Choice(ChoiceAnswer { indexes: vec![0] })),
                    resolved_at: at(NOW),
                    resolution: Some(AttentionResolution::Expired),
                }),
            ),
        ),
        case(
            "answer_request_allow",
            AnswerRequest {
                answer: AttentionAnswer::Allow(AllowAnswer { remember: true }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0001".into()),
            },
        ),
        case(
            "answer_request_deny",
            AnswerRequest {
                answer: AttentionAnswer::Deny(DenyAnswer {
                    message: "Cargo.toml は統括が直す".into(),
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0002".into()),
            },
        ),
        case(
            "answer_request_text",
            AnswerRequest {
                answer: AttentionAnswer::Text(TextAnswer {
                    text: "develop に向けてください".into(),
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0003".into()),
            },
        ),
        case(
            "answer_request_dismiss",
            AnswerRequest {
                answer: AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0004".into()),
            },
        ),
        case("attention_item_decision", decision_attention()),
        case("attention_item_auto_approved", auto_approved()),
        case("attention_stats", stats()),
        case(
            "resolved_attention_list",
            ResolvedAttentionList {
                items: vec![decision_attention()],
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<AttentionItem>(),
        schema::<AnswerRequest>(),
        schema::<ResolvedAttentionList>(),
        schema::<AttentionStats>(),
    ]
}

/// リスクの段階の設定で、Deck が聞かずに許可した権限の確認。
fn auto_approved() -> AttentionItem {
    let mut item = permission_attention();
    item.id = AttentionId("att-3".into());
    item.status = AttentionStatus::Answered;
    item.ask = "Read を使ってよいですか".into();
    if let Some(permission) = item.permission.as_mut() {
        permission.tool_name = "Read".into();
        permission.input_preview = "{\"file_path\":\"/work/project-deck/README.md\"}".into();
        permission.truncation = None;
    }
    item.answer = Some(AttentionAnswer::Allow(AllowAnswer { remember: false }));
    item.resolved_at = Some(item.created_at);
    item.risk = Some(RiskTier::Read);
    item.by_policy = Some(true);
    if let Some(display) = item.display.as_mut() {
        display.title = "Read の実行を許可しますか".into();
        display.permission_input = Some("/work/project-deck/README.md".into());
        display.answer_summary = Some("許可（自動・読み取り）".into());
    }
    item
}

fn stats() -> AttentionStats {
    let read = AttentionCounts {
        opened: 46,
        open: 1,
        approved: 20,
        denied: 0,
        expired: 1,
        superseded: 0,
        withdrawn: 0,
        auto_approved: 24,
        auto_denied: 0,
        decisions: 20,
        approval_percent: Some(100),
        median_secs: Some(12),
        p90_secs: Some(95),
    };
    let irreversible = AttentionCounts {
        opened: 9,
        open: 0,
        approved: 6,
        denied: 2,
        expired: 1,
        superseded: 0,
        withdrawn: 0,
        auto_approved: 0,
        auto_denied: 0,
        decisions: 8,
        approval_percent: Some(75),
        median_secs: Some(40),
        p90_secs: Some(300),
    };
    let decision = AttentionCounts {
        opened: 3,
        open: 1,
        approved: 1,
        denied: 0,
        expired: 0,
        superseded: 1,
        withdrawn: 0,
        auto_approved: 0,
        auto_denied: 0,
        decisions: 1,
        approval_percent: Some(100),
        median_secs: Some(600),
        p90_secs: Some(600),
    };
    let mut permission = read.clone();
    permission.opened += irreversible.opened;
    permission.approved += irreversible.approved;
    permission.denied += irreversible.denied;
    permission.expired += irreversible.expired;
    permission.decisions += irreversible.decisions;
    permission.approval_percent = Some(92);
    permission.median_secs = Some(15);
    permission.p90_secs = Some(240);
    let empty = |kind| AttentionKindStats {
        kind,
        counts: AttentionCounts::default(),
    };
    AttentionStats {
        generated_at: at(NOW),
        closed_counted: 56,
        closed_limit: 2000,
        tiers: vec![
            RiskTierStats::new(RiskTier::Read, read),
            RiskTierStats::new(RiskTier::ReversibleWrite, AttentionCounts::default()),
            RiskTierStats::new(RiskTier::Irreversible, irreversible),
        ],
        kinds: vec![
            AttentionKindStats {
                kind: AttentionKind::Permission,
                counts: permission,
            },
            AttentionKindStats {
                kind: AttentionKind::Decision,
                counts: decision,
            },
            empty(AttentionKind::Question),
            empty(AttentionKind::ReviewRequest),
            empty(AttentionKind::Blocked),
        ],
    }
}
