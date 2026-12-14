//! Track の出所（`GET /v2/track-provenance`、#319）：作った人と採用の記録。

use crate::common::*;

async fn provenance(h: &Harness, track: &str) -> TrackProvenance {
    read(
        h.get(&format!("{TRACK_PROVENANCE_PATH}?track={track}"))
            .await,
    )
    .await
}

fn by_user(at: Timestamp) -> TrackAdoption {
    TrackAdoption {
        at,
        by: TrackActor::User,
        approval: None,
    }
}

/// GitHub から取り込んだ Track は「取り込み」。利用者が画面で Idea から上げると、採用の記録が付く。
#[tokio::test]
async fn imported_tracks_get_an_adoption_when_the_user_moves_them_out_of_idea() {
    let h = harness();
    let track = card_of(&h.state().await, 1).track;
    assert_eq!(track.column, Column::Idea);
    let before = provenance(&h, &track.id.0).await;
    assert_eq!(before.created_by, TrackActor::Imported);
    assert_eq!(before.created_at, None);
    assert!(before.adoptions.is_empty());

    adopt(&h, &track.id.0, "a1").await;
    let adopted = provenance(&h, &track.id.0).await;
    assert_eq!(
        adopted.created_by,
        TrackActor::Imported,
        "作った人は変えない"
    );
    assert_eq!(adopted.adoptions, [by_user(at(T0))]);

    // 同じ要求の送り直し、採用の列の中の移動、Done への移動では増えない。
    adopt(&h, &track.id.0, "a1").await;
    for (column, k) in [
        (Column::InProgress, "m1"),
        (Column::Preview, "m2"),
        (Column::Done, "m3"),
        (Column::Todo, "m4"),
    ] {
        let update = UpdateTrackRequest {
            column: Some(column),
            ..track_change(k)
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{}", track.id.0), &update).await).await;
    }
    assert_eq!(provenance(&h, &track.id.0).await, adopted);
}

/// 画面・HTTP で作った Track は利用者が作った。採用の列に直接作れば、作ったときに採用の記録も付く。
#[tokio::test]
async fn tracks_made_over_http_are_the_users() {
    let h = harness();
    let idea: Track = read(h.post("/v2/tracks", &new_track("案", vec![], "c1")).await).await;
    let made = provenance(&h, &idea.id.0).await;
    assert_eq!(made.created_by, TrackActor::User);
    assert_eq!(made.created_at, Some(at(T0)));
    assert!(made.adoptions.is_empty());

    let todo = CreateTrackRequest {
        column: Column::Todo,
        ..new_track("すぐやる", vec![], "c2")
    };
    let todo: Track = read(h.post("/v2/tracks", &todo).await).await;
    let made = provenance(&h, &todo.id.0).await;
    assert_eq!(made.created_by, TrackActor::User);
    assert_eq!(made.adoptions, [by_user(at(T0))]);

    // ない Track は 404。
    error(
        h.get(&format!("{TRACK_PROVENANCE_PATH}?track=nope")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}
