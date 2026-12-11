//! threads の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, envelope, schema, thread_list_item};

fn thread_post() -> ThreadPost {
    ThreadPost {
        id: ThreadPostId("tp-00000000-0000".into()),
        thread: ThreadId("th-00000000-0000".into()),
        pos: 0,
        body: "架空の説明".into(),
        author: Some("example-worker".into()),
        media: Some(ReportMedia {
            kind: ReportMediaKind::Video,
            content_type: "video/mp4".into(),
            size_bytes: 1_048_576,
            width: 1280,
            height: 720,
        }),
        draft: None,
        posted_at: at("2026-12-01T09:00:00Z"),
    }
}

fn thread_anchor() -> ThreadAnchor {
    ThreadAnchor {
        channel: ChannelRef::Track(TrackId("tr-00000000-0000".into())),
        message: Some(MessageRef {
            session: SessionId("00000000-0000-4000-8000-000000000054".into()),
            seq: 3,
        }),
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        case("thread_post", thread_post()),
        case("thread_list_item", thread_list_item()),
        case(
            "thread_list_page",
            ThreadListPage {
                project: ProjectId("project-deck".into()),
                threads: vec![thread_list_item()],
            },
        ),
        case(
            "thread_page",
            ThreadPage {
                id: ThreadId("th-00000000-0000".into()),
                project: ProjectId("project-deck".into()),
                title: "架空のスレッド".into(),
                created_at: at("2026-12-01T09:00:00Z"),
                posts: vec![thread_post()],
                anchor: thread_anchor(),
                session: Some(SessionId("00000000-0000-4000-8000-000000000055".into())),
                origin: Some(ConversationMessage {
                    attachments: Vec::new(),
                    session: SessionId("00000000-0000-4000-8000-000000000054".into()),
                    seq: 3,
                    role: MessageRole::Assistant,
                    blocks: vec![ContentBlock::Text(TextBlock {
                        text: "架空の起点の発言".into(),
                    })],
                    at: at("2026-12-01T08:59:00Z"),
                    turn_id: None,
                    uuid: None,
                    parent_uuid: None,
                    parent_tool_use_id: None,
                }),
            },
        ),
        case(
            "thread_send_outcome",
            ThreadSendOutcome {
                session: SessionId("00000000-0000-4000-8000-000000000055".into()),
                outcome: SendOutcome {
                    turn_id: None,
                    queued: false,
                    duplicate: false,
                },
            },
        ),
        case(
            "event_thread_session_started",
            envelope(
                1217,
                DeckEvent::ThreadSessionStarted(ThreadSession {
                    thread: ThreadId("th-00000000-0000".into()),
                    session: SessionId("00000000-0000-4000-8000-000000000055".into()),
                }),
            ),
        ),
        case(
            "create_text_thread_request",
            CreateTextThreadRequest {
                idempotency_key: IdempotencyKey("00000000-0000-4000-8000-000000000052".into()),
                title: "架空のスレッド".into(),
                body: "架空の説明".into(),
                author: Some("example-worker".into()),
                anchor: Some(thread_anchor()),
            },
        ),
        case(
            "add_text_post_request",
            AddTextPostRequest {
                idempotency_key: IdempotencyKey("00000000-0000-4000-8000-000000000053".into()),
                body: "追加の説明".into(),
                author: None,
            },
        ),
        case(
            "event_thread_created",
            envelope(
                1215,
                DeckEvent::ThreadCreated(NewThread {
                    thread: ThreadId("th-00000000-0000".into()),
                    project: ProjectId("project-deck".into()),
                    title: "架空のスレッド".into(),
                    created_at: at("2026-12-01T09:00:00Z"),
                    first_post: thread_post(),
                    anchor: Some(thread_anchor()),
                }),
            ),
        ),
        case(
            "event_thread_post_added",
            envelope(1216, DeckEvent::ThreadPostAdded(thread_post())),
        ),
        case(
            "new_thread",
            NewThread {
                thread: ThreadId("th-00000000-0000".into()),
                project: ProjectId("project-deck".into()),
                title: "架空のスレッド".into(),
                created_at: at("2026-12-01T09:00:00Z"),
                first_post: thread_post(),
                anchor: None,
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<ThreadPost>(),
        schema::<ThreadListItem>(),
        schema::<ThreadListPage>(),
        schema::<ThreadPage>(),
        schema::<CreateTextThreadRequest>(),
        schema::<AddTextPostRequest>(),
        schema::<NewThread>(),
        schema::<ThreadSendOutcome>(),
    ]
}
