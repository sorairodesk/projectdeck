use serde_json::{Value, json};

use crate::common::*;

// ---- 版の切り替えの前のドレイン（docs/release-switch.md の「ターンの切れ目で切り替える」） ----

#[tokio::test]
async fn draining_holds_new_turns_and_releases_them_after() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");

    let status: Value = read(
        h.post(deck_service::DRAIN_PATH, &json!({ "secs": 600 }))
            .await,
    )
    .await;
    assert_eq!(status["draining"], true);
    // 作業中のセッションは、切り替えると割り込まれるものとして見える。
    assert_eq!(status["busy"], json!([id.0]));

    // ドレインの間の発言は、空いた相手にも渡さずにためる。
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    let sent: SendOutcome = read(h.post(&path, &say("切り替えのあとで", "d1")).await).await;
    assert!(sent.queued);
    h.service.pump_runtime();
    assert!(h.sent_to(&id).is_empty());
    assert_eq!(h.session_queue(&id).await, ["切り替えのあとで"]);

    // 新しいセッションは始めない。
    error(
        h.post("/v2/sessions", &start_request(SessionRole::Work, "k2"))
            .await,
        ApiErrorKind::Conflict,
    )
    .await;

    let status: Value = read(h.get(deck_service::DRAIN_PATH).await).await;
    assert_eq!(status["busy"], json!([]));
    assert_eq!(status["queued_messages"], 1);

    // 解くと（切り替えのあとの版と同じく）ためた発言を渡す。
    let status: Value = read(h.delete(deck_service::DRAIN_PATH).await).await;
    assert_eq!(status["draining"], false);
    h.service.pump_runtime();
    assert_eq!(h.sent_to(&id), ["切り替えのあとで"]);
    assert!(h.session_queue(&id).await.is_empty());
}

#[tokio::test]
async fn drain_length_is_bounded() {
    let h = harness();
    for secs in [0, deck_service::DRAIN_MAX_SECS + 1] {
        error(
            h.post(deck_service::DRAIN_PATH, &json!({ "secs": secs }))
                .await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    let status: Value = read(h.get(deck_service::DRAIN_PATH).await).await;
    assert_eq!(status["draining"], false);
}
