//! 外したときに残っていた、作業の続きと判断待ち（#419）。外さなければ起きることも、同じ試験で見る。

use std::ops::Deref;

use deck_agent::{LimitSignal, PauseKind, PauseStop, PauseView, RateLimitKind};

use super::*;
use crate::dot::{dot_harness, new_project_dot_harness, set_up_dot, written};
use crate::limit_move;
use crate::overlap_watch::pair_asked;
use crate::overnight::night_until;
use crate::track_attempts;

/// 企画 `p` を画面から足した形の Deck。
struct Added {
    h: Harness,
    _dir: tempfile::TempDir,
}

impl Deref for Added {
    type Target = Harness;

    fn deref(&self) -> &Harness {
        &self.h
    }
}

fn added(h: Harness) -> Added {
    // 始まったばかりの会話は、動いているものとして数えられる。
    h.advance(120);
    let dir = tempfile::tempdir().unwrap();
    register_p(&h, dir.path());
    Added { h, _dir: dir }
}

fn add_back(h: &Harness) {
    let request = AddProjectRequest {
        id: id("p"),
        name: "P".into(),
        repo: "o/r".into(),
        expected_login: "Deck".into(),
        clone: false,
        base: None,
    };
    h.service.add_project(request).unwrap();
}

pub(super) fn turn_finished(session: &SessionId, is_error: bool, reason: &str) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: session.clone(),
        turn_id: None,
        is_error,
        stop_reason: Some(reason.into()),
        duration_ms: 1,
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cost_usd: 0.0,
        },
        models: Vec::new(),
    })
}

fn choose(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    })
}

/// 夜にして、Deck に判断待ちを見回らせる。
fn a_night_passes(h: &Harness) {
    night_until(h, h.clock.0.load(Ordering::SeqCst) + 8 * 3600);
    h.advance(60);
    h.service.tick_coordinators();
    h.service.tick_coordinators();
}

/// 版の切り替えで止めて、bot の停止中なので続きを待っている作業は、外すと、再開しても続けない。
#[tokio::test]
async fn work_paused_for_an_update_is_not_continued() {
    for remove in [false, true] {
        let h = harness();
        let work = h.start(SessionRole::Work, "w").await.session.id;
        let view = |view| {
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.fake.views.insert(work.clone(), view);
        };
        let running = PauseView {
            in_turn: true,
            ..PauseView::default()
        };
        view(running);
        h.owned_state(&work, SessionState::Working, SessionRole::Work);
        h.service.start_drain(600, true).unwrap();
        let ended = PauseView {
            turn_ended: Some(at(T0)),
            ..PauseView::default()
        };
        view(ended);
        let stop = PauseStop {
            session: work.clone(),
            at: at(T0),
            kind: PauseKind::Turn,
            tools: Vec::new(),
            agents: Vec::new(),
            own_turn: false,
            stopped_by_other: false,
        };
        h.runtime.0.lock().unwrap().fake.pending_stops.push(stop);
        h.runtime.push(turn_finished(&work, false, "interrupted"));
        h.owned_state(&work, SessionState::Interrupted, SessionRole::Work);
        {
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.fake.owned.clear();
            runtime.fake.parked = vec![work.clone()];
        }
        pause_bot(&h);
        h.service.stop_drain().unwrap();
        h.service.tick_coordinators();
        assert_eq!(h.sent_to(&work), Vec::<String>::new());

        let h = added(h);
        if remove {
            remove_p(&h);
        }
        resume_bot(&h);
        for _ in 0..3 {
            h.service.tick_coordinators();
            h.service.pump_runtime();
        }
        assert_eq!(h.sent_to(&work).len(), usize::from(!remove));
    }
}

/// 作業へ送って順番を待っていた bot の発言は、外すと取り消す（外す前から「使わない」でも）。利用者の発言は残って
/// 渡る。
#[tokio::test]
async fn messages_waiting_for_the_work_are_only_the_users() {
    for (unused, remove) in [(false, false), (false, true), (true, true)] {
        let (h, bot) = dot_harness(MemoryStore::default()).await;
        let work = h.start(SessionRole::Work, "w").await.session.id;
        h.owned_state(&work, SessionState::Working, SessionRole::Work);
        let message = json!({"session": work, "text": "bot から"});
        let sent = written(&bot, "send_to_session", message).await;
        assert_eq!(sent["queued"], true);
        let say = json!({"text": "利用者から", "idempotency_key": "say"});
        let _: Value = read(h.post(&format!("/v2/sessions/{work}/messages"), &say).await).await;
        pause_bot(&h);
        let h = added(h);
        // 渡す前に外す。
        h.runtime.push(DeckEvent::SessionUpdated({
            let mut idle = h.service.session(&work).unwrap().session;
            idle.state = SessionState::Idle;
            idle
        }));
        if unused {
            h.service.set_project_active(&id("p"), false).unwrap();
        }
        if remove {
            remove_p(&h);
        }
        resume_bot(&h);
        for _ in 0..4 {
            h.service.tick_coordinators();
            h.service.pump_runtime();
            h.owned_state(&work, SessionState::Idle, SessionRole::Work);
        }
        let heard = |text: &str| h.sent_to(&work).iter().any(|t| t.contains(text));
        assert_eq!((heard("bot から"), heard("利用者から")), (!remove, true));
    }
}

/// 再起動で止まった権限の確認に、夜の Deck は「再開する」と答えない。
#[tokio::test]
async fn deck_does_not_resume_the_work_at_night() {
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = MemoryStore::default();
        let mut owned = session("asked", SessionState::WaitingPermission);
        owned.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
        owned.role = Some(SessionRole::Work);
        owned.cwd = Some(dir.path().display().to_string());
        let work = owned.id.clone();
        let binding = WorkBinding {
            target: BindingTarget::Work(work_ref(1)),
            session: work.clone(),
        };
        let events = vec![
            DeckEvent::SessionUpdated(owned),
            DeckEvent::AttentionOpened(permission("p1", "asked")),
            DeckEvent::BindingAdded(binding),
        ];
        store.commit(at(T0), events).unwrap();
        let h = harness_with(store);
        h.service.poll_works().unwrap();
        let h = added(h);
        if remove {
            remove_p(&h);
        }
        let asks = h.state().await.attention;
        assert_eq!(asks.len(), 1);
        a_night_passes(&h);
        assert_eq!(h.sent_to(&work).is_empty(), remove);
        assert_eq!(h.state().await.attention == asks, remove);
    }
}

/// 夜の Deck は、外した企画のリポジトリの Issue に精査の結果を書かない。
#[tokio::test]
async fn deck_does_not_write_to_the_repository_at_night() {
    for remove in [false, true] {
        let (h, bot) = new_project_dot_harness(MemoryStore::default()).await;
        let track = card_of(&h.state().await, 1).track.id.0;
        let review = json!({"track": track, "recommend": "adopt", "text": "よい"});
        let asked = written(&bot, "review_idea", review).await;
        assert_eq!(asked["status"], "awaiting_approval");
        let h = added(h);
        if remove {
            remove_p(&h);
        }
        a_night_passes(&h);
        assert_eq!(h.github.state().comments.is_empty(), remove);
        assert_eq!(h.state().await.attention.len(), usize::from(remove));
    }
}

/// 夜の Deck は、外した企画の bot の質問に代わりに答えて、bot を起こさない。
#[tokio::test]
async fn deck_does_not_answer_the_bot_at_night() {
    for remove in [false, true] {
        let (h, bot) = dot_harness(MemoryStore::default()).await;
        let question = json!({
            "question": "どちら", "options": ["甲", "乙"], "recommended": 0,
            "reversible": true, "high_impact": false,
        });
        let (failed, text) = tool(&bot, "project-p", "ask_user", question).await;
        assert!(!failed, "{text}");
        let h = added(h);
        if remove {
            remove_p(&h);
        }
        let before = h.sent().len() + h.launched().len();
        a_night_passes(&h);
        assert_eq!(h.sent().len() + h.launched().len() == before, remove);
        assert_eq!(h.state().await.attention.len(), usize::from(remove));
    }
}

/// 期限が来たら閉じる質問も、外した企画の bot の分は、利用者が答えるまで開いたまま待つ。
#[tokio::test]
async fn an_expired_question_does_not_wake_the_bot() {
    for remove in [false, true] {
        let (h, bot) = dot_harness(MemoryStore::default()).await;
        let question = json!({
            "question": "どちら", "options": ["甲", "乙"], "recommended": 0,
            "deadline_minutes": 60, "on_timeout": "cancel",
        });
        let (failed, text) = tool(&bot, "project-p", "ask_user", question).await;
        assert!(!failed, "{text}");
        let h = added(h);
        if remove {
            remove_p(&h);
        }
        let before = h.sent().len() + h.launched().len();
        h.advance(3600);
        h.service.tick_coordinators();
        h.service.tick_coordinators();
        assert_eq!(h.sent().len() + h.launched().len() == before, remove);
        assert_eq!(h.state().await.attention.len(), usize::from(remove));
    }
}

/// 許しのない自動の開始を待つ作業を、外した企画の分は「始めてよいですか」と聞かない。外す前に聞いていれば、わけを付けて
/// 閉じる。
#[tokio::test]
async fn the_user_is_not_asked_to_start_its_work() {
    for asked_before in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let deck = startable(dir.path());
        deck.added("app", "me/app").await;
        deck.refactor_in_todo().await;
        let asks = async || {
            deck.h.service.start_ready_tracks().unwrap();
            deck.state().await.attention
        };
        let before = match asked_before {
            true => asks().await,
            false => Vec::new(),
        };
        assert_eq!(before.len(), usize::from(asked_before));
        deck.removed("app").await;
        assert_eq!(asks().await, []);
        if let [ask] = &before[..] {
            let closed = deck.h.service.resolved_attention().unwrap().items;
            let closed = closed.iter().find(|item| item.id == ask.id).unwrap();
            let closed = serde_json::to_string(closed).unwrap();
            assert!(closed.contains("企画を外した"), "{closed}");
        }
        deck.h.advance(60);
        deck.added("app", "me/app").await;
        assert_eq!(asks().await.len(), 1);
    }
}

/// 外したすぐあとに、開いていた「始めてよいですか」へ「待ちをやめる」と答えても、bot に届く。
#[tokio::test]
async fn giving_up_a_wait_still_reaches_the_bot() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    let create = json!({"project": "app"});
    let _: Value = read(deck.post("/v2/coordinators", &create).await).await;
    deck.refactor_in_todo().await;
    deck.h.service.start_ready_tracks().unwrap();
    let asks = deck.state().await.attention;
    deck.removed("app").await;
    let body = json!({
        "answer": {"kind": "choice", "data": {"indexes": [1]}}, "idempotency_key": "no",
    });
    let path = format!("/v2/attention/{}/answer", asks[0].id);
    let _: AttentionItem = read(deck.post(&path, &body).await).await;
    deck.h.service.tick_coordinators();
    let said = deck.said();
    let told = said
        .iter()
        .any(|t| t.contains("作業を始めるのをやめました"));
    assert!(told, "{said:#?}");
}

/// 企画をまたぐ bot とクラウドのエージェントの判断待ちにも、外した企画の話の分は（つないだ Issue がなくても）、夜の
/// Deck が代わりに答えない。ほかの企画の分には、今までどおり答える。
#[tokio::test]
async fn deck_does_not_answer_others_about_the_project_at_night() {
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let deck = startable(dir.path());
        deck.added("app", "me/app").await;
        deck.fetch();
        let mut track = deck.track("app", 1).await;
        track.id = TrackId("bare".into());
        track.links.clear();
        deck.h.emit(vec![DeckEvent::TrackUpdated(track)]);
        let ask = |id: &str, work| {
            let mut ask = attention(id, AttentionKind::Decision);
            ask.options = vec!["甲".into(), "乙".into()];
            ask.recommended = Some(0);
            ask.reversal = Some(ReversalPlan {
                reversibility: Reversibility::Instant,
                how: None,
                until: None,
            });
            ask.high_impact = Some(false);
            ask.work = work;
            ask.session = None;
            DeckEvent::AttentionOpened(ask)
        };
        let about = |name: &str, target: &str| Some(work(name, target, 1).work);
        deck.h.emit(vec![
            ask("cloud-ask:bare:1", None),
            ask("dot-ask:global:1", about("app", "me/app")),
            // 別の企画の話と、企画によらない話には、どちらでも答える。
            ask("dot-ask:global:2", about("p", "o/r")),
            ask("dot-ask:global:3", None),
            ask("dot-ask:project-p:1", None),
        ]);
        let manual = json!({
            "project": "app", "kind": "create_track", "mode": "manual",
            "idempotency_key": "manual",
        });
        let _: Value = read(deck.post("/v2/dot-approvals", &manual).await).await;
        let bot = mcp_router(deck.h.service.clone());
        let create = json!({"project": "app", "title": "あとで見る", "column": "idea"});
        let (failed, text) = tool(&bot, "global", "create_track", create).await;
        assert!(!failed && text.contains("awaiting_approval"), "{text}");
        if remove {
            deck.removed("app").await;
        }
        a_night_passes(&deck.h);
        let left = deck.state().await.attention;
        assert_eq!(left.len(), if remove { 3 } else { 0 }, "{left:#?}");
    }
}

/// 失敗が続いて止めた Track に、外している間に「再開する」と答えると、足し直したあとに bot へ届く。
#[tokio::test]
async fn an_answer_to_a_stopped_track_waits_until_the_project_is_back() {
    let (h, _, _, ask) = track_attempts::stopped().await;
    let h = added(h);
    remove_p(&h);
    let answered = answer(&h, &ask, choose(0), "resume").await;
    assert_eq!(answered.status(), StatusCode::OK);
    let told = |h: &Harness| {
        h.service.start_ready_tracks().unwrap();
        let dots = h.service.coordinators().unwrap().coordinators;
        let dot = dots.into_iter().find(|d| d.id.0 == "project-p").unwrap();
        let dot = dot.session.unwrap();
        h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
        h.service.tick_coordinators();
        let said = h.sent_to(&dot);
        said.iter()
            .filter(|t| t.contains("再開を選びました"))
            .count()
    };
    assert_eq!(told(&h), 0);
    add_back(&h);
    assert_eq!(told(&h), 1);
}

/// 外したあとに、失敗が続いた Track を続けるかを新しく聞かない。足し直すと聞く。
#[tokio::test]
async fn a_failing_track_is_not_asked_about_until_the_project_is_back() {
    let (h, bot) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = json!({"track": track, "prompt": "実装して"});
    let started = written(&bot, "start_track_session", start).await;
    let work = SessionId(started["session"].as_str().unwrap().into());
    h.owned_state(&work, SessionState::Idle, SessionRole::Work);
    for _ in 0..3 {
        h.emit(vec![turn_finished(&work, true, "error_during_execution")]);
    }
    let h = added(h);
    remove_p(&h);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.state().await.attention, []);
    add_back(&h);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.state().await.attention.len(), 1);
}

/// 外す前から「使わない」だった企画も、外す途中で落ちていれば、次の起動で承認待ちを取り下げる。
#[tokio::test]
async fn an_unused_project_is_also_settled_at_the_next_start() {
    let (h, bot) = dot_harness(MemoryStore::default()).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = json!({"track": track, "prompt": "実装して"});
    let asked = written(&bot, "start_track_session", start).await;
    assert_eq!(asked["status"], "awaiting_approval");
    h.service.set_project_active(&id("p"), false).unwrap();
    let dir = tempfile::tempdir().unwrap();
    register_p_as(&h, dir.path(), Some("2026-12-24T09:00:00Z"));
    h.service.settle_removed_projects();
    assert_eq!(h.state().await.attention, []);
}

/// ぶつかりの判断待ちは、外しても開いたまま残る。「dot に Track を分けさせる」と答えれば bot に届き、足し直しても
/// 同じ組を知らせ直さず、聞き直さない。
#[tokio::test]
async fn an_answered_overlap_is_not_asked_again_after_coming_back() {
    let places = tempfile::tempdir().unwrap();
    let (h, ask) = pair_asked(places.path()).await;
    let h = added(h);
    let about = |h: &Harness, part: &str| h.sent().iter().filter(|(_, t)| t.contains(part)).count();
    let told = about(&h, "merge されたあと");
    assert_eq!(told, 1);
    let watch = |rounds: usize| {
        for _ in 0..rounds {
            h.advance(15 * 60);
            h.service.watch_overlaps().unwrap();
            h.service.tick_coordinators();
        }
    };
    remove_p(&h);
    watch(2);
    assert_eq!(h.state().await.attention, std::slice::from_ref(&ask));
    let answered = answer(&h, &ask.id, choose(1), "split").await;
    assert_eq!(answered.status(), StatusCode::OK);
    watch(2);
    assert_eq!(about(&h, "分け方を見直してもらうと決めました"), 1);
    add_back(&h);
    watch(6);
    assert_eq!(about(&h, "merge されたあと"), told);
    assert_eq!(h.state().await.attention, []);
}

/// ぶつかりに「待たせる」と答えると、外した企画の Track は順番だけが変わり、会話には何も届かない。
#[tokio::test]
async fn holding_a_track_does_not_start_its_work() {
    for remove in [false, true] {
        let places = tempfile::tempdir().unwrap();
        let (h, ask) = pair_asked(places.path()).await;
        let h = added(h);
        if remove {
            remove_p(&h);
        }
        let before = h.sent().len();
        let answered = answer(&h, &ask.id, choose(0), "hold").await;
        assert_eq!(answered.status(), StatusCode::OK);
        h.service.tick_coordinators();
        assert_eq!(h.sent().len() == before, remove, "{:?}", h.sent());
        let tracks = h.state().await.tracks;
        assert!(tracks.iter().any(|card| !card.track.after.is_empty()));
    }
}

/// 外したあとに、その企画の bot が利用者と話して開いた送信の承認待ちは、起動し直しても消えない。
#[tokio::test]
async fn an_ask_opened_after_removal_survives_a_restart() {
    let (h, bot) = dot_harness(MemoryStore::default()).await;
    let work = h.start(SessionRole::Work, "w").await.session.id;
    h.owned_state(&work, SessionState::Idle, SessionRole::Work);
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Manual, "ask").await;
    let h = added(h);
    remove_p(&h);
    let message = json!({"session": work, "text": "続けて"});
    let asked = written(&bot, "send_to_session", message).await;
    assert_eq!(asked["status"], "awaiting_approval");
    let asks = h.state().await.attention;
    assert_eq!(asks.len(), 1);
    h.service.settle_removed_projects();
    assert_eq!(h.state().await.attention, asks);
}

/// 枠切れで止まった bot 自身のターンは、外すと続けない。外したあとに利用者が話して止まった分は続ける。
#[tokio::test]
async fn only_later_talk_with_the_bot_goes_on_after_the_limit() {
    for (before, after, goes_on) in [
        (false, false, true),
        (false, true, false),
        (true, false, true),
    ] {
        let (h, _) = limit_move::deck(r#"["team"]"#).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let h = added(h);
        if before {
            remove_p(&h);
        }
        let path = "/v2/coordinators/project-p/messages";
        let sent = h.say(path, "進めて", "say").await;
        let bot = sent.session.clone();
        let turn = sent.outcome.turn_id.clone().unwrap().0;
        let seen = |state| {
            let mut seen = session(&bot.0, state);
            seen.role = Some(SessionRole::Coordinator);
            seen.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
            seen.host = HostId("server".into());
            DeckEvent::SessionUpdated(seen)
        };
        let hit = LimitSignal::Hit(limit_move::limit(&h, RateLimitKind::Session, 3_600));
        limit_move::signal(&h, &bot, &turn, hit);
        let stopped = finished(&bot, &turn, true);
        h.emit(vec![
            seen(SessionState::Working),
            stopped,
            seen(SessionState::Idle),
        ]);
        if after {
            remove_p(&h);
        }
        h.advance(BACK + 600);
        look(&h);
        let asked = limit_move::told(&h, "deck_state で今の様子を見直してから");
        assert_eq!(asked, usize::from(goes_on), "{before} {after}");
    }
}

/// 再起動で止まり、リポジトリの保護中なので続きを待っている作業は、外すと、解けても続けない。
#[tokio::test]
async fn work_stopped_by_a_restart_is_not_continued() {
    for state in [SessionState::Working, SessionState::WaitingInput] {
        for remove in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let work = {
                let h = harness_in_data_dir(dir.path());
                let bot = set_up_dot(&h, "1").await;
                let track = card_of(&h.state().await, 1).track.id.0;
                let start = json!({"track": track, "prompt": "実装して"});
                let started = written(&bot, "start_track_session", start).await;
                let work = SessionId(started["session"].as_str().unwrap().into());
                let mut busy = h.service.session(&work).unwrap().session;
                busy.state = state;
                busy.role = Some(SessionRole::Work);
                busy.cwd = Some(dir.path().display().to_string());
                h.emit(vec![DeckEvent::SessionUpdated(busy)]);
                h.runtime.0.lock().unwrap().silent_start = true;
                h.service.shutdown();
                work
            };
            let h = harness_in_data_dir(dir.path());
            let _ = set_up_dot(&h, "2").await;
            register_sessions(&h, Some(&work));
            pause_bot(&h);
            cancel_bot_pause(&h);
            let h = added(h);
            h.service.tick_coordinators();
            assert_eq!(h.sent_to(&work), Vec::<String>::new());
            if remove {
                remove_p(&h);
            }
            register_sessions(&h, None);
            h.service.bot_drive().unwrap();
            resolve_bot_holds(&h).unwrap();
            for _ in 0..3 {
                h.service.tick_coordinators();
                h.service.pump_runtime();
            }
            let said = h.sent_to(&work);
            assert_eq!(said.is_empty(), remove, "{state:?} {said:?}");
        }
    }
}
