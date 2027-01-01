//! 看板のカードの Done に入った時刻（#2295）。本物の保存を通して確かめる。

use crate::common::*;

/// 時刻を進めてから、`column` へ移す。
async fn move_to(h: &Harness, id: &TrackId, column: Column, k: &str) {
    h.advance(10);
    let update = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{}", id.0), &update).await).await;
}

async fn done_at(h: &Harness, id: &TrackId) -> Option<Timestamp> {
    let state = h.state().await;
    let card = state.tracks.iter().find(|card| &card.track.id == id);
    card.unwrap().done_at
}

#[tokio::test]
async fn card_shows_when_the_track_last_entered_done() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness_in_data_dir(dir.path());
    // 本物の保存は空なので、偽の GitHub から企画を取り込む。
    h.service.poll_works().unwrap();
    let request = new_track("完了の時刻", Vec::new(), "new");
    let track: Track = read(h.post("/v2/tracks", &request).await).await;
    let id = track.id;
    assert_eq!(done_at(&h, &id).await, None);

    move_to(&h, &id, Column::Done, "done").await;
    assert_eq!(done_at(&h, &id).await, Some(at(T0 + 10)));

    h.advance(10);
    let rename = UpdateTrackRequest {
        title: Some("題名だけ直した".into()),
        ..track_change("rename")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{}", id.0), &rename).await).await;
    assert_eq!(done_at(&h, &id).await, Some(at(T0 + 10)));

    move_to(&h, &id, Column::Todo, "back").await;
    assert_eq!(done_at(&h, &id).await, None);
    move_to(&h, &id, Column::Done, "again").await;
    assert_eq!(done_at(&h, &id).await, Some(at(T0 + 40)));

    // 起動し直しても、保存の履歴から同じ値になる。
    drop(h);
    let h = harness_in_data_dir(dir.path());
    assert_eq!(done_at(&h, &id).await, Some(at(T0 + 40)));
}
