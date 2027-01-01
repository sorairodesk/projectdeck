//! sessions の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, NOW, at, case, envelope, schema, session_external, session_owned, work_ref};

fn usage() -> Usage {
    Usage {
        input_tokens: 1200,
        output_tokens: 340,
        cache_read_tokens: 56000,
        cost_usd: 0.0425,
    }
}

/// 画像を添えて送った利用者の発言。
fn photo_message() -> ConversationMessage {
    ConversationMessage {
        attachments: vec![AttachmentRef {
            id: AttachmentId("at00000000-0000000000000001".into()),
            content_type: "image/jpeg".into(),
            size_bytes: 1_536_000,
            width: 4032,
            height: 3024,
        }],
        session: session_owned().id,
        seq: 10,
        role: MessageRole::User,
        blocks: vec![ContentBlock::Text(TextBlock {
            text: "この画面の崩れを直してください".into(),
        })],
        at: at("2026-12-09T09:00:00Z"),
        turn_id: None,
        uuid: None,
        parent_uuid: None,
        parent_tool_use_id: None,
    }
}

fn message() -> ConversationMessage {
    ConversationMessage {
        attachments: Vec::new(),
        session: session_owned().id,
        seq: 12,
        role: MessageRole::Assistant,
        blocks: vec![
            ContentBlock::Omitted(OmittedBlock {
                reason: OmitReason::Thinking,
                block_id: None,
            }),
            ContentBlock::Text(TextBlock {
                text: "Cargo.toml に workspace を足します。".into(),
            }),
            ContentBlock::ToolUse(ToolUseBlock {
                block_id: BlockId("blk-12-2".into()),
                tool_use_id: "toolu_01".into(),
                name: "Edit".into(),
                input_preview: "{\"file_path\":\"Cargo.toml\"".into(),
                truncation: Some(Truncation {
                    shown_chars: 25,
                    total_bytes: 912,
                }),
            }),
        ],
        at: at("2026-12-01T09:29:48Z"),
        turn_id: Some(TurnId("turn-5".into())),
        uuid: Some("b7e0c1d2-0000-4000-8000-000000000012".into()),
        parent_uuid: Some("b7e0c1d2-0000-4000-8000-000000000011".into()),
        parent_tool_use_id: None,
    }
}

fn tool_result_message() -> ConversationMessage {
    ConversationMessage {
        attachments: Vec::new(),
        session: session_owned().id,
        seq: 13,
        role: MessageRole::User,
        blocks: vec![
            ContentBlock::ToolResult(ToolResultBlock {
                block_id: BlockId("blk-13-0".into()),
                tool_use_id: "toolu_01".into(),
                is_error: false,
                preview: "The file Cargo.toml has been updated.".into(),
                truncation: None,
            }),
            ContentBlock::Attachment(AttachmentBlock {
                block_id: BlockId("blk-13-1".into()),
                media_type: "image/png".into(),
                total_bytes: 48213,
            }),
            ContentBlock::Omitted(OmittedBlock {
                reason: OmitReason::Detail,
                block_id: Some(BlockId("blk-13-2".into())),
            }),
        ],
        at: at("2026-12-01T09:29:55Z"),
        turn_id: Some(TurnId("turn-5".into())),
        uuid: None,
        parent_uuid: None,
        parent_tool_use_id: Some("toolu_00".into()),
    }
}

pub fn cases() -> Vec<Case> {
    let binding = WorkBinding {
        target: BindingTarget::Work(work_ref()),
        session: session_owned().id,
    };
    vec![
        case("event_session_updated", envelope(1203, DeckEvent::SessionUpdated(session_owned()))),
        case("event_binding_added", envelope(1204, DeckEvent::BindingAdded(binding.clone()))),
        case("event_binding_removed", envelope(1205, DeckEvent::BindingRemoved(binding))),
        case("event_message_appended", envelope(1206, DeckEvent::MessageAppended(message()))),
        case(
            "event_message_delta",
            envelope(
                1207,
                DeckEvent::MessageDelta(MessageDelta {
                    session: session_owned().id,
                    turn_id: Some(TurnId("turn-6".into())),
                    text: "workspace を".into(),
                }),
            ),
        ),
        case(
            "event_turn_finished",
            envelope(
                1208,
                DeckEvent::TurnFinished(TurnFinished {
                    session: session_owned().id,
                    turn_id: Some(TurnId("turn-5".into())),
                    is_error: false,
                    stop_reason: Some("end_turn".into()),
                    duration_ms: 18250,
                    usage: usage(),
                    models: vec!["claude-opus-5-5".into(), "claude-haiku-4-5".into()],
                }),
            ),
        ),
        case(
            "agent_list",
            AgentList {
                sections: vec![
                    AgentSection {
                        kind: AgentSectionKind::NeedsAction,
                        rows: vec![AgentRow {
                            session: SessionId("session-work".into()),
                            project: Some("Project Deck".into()),
                            work: Some(work_ref()),
                            title: "段0の骨組みを作る".into(),
                            preview: Some("どちらの案にしますか。".into()),
                            state: SessionState::WaitingInput,
                            observed_at: Some(at(NOW)),
                            model: Some("sonnet".into()),
                            effort: Some(Effort::High),
                            role: Some(SessionRole::Work),
                            outside: None,
                        }],
                    },
                    AgentSection {
                        kind: AgentSectionKind::Outside,
                        rows: vec![AgentRow {
                            session: SessionId("session-terminal".into()),
                            project: None,
                            work: None,
                            title: "example-host の端末".into(),
                            preview: None,
                            state: SessionState::Unknown,
                            observed_at: None,
                            model: None,
                            effort: None,
                            role: None,
                            outside: Some(ExternalSource::Hook),
                        }],
                    },
                ],
            },
        ),
        case(
            "session_response_owned",
            SessionResponse {
                generated_at: at(NOW),
                session: session_owned(),
                agent_configs: vec![AgentConfigUse {
                    name: "skills".into(),
                    commit: "0123456789abcdef0123456789abcdef01234567".into(),
                    at: at("2026-12-01T09:29:00Z"),
                }],
                launches: vec![LaunchStamp {
                    executor: "claude_code".into(),
                    model: Some("opus".into()),
                    effort: Some(Effort::High),
                    permission_mode: Some("acceptEdits".into()),
                    settings_hash: "0123456789abcdef".into(),
                    at: at("2026-12-01T09:29:00Z"),
                    model_source: Some(ModelSource::Track),
                    role_model_saved: false,
                    budget_downgraded_from: None,
                    cli_version: Some("2.1.33".into()),
                    claude_account: Some("lab".into()),
                    claude_default_login: false,
                },
                LaunchStamp {
                    executor: "claude_code".into(),
                    model: Some("sonnet".into()),
                    effort: Some(Effort::High),
                    permission_mode: Some("acceptEdits".into()),
                    settings_hash: "fedcba9876543210".into(),
                    at: at("2026-12-01T10:00:00Z"),
                    model_source: Some(ModelSource::Track),
                    role_model_saved: false,
                    budget_downgraded_from: Some("opus".into()),
                    cli_version: Some("2.1.33".into()),
                    claude_account: None,
                    claude_default_login: true,
                }],
            },
        ),
        case(
            "session_response_external",
            SessionResponse {
                generated_at: at(NOW),
                session: session_external(),
                agent_configs: Vec::new(),
                launches: Vec::new(),
            },
        ),
        case(
            "session_response_paused_for_update",
            SessionResponse {
                generated_at: at(NOW),
                session: AgentSession {
                    state: SessionState::Interrupted,
                    paused_for_update: Some(at("2026-12-01T09:29:50Z")),
                    paused_hold: Some(PausedHold::BotStopped),
                    ..session_owned()
                },
                agent_configs: Vec::new(),
                launches: Vec::new(),
            },
        ),
        case(
            "message_page",
            MessagePage {
                session: session_owned().id,
                messages: vec![photo_message(), message(), tool_result_message()],
                has_more: false,
            },
        ),
        case(
            "chat_page",
            ChatPage::from_messages(&MessagePage {
                session: session_owned().id,
                messages: vec![photo_message(), message(), tool_result_message()],
                has_more: false,
            }),
        ),
        case(
            "block_body",
            BlockBody {
                block_id: BlockId("blk-12-2".into()),
                media_type: "application/json".into(),
                text: "{\"file_path\":\"Cargo.toml\",\"old_string\":\"[package]\",\"new_string\":\"[workspace]\"}".into(),
            },
        ),
        case(
            "send_request",
            SendRequest {
                text: "続けてください".into(),
                attachments: Vec::new(),
                interrupt: false,
                idempotency_key: IdempotencyKey("9b2d6c1e-send-0001".into()),
            },
        ),
        case(
            "send_request_with_attachments",
            SendRequest {
                text: "この画面の崩れを直してください".into(),
                attachments: vec![
                    AttachmentId("at00000000-0000000000000001".into()),
                    AttachmentId("at00000000-0000000000000002".into()),
                ],
                interrupt: false,
                idempotency_key: IdempotencyKey("9b2d6c1e-send-0002".into()),
            },
        ),
        case(
            "send_request_interrupting",
            SendRequest {
                text: "その方針をやめて、先に試験を直してください".into(),
                attachments: Vec::new(),
                interrupt: true,
                idempotency_key: IdempotencyKey("9b2d6c1e-send-0003".into()),
            },
        ),
        case(
            "attachment_ref",
            AttachmentRef {
                id: AttachmentId("at00000000-0000000000000001".into()),
                content_type: "image/heic".into(),
                size_bytes: 2_048_000,
                width: 4032,
                height: 3024,
            },
        ),
        case(
            "attachment_upload_query",
            AttachmentUploadQuery {
                idempotency_key: IdempotencyKey("9b2d6c1e-attach-0001".into()),
            },
        ),
        case(
            "send_outcome",
            SendOutcome {
                turn_id: Some(TurnId("turn-6".into())),
                queued: true,
                duplicate: false,
            },
        ),
        case(
            "start_session_request",
            StartSessionRequest {
                role: SessionRole::Chat,
                target: BindingTarget::Project(ProjectId("project-deck".into())),
                prompt: Some("段1の分担を相談したい".into()),
                model: Some("sonnet".into()),
                effort: Some(Effort::Medium),
                provider: None,
                idempotency_key: IdempotencyKey("9b2d6c1e-start-0001".into()),
            },
        ),
        case(
            "start_session_request_codex",
            StartSessionRequest {
                role: SessionRole::Work,
                target: BindingTarget::Project(ProjectId("project-deck".into())),
                prompt: Some("README を直す".into()),
                model: None,
                effort: None,
                provider: Some(Provider::Codex),
                idempotency_key: IdempotencyKey("9b2d6c1e-start-0002".into()),
            },
        ),
        case(
            "fork_session_request",
            ForkSessionRequest {
                prompt: None,
                idempotency_key: IdempotencyKey("9b2d6c1e-fork-0001".into()),
            },
        ),
        case("session_diff", session_diff()),
        case("checkpoint_list", checkpoint_list()),
        case("checkpoint", manual_checkpoint()),
        case(
            "create_checkpoint_request",
            CreateCheckpointRequest {
                label: Some("テストが通った".into()),
                idempotency_key: IdempotencyKey("9b2d6c1e-cp-0001".into()),
            },
        ),
        case(
            "restore_checkpoint_request",
            RestoreCheckpointRequest {
                confirm: true,
                idempotency_key: IdempotencyKey("9b2d6c1e-restore-0001".into()),
            },
        ),
        case(
            "restore_checkpoint_outcome",
            RestoreCheckpointOutcome {
                session: session_owned().id,
                restored: manual_checkpoint(),
                kept: before_restore_checkpoint(),
            },
        ),
        case(
            "checkpoint_diff_query",
            CheckpointDiffQuery { to: Some(4) },
        ),
        case("checkpoint_diff", checkpoint_diff()),
        case("checkpoint_diff_worktree", checkpoint_diff_worktree()),
        case(
            "session_skill_list",
            skill_list(
                SkillListState::Ready,
                vec![
                    SessionSkill {
                        name: "code-review".into(),
                        description: "今の差分を見直す".into(),
                    },
                    SessionSkill {
                        name: "release-notes".into(),
                        description: String::new(),
                    },
                ],
            ),
        ),
        case(
            "session_skill_list_empty",
            skill_list(SkillListState::Ready, Vec::new()),
        ),
        case(
            "session_skill_list_not_yet",
            skill_list(SkillListState::NotYet, Vec::new()),
        ),
        case(
            "session_skill_list_not_offered",
            skill_list(SkillListState::NotOffered, Vec::new()),
        ),
        case(
            "binding_request",
            BindingRequest {
                binding: WorkBinding {
                    target: BindingTarget::Work(work_ref()),
                    session: session_external().id,
                },
                idempotency_key: IdempotencyKey("9b2d6c1e-bind-0001".into()),
            },
        ),
        case(
            "work_binding",
            WorkBinding {
                target: BindingTarget::Work(work_ref()),
                session: session_external().id,
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<AgentList>(),
        schema::<SessionResponse>(),
        schema::<MessagePage>(),
        schema::<ChatPage>(),
        schema::<BlockBody>(),
        schema::<SendRequest>(),
        schema::<SendOutcome>(),
        schema::<AttachmentRef>(),
        schema::<AttachmentUploadQuery>(),
        schema::<StartSessionRequest>(),
        schema::<ForkSessionRequest>(),
        schema::<SessionDiff>(),
        schema::<CheckpointList>(),
        schema::<Checkpoint>(),
        schema::<CreateCheckpointRequest>(),
        schema::<RestoreCheckpointRequest>(),
        schema::<RestoreCheckpointOutcome>(),
        schema::<CheckpointDiffQuery>(),
        schema::<CheckpointDiff>(),
        schema::<SessionSkillList>(),
        schema::<BindingRequest>(),
        schema::<WorkBinding>(),
    ]
}

fn skill_list(state: SkillListState, skills: Vec<SessionSkill>) -> SessionSkillList {
    SessionSkillList {
        session: session_owned().id,
        state,
        skills,
    }
}

/// 作業の変更。コミットした変更と、追跡していない新しいファイル、バイナリ。
fn session_diff() -> SessionDiff {
    SessionDiff {
        generated_at: at(NOW),
        session: session_owned().id,
        base: Some("origin/develop".into()),
        merge_base: Some("7eccc75".into()),
        branch: Some("feature/review-comments".into()),
        files: vec![
            DiffFile {
                path: "crates/deck-web/src/review.rs".into(),
                old_path: None,
                status: DiffFileStatus::Modified,
                binary: false,
                additions: 1,
                deletions: 1,
                hunks: vec![DiffHunk {
                    header: "@@ -40,3 +40,3 @@ pub fn format".into(),
                    old_start: 40,
                    old_lines: 3,
                    new_start: 40,
                    new_lines: 3,
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Context,
                            old_line: Some(40),
                            new_line: Some(40),
                            text: "    let mut out = String::new();".into(),
                            cut: false,
                            cr: false,
                        },
                        DiffLine {
                            kind: DiffLineKind::Removed,
                            old_line: Some(41),
                            new_line: None,
                            text: "    out.push_str(\"レビュー\");".into(),
                            cut: false,
                            cr: false,
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(41),
                            text: "    out.push_str(\"レビューのコメント\");".into(),
                            cut: false,
                            cr: false,
                        },
                    ],
                }],
                truncated: false,
            },
            DiffFile {
                path: "notes/todo.md".into(),
                old_path: None,
                status: DiffFileStatus::Untracked,
                binary: false,
                additions: 1,
                deletions: 0,
                hunks: vec![DiffHunk {
                    header: "@@ -0,0 +1,1 @@".into(),
                    old_start: 0,
                    old_lines: 0,
                    new_start: 1,
                    new_lines: 1,
                    lines: vec![DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(1),
                        text: "- 行へのコメントを試す".into(),
                        cut: false,
                        cr: false,
                    }],
                }],
                truncated: false,
            },
            DiffFile {
                path: "docs/screen.png".into(),
                old_path: Some("docs/old-screen.png".into()),
                status: DiffFileStatus::Renamed,
                binary: true,
                additions: 0,
                deletions: 0,
                hunks: Vec::new(),
                truncated: false,
            },
        ],
        omitted_files: 0,
        truncated: false,
    }
}

/// 利用者が残したチェックポイント。
fn manual_checkpoint() -> Checkpoint {
    Checkpoint {
        number: 3,
        commit: "5d41402abc4b".into(),
        head: "7eccc75a1b2c".into(),
        label: Some("テストが通った".into()),
        kind: CheckpointKind::Manual,
        created_at: at("2026-12-01T09:00:00Z"),
        message_seq: Some(42),
        message_uuid: Some("2f0c6a1e-8d4b-4c3a-9f1e-0a1b2c3d4e5f".into()),
        changes: None,
    }
}

/// 戻す前に残したチェックポイント（名前なし）。
fn before_restore_checkpoint() -> Checkpoint {
    Checkpoint {
        number: 4,
        commit: "9e107d9d372b".into(),
        head: "7eccc75a1b2c".into(),
        label: None,
        kind: CheckpointKind::BeforeRestore,
        created_at: at(NOW),
        message_seq: Some(57),
        message_uuid: None,
        changes: None,
    }
}

/// チェックポイントの一覧。新しい順で、今の worktree との違いを付ける。
fn checkpoint_list() -> CheckpointList {
    let mut before = before_restore_checkpoint();
    before.changes = Some(CheckpointChanges {
        files: 0,
        additions: 0,
        deletions: 0,
    });
    let mut manual = manual_checkpoint();
    manual.changes = Some(CheckpointChanges {
        files: 2,
        additions: 14,
        deletions: 3,
    });
    CheckpointList {
        generated_at: at(NOW),
        session: session_owned().id,
        checkpoints: vec![before, manual],
        max_checkpoints: MAX_CHECKPOINTS_PER_SESSION,
    }
}

/// 2つのチェックポイントの間の変更。
fn checkpoint_diff() -> CheckpointDiff {
    CheckpointDiff {
        generated_at: at(NOW),
        session: session_owned().id,
        from: manual_checkpoint(),
        to: Some(before_restore_checkpoint()),
        files: session_diff().files,
        omitted_files: 0,
        truncated: false,
    }
}

/// チェックポイントから今の worktree までの変更（`to` を省く）。
fn checkpoint_diff_worktree() -> CheckpointDiff {
    CheckpointDiff {
        to: None,
        ..checkpoint_diff()
    }
}
