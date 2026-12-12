//! tracks の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, envelope, schema, track_card};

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
        case("track", track_card().track),
    ];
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
    cases
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<CreateTrackRequest>(),
        schema::<UpdateTrackRequest>(),
        schema::<TrackLinkRequest>(),
        schema::<SetTrackAfterRequest>(),
        schema::<Track>(),
    ]
}
