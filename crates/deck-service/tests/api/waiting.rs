//! 待っている会話が、待っていても進まないわけを画面に渡す（#1699）。

use serde_json::json;

use crate::common::*;
use crate::limit_move::{badge, deck, fail, finished, in_state, look, started, stop_by_limit};

/// 順番に次のアカウントがない。
const ALONE: &str = r#"["team"]"#;

async fn queue(h: &Harness, id: &SessionId) -> QueuedMessageList {
    read(h.get(&format!("/v2/sessions/{id}/queue")).await).await
}

/// bot が始めた作業中の会話。
async fn working() -> (Harness, Router, SessionId) {
    let (h, app) = deck(ALONE).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
    let id = started(&h, &app, 1, "opus").await;
    h.emit(vec![in_state(&id, SessionState::Working)]);
    (h, app, id)
}

async fn from_bot(app: &Router, id: &SessionId) {
    let arguments = json!({ "session": id.0, "text": "ついでにこれも" });
    let (is_error, text) = tool(app, "project-p", "send_to_session", arguments).await;
    assert!(!is_error && text.contains("queued"), "{text}");
}

fn waits_again(h: &Harness) {
    h.service.show_waits_again().unwrap();
}

/// 失敗が続いて止めた Track の会話では、手が空いても bot の発言が渡らない。順番待ちは、そのわけを返す。
#[tokio::test]
async fn a_queue_held_by_a_stopped_track_says_so() {
    let (h, app, id) = working().await;
    for turn in ["f1", "f2"] {
        fail(&h, &id, turn);
    }
    h.emit(vec![in_state(&id, SessionState::Working)]);
    from_bot(&app, &id).await;
    let list = queue(&h, &id).await;
    assert_eq!((list.messages.len(), list.hold), (1, None));
    waits_again(&h);
    let rev = h.state().await.rev;
    fail(&h, &id, "f3");
    look(&h);
    let list = queue(&h, &id).await;
    assert_eq!(list.messages.len(), 1);
    assert_eq!(list.hold, Some(WaitHold::TrackStopped));
    assert!(h.state().await.rev > rev);
}

/// bot を止めている間の順番待ちも同じ。止めた・再開したことは会話の状態を変えないが、版が進むので、画面が取り直せる。
#[tokio::test]
async fn a_queue_held_by_the_bot_pause_says_so_until_it_resumes() {
    let (h, app, id) = working().await;
    from_bot(&app, &id).await;
    waits_again(&h);
    let rev = h.state().await.rev;
    pause_bot(&h);
    waits_again(&h);
    let list = queue(&h, &id).await;
    assert_eq!(list.hold, Some(WaitHold::BotStopped));
    let held = h.state().await.rev;
    assert!(held > rev);
    // 変わらなければ、配り直さない。
    waits_again(&h);
    assert_eq!(h.state().await.rev, held);
    resume_bot(&h);
    waits_again(&h);
    assert_eq!(queue(&h, &id).await.hold, None);
    assert!(h.state().await.rev > held);
    h.emit(vec![
        finished(&id, "t1", false),
        in_state(&id, SessionState::Idle),
    ]);
    look(&h);
    assert!(queue(&h, &id).await.messages.is_empty());
}

/// 利用者の発言は、bot の発言が止まっていても先に渡るので、わけは付けない。
#[tokio::test]
async fn a_user_message_in_the_queue_is_not_held() {
    let (h, app, id) = working().await;
    from_bot(&app, &id).await;
    let out = crate::limit_move::say_to(&h, &id, "先にこれ", "m1").await;
    assert!(out.queued);
    pause_bot(&h);
    let list = queue(&h, &id).await;
    assert_eq!((list.messages.len(), list.hold), (2, None));
}

/// 枠が戻るのを待つ会話は、状態の一覧で分かる。bot を止めている間は、カードも「戻ったら続ける」と言わない。
#[tokio::test]
async fn a_limited_session_says_why_it_does_not_go_on() {
    let (h, _app, id) = working().await;
    stop_by_limit(&h, &id, "t1");
    look(&h);
    let waiting = |hold| {
        vec![LimitWaiting {
            session: id.clone(),
            hold,
        }]
    };
    assert_eq!(h.state().await.limit_waits, waiting(None));
    let label = badge(&h, 1).await.unwrap();
    assert!(label.contains("戻ったら同じ会話で続ける"), "{label}");
    waits_again(&h);
    let rev = h.state().await.rev;
    pause_bot(&h);
    waits_again(&h);
    let state = h.state().await;
    assert_eq!(state.limit_waits, waiting(Some(WaitHold::BotStopped)));
    assert!(state.rev > rev);
    let label = badge(&h, 1).await.unwrap();
    assert!(label.contains("bot を再開したら続ける"), "{label}");
    resume_bot(&h);
    assert_eq!(h.state().await.limit_waits, waiting(None));
    // 会話を止めれば、待たない。
    let path = format!("/v2/sessions/{id}/interrupt");
    assert!(h.post(&path, &json!({})).await.status().is_success());
    assert!(h.state().await.limit_waits.is_empty());
}
