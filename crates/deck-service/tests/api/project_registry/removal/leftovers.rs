//! 外したときに残っていた、作業の続きと判断待ち（#419）。外さなければ起きることも、同じ試験で見る。

use std::ops::Deref;

use deck_agent::{PauseKind, PauseStop, PauseView};

use super::*;
use crate::dot::{dot_harness, new_project_dot_harness, written};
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
    };
    h.service.add_project(request).unwrap();
}

fn turn_finished(session: &SessionId, is_error: bool, reason: &str) -> DeckEvent {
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
    })
}

fn choose(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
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

/// クラウドのエージェントの質問にも、外した企画の Track の分は、夜の Deck が代わりに答えない。
#[tokio::test]
async fn deck_does_not_answer_the_cloud_at_night() {
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let deck = startable(dir.path());
        deck.added("app", "me/app").await;
        deck.fetch();
        let track = deck.track("app", 1).await.id;
        let mut ask = attention(&format!("cloud-ask:{track}:1"), AttentionKind::Decision);
        ask.options = vec!["甲".into(), "乙".into()];
        ask.recommended = Some(0);
        ask.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: None,
            until: None,
        });
        ask.high_impact = Some(false);
        ask.work = None;
        ask.session = None;
        deck.h.emit(vec![DeckEvent::AttentionOpened(ask)]);
        if remove {
            deck.removed("app").await;
        }
        a_night_passes(&deck.h);
        assert_eq!(deck.state().await.attention.len(), usize::from(remove));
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
