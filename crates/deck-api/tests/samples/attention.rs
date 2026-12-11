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
    ]
}
