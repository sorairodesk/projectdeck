//! tracks の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, envelope, schema, track_card, work};

pub fn cases() -> Vec<Case> {
    let mut cases = vec![
        case(
            "create_track_request",
            CreateTrackRequest {
                project: track_card().track.project,
                title: "Track の API を足す".into(),
                column: Column::Todo,
                priority: Some(Priority::P1),
                tags: vec![Tag("web".into())],
                links: vec![track_card().track.links[0].item.clone()],
                model: Some("opus".into()),
                idempotency_key: IdempotencyKey("9b2d6c1e-track-0001".into()),
            },
        ),
        case(
            "update_track_request",
            UpdateTrackRequest {
                title: None,
                column: Some(Column::InProgress),
                priority: None,
                clear_priority: false,
                tags: None,
                model: Some("sonnet".into()),
                clear_model: false,
                idempotency_key: IdempotencyKey("9b2d6c1e-track-0002".into()),
            },
        ),
        case(
            "track_link_request",
            TrackLinkRequest {
                item: track_card().track.links[2].item.clone(),
                idempotency_key: IdempotencyKey("9b2d6c1e-track-0003".into()),
            },
        ),
        case(
            "set_track_after_request",
            SetTrackAfterRequest {
                after: track_card().track.after,
                auto_start: true,
                prompt: None,
                idempotency_key: IdempotencyKey("9b2d6c1e-track-0004".into()),
            },
        ),
        case(
            "triage_track_request_hold",
            TriageTrackRequest {
                decision: TriageDecision::Hold(TriageHold {
                    until: at("2027-01-15T00:00:00Z"),
                    reason: Some("看板の同期が落ち着いてから考える".into()),
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-track-0005".into()),
            },
        ),
        case(
            "triage_track_request_decline",
            TriageTrackRequest {
                decision: TriageDecision::Decline(TriageDecline {
                    reason: Some("今の方針（bot は列を動かさない）と合わない".into()),
                }),
                idempotency_key: IdempotencyKey("9b2d6c1e-track-0006".into()),
            },
        ),
        case("track", track_card().track),
    ];
    let mut idea = work();
    idea.column = Column::Idea;
    idea.pr = None;
    idea.triage = Some(IdeaTriage {
        review: Some(IdeaReview {
            recommend: IdeaRecommendation::Hold,
            text_markdown:
                "良い点：朝の確認が短くなる。\n手間：中。\n勧め：看板の同期のあとに回す。".into(),
            by: Some("muse".into()),
            at: at("2026-12-01T08:00:00Z"),
            url: "https://github.com/example/project-deck/issues/44#issuecomment-1001".into(),
            confidence: Some(55),
        }),
        hold: Some(IdeaHold {
            until: at("2027-01-15T00:00:00Z"),
            reason: Some("看板の同期が落ち着いてから考える".into()),
            at: at("2026-12-01T09:00:00Z"),
            url: "https://github.com/example/project-deck/issues/44#issuecomment-1002".into(),
        }),
    });
    cases.push(case("work_summary_idea_triage", idea));
    cases.push(case(
        "card_idea",
        CardIdea {
            recommend: Some(IdeaRecommendation::Hold),
            held_until: Some(at("2027-01-15T00:00:00Z")),
            confidence: Some(85),
            vetted: true,
        },
    ));
    // 取り込んだ Track を、窓口が利用者の承認を受けて上げた（#319）。
    cases.push(case(
        "track_provenance_imported",
        TrackProvenance {
            track: track_card().track.id,
            created_by: TrackActor::Imported,
            created_at: None,
            adoptions: vec![TrackAdoption {
                at: at("2026-12-14T02:38:00Z"),
                by: TrackActor::Gateway("duet".into()),
                approval: Some("Duet のチャット 2026-12-14 11:38 JST、利用者の指示".into()),
            }],
        },
    ));
    cases.push(case(
        "track_provenance_dot",
        TrackProvenance {
            track: TrackId("tr-dot".into()),
            created_by: TrackActor::Dot(CoordinatorId("project-p".into())),
            created_at: Some(at("2026-12-14T01:00:00Z")),
            adoptions: vec![TrackAdoption {
                at: at("2026-12-14T03:00:00Z"),
                by: TrackActor::User,
                approval: None,
            }],
        },
    ));
    cases.push(case(
        "track_provenance_user",
        TrackProvenance {
            track: TrackId("tr-user".into()),
            created_by: TrackActor::User,
            created_at: Some(at("2026-12-14T01:00:00Z")),
            adoptions: vec![],
        },
    ));
    cases.push(case(
        "event_track_updated",
        envelope(1218, DeckEvent::TrackUpdated(track_card().track)),
    ));
    let mut archived = track_card().track;
    archived.updated_at = at("2026-12-01T10:00:00Z");
    archived.archived_at = Some(at("2026-12-01T10:00:00Z"));
    cases.push(case(
        "event_track_archived",
        envelope(1219, DeckEvent::TrackUpdated(archived)),
    ));
    cases.extend(slow_run_cases());
    cases
}

fn slow_run_cases() -> Vec<Case> {
    let project = track_card().track.project;
    let run = SlowRun {
        track: track_card().track.id,
        session: SessionId("0f3c9a51-2d7e-4b8a-9c11-5e6f7a8b9c01".into()),
        running_since: at("2026-12-01T09:05:00Z"),
        threshold_minutes: DEFAULT_SLOW_RUN_MINUTES,
        noticed_at: at("2026-12-01T09:35:00Z"),
        ended_at: Some(at("2026-12-01T09:50:00Z")),
    };
    let setting = SlowRunSetting {
        project: project.clone(),
        threshold: Some(SlowRunThreshold::Minutes(45)),
    };
    vec![
        case("slow_run_setting", setting.clone()),
        case(
            "slow_run_setting_list",
            SlowRunSettingList {
                default_minutes: DEFAULT_SLOW_RUN_MINUTES,
                settings: vec![
                    setting,
                    SlowRunSetting {
                        project: ProjectId("sample-app".into()),
                        threshold: Some(SlowRunThreshold::Off),
                    },
                ],
            },
        ),
        case(
            "set_slow_run_setting_request",
            SetSlowRunSettingRequest {
                project,
                threshold: Some(SlowRunThreshold::Off),
                idempotency_key: IdempotencyKey("9b2d6c1e-slow-run-0001".into()),
            },
        ),
        case(
            "slow_run_query",
            SlowRunQuery {
                track: Some(run.track.clone()),
            },
        ),
        case(
            "slow_run_list",
            SlowRunList {
                runs: vec![
                    SlowRun {
                        running_since: at("2026-12-01T10:00:00Z"),
                        noticed_at: at("2026-12-01T10:30:00Z"),
                        ended_at: None,
                        ..run.clone()
                    },
                    run,
                ],
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<CreateTrackRequest>(),
        schema::<UpdateTrackRequest>(),
        schema::<TrackLinkRequest>(),
        schema::<SetTrackAfterRequest>(),
        schema::<TriageTrackRequest>(),
        schema::<WorkSummary>(),
        schema::<CardIdea>(),
        schema::<Track>(),
        schema::<TrackProvenance>(),
        schema::<SlowRunSetting>(),
        schema::<SlowRunSettingList>(),
        schema::<SetSlowRunSettingRequest>(),
        schema::<SlowRunQuery>(),
        schema::<SlowRunList>(),
    ]
}
