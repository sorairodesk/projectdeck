//! #773：bot が送る文の入口（停止・保護の確認、`bot_outbox`、dot への知らせ）。

use crate::common::*;
use crate::dot::{MESSAGES, dot_harness, written};

use deck_agent::AgentError;
use deck_store::{BotMessageState, BotOutboxStore, QueueTarget};

const DOT: &str = "project-p";

fn other_repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "other".into(),
    }
}

/// 利用者が画面から始めた作業のセッション。
async fn by_hand(h: &Harness, work: WorkRef, k: &str) -> SessionId {
    let request = StartSessionRequest {
        target: BindingTarget::Work(work),
        ..start_request(SessionRole::Work, k)
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    started.session.id
}

/// dot が始めた作業 #1 のセッション。
async fn by_dot(h: &Harness, app: &Router) -> SessionId {
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(app, "start_track_session", start).await;
    let id = SessionId(started["session"].as_str().unwrap().into());
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    id
}

fn turn(h: &Harness, id: &SessionId) {
    h.owned_state(id, SessionState::Working, SessionRole::Work);
    h.owned_state(id, SessionState::Idle, SessionRole::Work);
}

async fn user_says(h: &Harness, id: &SessionId, text: &str) -> SendOutcome {
    let path = format!("/v2/sessions/{id}/messages");
    read(h.post(&path, &say(text, text)).await).await
}

/// dot の道具で送る。順番待ちに入ったら `true`。
async fn bot_says(app: &Router, id: &SessionId, text: &str) -> bool {
    let send = serde_json::json!({ "session": id, "text": text });
    written(app, "send_to_session", send).await["queued"] == true
}

/// dot が始めた作業のターンが失敗で終わった知らせを出させる。
fn worker_failed(h: &Harness, id: &SessionId, what: &str) {
    h.emit(vec![DeckEvent::TurnFinished(TurnFinished {
        session: id.clone(),
        turn_id: None,
        is_error: true,
        stop_reason: Some(what.into()),
        duration_ms: 1,
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cost_usd: 0.0,
        },
        models: Vec::new(),
    })]);
}

/// dot に届いた、作業の知らせ。
fn told(h: &Harness) -> Vec<String> {
    let mut sent: Vec<String> = h.sent().into_iter().map(|(_, text)| text).collect();
    sent.retain(|text| text.starts_with("［Deck からの作業の知らせ］"));
    sent
}

/// `session` が動いているまま停止して取り消し、そのリポジトリを保護する。
fn protect(h: &Harness, session: &SessionId) {
    register_sessions(h, Some(session));
    pause_bot(h);
    cancel_bot_pause(h);
}

/// 相手が作業中なら `bot_outbox` で待ち、ターンのあとに、足した順で1つずつ渡る。渡した実行には bot の仕事の
/// 印が付き、利用者の発言では付かない。
#[tokio::test]
async fn bot_and_user_messages_to_a_working_session_go_out_in_the_order_they_were_added() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = by_hand(&h, work_ref(1), "hand").await;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    assert!(user_says(&h, &id, "u1").await.queued);
    assert!(bot_says(&app, &id, "b1").await);
    assert!(user_says(&h, &id, "u2").await.queued);
    assert_eq!(h.session_queue(&id).await, ["u1", "b1", "u2"]);
    assert!(h.sent_to(&id).is_empty(), "ターンの途中では渡さない");

    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["u1"]);
    assert!(h.runtime.0.lock().unwrap().bot_work.is_empty());
    turn(&h, &id);
    assert_eq!(h.sent_to(&id), ["u1", "b1"]);
    assert_eq!(
        h.runtime.0.lock().unwrap().bot_work,
        std::slice::from_ref(&id)
    );
    turn(&h, &id);
    assert_eq!(h.sent_to(&id), ["u1", "b1", "u2"]);
    // 表が空になったあとの bot の発言も、そのあとの利用者の発言より先に渡る。
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    assert!(bot_says(&app, &id, "b2").await);
    assert!(user_says(&h, &id, "u3").await.queued);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    turn(&h, &id);
    assert_eq!(h.sent_to(&id), ["u1", "b1", "u2", "b2", "u3"]);
    // 空いていれば、すぐに渡る。
    turn(&h, &id);
    assert!(!bot_says(&app, &id, "b3").await);
    assert_eq!(h.sent_to(&id).last().unwrap(), "b3");
}

/// 停止中は、利用者の発言だけが渡る。bot の発言は残り、再開後に1回だけ渡る。新しい bot の送信は断る。
#[tokio::test]
async fn the_pause_holds_back_only_the_bots_messages() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = by_hand(&h, work_ref(1), "hand").await;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    assert!(bot_says(&app, &id, "b1").await);
    assert!(user_says(&h, &id, "u1").await.queued);
    pause_bot(&h);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["u1"]);
    turn(&h, &id);
    // 止められた行だけなら、空いている相手にはすぐ渡る。
    assert!(!user_says(&h, &id, "u2").await.queued);
    assert_eq!(h.sent_to(&id), ["u1", "u2"]);
    turn(&h, &id);
    h.service.pump_runtime();
    let send = serde_json::json!({ "session": id, "text": "b2" });
    let (refused, text) = tool(&app, DOT, "send_to_session", send).await;
    assert!(refused && text.contains("bot_pause_fenced"), "{text}");
    assert_eq!(h.session_queue(&id).await, ["b1"]);
    assert_eq!(h.sent_to(&id), ["u1", "u2"]);
    assert!(h.runtime.0.lock().unwrap().bot_work.is_empty());

    resume_bot(&h);
    h.service.tick_coordinators();
    turn(&h, &id);
    assert_eq!(h.sent_to(&id), ["u1", "u2", "b1"]);
    assert!(h.session_queue(&id).await.is_empty());
}

/// ためた bot の発言も、画面から書き直しと取り消しができる。終わったセッションの分は消える。
#[tokio::test]
async fn held_bot_messages_can_be_edited_and_cancelled_and_go_away_with_the_session() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = by_hand(&h, work_ref(1), "hand").await;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    for text in ["b1", "b2", "b3"] {
        assert!(bot_says(&app, &id, text).await);
    }
    let list = h.queue(&queue_paths::session(&id)).await.messages;
    let edit = UpdateQueuedMessageRequest {
        text: "直した".into(),
    };
    let edited: QueuedMessage = read(h.put(&queue_paths::message(&list[0].id), &edit).await).await;
    assert_eq!(edited.text, "直した");
    let gone: QueuedMessage = read(h.delete(&queue_paths::message(&list[1].id)).await).await;
    assert_eq!(gone.text, "b2");
    assert_eq!(h.session_queue(&id).await, ["直した", "b3"]);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert_eq!(h.sent_to(&id), ["直した"]);
    h.owned_state(&id, SessionState::Done, SessionRole::Work);
    h.service.tick_coordinators();
    assert!(h.session_queue(&id).await.is_empty());
    assert_eq!(h.sent_to(&id), ["直した"]);
}

/// 前の版がためた発言は、bot のものかもしれないとして扱う：渡した実行に印が付き、停止中と保護中は渡らず、
/// 後ろの利用者の発言を妨げない。
#[tokio::test]
async fn messages_queued_by_the_previous_version_are_treated_as_if_the_bot_sent_them() {
    let store = MemoryStore::default();
    let old = store.queue_without_origin.clone();
    let (h, app) = dot_harness(store).await;
    let live = by_dot(&h, &app).await;
    let bound = by_hand(&h, work_ref(1), "bound").await;
    // Track だけにつないだセッションと、紐づけのないセッション。
    let track = card_of(&h.state().await, 1).track.id;
    let in_track = by_hand(&h, work_ref(2), "in-track").await;
    let loose = h.start(SessionRole::Work, "loose").await.session.id;
    for binding in h.state().await.bindings {
        if binding.session == in_track || binding.session == loose {
            let request = BindingRequest {
                idempotency_key: key(&format!("unbind-{binding:?}")),
                binding,
            };
            let _: WorkBinding = read(h.post("/v2/bindings/remove", &request).await).await;
        }
    }
    let request = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Track(track),
            session: in_track.clone(),
        },
        idempotency_key: key("bind-track"),
    };
    let _: WorkBinding = read(h.post("/v2/bindings", &request).await).await;

    let sessions = [&bound, &in_track, &loose];
    old.store(true, Ordering::SeqCst);
    for id in sessions {
        h.owned_state(id, SessionState::Working, SessionRole::Work);
        assert!(user_says(&h, id, &format!("{id}-1")).await.queued);
        assert!(user_says(&h, id, &format!("{id}-2")).await.queued);
    }
    old.store(false, Ordering::SeqCst);
    for id in sessions {
        h.owned_state(id, SessionState::Idle, SessionRole::Work);
        assert_eq!(h.sent_to(id), [format!("{id}-1")]);
        h.owned_state(id, SessionState::Working, SessionRole::Work);
    }
    assert_eq!(h.runtime.0.lock().unwrap().bot_work.len(), 3);

    // 1件目のターン中に停止 → 取り消しでリポジトリが保護中 → ターンが終わる。
    protect(&h, &live);
    for id in sessions {
        h.owned_state(id, SessionState::Idle, SessionRole::Work);
        h.service.pump_runtime();
        assert_eq!(h.sent_to(id).len(), 1, "保護中に前の版の発言が渡った");
        assert!(!user_says(&h, id, &format!("{id}-new")).await.queued);
        turn(&h, id);
        assert_eq!(h.sent_to(id)[1..], [format!("{id}-new")]);
        assert_eq!(h.session_queue(id).await, [format!("{id}-2")]);
    }
}

/// 保護中のリポジトリの作業には、ためた分も新しい分も渡らない。ほかのリポジトリの作業には渡る。
#[tokio::test]
async fn a_protected_repository_gets_no_bot_message_and_the_others_do() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let mut third = work_summary(3, Column::Todo);
    third.work.repo = other_repo();
    h.works.lock().unwrap().works.push(third.clone());
    h.service.poll_works().unwrap();
    let live = by_dot(&h, &app).await;
    let held = by_hand(&h, work_ref(2), "held").await;
    let free = by_hand(&h, third.work, "free").await;
    for id in [&held, &free] {
        h.owned_state(id, SessionState::Working, SessionRole::Work);
        assert!(bot_says(&app, id, "b1").await);
    }
    protect(&h, &live);
    for id in [&held, &free] {
        h.owned_state(id, SessionState::Idle, SessionRole::Work);
    }
    assert!(h.sent_to(&held).is_empty());
    assert_eq!(h.sent_to(&free), ["b1"]);
    let send = serde_json::json!({ "session": held, "text": "b2" });
    let (refused, text) = tool(&app, DOT, "send_to_session", send).await;
    assert!(
        refused && text.contains("bot_pause_handoff_scope_held"),
        "{text}"
    );
    turn(&h, &held);
    h.service.tick_coordinators();
    assert!(h.sent_to(&held).is_empty());
    assert_eq!(h.session_queue(&held).await, ["b1"]);

    // 元の実行が残っている間は、所有者でも解除できない。終わっても自動では解除せず、所有者が解除したあとに
    // 1回だけ渡る。
    let refused = resolve_bot_holds(&h).unwrap_err();
    assert!(
        refused.message.contains("bot_pause_manual_hold_required"),
        "{refused:?}"
    );
    register_sessions(&h, None);
    h.service.bot_drive().unwrap();
    h.service.tick_coordinators();
    assert!(h.sent_to(&held).is_empty(), "自動で解除した");
    resolve_bot_holds(&h).unwrap();
    assert!(h.service.bot_status().unwrap().exclusions.is_empty());
    turn(&h, &held);
    h.service.tick_coordinators();
    assert_eq!(h.sent_to(&held), ["b1"]);
}

/// 保護中のリポジトリの作業は、dot からも自動でも始まらない。利用者の開始は妨げない。
#[tokio::test]
async fn no_bot_run_starts_in_a_protected_repository() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let live = by_dot(&h, &app).await;
    let state = h.state().await;
    protect(&h, &live);
    let before = h.launched().len();
    let start = serde_json::json!({ "track": card_of(&state, 2).track.id, "prompt": "実装して" });
    let (refused, text) = tool(&app, DOT, "start_track_session", start).await;
    assert!(
        refused && text.contains("bot_pause_handoff_scope_held"),
        "{text}"
    );
    assert_eq!(h.launched().len(), before);
    // 自動の開始も始めず、失敗とも記録しない（解けたあとの回に見直す）。
    second_track_may_start(&h).await;
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.launched().len(), before);
    let auto = card_of(&h.state().await, 2).track.auto_start.unwrap();
    assert_eq!(auto.started, None);
    by_hand(&h, work_ref(2), "hand").await;
    assert_eq!(h.launched().len(), before + 1);
}

/// 渡す直前の印を書けなければ渡さない。渡したあとに行を消せなくても、届いたか分からなくても、渡し直さず、
/// 後ろの発言は渡る。
#[tokio::test]
async fn a_bot_message_is_never_delivered_twice() {
    let store = MemoryStore::default();
    let (marks, removes) = (
        store.fail_bot_outbox_marks.clone(),
        store.fail_bot_outbox_removes.clone(),
    );
    let (h, app) = dot_harness(store).await;
    let id = by_hand(&h, work_ref(1), "hand").await;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    for text in ["b1", "b2", "b3"] {
        assert!(bot_says(&app, &id, text).await);
    }
    marks.store(true, Ordering::SeqCst);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    assert!(h.sent_to(&id).is_empty(), "印を書けないのに渡した");
    marks.store(false, Ordering::SeqCst);
    h.clock.0.fetch_add(60, Ordering::SeqCst);

    removes.store(true, Ordering::SeqCst);
    h.service.tick_coordinators();
    turn(&h, &id);
    assert_eq!(h.sent_to(&id), ["b1", "b2"], "消せなくても1回だけ");
    removes.store(false, Ordering::SeqCst);

    // 時間切れ（届いたか分からない）は渡し直さない。
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    turn(&h, &id);
    h.clock.0.fetch_add(60, Ordering::SeqCst);
    turn(&h, &id);
    assert_eq!(h.sent_to(&id), ["b1", "b2"]);
    // 記録だけの行は、画面にも、すぐ送れるかの判断にも出ない。
    assert!(h.session_queue(&id).await.is_empty());
    assert!(!user_says(&h, &id, "u1").await.queued);
    assert_eq!(h.sent_to(&id), ["b1", "b2", "u1"]);
}

/// 枠が空いていなければ、bot の発言は `ProcessPool` に入れずに待つ。
#[tokio::test]
async fn a_bot_message_waits_in_the_outbox_when_there_is_no_room() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = by_hand(&h, work_ref(1), "hand").await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    h.runtime.0.lock().unwrap().no_room = true;
    assert!(bot_says(&app, &id, "b1").await);
    h.service.pump_runtime();
    assert!(h.sent_to(&id).is_empty());
    h.runtime.0.lock().unwrap().no_room = false;
    turn(&h, &id);
    assert_eq!(h.sent_to(&id), ["b1"]);
}

/// 停止中に時間をあけて出た dot への知らせは、再開後に、直後に出た分と一緒に、出た順で1通にまとめて届く。
/// 利用者の dot への発言は、知らせがたまっていてもいなくても、停止中は同じに断る。
#[tokio::test]
async fn notices_to_the_dot_during_a_pause_arrive_as_one_message_after_the_resume() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let worker = by_dot(&h, &app).await;
    pause_bot(&h);
    let path = format!("/v2/coordinators/{DOT}/messages");
    let refused = error(
        h.post(&path, &say("相談", "s1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(refused.message.contains("bot_pause_fenced"));
    for what in ["n1", "n2", "n3"] {
        worker_failed(&h, &worker, what);
        h.clock.0.fetch_add(10, Ordering::SeqCst);
        h.service.tick_coordinators();
    }
    assert!(told(&h).is_empty());
    assert_eq!(h.coordinator_queue(DOT).await.len(), 3);
    let refused = error(
        h.post(&path, &say("相談", "s2")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(refused.message.contains("bot_pause_fenced"));

    resume_bot(&h);
    worker_failed(&h, &worker, "n4");
    h.service.tick_coordinators();
    let told = told(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    let places: Vec<usize> = ["n1", "n2", "n3", "n4"]
        .iter()
        .map(|what| told[0].find(what).unwrap())
        .collect();
    assert!(places.is_sorted(), "{}", told[0]);
    assert!(told[0].contains("知らせ 4 件"), "{}", told[0]);
    assert!(h.coordinator_queue(DOT).await.is_empty());
}

/// 保存先に移した Todo の知らせが残っている間は、催促の時刻が来ても、同じ知らせを重ねて出さない。
#[tokio::test]
async fn a_todo_notice_kept_during_a_pause_is_not_doubled() {
    const HEAD: &str = "［Deck からの Todo の知らせ］";
    let (h, app) = dot_harness(MemoryStore::default()).await;
    // dot を起こしておく（会話がないと、枠を待たずに起こす指示になる）。
    let worker = by_dot(&h, &app).await;
    worker_failed(&h, &worker, "n1");
    let dot = h.dot(DOT).await.coordinator.session.unwrap();
    h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
    h.runtime.0.lock().unwrap().no_room = true;
    h.service.notify_todo_tracks().unwrap();
    pause_bot(&h);
    h.service.tick_coordinators();
    let kept = h.coordinator_queue(DOT).await;
    assert!(kept.len() == 1 && kept[0].starts_with(HEAD), "{kept:?}");
    resume_bot(&h);
    h.advance(7 * 60 * 60);
    h.service.notify_todo_tracks().unwrap();
    h.runtime.0.lock().unwrap().no_room = false;
    h.service.tick_coordinators();
    let sent = h.sent();
    let count: usize = sent
        .iter()
        .map(|(_, text)| text.matches(HEAD).count())
        .sum();
    assert_eq!(count, 1, "{sent:?}");
}

/// 同じ dot への知らせでも、保護中のリポジトリの分だけが残り、解けたあとに届く。
#[tokio::test]
async fn only_notices_about_a_protected_repository_stay_behind() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let mut third = work_summary(3, Column::Todo);
    third.work.repo = other_repo();
    h.works.lock().unwrap().works.push(third.clone());
    h.service.poll_works().unwrap();
    let live = by_dot(&h, &app).await;
    let free = by_hand(&h, third.work, "free").await;
    h.owned_state(&free, SessionState::Idle, SessionRole::Work);
    // 送ると dot の受け持ちになる。
    assert!(!bot_says(&app, &free, "見て").await);
    protect(&h, &live);
    worker_failed(&h, &live, "held-notice");
    worker_failed(&h, &free, "free-notice");
    h.service.tick_coordinators();
    let first = told(&h);
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].contains("free-notice") && !first[0].contains("held-notice"));
    // dot のターンが終わったことにしても、保護中の知らせだけでは起こさず、消えもしない。
    let dot = h.dot(DOT).await.coordinator.session.unwrap();
    h.owned_state(&dot, SessionState::Working, SessionRole::Coordinator);
    h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
    h.service.tick_coordinators();
    assert_eq!(told(&h).len(), 1);
    // 止めると、残っていた知らせは保存先に移る。
    pause_bot(&h);
    h.service.tick_coordinators();
    let kept = h.coordinator_queue(DOT).await;
    assert!(
        kept.len() == 1 && kept[0].contains("held-notice"),
        "{kept:?}"
    );
}

/// 届いたか分からない知らせは送り直さず、渡していないと分かるものは残して送り直す。
#[tokio::test]
async fn a_notice_that_may_have_arrived_is_not_sent_again() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let worker = by_dot(&h, &app).await;
    // 渡していない：残る。
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::InputStuck);
    worker_failed(&h, &worker, "n1");
    assert!(told(&h).is_empty());
    h.service.tick_coordinators();
    assert_eq!(told(&h).len(), 1);
    // 分からない：外す。停止と再開を挟んでも送らない。
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    let dot = h.dot(DOT).await.coordinator.session.unwrap();
    h.owned_state(&dot, SessionState::Working, SessionRole::Coordinator);
    h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
    worker_failed(&h, &worker, "n2");
    pause_bot(&h);
    h.service.tick_coordinators();
    assert!(h.coordinator_queue(DOT).await.is_empty());
    resume_bot(&h);
    h.service.tick_coordinators();
    assert!(told(&h).iter().all(|text| !text.contains("n2")));
}

fn location(dir: &tempfile::TempDir) -> StoreLocation {
    StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    }
}

/// 停止済みのまま（ドレインに入らずに）切り替えても、動いているまま切り替えても、dot への知らせは残り、次の
/// 版が1回だけ渡す。
#[tokio::test]
async fn notices_survive_a_switch_without_a_drain() {
    let dir = tempfile::tempdir().unwrap();
    let dots = dir.path().join("dots");
    let open = || {
        harness_built(
            SqliteStore::open(location(&dir)).unwrap(),
            Some(dots.clone()),
            true,
            None,
        )
    };
    let worker = {
        let (h, app) = dot_harness(SqliteStore::open(location(&dir)).unwrap()).await;
        let worker = by_dot(&h, &app).await;
        // 動いているが、dot は枠が空かなくて受け取れない。
        h.runtime.0.lock().unwrap().no_room = true;
        worker_failed(&h, &worker, "before");
        assert_eq!(h.coordinator_queue(DOT).await.len(), 0, "メモリにある");
        h.service.shutdown();
        worker
    };
    {
        let h = open();
        assert_eq!(h.coordinator_queue(DOT).await.len(), 1);
        assert!(told(&h).is_empty());
        pause_bot(&h);
        h.service.bot_drive().unwrap();
        h.service.shutdown();
    }
    let h = open();
    assert!(told(&h).is_empty());
    h.service.tick_coordinators();
    assert!(told(&h).is_empty(), "停止中に渡した");
    resume_bot(&h);
    h.service.tick_coordinators();
    h.service.tick_coordinators();
    let told = told(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("before") && told[0].contains(&worker.0));
}

/// 前の実行のものになったセッションにためた bot の発言は、停止中は起こさず、再開後に、bot の仕事として同じ会話を
/// 起こし直してから1回渡る。
#[tokio::test]
async fn a_bot_message_to_a_session_of_the_previous_run_revives_it_as_bot_work() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let folder = tempfile::tempdir().unwrap();
    let id = by_hand(&h, work_ref(1), "hand").await;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    assert!(bot_says(&app, &id, "b1").await);
    h.runtime.0.lock().unwrap().fake.close(&id).unwrap();
    let mut old = session(&id.0, SessionState::Unknown);
    old.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    old.role = Some(SessionRole::Work);
    old.cwd = Some(folder.path().display().to_string());
    pause_bot(&h);
    let before = h.launched().len();
    h.emit(vec![DeckEvent::SessionUpdated(old)]);
    h.service.tick_coordinators();
    assert_eq!(h.launched().len(), before, "停止中に起こした");

    resume_bot(&h);
    h.service.tick_coordinators();
    h.service.tick_coordinators();
    let launched = h.launched();
    assert_eq!(launched.len(), before + 1);
    let revived = launched.last().unwrap();
    assert_eq!(revived.start, StartFrom::Resume(id.clone()));
    assert_eq!(revived.started_by, deck_agent::StartedBy::Bot);
    assert_eq!(h.sent_to(&id), ["b1"]);
    assert_eq!(
        h.runtime.0.lock().unwrap().bot_work,
        std::slice::from_ref(&id)
    );
}

/// 切り替え（ドレイン）の間にためた bot の発言と dot への知らせは、次の版が1回だけ渡す。渡している途中で落ちた
/// 発言は、渡したか分からないので渡し直さない。
#[tokio::test]
async fn a_restart_delivers_what_was_waiting_and_not_what_was_being_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let dots = dir.path().join("dots");
    let (id, worker) = {
        let (h, app) = dot_harness(SqliteStore::open(location(&dir)).unwrap()).await;
        let worker = by_dot(&h, &app).await;
        let id = by_hand(&h, work_ref(2), "hand").await;
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        assert!(bot_says(&app, &id, "b1").await);
        assert!(bot_says(&app, &id, "b2").await);
        let _: serde_json::Value = read(
            h.post(
                deck_service::DRAIN_PATH,
                &serde_json::json!({ "secs": 600 }),
            )
            .await,
        )
        .await;
        h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        worker_failed(&h, &worker, "n1");
        h.service.tick_coordinators();
        assert_eq!(h.coordinator_queue(DOT).await.len(), 1);
        assert_eq!(h.session_queue(&id).await, ["b1", "b2"]);
        assert!(h.sent_to(&id).is_empty() && told(&h).is_empty());
        h.service.shutdown();
        (id, worker)
    };
    let mut store = SqliteStore::open(location(&dir)).unwrap();
    let rows = store
        .bot_messages_for(&QueueTarget::Session(id.clone()))
        .unwrap();
    store
        .mark_bot_messages(
            std::slice::from_ref(&rows[0].message.id),
            BotMessageState::Sending,
        )
        .unwrap();
    drop(store);

    let h = harness_built(
        SqliteStore::open(location(&dir)).unwrap(),
        Some(dots),
        true,
        None,
    );
    assert_eq!(h.session_queue(&id).await, ["b2"]);
    h.service.tick_coordinators();
    turn(&h, &id);
    h.service.tick_coordinators();
    // 偽の実行環境は番号を1から振り直すので、dot のセッションの分を除いて見る。
    let told = told(&h);
    let mut sent = h.sent_to(&id);
    sent.retain(|text| !told.contains(text));
    assert_eq!(sent, ["b2"]);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("n1") && told[0].contains(&worker.0));
    h.service.shutdown();
    drop(h);
    let store = SqliteStore::open(location(&dir)).unwrap();
    let left: Vec<_> = store.bot_messages().unwrap();
    let left: Vec<_> = left.iter().map(|b| (&b.message.id, b.state)).collect();
    assert_eq!(left, [(&rows[0].message.id, BotMessageState::Unknown)]);
}

fn one_slot() -> Harness {
    let h = harness_with_limits(
        MemoryStore::default(),
        None,
        true,
        Some(PoolLimits {
            max_live_processes: Some(1),
            idle_stop_secs: None,
        }),
        Devices::none(),
        GhAccounts::default(),
        DefaultModels::default(),
    );
    h.service.poll_works().unwrap();
    h
}

/// Track #2 を、前の Track #1 が終わったら自動で始めるようにし（起動元は bot）、#1 を終わらせる。
async fn second_track_may_start(h: &Harness) {
    let state = h.state().await;
    let (one, two) = (card_of(&state, 1).track.id, card_of(&state, 2).track.id);
    adopt(h, &one.0, "a1").await;
    adopt(h, &two.0, "a2").await;
    let after = SetTrackAfterRequest {
        after: vec![one.clone()],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{two}/after"), &after).await).await;
    let link = link_request(TrackItem::Pr(item(7)), "link");
    let _: Track = read(h.post(&format!("/v2/tracks/{one}/links"), &link).await).await;
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
}

/// 枠が満杯で順番待ちの bot の作業は、停止中は起きず、項目も残らず停止済みになる。再開後に、最初の発言が1回だけ
/// 届く。
#[tokio::test]
async fn a_queued_bot_run_starts_with_its_first_message_once_after_the_resume() {
    let h = one_slot();
    let first = by_hand(&h, work_ref(1), "first").await;
    let path = format!("/v2/sessions/{first}/messages");
    let _: SendOutcome = read(h.post(&path, &say("長い作業", "u1")).await).await;
    second_track_may_start(&h).await;
    h.service.start_ready_tracks().unwrap();
    let queued = card_of(&h.state().await, 2).track.auto_start.unwrap();
    let queued = queued.started.unwrap().session.unwrap();
    assert_eq!(h.launched().len(), 1, "枠が空くまで起こさない");

    pause_bot(&h);
    h.service.bot_drive().unwrap();
    let status = h.service.bot_status().unwrap();
    assert_eq!(status.phase, BotPhase::Paused, "{:?}", status.unresolved);
    // 枠が空いても起きない。
    h.owned_state(&first, SessionState::Idle, SessionRole::Work);
    h.clock.0.fetch_add(5, Ordering::SeqCst);
    h.service.pump_runtime();
    h.service.pump_runtime();
    assert_eq!(h.launched().len(), 1);
    assert!(h.sent_to(&queued).is_empty());

    resume_bot(&h);
    h.service.pump_runtime();
    h.service.pump_runtime();
    assert_eq!(h.launched().len(), 2);
    let sent = h.sent_to(&queued);
    assert_eq!(sent.len(), 1, "{sent:?}");
}

/// 枠が数秒で空くときも、bot の発言は `ProcessPool` の順番待ちに入れず、`bot_outbox` で待つ（#877）。
#[tokio::test]
async fn a_bot_message_stays_in_the_outbox_until_the_idle_chat_has_settled() {
    let h = one_slot();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "auto").await;
    let app = mcp_router(h.service.clone());
    let id = by_hand(&h, work_ref(1), "first").await;
    turn(&h, &id);
    h.clock.0.fetch_add(60, Ordering::SeqCst);
    // 枠を譲らせて、`id` を止めておく。
    let other = by_hand(&h, work_ref(2), "second").await;
    turn(&h, &other);

    h.clock.0.fetch_add(1, Ordering::SeqCst);
    assert!(bot_says(&app, &id, "b1").await);
    h.service.pump_runtime();
    assert_eq!(h.session_queue(&id).await.len(), 1);
    let session = |state: StateSnapshot| state.sessions.into_iter().find(|s| s.id == id);
    let state = session(h.state().await).unwrap().state;
    assert_eq!(
        state,
        SessionState::Idle,
        "`ProcessPool` の順番待ちに入った"
    );
    assert_eq!(h.launched().len(), 2);

    h.clock.0.fetch_add(4, Ordering::SeqCst);
    h.service.tick_coordinators();
    h.service.pump_runtime();
    assert_eq!(h.sent_to(&id), ["b1"]);
    assert!(h.session_queue(&id).await.is_empty());
}

/// 前の起動の会話（この起動のプールは知らない）。
fn of_the_last_run(h: &Harness, id: &str) -> SessionId {
    let mut old = session(id, SessionState::Unknown);
    old.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    old.role = Some(SessionRole::Work);
    old.cwd = Some(std::env::temp_dir().display().to_string());
    let id = old.id.clone();
    h.emit(vec![
        DeckEvent::SessionUpdated(old),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Work(work_ref(1)),
            session: id.clone(),
        }),
    ]);
    id
}

/// 前の起動の会話へたまった bot の発言は、並んだ順に、順番が来て起きたその回に渡る（起きたばかりの会話は、渡す前に
/// 枠を譲らない。#877）。
#[tokio::test]
async fn bot_messages_to_chats_of_the_last_run_go_out_in_the_order_they_queued() {
    let h = one_slot();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "auto").await;
    let app = mcp_router(h.service.clone());
    let first = by_hand(&h, work_ref(1), "first").await;
    h.owned_state(&first, SessionState::Working, SessionRole::Work);
    let old = ["o1", "o2", "o3"].map(|id| of_the_last_run(&h, id));
    for id in &old {
        assert!(bot_says(&app, id, "b").await);
        h.service.tick_coordinators();
    }
    turn(&h, &first);
    let mut order: Vec<SessionId> = Vec::new();
    for _ in 0..40 {
        h.clock.0.fetch_add(1, Ordering::SeqCst);
        h.service.tick_coordinators();
        h.service.pump_runtime();
        for id in &old {
            if !order.contains(id) && h.sent_to(id) == ["b"] {
                order.push(id.clone());
                turn(&h, id);
            }
        }
    }
    assert_eq!(order, old);
    assert_eq!(h.launched().len(), 4, "渡す前に止めて、起こし直した");
}

/// 前の起動の会話は、発言なしで起こし直して順番を待つ。発言は保存先に残るが、置き忘れの裏の作業が枠を使い続けて
/// いれば、ほかの順番待ちと同じく5分ほどで場所を空ける（#877）。
#[tokio::test]
async fn a_message_to_a_chat_of_the_last_run_is_not_held_back_by_leftover_work() {
    let h = one_slot();
    let old = of_the_last_run(&h, "old");
    let server = by_hand(&h, work_ref(2), "server").await;
    turn(&h, &server);
    h.runtime.0.lock().unwrap().background = vec![server.clone()];
    h.clock.0.fetch_add(3600, Ordering::SeqCst);
    let path = format!("/v2/sessions/{old}/messages");
    let _: SendOutcome = read(h.post(&path, &say("続き", "u1")).await).await;
    assert_eq!(h.session_queue(&old).await.len(), 1);
    let minutes = (0..10)
        .position(|_| {
            h.clock.0.fetch_add(60, Ordering::SeqCst);
            h.service.tick_coordinators();
            h.service.pump_runtime();
            h.sent_to(&old) == ["続き"]
        })
        .expect("届かない");
    assert!((4..7).contains(&minutes), "{minutes}");
}

/// 止めてある会話への bot の発言も、置き忘れの裏の作業が枠を使い続けていれば、5分ほどで場所を空けて渡る。
#[tokio::test]
async fn a_bot_message_to_a_parked_chat_is_not_held_back_by_leftover_work() {
    let h = one_slot();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "auto").await;
    let app = mcp_router(h.service.clone());
    let id = by_hand(&h, work_ref(1), "first").await;
    turn(&h, &id);
    h.clock.0.fetch_add(60, Ordering::SeqCst);
    let server = by_hand(&h, work_ref(2), "server").await;
    turn(&h, &server);
    h.runtime.0.lock().unwrap().background = vec![server];
    h.clock.0.fetch_add(3600, Ordering::SeqCst);
    assert!(bot_says(&app, &id, "b1").await);
    let minutes = (0..10)
        .position(|_| {
            h.clock.0.fetch_add(60, Ordering::SeqCst);
            h.service.tick_coordinators();
            h.service.pump_runtime();
            h.sent_to(&id) == ["b1"]
        })
        .expect("届かない");
    assert!((4..7).contains(&minutes), "{minutes}");
}

/// 保護中の bot の指示を持って待つ会話に利用者が発言を足しても、起こせないので、ほかの会話の裏の作業を止めない。
#[tokio::test]
async fn a_chat_that_may_not_start_does_not_cost_another_its_background_work() {
    let h = one_slot();
    let first = by_hand(&h, work_ref(1), "first").await;
    second_track_may_start(&h).await;
    h.service.start_ready_tracks().unwrap();
    let queued = card_of(&h.state().await, 2).track.auto_start.unwrap();
    let queued = queued.started.unwrap().session.unwrap();
    turn(&h, &first);
    h.runtime.0.lock().unwrap().background = vec![first.clone()];
    protect(&h, &queued);
    let path = format!("/v2/sessions/{queued}/messages");
    let _: SendOutcome = read(h.post(&path, &say("足す", "u1")).await).await;
    h.clock.0.fetch_add(3600, Ordering::SeqCst);
    for _ in 0..10 {
        h.clock.0.fetch_add(60, Ordering::SeqCst);
        h.service.tick_coordinators();
        h.service.pump_runtime();
    }
    let closed = RuntimeCall::Close(first);
    assert!(!h.runtime.calls().contains(&closed));
    assert_eq!(h.launched().len(), 1);
}

/// 起動した直後の利用者の相談は、止められた知らせに妨げられない（dot 宛ての待ちは、渡せるものだけを数える）。
#[tokio::test]
async fn a_user_message_to_the_dot_is_not_queued_behind_notices_that_cannot_go() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let live = by_dot(&h, &app).await;
    let _ = h.say(MESSAGES, "全体に相談", "g1").await;
    let path = format!("/v2/coordinators/{DOT}/messages");
    let first = h.say(&path, "相談", "p1").await;
    h.dot_turn(&first, 10, "はい", 100);
    protect(&h, &live);
    worker_failed(&h, &live, "held");
    pause_bot(&h);
    h.service.tick_coordinators();
    assert_eq!(h.coordinator_queue(DOT).await.len(), 1);
    resume_bot(&h);
    let second = h.say(&path, "続き", "p2").await;
    assert!(!second.outcome.queued);
}

/// 全体の流れの、届いたか分からない発言の知らせ。
async fn unconfirmed(h: &Harness) -> Vec<TimelineEntry> {
    let page: TimelinePage = read(h.get("/v2/timeline?limit=50").await).await;
    let mut entries = page.entries;
    entries.retain(|entry| entry.summary.contains("届いたか分からない"));
    entries
}

/// 順番待ちから渡した利用者の発言が届いたか分からなければ、渡し直さず、全体の流れで利用者に知らせる（#773）。
#[tokio::test]
async fn a_queued_user_message_that_may_not_have_arrived_is_told_and_never_resent() {
    let (h, _app) = dot_harness(MemoryStore::default()).await;
    let id = by_hand(&h, work_ref(1), "hand").await;
    h.runtime.0.lock().unwrap().keep_unknown = true;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    assert!(user_says(&h, &id, "続きを\nお願い").await.queued);
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    let told = unconfirmed(&h).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].session.as_ref(), Some(&id));
    assert!(told[0].summary.contains("「続きを お願い」"), "{told:?}");
    for _ in 0..3 {
        h.clock.0.fetch_add(60, Ordering::SeqCst);
        turn(&h, &id);
    }
    assert!(h.sent_to(&id).is_empty(), "渡し直した");
    assert!(h.session_queue(&id).await.is_empty());
    assert_eq!(unconfirmed(&h).await.len(), 1);
}

/// 統括 dot 宛ての利用者の発言も同じ。前に届いたか分からない実行には渡さず、順番待ちに残す。
#[tokio::test]
async fn a_queued_user_message_to_the_dot_that_may_not_have_arrived_is_never_resent() {
    let (h, _app) = dot_harness(MemoryStore::default()).await;
    let path = format!("/v2/coordinators/{DOT}/messages");
    let first = h.say(&path, "相談", "p1").await;
    h.owned_state(
        &first.session,
        SessionState::Working,
        SessionRole::Coordinator,
    );
    let second = h.say(&path, "続き", "p2").await;
    let third = h.say(&path, "その次", "p3").await;
    assert!(second.outcome.queued && third.outcome.queued);
    {
        let mut runtime = h.runtime.0.lock().unwrap();
        runtime.keep_unknown = true;
        runtime.fail_send = Some(AgentError::DeliveryUnknown);
    }
    h.dot_turn(&first, 10, "はい", 100);
    let told = unconfirmed(&h).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].summary.contains("「続き」"), "{told:?}");
    let sent = h.sent_to(&first.session).len();
    for _ in 0..3 {
        h.clock.0.fetch_add(60, Ordering::SeqCst);
        h.service.tick_coordinators();
        h.service.pump_runtime();
    }
    assert_eq!(h.sent_to(&first.session).len(), sent, "渡し直した");
    assert_eq!(h.coordinator_queue(DOT).await, ["その次"]);
}

/// 枠を待っている間に bot を長く止めても、再開したとたんに、ほかの会話の裏の作業を止めない（#1722）。
#[tokio::test]
async fn a_pause_does_not_count_as_waiting_for_room() {
    for paused in [false, true] {
        let h = one_slot();
        let old = of_the_last_run(&h, "old");
        let server = by_hand(&h, work_ref(2), "server").await;
        turn(&h, &server);
        h.runtime.0.lock().unwrap().background = vec![server.clone()];
        h.clock.0.fetch_add(3600, Ordering::SeqCst);
        let path = format!("/v2/sessions/{old}/messages");
        let _: SendOutcome = read(h.post(&path, &say("続き", "u1")).await).await;
        let round = |secs| {
            h.clock.0.fetch_add(secs, Ordering::SeqCst);
            h.service.tick_coordinators();
            h.service.pump_runtime();
        };
        round(10);
        if paused {
            pause_bot(&h);
            (0..20).for_each(|_| round(60));
            resume_bot(&h);
        }
        round(10);
        round(10);
        let closed = RuntimeCall::Close(server);
        assert!(!h.runtime.calls().contains(&closed), "停止: {paused}");
    }
}

/// 枠を待っている bot の開始を利用者が中断したら、会話を終わらせて bot に1回知らせる。あとで指示のないまま起きて、
/// だれも進めない Track が残らない（#1722）。
#[tokio::test]
async fn an_interrupted_start_ends_and_the_bot_is_told() {
    let h = one_slot();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let first = by_hand(&h, work_ref(1), "first").await;
    user_says(&h, &first, "長い作業").await;
    second_track_may_start(&h).await;
    h.service.start_ready_tracks().unwrap();
    let queued = card_of(&h.state().await, 2).track.auto_start.unwrap();
    let queued = queued.started.unwrap().session.unwrap();
    h.trick_titles();
    let act = format!("/v2/sessions/{queued}/interrupt");
    let done: SessionResponse = read(h.post(&act, &serde_json::json!({})).await).await;
    assert_eq!(done.session.state, SessionState::Done);
    turn(&h, &first);
    for _ in 0..5 {
        h.clock.0.fetch_add(60, Ordering::SeqCst);
        h.service.tick_coordinators();
        h.service.start_ready_tracks().unwrap();
        h.service.pump_runtime();
    }
    let works = |spec: &LaunchSpec| spec.role == SessionRole::Work;
    assert_eq!(h.launched().into_iter().filter(works).count(), 1);
    assert!(h.sent_to(&queued).is_empty());
    let told = crate::limit_move::told(&h, "一度も動いていないので、会話を終わらせました");
    assert_eq!(told, 1);
    h.assert_told_titles_inside("一度も動いていないので、会話を終わらせました");
}
