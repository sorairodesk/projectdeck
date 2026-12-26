use std::sync::atomic::AtomicBool;

use deck_agent::AgentError;

use crate::attachments::{upload, with_images};
use crate::common::*;
use crate::dot::{MESSAGES, dot_harness, written};
use crate::duet::duet_tool;
use crate::limit_move::{deck, in_state, last_start, look, sent_to, started, stop_by_limit};

pub(crate) mod marks;

// ---- 送る欄の順番待ち ----

impl Harness {
    pub(crate) async fn queue(&self, path: &str) -> QueuedMessageList {
        read(self.get(path).await).await
    }

    pub(crate) async fn session_queue(&self, id: &SessionId) -> Vec<String> {
        let list = self.queue(&queue_paths::session(id)).await;
        list.messages.into_iter().map(|m| m.text).collect()
    }

    pub(crate) async fn coordinator_queue(&self, id: &str) -> Vec<String> {
        let list = self
            .queue(&queue_paths::coordinator(&CoordinatorId(id.into())))
            .await;
        list.messages.into_iter().map(|m| m.text).collect()
    }

    pub(crate) async fn delete(&self, path: &str) -> Response {
        self.raw(Request::delete(path).body(Body::empty()).unwrap())
            .await
    }

    /// Deck が持つセッションの状態が変わったことを、本物の deck-agent と同じように出す。
    pub(crate) fn owned_state(&self, id: &SessionId, state: SessionState, role: SessionRole) {
        let mut session = session(&id.0, state);
        session.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        session.role = Some(role);
        self.emit(vec![DeckEvent::SessionUpdated(session)]);
    }

    pub(crate) fn sent_to(&self, id: &SessionId) -> Vec<String> {
        self.sent()
            .into_iter()
            .filter(|(session, _)| session == id)
            .map(|(_, text)| text)
            .collect()
    }
}

#[tokio::test]
async fn messages_sent_while_working_wait_and_go_out_one_per_turn() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let path = format!("/v2/sessions/{id}/messages");
    let first: SendOutcome = read(h.post(&path, &say("一つ目", "q1")).await).await;
    assert!(!first.queued);
    h.owned_state(&id, SessionState::Working, SessionRole::Work);

    // 作業中に2つ続けて送ると、2つとも順番待ちに並び、CLI には渡さない。
    let second: SendOutcome = read(h.post(&path, &say("二つ目", "q2")).await).await;
    let third: SendOutcome = read(h.post(&path, &say("三つ目", "q3")).await).await;
    assert!(second.queued && third.queued);
    assert_eq!(second.turn_id, None);
    assert_eq!(h.session_queue(&id).await, ["二つ目", "三つ目"]);
    assert_eq!(h.sent_to(&id), ["一つ目"]);
    // 同じ鍵の再送は、二重にためない。
    let again: SendOutcome = read(h.post(&path, &say("二つ目", "q2")).await).await;
    assert!(again.queued && again.duplicate);
    assert_eq!(h.session_queue(&id).await.len(), 2);

    // ターンが終わっていなければ、定期の取り出しでも渡さない。
    h.service.pump_runtime();
    assert_eq!(h.sent_to(&id), ["一つ目"]);

    // ターンが終わったら、古い順に1つだけ渡す。
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["一つ目", "二つ目"]);
    assert_eq!(h.session_queue(&id).await, ["三つ目"]);

    // 残りがあるあいだは、相手が空いていても追い越さずに後ろに並べる。
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let fourth: SendOutcome = read(h.post(&path, &say("四つ目", "q4")).await).await;
    assert!(fourth.queued);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["一つ目", "二つ目", "三つ目"]);
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["一つ目", "二つ目", "三つ目", "四つ目"]);
    assert!(h.session_queue(&id).await.is_empty());
}

#[tokio::test]
async fn queued_messages_can_be_edited_or_cancelled_before_they_go_out() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let path = format!("/v2/sessions/{id}/messages");
    // 権限の確認を待っているあいだも、送った文はためる。
    h.owned_state(&id, SessionState::WaitingPermission, SessionRole::Work);
    for (text, k) in [("直す前", "e1"), ("消す", "e2"), ("残す", "e3")] {
        let sent: SendOutcome = read(h.post(&path, &say(text, k)).await).await;
        assert!(sent.queued);
    }
    let list = h.queue(&queue_paths::session(&id)).await;
    let (edit, cancel) = (list.messages[0].clone(), list.messages[1].clone());

    let request = UpdateQueuedMessageRequest {
        text: "直した".into(),
    };
    let edited: QueuedMessage = read(h.put(&queue_paths::message(&edit.id), &request).await).await;
    assert_eq!(edited.text, "直した");
    assert_eq!(edited.queued_at, edit.queued_at);
    let blank = UpdateQueuedMessageRequest { text: " ".into() };
    error(
        h.put(&queue_paths::message(&edit.id), &blank).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let cancelled: QueuedMessage = read(h.delete(&queue_paths::message(&cancel.id)).await).await;
    assert_eq!(cancelled.text, "消す");
    error(
        h.delete(&queue_paths::message(&cancel.id)).await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert_eq!(h.session_queue(&id).await, ["直した", "残す"]);

    // 渡したあとは、書き直しも取り消しもできない。
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["直した"]);
    error(
        h.put(&queue_paths::message(&edit.id), &request).await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.get(&queue_paths::session(&SessionId("none".into())))
            .await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn ended_sessions_refuse_with_a_reason() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Done, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    error(
        h.post(&path, &say("続き", "x1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(h.session_queue(&id).await.is_empty());
    assert!(h.sent_to(&id).is_empty());

    // 前の実行のセッション（未確認）で、作業フォルダがもうないものは、ためずに断る。
    let other = h.start(SessionRole::Work, "k2").await.session.id;
    h.runtime.0.lock().unwrap().fake.close(&other).unwrap();
    let mut gone = session(&other.0, SessionState::Unknown);
    gone.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    gone.role = Some(SessionRole::Work);
    gone.cwd = Some("/nonexistent/deck-worktree".into());
    h.emit(vec![DeckEvent::SessionUpdated(gone)]);
    let path = format!("/v2/sessions/{other}/messages");
    error(
        h.post(&path, &say("続き", "x2")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(h.session_queue(&other).await.is_empty());
}

/// サービスの再起動で前の実行のもの（未確認）になったセッションに送ると、同じ会話を `--resume` で
/// 起こし直してから渡す（fork して最初からやり直さない）。
#[tokio::test]
async fn sessions_from_the_previous_run_resume_the_same_conversation() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    // 再起動でプロセスを失い、状態が未確認になった。
    h.runtime.0.lock().unwrap().fake.close(&id).unwrap();
    let mut old = session(&id.0, SessionState::Unknown);
    old.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    old.role = Some(SessionRole::Work);
    old.cwd = Some(dir.path().display().to_string());
    old.model = Some("opus".into());
    h.emit(vec![DeckEvent::SessionUpdated(old)]);

    let path = format!("/v2/sessions/{id}/messages");
    let sent: SendOutcome = read(h.post(&path, &say("続きをお願い", "r1")).await).await;
    assert!(!sent.queued);
    let Some(RuntimeCall::Start(spec)) = h
        .runtime
        .calls()
        .into_iter()
        .rev()
        .find(|c| matches!(c, RuntimeCall::Start(_)))
    else {
        panic!("起こし直していない");
    };
    assert_eq!(spec.start, StartFrom::Resume(id.clone()));
    assert_eq!(spec.role, SessionRole::Work);
    assert_eq!(spec.model.as_deref(), Some("opus"));
    assert!(spec.allowed_tools.iter().any(|t| t == "Bash(cargo test:*)"));
    assert_eq!(h.sent_to(&id), ["続きをお願い"]);
}

/// 作業フォルダが消えた前の実行のセッションは、もう再開できないと分かる種類で断る（#449）。
/// 画面はこれで「新しいセッションで始める」を出す。少し待てば送れる失敗とは分ける。
#[tokio::test]
async fn a_session_whose_folder_is_gone_says_to_start_a_new_one() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.runtime.0.lock().unwrap().fake.close(&id).unwrap();
    let mut old = session(&id.0, SessionState::Unknown);
    old.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    old.role = Some(SessionRole::Work);
    old.cwd = Some(dir.path().join("gone").display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(old)]);

    let path = format!("/v2/sessions/{id}/messages");
    let refused = error(
        h.post(&path, &say("続きをお願い", "g1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(
        refused.hint,
        Some(ApiErrorHint::NewSession),
        "{}",
        refused.message
    );
    assert!(h.sent_to(&id).is_empty());
}

/// 終わったセッションへの送信も、新しいセッションで始めると分かる種類で断る（#449）。
#[tokio::test]
async fn an_ended_session_says_to_start_a_new_one() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.runtime.0.lock().unwrap().fake.close(&id).unwrap();
    let mut done = session(&id.0, SessionState::Done);
    done.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    done.role = Some(SessionRole::Work);
    h.emit(vec![DeckEvent::SessionUpdated(done)]);

    let path = format!("/v2/sessions/{id}/messages");
    let refused = error(
        h.post(&path, &say("続きをお願い", "e1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(
        refused.hint,
        Some(ApiErrorHint::NewSession),
        "{}",
        refused.message
    );
}

#[tokio::test]
async fn interrupting_a_session_waiting_to_start_drops_its_queue() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Queued, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    let image: AttachmentRef = read(h.raw(upload("up", "image/png", small_png(1))).await).await;
    let request = with_images("あとで", &[&image], "i1");
    let queued: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(queued.queued);
    assert_eq!(h.session_queue(&id).await.len(), 1);
    let mark = h.home.path();
    let mark = mark.join(format!("attachments/{}.sent", image.id.0));
    assert!(mark.exists());
    let interrupt = Request::post(format!("/v2/sessions/{id}/interrupt"))
        .body(Body::empty())
        .unwrap();
    read::<SessionResponse>(h.raw(interrupt).await).await;
    assert!(h.session_queue(&id).await.is_empty());
    assert!(!mark.exists(), "渡さずに消した");
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert!(h.sent_to(&id).is_empty());
}

#[tokio::test]
async fn messages_to_a_working_dot_wait_for_the_turn_to_end() {
    let h = harness();
    let first = h.say(MESSAGES, "相談", "w1").await;
    assert!(!first.outcome.queued);
    // 本物の deck-agent は、送ると作業中になったことを出す。
    h.owned_state(
        &first.session,
        SessionState::Working,
        SessionRole::Coordinator,
    );
    // 返答の途中に送った2つは、順番待ちにためる。
    let second = h.say(MESSAGES, "追加1", "w2").await;
    let third = h.say(MESSAGES, "追加2", "w3").await;
    assert!(second.outcome.queued && third.outcome.queued);
    assert_eq!(second.session, first.session);
    assert_eq!(h.coordinator_queue("global").await, ["追加1", "追加2"]);
    assert_eq!(h.sent_to(&first.session), ["相談"]);

    // ターンが終わったら、1つ目だけを渡す。
    h.dot_turn(&first, 10, "はい", 100);
    assert_eq!(h.sent_to(&first.session), ["相談", "追加1"]);
    assert_eq!(h.coordinator_queue("global").await, ["追加2"]);
    let next = CoordinatorSendOutcome {
        session: first.session.clone(),
        outcome: SendOutcome {
            turn_id: Some(TurnId("fake-turn-2".into())),
            queued: false,
            duplicate: false,
        },
    };
    h.dot_turn(&next, 20, "はい", 101);
    assert_eq!(h.sent_to(&first.session), ["相談", "追加1", "追加2"]);
    assert!(h.coordinator_queue("global").await.is_empty());
    error(
        h.get(&queue_paths::coordinator(&CoordinatorId("none".into())))
            .await,
        ApiErrorKind::NotFound,
    )
    .await;
}

// ---- 発言の行・再送の鍵・応答を、一緒に保存する（#804） ----

/// 再送の鍵の保存だけを失敗させられる Harness。
pub(crate) fn harness_failing_keys() -> (Harness, Arc<AtomicBool>) {
    let store = MemoryStore::default();
    let failing = store.fail_keyed_writes.clone();
    let h = harness_with(store);
    h.service.poll_works().unwrap();
    (h, failing)
}

async fn drain(h: &Harness) {
    let body = serde_json::json!({ "secs": 600 });
    read::<serde_json::Value>(h.post(deck_service::DRAIN_PATH, &body).await).await;
}

/// 鍵を保存できない間に送ると失敗を返して行を残さず、同じ鍵で送り直すと1行だけためる。さらに送り直しても増えない。
async fn kept_once(h: &Harness, failing: &AtomicBool, path: &str, queue: &str) {
    let request = say("一度だけ", "once");
    let texts = async || -> Vec<String> {
        let list = h.queue(queue).await;
        list.messages.into_iter().map(|m| m.text).collect()
    };
    failing.store(true, Ordering::SeqCst);
    let refused = h.post(path, &request).await;
    failing.store(false, Ordering::SeqCst);
    let status = refused.status();
    let left = texts().await;
    assert!(h.post(path, &request).await.status().is_success());
    let resent = texts().await;
    assert_eq!(
        resent,
        ["一度だけ"],
        "送り直すと {} 行になった",
        resent.len()
    );
    assert!(!status.is_success(), "鍵を保存できないのに受け付けた");
    assert!(left.is_empty(), "失敗したのに行が残った: {left:?}");

    let again: serde_json::Value = read(h.post(path, &request).await).await;
    let outcome = again.get("outcome").unwrap_or(&again);
    assert_eq!(outcome["duplicate"], true);
    assert_eq!(texts().await, ["一度だけ"]);
    image_marked_when_kept(h, failing, path).await;
}

/// 添えた画像は、保存に失敗したら「添えた」ことにせず、送り直しで使える。ためたあとは、別の発言に添えられない。
pub(crate) async fn image_marked_when_kept(h: &Harness, failing: &AtomicBool, path: &str) {
    let image: AttachmentRef = read(h.raw(upload("up", "image/png", small_png(1))).await).await;
    let request = with_images("見て", &[&image], "image");
    failing.store(true, Ordering::SeqCst);
    assert!(!h.post(path, &request).await.status().is_success());
    failing.store(false, Ordering::SeqCst);
    let kept = h.post(path, &request).await;
    assert!(kept.status().is_success(), "保存に失敗したのに印が付いた");
    let other = with_images("また", &[&image], "other");
    error(h.post(path, &other).await, ApiErrorKind::Invalid).await;
}

#[tokio::test]
async fn a_message_to_a_working_session_is_kept_with_its_key_or_not_at_all() {
    let (h, failing) = harness_failing_keys();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    kept_once(&h, &failing, &path, &queue_paths::session(&id)).await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    let sent = h.sent_to(&id);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0] == "一度だけ" && sent[1].starts_with("見て"));
}

#[tokio::test]
async fn a_message_while_draining_is_kept_with_its_key_or_not_at_all() {
    let (h, failing) = harness_failing_keys();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    drain(&h).await;
    let path = format!("/v2/sessions/{id}/messages");
    kept_once(&h, &failing, &path, &queue_paths::session(&id)).await;
}

#[tokio::test]
async fn a_message_to_a_working_dot_is_kept_with_its_key_or_not_at_all() {
    let (h, failing) = harness_failing_keys();
    let first = h.say(MESSAGES, "相談", "w1").await;
    h.owned_state(
        &first.session,
        SessionState::Working,
        SessionRole::Coordinator,
    );
    let queue = queue_paths::coordinator(&CoordinatorId("global".into()));
    kept_once(&h, &failing, MESSAGES, &queue).await;
}

/// 空いている dot にも、版の切り替え中は渡さずにためる。
#[tokio::test]
async fn a_message_to_a_dot_while_draining_is_kept_with_its_key_or_not_at_all() {
    let (h, failing) = harness_failing_keys();
    let first = h.say(MESSAGES, "相談", "w1").await;
    h.dot_turn(&first, 10, "はい", 100);
    drain(&h).await;
    let queue = queue_paths::coordinator(&CoordinatorId("global".into()));
    kept_once(&h, &failing, MESSAGES, &queue).await;
}

/// 鍵のない窓口からの発言も、版の切り替え中は保存先にためる。
#[tokio::test]
async fn a_gateway_message_to_a_dot_while_draining_is_kept() {
    let h = harness();
    let first = h.say(MESSAGES, "相談", "w1").await;
    h.dot_turn(&first, 10, "はい", 100);
    drain(&h).await;
    let app = mcp_router(h.service.clone());
    let arguments = serde_json::json!({ "dot": "global", "text": "今の状況は？" });
    let (is_error, text) = duet_tool(&app, "send_to_dot", arguments).await;
    assert!(!is_error, "{text}");
    let queued = h.coordinator_queue("global").await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(queued[0].ends_with("今の状況は？"));
}

/// 空いた `project-p` の dot に、送らなかった知らせ（作業の判断待ち）を1件数えさせる。
async fn count_a_quiet_notice(h: &Harness, app: &Router) {
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(app, "start_track_session", start).await;
    let worker = SessionId(started["session"].as_str().unwrap().into());
    let first = h
        .say("/v2/coordinators/project-p/messages", "相談", "w1")
        .await;
    h.dot_turn(&first, 10, "はい", 100);
    let mut ask = attention("permission:w1", AttentionKind::Permission);
    ask.session = Some(worker);
    h.emit(vec![DeckEvent::AttentionOpened(ask)]);
}

/// dot への発言に添える「送らなかった知らせ」の数は、保存に失敗しても失わず、送り直したときに1回だけ添える。
#[tokio::test]
async fn a_failed_save_keeps_the_count_of_notices_not_sent_to_the_dot() {
    let store = MemoryStore::default();
    let failing = store.fail_keyed_writes.clone();
    let (h, app) = dot_harness(store).await;
    count_a_quiet_notice(&h, &app).await;
    let path = "/v2/coordinators/project-p/messages";
    drain(&h).await;

    failing.store(true, Ordering::SeqCst);
    let refused = h.post(path, &say("続き", "w2")).await;
    assert!(!refused.status().is_success());
    failing.store(false, Ordering::SeqCst);
    assert!(h.say(path, "続き", "w2").await.outcome.queued);
    let queued = h.coordinator_queue("project-p").await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(queued[0].starts_with("続き\n\n"), "{}", queued[0]);
    assert!(
        queued[0].contains("判断待ち（利用者が答える） 1 件"),
        "{}",
        queued[0]
    );
}

/// 鍵のない窓口からの発言も、順番待ちに保存できなければ、添えた数を戻す（#1566）。
#[tokio::test]
async fn a_failed_gateway_save_keeps_the_count_of_notices_not_sent_to_the_dot() {
    let store = MemoryStore::default();
    let failing = store.fail_queue_writes.clone();
    let (h, app) = dot_harness(store).await;
    count_a_quiet_notice(&h, &app).await;
    drain(&h).await;

    let gateway = mcp_router(h.service.clone());
    let send = async || {
        let arguments = serde_json::json!({ "dot": "project-p", "text": "今の状況は？" });
        duet_tool(&gateway, "send_to_dot", arguments).await
    };
    failing.store(true, Ordering::SeqCst);
    let (is_error, text) = send().await;
    assert!(is_error, "{text}");
    assert!(h.coordinator_queue("project-p").await.is_empty());
    failing.store(false, Ordering::SeqCst);
    let (is_error, text) = send().await;
    assert!(!is_error, "{text}");
    let queued = h.coordinator_queue("project-p").await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(
        queued[0].contains("判断待ち（利用者が答える） 1 件"),
        "{}",
        queued[0]
    );
}

/// 空いている相手へ直接渡した発言は、鍵を保存できなくても結果を返す（もう渡したので、断ると2回になる）。
#[tokio::test]
async fn a_message_already_handed_over_is_accepted_even_if_its_key_is_lost() {
    let (h, failing) = harness_failing_keys();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    failing.store(true, Ordering::SeqCst);
    let path = format!("/v2/sessions/{id}/messages");
    let sent: SendOutcome = read(h.post(&path, &say("すぐ", "d1")).await).await;
    assert!(!sent.queued);
    assert_eq!(h.sent_to(&id), ["すぐ"]);
}

/// 受け付けたあと、応答を返す前に落ちて送り直しても1行のまま。画像に印を置く途中で落ちていれば、残りも置く。
#[tokio::test]
async fn a_message_resent_after_a_restart_stays_one_row() {
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        let h = harness_in_data_dir(dir.path());
        h.service.poll_works().unwrap();
        h
    };
    let h = open();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    let one: AttachmentRef = read(h.raw(upload("a1", "image/png", small_png(1))).await).await;
    let two: AttachmentRef = read(h.raw(upload("a2", "image/png", small_png(2))).await).await;
    let request = with_images("一度だけ", &[&one, &two], "once");
    let first: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(first.queued && !first.duplicate);
    let kept = h.queue(&queue_paths::session(&id)).await;
    drop(h);
    let mark = dir.path().join(format!("attachments/{}.sent", two.id.0));
    std::fs::remove_file(&mark).unwrap();

    let h = open();
    let again: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(again.queued && again.duplicate);
    assert_eq!(h.queue(&queue_paths::session(&id)).await, kept);
    assert!(mark.exists());

    // 取り消した発言の画像には、再送でも印を戻さない。
    let cancel = queue_paths::message(&kept.messages[0].id);
    read::<QueuedMessage>(h.delete(&cancel).await).await;
    assert!(!mark.exists());
    let again: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(again.duplicate && !mark.exists());
}

/// 順番待ちに足してから画像に印を置く前に落ち、送り直しもなかった形にする。
fn forget_mark(h: &Harness, image: &AttachmentRef) -> std::path::PathBuf {
    let mark = h
        .home
        .path()
        .join(format!("attachments/{}.sent", image.id.0));
    std::fs::remove_file(&mark).unwrap();
    mark
}

/// 印を置く前に落ちていても、発言を渡し終えると画像に印が付く（#1566）。届いたか分からないときも付け、渡せずに
/// 残した発言と、取り消した発言には付けない。
#[tokio::test]
async fn a_delivered_message_marks_its_images_even_if_the_mark_was_lost() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let path = format!("/v2/sessions/{id}/messages");
    let queue = queue_paths::session(&id);
    let kept = async |shade: u8, k: &str| {
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        let up = upload(&format!("up-{k}"), "image/png", small_png(shade));
        let image: AttachmentRef = read(h.raw(up).await).await;
        let sent: SendOutcome = read(h.post(&path, &with_images("見て", &[&image], k)).await).await;
        assert!(sent.queued);
        (forget_mark(&h, &image), image)
    };

    let (mark, image) = kept(1, "sent").await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id).len(), 1);
    assert!(mark.exists());
    let other = with_images("また", &[&image], "other");
    error(h.post(&path, &other).await, ApiErrorKind::Invalid).await;

    let (mark, _) = kept(2, "failed").await;
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::Io("試験".into()));
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    let waiting = h.queue(&queue).await.messages;
    assert_eq!(waiting.len(), 1);
    assert!(!mark.exists(), "渡していない");
    read::<QueuedMessage>(h.delete(&queue_paths::message(&waiting[0].id)).await).await;
    assert!(!mark.exists(), "取り消した");

    h.advance(60);
    let (mark, _) = kept(3, "unknown").await;
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert!(h.queue(&queue).await.messages.is_empty());
    assert!(mark.exists(), "届いたかもしれない");
}

/// 統括 bot への発言も同じ。画像の置き場を書いただけの文は、ない画像の印を作らない。
#[tokio::test]
async fn a_message_delivered_to_a_dot_marks_its_images() {
    let h = harness();
    h.service.poll_works().unwrap();
    let first = h.say(MESSAGES, "相談", "w1").await;
    let state = |state| h.owned_state(&first.session, state, SessionRole::Coordinator);
    state(SessionState::Working);
    let image: AttachmentRef = read(h.raw(upload("up", "image/png", small_png(1))).await).await;
    let request = with_images("見て", &[&image], "w2");
    assert!(
        read::<CoordinatorSendOutcome>(h.post(MESSAGES, &request).await)
            .await
            .outcome
            .queued
    );
    let mark = forget_mark(&h, &image);
    let quoted = "［添付した画像（Read で読める）］\n/old/at1-none.png";
    assert!(h.say(MESSAGES, quoted, "w3").await.outcome.queued);
    h.dot_turn(&first, 10, "はい", 100);
    h.service.tick_coordinators();
    assert!(mark.exists());
    state(SessionState::Working);
    h.dot_turn(&first, 10, "はい", 200);
    h.service.tick_coordinators();
    assert!(h.coordinator_queue("global").await.is_empty());
    assert!(!mark.with_file_name("at1-none.sent").exists());
}

/// 枠切れで止まった会話に渡せず、新しい会話に回した発言の画像にも、印が付く。
#[tokio::test]
async fn a_message_moved_to_the_next_account_marks_its_images() {
    let (h, app) = deck(r#"["team", "default"]"#).await;
    let first = started(&h, &app, 1, "opus").await;
    h.runtime.push(in_state(&first, SessionState::Working));
    h.service.pump_runtime();
    let image: AttachmentRef = read(h.raw(upload("up", "image/png", small_png(1))).await).await;
    let path = format!("/v2/sessions/{first}/messages");
    let request = with_images("これを見て", &[&image], "m1");
    let sent: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(sent.queued);
    let mark = forget_mark(&h, &image);
    h.runtime.0.lock().unwrap().no_room = true;
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::Io("試験".into()));
    stop_by_limit(&h, &first, "t1");
    h.emit(vec![in_state(&first, SessionState::Failed)]);
    look(&h);
    look(&h);
    assert!(h.session_queue(&first).await.is_empty());
    assert_eq!(sent_to(&h, &first, "これを見て"), 0);
    let prompt = last_start(&h).prompt.unwrap();
    assert!(prompt.contains("これを見て"), "{prompt}");
    assert!(mark.exists());
}

// ---- 画像の「添えた」印（#1723） ----

async fn uploaded(h: &Harness, k: &str, shade: u8) -> AttachmentRef {
    read(h.raw(upload(k, "image/png", small_png(shade))).await).await
}

fn is_marked(h: &Harness, image: &AttachmentRef) -> bool {
    let mark = format!("attachments/{}.sent", image.id.0);
    h.home.path().join(mark).exists()
}

/// 直接渡した発言が届いたか分からないときも、画像に印が付く。渡していなければ付かない。
async fn image_marked_when_unconfirmed(h: &Harness, path: &str) {
    let image = uploaded(h, "up-direct", 1).await;
    for (failure, kind, marked) in [
        (AgentError::Io("試験".into()), ApiErrorKind::Upstream, false),
        (AgentError::DeliveryUnknown, ApiErrorKind::Internal, true),
    ] {
        let key = format!("direct-{marked}");
        h.runtime.0.lock().unwrap().fail_send = Some(failure);
        let sent = h.post(path, &with_images("見て", &[&image], &key)).await;
        error(sent, kind).await;
        assert_eq!(is_marked(h, &image), marked, "{path}");
    }
}

#[tokio::test]
async fn an_unconfirmed_direct_message_marks_its_images() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    image_marked_when_unconfirmed(&h, &format!("/v2/sessions/{id}/messages")).await;
}

#[tokio::test]
async fn an_unconfirmed_direct_message_to_a_dot_marks_its_images() {
    let h = harness();
    h.service.poll_works().unwrap();
    let first = h.say(MESSAGES, "相談", "w1").await;
    h.dot_turn(&first, 10, "はい", 100);
    image_marked_when_unconfirmed(&h, MESSAGES).await;
}

#[tokio::test]
async fn an_unconfirmed_direct_message_to_a_thread_marks_its_images() {
    let h = harness();
    h.service.poll_works().unwrap();
    let create = CreateTextThreadRequest {
        idempotency_key: key("t1"),
        title: "相談".into(),
        body: "本文".into(),
        author: None,
        anchor: None,
    };
    let created: NewThread = read(h.post("/v2/projects/p/threads", &create).await).await;
    let path = format!("/v2/threads/{}/messages", created.thread.0);
    image_marked_when_unconfirmed(&h, &path).await;
}

/// 印が失われている間に、同じ画像を2つの発言に添えて、順番待ちに並べる。
async fn queued_with_one_image(h: &Harness, id: &SessionId, k: &str, shade: u8) -> AttachmentRef {
    h.owned_state(id, SessionState::Working, SessionRole::Work);
    let image = uploaded(h, &format!("up-{k}"), shade).await;
    let path = format!("/v2/sessions/{id}/messages");
    for n in [1, 2] {
        if n == 2 {
            forget_mark(h, &image);
        }
        let request = with_images(&format!("{n}つ目"), &[&image], &format!("{k}-{n}"));
        assert!(
            read::<SendOutcome>(h.post(&path, &request).await)
                .await
                .queued
        );
    }
    image
}

/// 取り消した発言の画像を、渡した発言か、列に残るほかの発言も使っていれば、印を外さない。
#[tokio::test]
async fn cancelling_a_message_keeps_the_mark_of_an_image_another_message_uses() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let queue = queue_paths::session(&id);
    let cancel_first = async || {
        let first = h.queue(&queue).await.messages.remove(0);
        read::<QueuedMessage>(h.delete(&queue_paths::message(&first.id)).await).await;
    };

    // 片方を渡したあとに、もう片方を取り消す。
    let image = queued_with_one_image(&h, &id, "sent", 1).await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id).len(), 1);
    cancel_first().await;
    assert!(is_marked(&h, &image), "渡した画像の印が外れた");

    // どちらも渡していなければ、最後の1つを取り消したときに外れる。
    let image = queued_with_one_image(&h, &id, "none", 2).await;
    cancel_first().await;
    assert!(is_marked(&h, &image), "列に残る発言の画像の印が外れた");
    cancel_first().await;
    assert!(!is_marked(&h, &image));
}

/// 起こす順番を待つ会話の中断は、ためた発言をまとめて取り消す。渡した発言の画像の印は残す。
#[tokio::test]
async fn dropping_a_queue_keeps_the_mark_of_a_delivered_image() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let sent = queued_with_one_image(&h, &id, "sent", 1).await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    let waiting = queued_with_one_image(&h, &id, "none", 2).await;
    assert_eq!(h.session_queue(&id).await.len(), 3);
    h.owned_state(&id, SessionState::Queued, SessionRole::Work);
    let interrupt = format!("/v2/sessions/{id}/interrupt");
    let request = Request::post(interrupt).body(Body::empty()).unwrap();
    assert!(h.raw(request).await.status().is_success());
    assert!(h.session_queue(&id).await.is_empty());
    assert!(is_marked(&h, &sent), "渡した画像の印が外れた");
    assert!(!is_marked(&h, &waiting));
}

// ---- 今すぐ伝える（#487） ----

fn at_once(text: &str, k: &str) -> SendRequest {
    SendRequest {
        interrupt: true,
        ..say(text, k)
    }
}

impl Harness {
    /// 割り込んで渡した発言。
    fn sent_at_once(&self) -> Vec<String> {
        let calls = self.runtime.calls().into_iter();
        calls
            .filter_map(|call| match call {
                RuntimeCall::SendNow { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }
}

/// 作業中の相手には、順番待ちを追い越して1回だけ渡る。順番待ちの中身は残り、ターンのあとに渡る。
#[tokio::test]
async fn a_message_sent_at_once_overtakes_the_queue_and_leaves_it() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    let waiting: SendOutcome = read(h.post(&path, &say("あとで", "q1")).await).await;
    assert!(waiting.queued);

    let request = at_once("方針を変えて", "n1");
    let sent: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(!sent.queued && sent.turn_id.is_some());
    assert_eq!(h.sent_at_once(), ["方針を変えて"]);
    assert_eq!(h.session_queue(&id).await, ["あとで"]);
    // 同じ鍵の再送は、もう一度割り込まない。
    let again: SendOutcome = read(h.post(&path, &request).await).await;
    assert!(again.duplicate);
    assert_eq!(h.sent_at_once().len(), 1);

    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["あとで"]);
    assert!(h.session_queue(&id).await.is_empty());
}

/// 起きる順番・権限の確認・回答を待つ相手と、版の切り替え中は、ふつうに並べて、並べたと返す。
#[tokio::test]
async fn a_message_sent_at_once_waits_when_it_cannot_overtake() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let path = format!("/v2/sessions/{id}/messages");
    let states = [
        SessionState::Queued,
        SessionState::WaitingPermission,
        SessionState::WaitingInput,
    ];
    for (n, state) in states.into_iter().enumerate() {
        h.owned_state(&id, state, SessionRole::Work);
        let request = at_once("今すぐ", &format!("n{n}"));
        let sent: SendOutcome = read(h.post(&path, &request).await).await;
        assert!(sent.queued, "{state:?}");
    }
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    // 割り込む渡し方のない実装へは、直接渡さない（順番待ちの一覧に出ず、取り消せなくなる）。
    let no_interrupt = |on: bool| {
        let mut state = h.runtime.0.lock().unwrap();
        state.no_interrupt = on.then(|| id.clone()).into_iter().collect();
    };
    no_interrupt(true);
    let sent: SendOutcome = read(h.post(&path, &at_once("今すぐ", "n8")).await).await;
    assert!(sent.queued);
    no_interrupt(false);
    drain(&h).await;
    let sent: SendOutcome = read(h.post(&path, &at_once("今すぐ", "n9")).await).await;
    assert!(sent.queued);
    assert_eq!(h.session_queue(&id).await.len(), 5);
    assert!(h.sent_at_once().is_empty());
}

/// 押すのとターンの終わりが重なり、順番待ちがまだ残っていても、「今すぐ」は先に渡る。
#[tokio::test]
async fn a_message_sent_at_once_goes_first_even_if_the_turn_just_ended() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    read::<SendOutcome>(h.post(&path, &say("あとで", "q1")).await).await;
    // ターンが終わった知らせは、送る要求の中で初めて読まれる。
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    h.runtime.push(DeckEvent::SessionUpdated(idle));
    let sent: SendOutcome = read(h.post(&path, &at_once("今すぐ", "n1")).await).await;
    assert!(!sent.queued);
    assert_eq!(h.sent_at_once(), ["今すぐ"]);
}

/// 届いたか分からなければ、そう返す。順番待ちには足さず、その実行にはもう割り込まない。同じ鍵の再送は、相手が
/// また書けるようになっても渡さず、同じことを返す。
#[tokio::test]
async fn an_unconfirmed_message_sent_at_once_says_so() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    let refused = h.post(&path, &at_once("今すぐ", "n1")).await;
    let refused = error(refused, ApiErrorKind::Internal).await;
    assert_eq!(refused.message, AgentError::DeliveryUnknown.to_string());
    let unknown = Some(deck_api::approval_kinds::DELIVERY_UNKNOWN);
    assert_eq!(refused.approval_kind.as_deref(), unknown);

    h.runtime.0.lock().unwrap().write_unknown.insert(id.clone());
    let again = error(
        h.post(&path, &at_once("今すぐ", "n1")).await,
        ApiErrorKind::Internal,
    )
    .await;
    assert_eq!(again, refused);
    let other = h.post(&path, &at_once("もう一度", "n2")).await;
    let other = error(other, ApiErrorKind::Conflict).await;
    assert_eq!(other.message, AgentError::InputStuck.to_string());

    h.runtime.0.lock().unwrap().write_unknown.clear();
    let again = error(
        h.post(&path, &at_once("今すぐ", "n1")).await,
        ApiErrorKind::Internal,
    )
    .await;
    assert_eq!(again, refused);
    assert!(h.session_queue(&id).await.is_empty());
    assert!(h.sent_at_once().is_empty());
}

/// ふつうの送信も、届いたか分からないまま終わった鍵では、もう一度渡さない。
#[tokio::test]
async fn an_unconfirmed_message_is_not_handed_over_again_with_its_key() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    let path = format!("/v2/sessions/{id}/messages");
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    let first = error(
        h.post(&path, &say("一度", "s1")).await,
        ApiErrorKind::Internal,
    )
    .await;
    let again = error(
        h.post(&path, &say("一度", "s1")).await,
        ApiErrorKind::Internal,
    )
    .await;
    assert_eq!(first, again);
    assert!(h.sent_to(&id).is_empty());
}

/// bot とスレッドの会話では使えない。
#[tokio::test]
async fn only_work_sessions_take_a_message_at_once() {
    let h = harness();
    let refused = h.post(MESSAGES, &at_once("今すぐ", "n1")).await;
    error(refused, ApiErrorKind::Invalid).await;
    let request = at_once("今すぐ", "n2");
    let refused = h.post("/v2/threads/t/messages", &request).await;
    error(refused, ApiErrorKind::Invalid).await;
    assert!(h.sent().is_empty());
}
