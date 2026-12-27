//! Codex の会話へ bot が送るときの、受け方と断り方（渡すのは `codex_send.rs`）。守られたフォルダで止めてある会話は、
//! 起こさずに待たせる（#90）。

use crate::common::*;
use crate::executor_guards::Guarded;
use crate::limit_move::{finished, in_state, starts, told};
use crate::start_queue::{ROOMY, monitor};
use crate::waiting::working;

/// `id` を、動いている Codex の会話にする。
pub(crate) fn as_codex(id: &SessionId, state: SessionState) -> DeckEvent {
    let DeckEvent::SessionUpdated(mut session) = in_state(id, state) else {
        unreachable!()
    };
    session.provider = Provider::Codex;
    DeckEvent::SessionUpdated(session)
}

async fn from_bot(app: &Router, id: &SessionId) -> (bool, String) {
    let arguments = serde_json::json!({ "session": id.0, "text": "bot から" });
    tool(app, "project-p", "send_to_session", arguments).await
}

/// 順番待ちを、枠を待つ長さの上限より長く回す。
fn wait_long(h: &Harness) {
    for _ in 0..4 {
        h.advance(600);
        h.service.tick_coordinators();
    }
}

fn bot_marks(h: &Harness) -> usize {
    h.runtime.0.lock().unwrap().bot_work.len()
}

/// もう受けない Codex の会話の状態と、断りの文。
async fn go_away(h: &Harness, id: &SessionId, draining: bool) -> &'static str {
    if draining {
        h.emit(vec![as_codex(id, SessionState::Idle)]);
        h.service.start_drain(600, false).unwrap();
        "切り替えると、この会話は終わり、続きはできない"
    } else {
        h.emit(vec![as_codex(id, SessionState::Interrupted)]);
        "再開できない"
    }
}

/// bot の発言は、手が空いていても作業中でも、ためる。準備ができたと聞くまでは、枠が空いても、Claude の渡し方でも渡さない。
/// 利用者の発言も、後ろに並ぶ。
#[tokio::test]
async fn a_running_codex_queues_messages_from_the_bot() {
    let (h, app, id) = working().await;
    let (sent, marks) = (h.sent_to(&id), bot_marks(&h));
    for state in [SessionState::Working, SessionState::Idle] {
        h.emit(vec![as_codex(&id, state)]);
        let (failed, text) = from_bot(&app, &id).await;
        assert!(!failed && text.contains("queued"), "{text}");
    }
    let queued = h.session_queue(&id).await;
    assert_eq!(queued, ["bot から", "bot から"]);
    h.runtime.0.lock().unwrap().no_room = true;
    wait_long(&h);
    h.runtime.0.lock().unwrap().no_room = false;
    wait_long(&h);
    assert_eq!(h.session_queue(&id).await, queued);
    assert_eq!(h.sent_to(&id), sent);
    assert_eq!(bot_marks(&h), marks);
    assert_eq!(h.runtime.0.lock().unwrap().leftover_asks, 0);
    let mine = h.service.send_message(&id, say("続き", "k1"), true);
    assert!(mine.unwrap().queued);
    assert_eq!(h.session_queue(&id).await.len(), 3);
}

/// 断られた利用者の Codex は、bot の担当にならない。
#[tokio::test]
async fn a_refused_message_leaves_the_session_to_the_user() {
    for draining in [false, true] {
        refused_after_the_answer(draining).await;
    }
}

async fn refused_after_the_answer(draining: bool) {
    let (h, app, of_bot) = working().await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Manual, "ask").await;
    let id = h.start(SessionRole::Work, "mine").await.session.id;
    let project = BindingTarget::Project(ProjectId("p".into()));
    h.emit(vec![
        in_state(&id, SessionState::Idle),
        DeckEvent::BindingAdded(WorkBinding {
            target: project,
            session: id.clone(),
        }),
    ]);
    h.emit(vec![as_codex(&id, SessionState::Idle)]);
    let (failed, text) = from_bot(&app, &id).await;
    assert!(!failed, "{text}");
    // 許可を待つ間に、受けられなくなる。
    let why = go_away(&h, &id, draining).await;
    let open = h.state().await.attention;
    let ask = open.iter().find(|a| a.id.0.starts_with("dot-write:"));
    let answered = answer(&h, &ask.unwrap().id, allow(), "yes").await;
    let error = error(answered, ApiErrorKind::Conflict).await;
    assert!(error.message.contains(why), "{}", error.message);
    assert!(h.session_queue(&id).await.is_empty());
    h.service.stop_drain().unwrap();
    pause_bot(&h);
    h.service.bot_drive().unwrap();
    let waits = h.service.bot_status().unwrap().unresolved;
    assert!(
        waits.iter().any(|w| w.target.contains(&of_bot.0)),
        "{waits:?}"
    );
    assert!(waits.iter().all(|w| !w.target.contains(&id.0)), "{waits:?}");
}

/// もう受けない Codex には、利用者に許可を頼む前に断る。必ず断られる許可を、利用者に選ばせない。
#[tokio::test]
async fn the_user_is_not_asked_to_allow_a_message_codex_cannot_take() {
    for draining in [false, true] {
        let (h, app, id) = working().await;
        set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Manual, "ask").await;
        let why = go_away(&h, &id, draining).await;
        let (failed, text) = from_bot(&app, &id).await;
        assert!(failed && text.contains(why), "{text}");
        let open = h.state().await.attention;
        assert!(open.iter().all(|a| !a.id.0.starts_with("dot-write:")));
    }
}

/// 作業の知らせは、続きを頼める Codex では送り方を、終わった Codex では、続けられないことを伝える。
#[tokio::test]
async fn a_notice_about_an_ended_codex_does_not_offer_to_go_on() {
    for (state, ended) in [
        (SessionState::Idle, false),
        (SessionState::Interrupted, true),
        (SessionState::Done, true),
    ] {
        let (h, _app, id) = working().await;
        h.emit(vec![as_codex(&id, state), finished(&id, "t1", false)]);
        h.service.tick_coordinators();
        assert_eq!(
            told(&h, "続きを頼むときは send_to_session"),
            usize::from(!ended)
        );
        assert_eq!(told(&h, "この会話の続きはできません"), usize::from(ended));
    }
}

/// 終わっていない Codex の会話が持つ作業を、bot に重ねて始めさせない。一覧でも、Codex の会話と分かるようにする。
#[tokio::test]
async fn the_bot_does_not_start_a_second_session_beside_codex() {
    for (state, refused) in [
        (SessionState::Working, true),
        (SessionState::Idle, true),
        (SessionState::Interrupted, true),
        (SessionState::Done, false),
    ] {
        let (h, app, id) = working().await;
        // `deck_state` が、まだ測っていない PC を測る。試験の PC が混んでいると、2つ目の開始が待たされる。
        monitor(&h, ROOMY);
        h.emit(vec![as_codex(&id, state)]);
        let (_, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
        let listed: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut sessions = listed["sessions"].as_array().unwrap().iter();
        if let Some(found) = sessions.find(|s| s["id"] == id.0.as_str()) {
            assert_eq!(found["provider"], "codex");
            // 終わる途中のものには、もう送れない。
            let listens = refused && state != SessionState::Interrupted;
            assert_eq!(found.get("note").is_some(), listens, "{state:?} {found}");
        } else {
            assert!(!refused, "{text}");
        }
        let launched = h.launched().len();
        let track = card_of(&h.state().await, 1).track.id.0;
        let start = serde_json::json!({ "track": track, "prompt": "続きをして" });
        let (failed, text) = tool(&app, "project-p", "start_track_session", start).await;
        assert_eq!(failed, refused, "{state:?} {text}");
        assert_eq!(text.contains("重ねて始めない"), refused, "{text}");
        assert_eq!(h.launched().len() > launched, !refused, "{state:?}");
    }
}

/// 同じ Track で Claude の会話が続いていても、Codex の横では始めない。承認が要る企画では、必ず断られる開始を、利用者に
/// 許可させない。
#[tokio::test]
async fn codex_blocks_a_start_before_the_user_is_asked() {
    let (h, app, id) = working().await;
    let track = card_of(&h.state().await, 1).track.id;
    let claude = h.start(SessionRole::Work, "claude").await.session.id;
    h.emit(vec![
        DeckEvent::BindingAdded(WorkBinding {
            session: claude.clone(),
            target: BindingTarget::Track(track.clone()),
        }),
        in_state(&claude, SessionState::Working),
        as_codex(&id, SessionState::Working),
    ]);
    let start = serde_json::json!({ "track": track.0, "prompt": "続きをして" });
    let ask = || tool(&app, "project-p", "start_track_session", start.clone());
    let (failed, text) = ask().await;
    assert!(failed && text.contains("重ねて始めない"), "{text}");
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
    let (failed, text) = ask().await;
    assert!(failed && text.contains("重ねて始めない"), "{text}");
    let open = h.state().await.attention;
    assert!(open.iter().all(|a| !a.id.0.starts_with("dot-write:")));

    // 頼んだあとで Codex の会話になっても、始めない。
    h.emit(vec![in_state(&id, SessionState::Idle)]);
    let (failed, text) = ask().await;
    assert!(!failed && text.contains("awaiting_approval"), "{text}");
    h.emit(vec![as_codex(&id, SessionState::Idle)]);
    let open = h.state().await.attention;
    let asked = open.iter().find(|a| a.id.0.starts_with("dot-write:"));
    let launched = starts(&h).len();
    let refused = answer(&h, &asked.unwrap().id, allow(), "yes").await;
    let error = error(refused, ApiErrorKind::Conflict).await;
    assert!(error.message.contains("重ねて始めない"), "{error:?}");
    assert_eq!(starts(&h).len(), launched);
}

/// 守られたフォルダで止めてある会話には、利用者のためた発言も bot の発言も、守りが解けてから渡す。起こせない間は、
/// ほかの会話の裏の作業を止めて場所を空けさせない。
#[tokio::test]
async fn a_parked_conversation_waits_for_a_guarded_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (guard, h) = Guarded::on(&dir.path().to_string_lossy());
    let app = crate::dot::set_up_dot(&h, "1").await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let (failed, text) = tool(&app, "project-p", "start_track_session", start).await;
    assert!(!failed, "{text}");
    let started: serde_json::Value = serde_json::from_str(&text).unwrap();
    let id = SessionId(started["session"].as_str().unwrap().into());
    let at_folder = |state| {
        let mut session = session(&id.0, state);
        session.role = Some(SessionRole::Work);
        session.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        session.cwd = Some(dir.path().to_string_lossy().into_owned());
        DeckEvent::SessionUpdated(session)
    };
    h.runtime.0.lock().unwrap().fake.parked.push(id.clone());
    h.emit(vec![at_folder(SessionState::Idle)]);
    let marks = bot_marks(&h);
    let (failed, text) = from_bot(&app, &id).await;
    assert!(!failed && text.contains("queued"), "{text}");
    h.service
        .send_message(&id, say("利用者から", "k"), false)
        .unwrap();
    for no_room in [true, false] {
        h.runtime.0.lock().unwrap().no_room = no_room;
        wait_long(&h);
    }
    assert!(h.sent_to(&id).is_empty());
    assert_eq!(bot_marks(&h), marks);
    assert_eq!(h.runtime.0.lock().unwrap().leftover_asks, 0);
    guard.lift(&h);
    wait_long(&h);
    let sent = h.sent_to(&id).join("\n");
    assert!(
        sent.contains("利用者から") && sent.contains("bot から"),
        "{sent}"
    );
}
