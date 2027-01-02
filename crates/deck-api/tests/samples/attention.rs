//! attention の見本。値はすべて架空。

use deck_api::attention_groups::{
    AnswerConflict, AnswerConflictState, AttentionGroupLog, GroupAnswer, RecordGroupAnswerRequest,
};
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
                    answer: Some(AttentionAnswer::Allow(AllowAnswer {
                        remember: false,
                        edited_input: None,
                        edited_risk: None,
                    })),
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
                    answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
                        indexes: vec![0],
                        edits: None, reason: None,
                    })),
                    resolved_at: at(NOW),
                    resolution: Some(AttentionResolution::Expired),
                }),
            ),
        ),
        case(
            "seen_request",
            SeenRequest {
                idempotency_key: IdempotencyKey("9b2d6c1e-seen-0001".into()),
            },
        ),
        case(
            "attention_seen",
            AttentionSeen {
                attention: AttentionId("att-1".into()),
                open: true,
                first_seen_at: Some(at("2026-12-01T09:20:00Z")),
                last_seen_at: Some(at(NOW)),
            },
        ),
        case(
            "attention_seen_closed",
            AttentionSeen {
                attention: AttentionId("att-2".into()),
                open: false,
                first_seen_at: None,
                last_seen_at: None,
            },
        ),
        case(
            "answer_request_allow",
            AnswerRequest {
                answer: AttentionAnswer::Allow(AllowAnswer {
                    remember: true,
                    edited_input: None,
                    edited_risk: None,
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0001".into()),
                approval: None,
            },
        ),
        case(
            "answer_request_deny",
            AnswerRequest {
                answer: AttentionAnswer::Deny(DenyAnswer {
                    message: "Cargo.toml は統括が直す".into(),
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0002".into()),
                approval: None,
            },
        ),
        case(
            "answer_request_text",
            AnswerRequest {
                answer: AttentionAnswer::Text(TextAnswer {
                    text: "develop に向けてください".into(),
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0003".into()),
                approval: None,
            },
        ),
        case(
            "answer_request_dismiss",
            AnswerRequest {
                answer: AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0004".into()),
                approval: None,
            },
        ),
        case(
            "answer_request_choice_with_edits",
            AnswerRequest {
                answer: AttentionAnswer::Choice(ChoiceAnswer {
                    indexes: vec![0],
                    edits: Some("題は「12月の変更」にする".into()), reason: None,
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0005".into()),
                approval: None,
            },
        ),
        case(
            "answer_request_choice_with_reason",
            AnswerRequest {
                answer: AttentionAnswer::Choice(ChoiceAnswer {
                    indexes: vec![1],
                    edits: None,
                    reason: Some("今の計画と重なるので、まだ付けない".into()),
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0007".into()),
                approval: None,
            },
        ),
        case("attention_item_idea_suggestion", idea_suggestion()),
        case(
            "answer_request_allow_edited",
            AnswerRequest {
                answer: AttentionAnswer::Allow(AllowAnswer {
                    remember: false,
                    edited_input: Some(
                        "{\"file_path\":\"Cargo.toml\",\"old_string\":\"edition = \\\"2021\\\"\",\"new_string\":\"edition = \\\"2024\\\"\"}".into(),
                    ),
                    edited_risk: None,
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0006".into()),
                approval: None,
            },
        ),
        case(
            "answer_request_approval",
            AnswerRequest {
                answer: AttentionAnswer::Allow(AllowAnswer {
                    remember: false,
                    edited_input: None,
                    edited_risk: None,
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-answer-0007".into()),
                approval: Some(ApprovalRef {
                    generation: "4f0c2a7e-1111-4222-8333-944455556666".into(),
                    fingerprint: "sha256:0f1e2d3c".into(),
                    choice: ApprovalChoice::AllowOnce,
                }),
            },
        ),
        case("attention_item_approval_open", approval(None)),
        case(
            "attention_item_approval_not_sent",
            approval(Some(ApprovalDelivery {
                state: delivery_states::NOT_SENT.into(),
                reason: Some("entry_error:stale_generation".into()),
            })),
        ),
        case("attention_item_decision", decision_attention()),
        case("attention_item_editable_permission", editable_permission()),
        case("attention_item_auto_approved", auto_approved()),
        case("attention_item_incomplete_packet", incomplete_packet()),
        case("attention_stats", stats()),
        case(
            "measurement_contract",
            MeasurementContract {
                metric: "p95 の応答時間（ms）".into(),
                direction: MetricDirection::LowerIsBetter,
                baseline: 120.0,
                target: 100.0,
                noise_floor: 5.0,
                seeds: 3,
                held_out: Some("本番の1日分の要求を取り置き".into()),
                forbidden: vec!["計測のスクリプトを書き換えない".into()],
                rule: AcceptRule::Both,
            },
        ),
        case(
            "reversal_plan_windowed",
            ReversalPlan {
                reversibility: Reversibility::Windowed,
                how: Some("deckctl で前の版に入口を戻す（古い版は残してある）".into()),
                until: Some(at("2026-12-08T09:30:00Z")),
            },
        ),
        case(
            "resolved_attention_list",
            ResolvedAttentionList {
                items: vec![decision_attention()],
            },
        ),
        case(
            "record_group_answer_request",
            RecordGroupAnswerRequest {
                idempotency_key: IdempotencyKey("9b2d6c1e-group-0001".into()),
                first: AttentionId("dot-ask:project-p:1".into()),
                sent: vec![AttentionId("dot-ask:project-p:2".into())],
                failed: Vec::new(),
                skipped: vec![AttentionId("dot-ask:project-p:3".into())],
                excluded: vec![AttentionId("dot-ask:project-p:4".into())],
            },
        ),
        case("group_answer", group_answer()),
        case(
            "attention_group_log",
            AttentionGroupLog {
                answers: vec![group_answer()],
                conflicts: vec![AnswerConflict {
                    found_at: at(NOW),
                    state: AnswerConflictState::KeepLater,
                    attention: Some(AttentionId("answer-conflict:dot-ask:project-p:6".into())),
                    project: Some(ProjectId("p".into())),
                    earlier: vec![AttentionId("dot-ask:project-p:5".into())],
                    later: vec![AttentionId("dot-ask:project-p:6".into())],
                    others: vec![AttentionId("dot-ask:project-p:7".into())],
                    after: vec![AttentionId("dot-ask:project-p:8".into())],
                }],
            },
        ),
    ]
}

/// 組にまとめて送った答え1回の記録。
fn group_answer() -> GroupAnswer {
    GroupAnswer {
        recorded_at: at(NOW),
        first: AttentionId("dot-ask:project-p:1".into()),
        answer: AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: None,
        }),
        sent: vec![AttentionId("dot-ask:project-p:2".into())],
        failed: Vec::new(),
        skipped: vec![AttentionId("dot-ask:project-p:3".into())],
        excluded: vec![AttentionId("dot-ask:project-p:4".into())],
    }
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<AttentionItem>(),
        schema::<AnswerRequest>(),
        schema::<SeenRequest>(),
        schema::<AttentionSeen>(),
        schema::<ResolvedAttentionList>(),
        schema::<RecordGroupAnswerRequest>(),
        schema::<GroupAnswer>(),
        schema::<AttentionGroupLog>(),
        schema::<AttentionStats>(),
        schema::<ReversalPlan>(),
        schema::<MeasurementContract>(),
    ]
}

/// リスクの段階の設定で、Deck が聞かずに許可した権限の確認。
fn idea_suggestion() -> AttentionItem {
    AttentionItem {
        id: AttentionId("att-idea-suggestion".into()),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: "この Idea に「精査済み」の印を付けるか".into(),
        options: vec!["精査済みにする".into(), "付けない".into()],
        multi_select: false,
        recommended: Some(0),
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: at(NOW),
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: None,
        replaces: None,
        resolution: None,
        risk: None,
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: None,
        suggestion: Some(IdeaSuggestion {
            track: TrackId("tr-idea".into()),
            confidence: 55,
            recommend: IdeaRecommendation::Adopt,
            rationale_markdown: "朝の確認が短くなる。手間は中。".into(),
        }),
        display: None,
    }
}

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
    item.answer = Some(AttentionAnswer::Allow(AllowAnswer {
        remember: false,
        edited_input: None,
        edited_risk: None,
    }));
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
        packets: PacketStats {
            checked: 4,
            incomplete: 1,
            incomplete_percent: Some(25),
            gaps: vec![
                PacketGapCount {
                    gap: PacketGap::Options,
                    count: 0,
                },
                PacketGapCount {
                    gap: PacketGap::Recommendation,
                    count: 1,
                },
                PacketGapCount {
                    gap: PacketGap::Premise,
                    count: 1,
                },
                PacketGapCount {
                    gap: PacketGap::Deadline,
                    count: 0,
                },
            ],
        },
        budget: Some(AttentionBudget {
            open: 2,
            oldest_open_at: Some(at("2026-12-01T08:00:00Z")),
            oldest_wait_secs: Some(5400),
            answered_today: 7,
            day_start: at("2026-11-30T15:00:00Z"),
        }),
        material: None,
    }
}

/// bot が出した、推しと前提が欠けた判断待ち（#226 の材料不足の印）。
fn incomplete_packet() -> AttentionItem {
    let mut item = decision_attention();
    item.id = AttentionId("dot-ask:project-deck:20261201T092000Z".into());
    item.status = AttentionStatus::Open;
    item.answer = None;
    item.resolved_at = None;
    item.recommended = None;
    item.premise = None;
    if let Some(display) = item.display.as_mut() {
        display.recommendation = None;
        display.answer_summary = None;
        display.missing = vec![PacketGap::Recommendation, PacketGap::Premise];
        // 正式パックの対象（#246）の質問の見本。
        display.explained = Some(true);
    }
    item
}

/// 版を確かめて答える権限の確認（#90）。`delivery` があれば、答えたあと。
fn approval(delivery: Option<ApprovalDelivery>) -> AttentionItem {
    let mut item = permission_attention();
    item.risk = None;
    if delivery.is_some() {
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        }));
        item.resolved_at = Some(at("2026-12-01T09:31:00Z"));
    }
    if let Some(display) = item.display.as_mut() {
        display.can_remember = false;
    }
    if let Some(permission) = item.permission.as_mut() {
        permission.approval = Some(ApprovalOffer {
            generation: "4f0c2a7e-1111-4222-8333-944455556666".into(),
            fingerprint: "sha256:0f1e2d3c".into(),
            choices: vec![
                ApprovalChoice::AllowOnce.name().into(),
                ApprovalChoice::Deny.name().into(),
            ],
            delivery,
        });
    }
    item
}

/// 入力を直して許可できる権限の確認と、許可すると起きること。
fn editable_permission() -> AttentionItem {
    let mut item = permission_attention();
    let input = "{\"file_path\":\"Cargo.toml\",\"old_string\":\"edition = \\\"2021\\\"\",\"new_string\":\"edition = \\\"2024\\\"\"}";
    if let Some(permission) = item.permission.as_mut() {
        permission.input_preview = input.into();
        permission.truncation = None;
    }
    item.display = Some(AttentionDisplay {
        kind_label: "権限の確認".into(),
        title: "Edit の実行を許可しますか".into(),
        recommendation: None,
        permission_input: Some(input.into()),
        answer_summary: None,
        can_remember: true,
        one_tap: false,
        can_edit: true,
        impact: Some(ActionImpact {
            files: vec!["Cargo.toml".into()],
            commands: Vec::new(),
            destinations: Vec::new(),
            diffs: vec![DiffPreview {
                path: "Cargo.toml".into(),
                before: "edition = \"2021\"".into(),
                after: "edition = \"2024\"".into(),
                cut: false,
                replace_all: false,
            }],
            more_diffs: None,
        }),
        missing: Vec::new(),
        explained: None,
    });
    item
}
