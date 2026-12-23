//! state の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{
    Case, NOW, at, case, dot_approval, envelope, idea_issue_setting, merge_queue_entry,
    merge_queue_merged, permission_attention, pr_review_enqueued, pr_review_held, project, schema,
    session_external, session_owned, session_settings, timeline_entry, track_card, work, work_ref,
};

fn session_unobserved() -> AgentSession {
    AgentSession {
        id: SessionId("legacy-codex-thread".into()),
        provider: Provider::Codex,
        role: Some(SessionRole::Work),
        ownership: Ownership::External(ExternalSession {
            source: ExternalSource::Transcript,
        }),
        state: SessionState::Unknown,
        observed: None,
        freshness: Freshness::Unobserved,
        host: HostId("deck-server".into()),
        cwd: None,
        name: None,
        model: None,
        effort: None,
        permission_mode: None,
        cli_version: None,
        parent: None,
        usage: None,
        context_tokens: None,
        last_message_preview: None,
        started_at: None,
        restart_handling: None,
    }
}

pub fn cases() -> Vec<Case> {
    let binding = WorkBinding {
        target: BindingTarget::Work(work_ref()),
        session: session_owned().id,
    };
    vec![
        case(
            "state_snapshot",
            StateSnapshot {
                rev: Rev(1204),
                generated_at: at(NOW),
                projects: vec![project()],
                works: vec![work()],
                sessions: vec![session_owned(), session_external(), session_unobserved()],
                bindings: vec![
                    binding.clone(),
                    WorkBinding {
                        target: BindingTarget::Project(ProjectId("project-deck".into())),
                        session: SessionId("c0ffee00-1111-4222-8333-444455556666".into()),
                    },
                    WorkBinding {
                        target: BindingTarget::Track(track_card().track.id),
                        session: session_owned().id,
                    },
                ],
                attention: vec![permission_attention()],
                sources: vec![
                    SourceStatus {
                        source: SourceKind::GitHub,
                        state: FetchState::Ok,
                        last_success_at: Some(at("2026-12-01T09:28:00Z")),
                        message: None,
                        held_writes: None,
                    },
                    SourceStatus {
                        source: SourceKind::ClaudeCode,
                        state: FetchState::Failed,
                        last_success_at: Some(at("2026-12-01T09:25:00Z")),
                        message: Some("claude agents --json が終了コード 1 で終わった".into()),
                        held_writes: None,
                    },
                    SourceStatus {
                        source: SourceKind::GitHubProjects,
                        state: FetchState::Ok,
                        last_success_at: Some(at("2026-12-01T09:29:00Z")),
                        message: None,
                        held_writes: Some(2),
                    },
                ],
                agent_settings: vec![
                    AgentSettings {
                        target: SettingsTarget::Project(ProjectId("project-deck".into())),
                        model: Some("opus".into()),
                        effort: Some(Effort::High),
                    },
                    session_settings(),
                ],
                dot_approvals: vec![dot_approval()],
                tracks: vec![track_card()],
                idea_issue_settings: vec![idea_issue_setting()],
                merge_queue: vec![merge_queue_entry(), merge_queue_merged()],
                pr_reviews: vec![pr_review_held(), pr_review_enqueued()],
                said: vec![SessionSaid {
                    session: session_owned().id,
                    seq: 41,
                    at: at("2026-12-01T09:27:00Z"),
                }],
                steps: vec![SessionSteps {
                    session: session_owned().id,
                    done: 1,
                    total: 3,
                    steps: vec![
                        Step {
                            text: "失敗する試験を書く".into(),
                            state: StepState::Completed,
                        },
                        Step {
                            text: "保存の処理を直す".into(),
                            state: StepState::InProgress,
                        },
                        Step {
                            text: "説明書を直す".into(),
                            state: StepState::Pending,
                        },
                    ],
                }],
            },
        ),
        case(
            "event_work_updated",
            envelope(1202, DeckEvent::WorkUpdated(work())),
        ),
        case(
            "event_timeline_appended",
            envelope(1211, DeckEvent::TimelineAppended(timeline_entry())),
        ),
        case(
            "event_gap",
            envelope(
                1212,
                DeckEvent::Gap(Gap {
                    since: Rev(10),
                    reason: "rev 10 より後の出来事はもう持っていない".into(),
                }),
            ),
        ),
        case(
            "event_source_updated",
            envelope(
                1213,
                DeckEvent::SourceUpdated(SourceStatus {
                    source: SourceKind::GitHub,
                    state: FetchState::Failed,
                    last_success_at: Some(at("2026-12-01T09:28:00Z")),
                    message: Some("gh の認証が切れている".into()),
                    held_writes: None,
                }),
            ),
        ),
        case(
            "timeline_page",
            TimelinePage {
                entries: vec![timeline_entry()],
                has_more: true,
            },
        ),
        case(
            "work_detail",
            WorkDetail {
                summary: work(),
                body_markdown: "## 目的\n\n段0の骨組みを作る。".into(),
                pr: Some(PrDetail {
                    pr: work().pr.unwrap(),
                    title: "refactor: Cargo workspace と deck-api を用意する".into(),
                    body_markdown: "Refs #44".into(),
                    files: vec![
                        PrFile {
                            path: "Cargo.toml".into(),
                            additions: 20,
                            deletions: 0,
                            patch: Some("@@ -0,0 +1,2 @@\n+[workspace]\n+resolver = \"3\"".into()),
                            truncation: None,
                        },
                        PrFile {
                            path: "schema/api/StateSnapshot.schema.json".into(),
                            additions: 900,
                            deletions: 0,
                            patch: None,
                            truncation: Some(Truncation {
                                shown_chars: 0,
                                total_bytes: 31000,
                            }),
                        },
                    ],
                }),
                fetched_at: at("2026-12-01T09:28:00Z"),
            },
        ),
        case(
            "api_error_forbidden",
            ApiError {
                hint: None,
                kind: ApiErrorKind::Forbidden,
                message: "観測しているだけのセッションには送れない。fork して送る".into(),
                approval_kind: None,
            },
        ),
        case(
            "api_error_new_session",
            ApiError::new(
                ApiErrorKind::Conflict,
                "前の実行のセッションの作業フォルダがもうないので再開できない。新しいセッションで始める",
            )
            .with_hint(ApiErrorHint::NewSession),
        ),
        case(
            "api_error_approval_changed",
            ApiError::new(
                ApiErrorKind::NotFetched,
                "確かめている間に、確認の中身が変わった。新しい内容を見て答え直す",
            )
            .with_hint(ApiErrorHint::RetryLater)
            .with_approval_kind(approval_kinds::APPROVAL_VALIDATION_CONFLICT),
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<StateSnapshot>(),
        schema::<EventEnvelope>(),
        schema::<TimelinePage>(),
        schema::<WorkDetail>(),
        schema::<ApiError>(),
    ]
}
