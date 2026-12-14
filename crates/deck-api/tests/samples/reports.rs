//! reports の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{
    Case, NOW, at, case, decision_attention, envelope, schema, session_owned, thread_list_item,
    timeline_entry, work, work_ref,
};

fn report() -> ProgressReport {
    ProgressReport {
        id: ReportId("r-00000000-0000".into()),
        project: ProjectId("project-deck".into()),
        title: "架空の節目".into(),
        summary: "架空の説明".into(),
        author: Some("example-worker".into()),
        posted_at: at("2026-12-01T09:00:00Z"),
        media: ReportMedia {
            kind: ReportMediaKind::Video,
            content_type: "video/mp4".into(),
            size_bytes: 1_048_576,
            width: 1280,
            height: 720,
        },
        links: vec![ReportLink {
            kind: ReportLinkKind::PullRequest,
            repo: work_ref().repo,
            number: 2,
        }],
    }
}

pub fn cases() -> Vec<Case> {
    let item = |time: &str, content: ProgressContent| ProgressItem {
        at: at(time),
        content,
    };
    vec![
        case("progress_report", report()),
        case(
            "event_report_posted",
            envelope(1213, DeckEvent::ReportPosted(report())),
        ),
        case(
            "report_upload_query",
            ReportUploadQuery {
                idempotency_key: IdempotencyKey("00000000-0000-4000-8000-000000000051".into()),
                title: "架空の節目".into(),
                summary: Some("架空の説明".into()),
                author: None,
                issues: Some("example/example#1".into()),
                pulls: None,
            },
        ),
        case(
            "progress_page",
            ProgressPage {
                generated_at: at(NOW),
                project: ProjectId("project-deck".into()),
                items: vec![
                    item(
                        "2026-12-01T09:20:00Z",
                        ProgressContent::Attention(decision_attention()),
                    ),
                    item(
                        "2026-12-01T10:00:00Z",
                        ProgressContent::Thread(thread_list_item()),
                    ),
                    item("2026-12-01T09:00:00Z", ProgressContent::Report(report())),
                    item("2026-12-01T08:00:00Z", ProgressContent::PullRequest(work())),
                    item("2026-11-30T08:00:00Z", ProgressContent::Done(work())),
                ],
            },
        ),
        case(
            "project_activity_query",
            ProjectActivityQuery {
                before: Some(Rev(1203)),
                limit: Some(50),
            },
        ),
        case(
            "project_activity",
            ProjectActivity {
                generated_at: at(NOW),
                project: ProjectId("project-deck".into()),
                name: "Project Deck".into(),
                branches: vec![
                    ActivityBranch {
                        kind: ActivityBranchKind::Track,
                        label: "段0の骨組み".into(),
                        track: Some(TrackId("tr6a1f0000-0123456789abcdef".into())),
                        items: vec![
                            ActivityItem {
                                kind: ActivityItemKind::Pr,
                                label: "PR #51（#44）".into(),
                                work: Some(work_ref()),
                                session: None,
                                entries: vec![timeline_entry()],
                            },
                            ActivityItem {
                                kind: ActivityItemKind::Session,
                                label: "段0の実装".into(),
                                work: None,
                                session: Some(session_owned().id),
                                entries: vec![TimelineEntry {
                                    rev: Rev(1198),
                                    at: at("2026-12-01T09:00:00Z"),
                                    kind: TimelineKind::SessionStarted,
                                    summary: "セッションを始めた".into(),
                                    work: Some(work_ref()),
                                    session: Some(session_owned().id),
                                }],
                            },
                        ],
                    },
                    ActivityBranch {
                        kind: ActivityBranchKind::Untracked,
                        label: "Track なし".into(),
                        track: None,
                        items: vec![ActivityItem {
                            kind: ActivityItemKind::Issue,
                            label: "#44 段0の骨組み".into(),
                            work: Some(work_ref()),
                            session: None,
                            entries: vec![TimelineEntry {
                                rev: Rev(1190),
                                at: at("2026-12-01T08:30:00Z"),
                                kind: TimelineKind::ColumnChanged,
                                summary: "#44 を In progress に移した".into(),
                                work: Some(work_ref()),
                                session: None,
                            }],
                        }],
                    },
                ],
                has_more: true,
                next_before: Some(Rev(1190)),
            },
        ),
        case(
            "project_history_query",
            ProjectHistoryQuery {
                before: Some(history_cursor()),
                limit: Some(30),
            },
        ),
        case(
            "project_history",
            ProjectHistory {
                generated_at: at(NOW),
                project: ProjectId("project-deck".into()),
                items: vec![
                    HistoryItem {
                        at: at("2026-12-01T10:00:00Z"),
                        content: HistoryContent::Post(ThreadPost {
                            id: ThreadPostId("tp-00000000-0001".into()),
                            thread: thread_list_item().id,
                            pos: 1,
                            body: "架空の説明".into(),
                            author: Some("example-worker".into()),
                            media: thread_list_item().latest_media,
                            posted_at: at("2026-12-01T10:00:00Z"),
                            draft: None,
                        }),
                    },
                    HistoryItem {
                        at: at("2026-12-01T09:30:00Z"),
                        content: HistoryContent::Line(HistoryLine {
                            kind: HistoryLineKind::PrMerged,
                            text: "「段0の骨組み」の PR #51 が merge された".into(),
                            url: Some("https://example.invalid/pull/51".into()),
                            work: Some(work_ref()),
                            thread: None,
                            author: None,
                        }),
                    },
                    HistoryItem {
                        at: at("2026-12-01T09:00:00Z"),
                        content: HistoryContent::Line(HistoryLine {
                            kind: HistoryLineKind::Post,
                            text: "「架空のスレッド」架空の説明".into(),
                            url: None,
                            work: None,
                            thread: Some(thread_list_item().id),
                            author: Some("dev".into()),
                        }),
                    },
                ],
                threads: vec![thread_list_item()],
                has_more: true,
                next_before: Some(history_cursor()),
            },
        ),
        case(
            "mcp_call_query",
            McpCallQuery {
                before: Some(McpCallId("mc-1764579600000-0002".into())),
                limit: Some(50),
                server: Some(McpCallServer::Dot),
                caller: Some("example-dot".into()),
                tool: Some("send_to_session".into()),
                failed: Some(true),
                out_of_scope: Some(true),
            },
        ),
        case(
            "mcp_call_page",
            McpCallPage {
                generated_at: at(NOW),
                calls: vec![
                    McpCall {
                        id: McpCallId("mc-1764579600000-0003".into()),
                        at: at("2026-12-01T09:00:00Z"),
                        server: McpCallServer::Dot,
                        caller: Some("example-dot".into()),
                        tool: "send_to_session".into(),
                        arguments:
                            r#"{"session":"s-00000000-0000","text":"架空の指示…（全 820 文字）"}"#
                                .into(),
                        failed: true,
                        error: Some("架空の失敗の文".into()),
                        result_chars: 7,
                        duration_ms: 12,
                        out_of_scope: false,
                    },
                    McpCall {
                        id: McpCallId("mc-1764579600000-0002".into()),
                        at: at("2026-12-01T09:00:00Z"),
                        server: McpCallServer::CloudAgent,
                        caller: Some("muse".into()),
                        tool: "deck_state".into(),
                        arguments: r#"{"sections":["tracks"],"token":"（伏せた）"}"#.into(),
                        failed: false,
                        error: None,
                        result_chars: 2048,
                        duration_ms: 35,
                        out_of_scope: false,
                    },
                ],
                has_more: true,
                next_before: Some(McpCallId("mc-1764579600000-0002".into())),
                kept_since: Some(at("2026-11-30T09:00:00Z")),
                callers: vec!["example-dot".into(), "muse".into()],
                tools: vec!["deck_state".into(), "send_to_session".into()],
            },
        ),
    ]
}

fn history_cursor() -> HistoryCursor {
    HistoryCursor("t1190~p1764579600.tp-00000000-0000".into())
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<ProgressReport>(),
        schema::<ProgressPage>(),
        schema::<ReportUploadQuery>(),
        schema::<ProjectActivityQuery>(),
        schema::<ProjectActivity>(),
        schema::<ProjectHistoryQuery>(),
        schema::<ProjectHistory>(),
        schema::<McpCallQuery>(),
        schema::<McpCallPage>(),
    ]
}
