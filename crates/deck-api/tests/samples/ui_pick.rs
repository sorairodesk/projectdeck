//! UI pick と企画の mod の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, schema};

fn project() -> ProjectId {
    ProjectId("project-deck".into())
}

fn image() -> PickImageRef {
    PickImageRef {
        id: PickImageId("pi00000000-0000000000000000".into()),
        media: ReportMedia {
            kind: ReportMediaKind::Image,
            content_type: "image/png".into(),
            size_bytes: 204_800,
            width: 1440,
            height: 900,
        },
    }
}

fn pick(image: Option<PickImageRef>) -> UiPick {
    UiPick {
        page: PageContext {
            url: "http://127.0.0.1:18765/web/#/projects/project-deck".into(),
            title: "架空の画面".into(),
            viewport: Viewport {
                width: 1440,
                height: 900,
            },
        },
        elements: vec![
            PickedElement {
                ui_marks: vec![
                    UiMark {
                        name: "works-board".into(),
                        key: None,
                    },
                    UiMark {
                        name: "work-card".into(),
                        key: Some("example/project-deck#44".into()),
                    },
                ],
                selector: r#"[data-ui="work-card"][data-ui-key="example/project-deck#44"]"#.into(),
                tag: "div".into(),
                text: "#44 架空の作業".into(),
                rect: PageRect {
                    x: 727,
                    y: 378,
                    width: 343,
                    height: 202,
                },
            },
            PickedElement {
                ui_marks: vec![],
                selector: "main > button:nth-of-type(1)".into(),
                tag: "button".into(),
                text: String::new(),
                rect: PageRect {
                    x: 0,
                    y: 0,
                    width: 24,
                    height: 24,
                },
            },
        ],
        image,
    }
}

fn note(delivery: NoteDelivery, image: Option<PickImageRef>) -> UiNote {
    UiNote {
        id: UiNoteId("un00000000-0000000000000000".into()),
        project: project(),
        text: "架空の指示".into(),
        pick: pick(image),
        destination: ChannelRef::Project(project()),
        created_at: at("2026-12-01T09:00:00Z"),
        delivery,
        issue: None,
    }
}

fn sent() -> UiNote {
    note(
        NoteDelivery::Sent(NoteSent {
            session: SessionId("00000000-0000-4000-8000-000000000001".into()),
            turn_id: Some(TurnId("turn-0001".into())),
            queued: false,
        }),
        Some(image()),
    )
}

/// 送れなかったが、Issue にした指示メモ。
fn with_issue() -> UiNote {
    UiNote {
        issue: Some(IdeaIssue {
            number: IssueNumber(4242),
            url: "https://github.com/example/app/issues/4242".into(),
        }),
        ..failed()
    }
}

fn failed() -> UiNote {
    note(
        NoteDelivery::Failed(NoteFailed {
            error: "架空の失敗の理由".into(),
        }),
        None,
    )
}

fn ui_pick_config() -> ModConfig {
    ModConfig::UiPick(UiPickConfig {
        pages: vec![
            PageMatch::DeckWeb,
            PageMatch::Url(UrlPageMatch {
                origin: "http://127.0.0.1:8000".into(),
                path_prefix: "/viewer/".into(),
            }),
        ],
    })
}

fn project_mod() -> ProjectMod {
    ProjectMod {
        project: project(),
        enabled: true,
        config: ui_pick_config(),
        updated_at: at("2026-12-01T09:00:00Z"),
    }
}

fn key(tail: &str) -> IdempotencyKey {
    IdempotencyKey(format!("00000000-0000-4000-8000-0000000000{tail}"))
}

pub fn cases() -> Vec<Case> {
    vec![
        case("ui_note_sent", sent()),
        case("ui_note_failed", failed()),
        case("ui_note_with_issue", with_issue()),
        case(
            "ui_note_page",
            UiNotePage {
                project: project(),
                notes: vec![failed(), sent()],
            },
        ),
        case(
            "create_ui_note_request",
            CreateUiNoteRequest {
                idempotency_key: key("61"),
                text: "架空の指示".into(),
                pick: pick(Some(image())),
                destination: ChannelRef::Project(project()),
            },
        ),
        case(
            "resend_ui_note_request",
            ResendUiNoteRequest {
                idempotency_key: key("62"),
            },
        ),
        case(
            "create_ui_note_issue_request",
            CreateUiNoteIssueRequest {
                idempotency_key: key("64"),
            },
        ),
        case("pick_image_ref", image()),
        case(
            "pick_image_upload_query",
            PickImageUploadQuery {
                idempotency_key: key("63"),
            },
        ),
        case(
            "pick_context_query",
            PickContextQuery {
                url: "http://127.0.0.1:18765/web/#/projects/project-deck".into(),
            },
        ),
        case(
            "pick_context",
            PickContext {
                project: Some(project()),
                project_name: Some("架空の企画".into()),
                destinations: vec![
                    DestinationOption {
                        channel: ChannelRef::Project(project()),
                        label: "架空の企画の dot".into(),
                        unavailable: None,
                    },
                    DestinationOption {
                        channel: ChannelRef::Track(TrackId("tr00000000-0000000000000000".into())),
                        label: "架空の Track".into(),
                        unavailable: Some("架空の理由".into()),
                    },
                ],
            },
        ),
        case(
            "pick_context_without_owner",
            PickContext {
                project: None,
                project_name: None,
                destinations: vec![],
            },
        ),
        case("project_mod", project_mod()),
        case(
            "project_mod_list",
            ProjectModList {
                project: project(),
                mods: vec![project_mod()],
            },
        ),
        case(
            "set_project_mod_request",
            SetProjectModRequest {
                enabled: false,
                config: ui_pick_config(),
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<UiNote>(),
        schema::<UiNotePage>(),
        schema::<CreateUiNoteRequest>(),
        schema::<ResendUiNoteRequest>(),
        schema::<CreateUiNoteIssueRequest>(),
        schema::<PickImageRef>(),
        schema::<PickImageUploadQuery>(),
        schema::<PickContextQuery>(),
        schema::<PickContext>(),
        schema::<ProjectMod>(),
        schema::<ProjectModList>(),
        schema::<SetProjectModRequest>(),
    ]
}
