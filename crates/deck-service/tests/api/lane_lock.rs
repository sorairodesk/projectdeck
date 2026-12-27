//! 同じ区画の作業どうしが、互いに待って止まらないか（#1808）。

use crate::common::*;
use crate::start_queue::{ROOMY, monitor, open_queue, started_session, starts, track_id};

async fn open() -> (Harness, Router) {
    let devices = Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new());
    let (h, app) = open_queue(devices).await;
    monitor(&h, ROOMY);
    (h, app)
}

/// 区画を書いて、dot が Issue の作業を始める。断られたら、そのわけ。
async fn ask(
    h: &Harness,
    app: &Router,
    issue: u32,
    lanes: &[&str],
) -> Result<serde_json::Value, String> {
    let arguments = serde_json::json!({
        "track": track_id(h, issue).await,
        "prompt": format!("#{issue} を実装する"),
        "lanes": lanes,
    });
    let (is_error, text) = tool(app, "project-p", "start_track_session", arguments).await;
    match is_error {
        true => Err(text),
        false => Ok(serde_json::from_str(&text).unwrap()),
    }
}

fn put_lanes(h: &Harness, mut track: Track, lane: &str) {
    track.lanes = vec![lane.into()];
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
}

/// もう始めた作業の前に、同じ区画の未着手の作業を置いても待たないので、黙って先へ進めずに、わけを付けて断る。
#[tokio::test]
async fn an_order_a_started_track_would_not_keep_is_refused() {
    let (h, app) = open().await;
    let first = card_of(&h.state().await, 1).track;
    put_lanes(&h, first.clone(), "api");
    let path = format!("/v2/tracks/{}/after", track_id(&h, 2).await);
    let order = |auto_start: bool, k: &str| SetTrackAfterRequest {
        after: vec![first.id.clone()],
        auto_start,
        prompt: Some("続きの作業".into()),
        idempotency_key: key(k),
    };
    started_session(&ask(&h, &app, 2, &["api"]).await.unwrap());
    let before = card_of(&h.state().await, 2).track;
    for auto in [true, false] {
        let refused = h.post(&path, &order(auto, &format!("a-{auto}"))).await;
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        assert_eq!(card_of(&h.state().await, 2).track, before);
    }
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "続きの作業").is_empty());

    // 区画が違えば、置いた順のまま待つ。そのあとで区画が重なっても、画面が送り直した同じ順番は断らない。
    put_lanes(&h, first.clone(), "web");
    let _: Track = read(h.post(&path, &order(false, "b")).await).await;
    put_lanes(&h, first.clone(), "api");
    let _: Track = read(h.post(&path, &order(false, "c")).await).await;
    // 自動の開始を新しく付けると、待たずに始まるので断る。
    let refused = h.post(&path, &order(true, "d")).await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
}

/// 利用者が「x が終わったら続きを始める」と決めた作業 t の区画を、あとから x に足す頼みも断る。待ちに入れると、t の続きが
/// すぐ始まる。
#[tokio::test]
async fn a_claim_that_would_let_the_later_track_go_first_is_refused() {
    let (h, app) = open().await;
    started_session(&ask(&h, &app, 2, &["api"]).await.unwrap());
    let first = track_id(&h, 1).await;
    let order = SetTrackAfterRequest {
        after: vec![TrackId(first)],
        auto_start: true,
        prompt: Some("続きの作業".into()),
        idempotency_key: key("a"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 2).await);
    let _: Track = read(h.post(&path, &order).await).await;
    h.trick_titles();
    let before = h.state().await;
    let refused = ask(&h, &app, 1, &["api"]).await.unwrap_err();
    assert!(refused.contains("順番が逆になる"), "{refused}");
    assert_title_kept_inside(&refused);
    assert_eq!(
        card_of(&h.state().await, 1).track,
        card_of(&before, 1).track
    );
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "続きの作業").is_empty());
    started_session(&ask(&h, &app, 1, &["web"]).await.unwrap());
}

/// 互いに待つ形になる頼みは、利用者に承認を聞く前に断る。
#[tokio::test]
async fn a_mutual_wait_is_refused_before_the_user_is_asked() {
    let (h, app) = open().await;
    started_session(&ask(&h, &app, 1, &["api"]).await.unwrap());
    started_session(&ask(&h, &app, 2, &["web"]).await.unwrap());
    h.trick_titles();
    let waiting = ask(&h, &app, 1, &["api", "web"]).await.unwrap();
    assert_eq!(waiting["status"], "waiting", "{waiting}");
    assert_title_kept_inside(waiting["message"].as_str().unwrap());
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "m").await;
    let before = h.state().await;
    let refused = ask(&h, &app, 2, &["web", "api"]).await.unwrap_err();
    assert!(refused.contains("互いに終わるのを待つ"), "{refused}");
    assert_title_kept_inside(&refused);
    let now = h.state().await;
    assert_eq!(now.attention, before.attention);
    assert_eq!(card_of(&now, 2).track, card_of(&before, 2).track);
}
