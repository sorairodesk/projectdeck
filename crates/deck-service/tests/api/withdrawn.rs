//! 採用を外したか終えた作業に、その前に頼んでいたことを渡さない（`service/withdrawn.rs`、#1709）。

use deck_store::{MarkState, MessageQueue, MessageRef};

use crate::attention_stale::move_to;
use crate::codex_messages::as_codex;
use crate::common::*;
use crate::dot::{declined_review, dot_harness, written};
use crate::executor_guards::Place;
use crate::gateway::{agent_token, bind_work, enable_cloud, gateway_tool};
use crate::limit_move::told;
use crate::limit_resume::show_pr;
use crate::send_queue::marks::mark;

async fn first_track(h: &Harness) -> TrackId {
    card_of(&h.state().await, 1).track.id
}

/// bot が始めて、作業中の会話。
async fn working(h: &Harness, app: &Router) -> SessionId {
    let args = serde_json::json!({ "track": first_track(h).await, "prompt": "実装して" });
    let started = written(app, "start_track_session", args).await;
    let id = SessionId(started["session"].as_str().unwrap().into());
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    id
}

async fn bot_says(app: &Router, id: &SessionId, text: &str) {
    let send = serde_json::json!({ "session": id, "text": text });
    let sent = written(app, "send_to_session", send).await;
    assert_eq!(sent["queued"], true, "{sent}");
}

/// ターンが終わり、定期の処理が何回か回る。
fn rest(h: &Harness, id: &SessionId) {
    h.owned_state(id, SessionState::Idle, SessionRole::Work);
    for _ in 0..3 {
        h.advance(10);
        h.service.start_ready_tracks().unwrap();
        h.service.tick_coordinators();
    }
}

/// 順番を待つ間に Track を採用の列から外したら、bot の発言は渡さず、bot に知らせる。利用者の発言は渡す。
#[tokio::test]
async fn a_bot_message_waiting_when_the_track_is_withdrawn_is_dropped() {
    for column in [Column::Idea, Column::Done, Column::Preview] {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let id = working(&h, &app).await;
        h.trick_titles();
        bot_says(&app, &id, "bot の続き").await;
        let path = format!("/v2/sessions/{id}/messages");
        let _: SendOutcome = read(h.post(&path, &say("利用者の頼み", "m1")).await).await;
        h.advance(5);
        move_to(&h, &first_track(&h).await, column, "move").await;
        rest(&h, &id);
        rest(&h, &id);
        let sent = h.sent_to(&id);
        let handed = |text: &str| sent.iter().any(|sent| sent.contains(text));
        assert_eq!(
            handed("bot の続き"),
            column == Column::Preview,
            "{column:?}"
        );
        assert!(handed("利用者の頼み"), "{column:?}: {sent:?}");
        let notices = told(&h, "渡さずに取り消しました");
        assert_eq!(
            notices,
            usize::from(column != Column::Preview),
            "{column:?}"
        );
        if notices > 0 {
            h.assert_told_titles_inside("渡さずに取り消しました");
        }
        assert!(h.session_queue(&id).await.is_empty(), "{column:?}");
    }
}

/// 作業 #1 の PR #7 の CI が、`head` で落ちた。
fn ci_failed(h: &Harness, head: &str) {
    let mut work = work_summary(1, Column::InProgress);
    let mut found = pr(PrState::Open);
    found.number = 7;
    found.head_sha = Some(head.into());
    found.ci = Some(CiState::Failed);
    work.pr = Some(found);
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
}

/// 知らせの回を何回か回す。作業の会話と bot は手すき。
fn notice_rounds(h: &Harness) {
    for _ in 0..3 {
        h.advance(10);
        h.service.advance_merge_queue().unwrap();
        for dot in h.service.coordinators().unwrap().coordinators {
            if let Some(session) = dot.session {
                h.owned_state(&session, SessionState::Idle, SessionRole::Coordinator);
            }
        }
        h.service.tick_coordinators();
    }
}

/// 採用を取り消したあとに出た CI の失敗と差し戻しは、作業の会話にも bot にも渡さない。採用し直すと、1回だけ届く。Done と
/// 採用したままの作業には、今までどおり届く（#1797）。
#[tokio::test]
async fn pr_notices_wait_while_the_adoption_is_withdrawn() {
    for (column, ended, held) in [
        (Column::Idea, false, true),
        (Column::Idea, true, true),
        (Column::Done, false, false),
        (Column::Preview, false, false),
        (Column::Preview, true, false),
    ] {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let id = working(&h, &app).await;
        h.advance(5);
        show_pr(&h, 1, 7, PrState::Open);
        h.service.advance_merge_queue().unwrap();
        let track = first_track(&h).await;
        move_to(&h, &track, column, "away").await;
        let state = if ended {
            SessionState::Done
        } else {
            SessionState::Idle
        };
        h.owned_state(&id, state, SessionRole::Work);
        ci_failed(&h, "aaaaaaa111");
        h.emit(vec![declined_review(
            "aaaaaaa111",
            h.clock.now().unix_secs(),
        )]);
        let heard = || {
            ["の CI が落ちました", "独立レビューで差し戻されました"].map(|text| {
                h.owned_state(&id, state, SessionRole::Work);
                let all = h.sent().into_iter().map(|(_, sent)| sent);
                all.map(|sent| sent.matches(text).count()).sum::<usize>()
            })
        };
        let case = format!("{column:?} {ended}");
        for _ in 0..3 {
            notice_rounds(&h);
            heard();
        }
        assert_eq!(heard(), if held { [0, 0] } else { [1, 1] }, "{case}");
        move_to(&h, &track, Column::InProgress, "back").await;
        for _ in 0..3 {
            notice_rounds(&h);
            heard();
        }
        assert_eq!(heard(), [1, 1], "{case}");
    }
}

/// 会話が受け持つ別の Track を Idea に戻しても、採用したままの Track の PR の知らせは届く（#1797）。
#[tokio::test]
async fn a_withdrawn_track_does_not_hold_notices_of_another_track() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = working(&h, &app).await;
    let other = card_of(&h.state().await, 2).track.id;
    let request = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Track(other.clone()),
            session: id.clone(),
        },
        idempotency_key: key("both"),
    };
    let _: WorkBinding = read(h.post("/v2/bindings", &request).await).await;
    show_pr(&h, 1, 7, PrState::Open);
    h.service.advance_merge_queue().unwrap();
    h.advance(5);
    move_to(&h, &other, Column::Idea, "away").await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    ci_failed(&h, "aaaaaaa111");
    notice_rounds(&h);
    assert_eq!(told(&h, "の CI が落ちました"), 1);
}

/// 見送ってしまった作業も同じく待ち、戻すと届く。待つ間は、直しの制限時間（120分）を数えない（#1797）。
#[tokio::test]
async fn a_declined_work_waits_without_using_up_the_time_to_fix() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = working(&h, &app).await;
    show_pr(&h, 1, 7, PrState::Open);
    h.service.advance_merge_queue().unwrap();
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    ci_failed(&h, "aaaaaaa111");
    notice_rounds(&h);
    let heard = || told(&h, "の CI が落ちました");
    assert_eq!(heard(), 1);
    h.advance(5);
    let track = first_track(&h).await;
    move_to(&h, &track, Column::Idea, "away").await;
    let mut kept = card_of(&h.state().await, 1).track;
    let mut away = kept.clone();
    away.archived_at = Some(h.clock.now());
    h.emit(vec![DeckEvent::TrackUpdated(away)]);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    ci_failed(&h, "bbbbbbb111");
    notice_rounds(&h);
    h.advance(3 * 3600);
    notice_rounds(&h);
    assert_eq!(heard(), 1);
    kept.updated_at = h.clock.now();
    h.emit(vec![DeckEvent::TrackUpdated(kept)]);
    move_to(&h, &track, Column::InProgress, "back").await;
    notice_rounds(&h);
    assert_eq!(heard(), 2);
    let open = h.state().await.attention;
    assert!(!open.iter().any(|a| a.id.0.starts_with("fix-loop:")));
}

/// 採用を取り消した作業でも、PR の merge は bot に1回伝わる（#1797）。
#[tokio::test]
async fn a_merge_of_a_withdrawn_work_is_still_told_to_the_bot() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = working(&h, &app).await;
    show_pr(&h, 1, 7, PrState::Open);
    h.service.advance_merge_queue().unwrap();
    h.advance(5);
    move_to(&h, &first_track(&h).await, Column::Idea, "away").await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    show_pr(&h, 1, 7, PrState::Merged);
    notice_rounds(&h);
    notice_rounds(&h);
    assert_eq!(told(&h, "PR #7 が merge されました"), 1);
}

/// 渡したかもしれない発言（#90）は残し、取り消したと数えない。残っている間、同じ知らせを繰り返さない。
#[tokio::test]
async fn a_message_that_may_have_been_handed_is_not_called_withdrawn() {
    for state in [MarkState::Sending, MarkState::Rejected, MarkState::Unknown] {
        for others in [0, 2] {
            let place = Place::new();
            let (h, app) = dot_harness(place.store()).await;
            let id = working(&h, &app).await;
            for n in 0..=others {
                bot_says(&app, &id, &format!("bot の頼み{n}")).await;
            }
            let path = queue_paths::session(&id);
            let first = h.queue(&path).await.messages.remove(0).id;
            let queue = MessageQueue::Bot;
            mark(&place, &MessageRef { queue, id: first }, "g", state);
            h.advance(5);
            move_to(&h, &first_track(&h).await, Column::Idea, "move").await;
            for _ in 0..4 {
                h.emit(vec![as_codex(&id, SessionState::Idle)]);
                h.advance(10);
                h.service.tick_coordinators();
            }
            assert_eq!(h.session_queue(&id).await, ["bot の頼み0"], "{state:?}");
            let notices = told(&h, "渡さずに取り消しました");
            assert_eq!(notices, usize::from(others > 0), "{state:?} {others}");
            assert_eq!(told(&h, "発言 2 件は"), notices, "{state:?} {others}");
            assert_eq!(told(&h, "- bot の頼み0"), 0, "{state:?} {others}");
        }
    }
}

/// Idea の Track を見送る。Track はしまわれる。
pub(crate) async fn decline(h: &Harness, track: &TrackId) {
    let request = TriageTrackRequest {
        decision: TriageDecision::Decline(TriageDecline { reason: None }),
        idempotency_key: key("decline"),
    };
    let path = format!("/v2/tracks/{track}/triage");
    let kept: Track = read(h.post(&path, &request).await).await;
    assert!(kept.archived_at.is_some());
}

/// 見回りが止まっているドレインの間に、Idea に戻して見送ったときも渡さない。知らせには、取り消した発言の頭が載る。
#[tokio::test]
async fn a_message_to_work_that_was_declined_is_dropped() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = working(&h, &app).await;
    bot_says(&app, &id, "bot の続き").await;
    h.service.start_drain(600, false).unwrap();
    let track = first_track(&h).await;
    move_to(&h, &track, Column::Idea, "back").await;
    decline(&h, &track).await;
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    h.service.stop_drain().unwrap();
    rest(&h, &id);
    rest(&h, &id);
    assert!(h.sent_to(&id).is_empty(), "{:?}", h.sent_to(&id));
    assert_eq!(told(&h, "見送られた"), 1);
    assert_eq!(told(&h, "- bot の続き"), 1);
}

/// 見送ったあとに頼んだものは、採用していない作業へあとから送ったものなので、渡す。Track だけに紐づく会話でも、待つ間に
/// 見送れば渡さない。
#[tokio::test]
async fn a_message_asked_after_the_work_was_declined_is_handed() {
    for (case, handed) in [
        ("bot が始めた会話", 1),
        ("Issue だけに紐づく会話", 1),
        ("Track だけに紐づき、待つ間に見送る", 0),
    ] {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let track = first_track(&h).await;
        let id = if case == "bot が始めた会話" {
            working(&h, &app).await
        } else {
            let target = match handed {
                1 => BindingTarget::Work(work_ref(1)),
                _ => BindingTarget::Track(track.clone()),
            };
            let request = StartSessionRequest {
                target,
                ..start_request(SessionRole::Work, "by-hand")
            };
            let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
            started.session.id
        };
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        let mut ask = None;
        if handed == 0 {
            bot_says(&app, &id, "片付けて").await;
        } else if case == "bot が始めた会話" {
            // 許可を頼んでおき、利用者が見送ったあとに許可する。
            set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Manual, "ask").await;
            let send = serde_json::json!({ "session": id, "text": "片付けて" });
            let asked = written(&app, "send_to_session", send).await;
            ask = Some(AttentionId(asked["attention"].as_str().unwrap().into()));
        }
        h.advance(5);
        h.service.start_drain(600, false).unwrap();
        move_to(&h, &track, Column::Idea, "back").await;
        decline(&h, &track).await;
        h.service.stop_drain().unwrap();
        h.advance(5);
        if let Some(ask) = &ask {
            let answered = answer(&h, ask, allow(), "allow").await;
            assert_eq!(answered.status(), StatusCode::OK);
        } else if handed == 1 {
            // 見送ったあとに頼むと、「自動」でも聞く（#1636）。
            let ask = ask_to_send(&app, &id, "片付けて").await;
            let answered = answer(&h, &ask, allow(), "allow").await;
            assert_eq!(answered.status(), StatusCode::OK);
        }
        rest(&h, &id);
        assert_eq!(h.sent_to(&id).len(), handed, "{case}: {:?}", h.sent_to(&id));
    }
}

/// Done に動かしても PR が開いたままの作業と、前の段の Track だけが終わった作業には、渡す。
#[tokio::test]
async fn a_message_to_work_that_goes_on_is_handed() {
    for case in ["PR が開いたまま", "前の段だけ Done"] {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let track = first_track(&h).await;
        if case == "前の段だけ Done" {
            let earlier = CreateTrackRequest {
                column: Column::Preview,
                ..new_track("前の段", vec![], "earlier")
            };
            let earlier: Track = read(h.post("/v2/tracks", &earlier).await).await;
            let id = working(&h, &app).await;
            let request = BindingRequest {
                binding: WorkBinding {
                    target: BindingTarget::Track(earlier.id.clone()),
                    session: id.clone(),
                },
                idempotency_key: key("earlier-bind"),
            };
            let _: WorkBinding = read(h.post("/v2/bindings", &request).await).await;
            bot_says(&app, &id, "bot の続き").await;
            move_to(&h, &earlier.id, Column::Done, "done").await;
            rest(&h, &id);
            assert_eq!(h.sent_to(&id).len(), 1, "{case}: {:?}", h.sent_to(&id));
        } else {
            let id = working(&h, &app).await;
            show_pr(&h, 1, 7, PrState::Open);
            bot_says(&app, &id, "bot の続き").await;
            move_to(&h, &track, Column::Done, "done").await;
            rest(&h, &id);
            assert_eq!(h.sent_to(&id).len(), 1, "{case}: {:?}", h.sent_to(&id));
        }
    }
}

/// 窓口からの頼みも同じ。採用し直しても、取り消した頼みは渡らない。
#[tokio::test]
async fn a_message_from_the_gateway_is_dropped_too() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let muse = agent_token(&h, "muse").await;
    let id = h.start(SessionRole::Work, "w1").await.session.id;
    bind_work(&h, &id, 1, "b1").await;
    h.service.poll_works().unwrap();
    let track = first_track(&h).await;
    adopt(&h, &track.0, "adopt").await;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    let send = serde_json::json!({ "session": id.0, "text": "表も足して" });
    let (is_error, sent) = gateway_tool(&app, &muse, "send_to_session", send).await;
    assert!(!is_error && sent.to_string().contains("queued"), "{sent}");
    h.advance(5);
    move_to(&h, &track, Column::Idea, "back").await;
    rest(&h, &id);
    move_to(&h, &track, Column::Todo, "again").await;
    rest(&h, &id);
    assert!(h.sent_to(&id).is_empty(), "{:?}", h.sent_to(&id));
}

/// 始めたあとで採用を取り消した作業には、「自動」でも聞いてから送る。許可すれば、取り消したあとでも渡す。採用し直せば聞かない
/// （#1636）。
#[tokio::test]
async fn a_message_asked_after_the_withdrawal_needs_the_users_yes() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let id = working(&h, &app).await;
    let track = first_track(&h).await;
    h.advance(5);
    move_to(&h, &track, Column::Idea, "back").await;
    h.advance(5);
    let ask = ask_to_send(&app, &id, "片付けて終わって").await;
    rest(&h, &id);
    assert!(h.sent_to(&id).is_empty());
    let item = h.state().await.attention.remove(0);
    assert_eq!(item.id, ask);
    assert!(item.ask.contains("採用を取り消されている"), "{}", item.ask);
    let allowed = answer(&h, &ask, allow(), "allow").await;
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(h.sent_to(&id).len(), 1);
    rest(&h, &id);
    assert_eq!(h.sent_to(&id).len(), 1);

    move_to(&h, &track, Column::Todo, "again").await;
    h.advance(5);
    sent_unasked(&app, &id, "続けて").await;
    // 終えただけの作業は、取り消したのではないので聞かない。
    move_to(&h, &track, Column::Done, "done").await;
    h.advance(5);
    sent_unasked(&app, &id, "後片付けをして").await;
}

/// bot が送り、聞かずに通る。
async fn sent_unasked(app: &Router, id: &SessionId, text: &str) {
    let send = serde_json::json!({ "session": id, "text": text });
    let sent = written(app, "send_to_session", send).await;
    assert_eq!(sent["status"], "done", "{sent}");
}

/// bot が送ろうとして、判断待ちになる。
async fn ask_to_send(app: &Router, id: &SessionId, text: &str) -> AttentionId {
    let send = serde_json::json!({ "session": id, "text": text });
    let asked = written(app, "send_to_session", send).await;
    assert_eq!(asked["status"], "awaiting_approval", "{asked}");
    AttentionId(asked["attention"].as_str().unwrap().into())
}

/// 採用しないまま利用者が画面から始めた作業は、取り消したものではないので聞かない。あとで採用して取り消したら聞く。
#[tokio::test]
async fn work_the_user_started_without_adopting_is_not_asked() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = first_track(&h).await;
    move_to(&h, &track, Column::Idea, "idea").await;
    h.advance(5);
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(1)),
        ..start_request(SessionRole::Work, "by-hand")
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let id = started.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    h.advance(5);
    bot_says(&app, &id, "続けて").await;
    move_to(&h, &track, Column::Todo, "adopt").await;
    h.advance(5);
    move_to(&h, &track, Column::Idea, "back").await;
    h.advance(5);
    ask_to_send(&app, &id, "まだ続けて").await;
}

/// 夜の再開は、採用を取り消した作業なら朝まで待つ。採用したままなら再開する（#1636）。
#[tokio::test]
async fn at_night_withdrawn_work_is_not_resumed() {
    for case in ["採用したまま", "Idea に戻す", "見送る"] {
        let withdrawn = case != "採用したまま";
        let dir = tempfile::tempdir().unwrap();
        let mut store = MemoryStore::default();
        let mut owned = session("asked", SessionState::WaitingPermission);
        owned.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
        owned.role = Some(SessionRole::Work);
        owned.cwd = Some(dir.path().display().to_string());
        let id = owned.id.clone();
        let events = vec![
            DeckEvent::SessionUpdated(owned),
            DeckEvent::AttentionOpened(permission("p1", "asked")),
            DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Work(work_ref(1)),
                session: id.clone(),
            }),
        ];
        store.commit(at(T0), events).unwrap();
        let h = harness_with(store);
        h.service.poll_works().unwrap();
        let track = first_track(&h).await;
        move_to(&h, &track, Column::Todo, "adopt").await;
        h.advance(5);
        if withdrawn {
            move_to(&h, &track, Column::Idea, "back").await;
        }
        if case == "見送る" {
            decline(&h, &track).await;
        }
        crate::overnight::night_until(&h, T0 + 8 * 3_600);
        h.advance(60);
        h.advance(60);
        assert_eq!(h.sent_to(&id).is_empty(), withdrawn, "{case}");
        let left = h.state().await.attention;
        assert_eq!(left.is_empty(), !withdrawn, "{case}");
        if case == "Idea に戻す" {
            move_to(&h, &track, Column::Todo, "again").await;
            h.advance(60);
            assert_eq!(h.sent_to(&id).len(), 1, "採用し直せば、同じ夜に再開する");
        }
    }
}

/// 保護で待たせている間に採用を外したら、保護を解いても渡さない。
#[tokio::test]
async fn a_message_held_by_a_protection_is_dropped() {
    for column in [Column::Idea, Column::Done] {
        let (h, app) = dot_harness(MemoryStore::default()).await;
        let id = working(&h, &app).await;
        bot_says(&app, &id, "bot の続き").await;
        // 停止して取り消すと、動いている作業のリポジトリが保護される。
        register_sessions(&h, Some(&id));
        pause_bot(&h);
        cancel_bot_pause(&h);
        rest(&h, &id);
        assert!(h.sent_to(&id).is_empty(), "保護中");
        move_to(&h, &first_track(&h).await, column, "move").await;
        register_sessions(&h, None);
        resolve_bot_holds(&h).unwrap();
        rest(&h, &id);
        assert!(
            h.sent_to(&id).is_empty(),
            "{column:?}: {:?}",
            h.sent_to(&id)
        );
    }
}

/// 答えを待って止まった作業は、起こし直したあとに Deck が続きを頼む。止まる前に採用を取り消していれば頼まず、わけを残す
/// （#2162）。取り消したあとに頼んだものと、採用したままのものには頼む。
#[tokio::test]
async fn withdrawn_work_is_not_continued_after_a_restart() {
    for (case, continued) in [
        ("採用したまま", true),
        ("Idea に戻す", false),
        ("見送る", false),
        ("Idea に戻したあとに頼む", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        let id = {
            let h = harness_in_data_dir(dir.path());
            let app = crate::dot::set_up_dot(&h, "").await;
            let id = working(&h, &app).await;
            h.advance(5);
            let track = first_track(&h).await;
            match case {
                "採用したまま" => {}
                _ => move_to(&h, &track, Column::Idea, "back").await,
            }
            if case == "見送る" {
                decline(&h, &track).await;
            }
            let said = |role, seq| ConversationMessage {
                role,
                at: h.clock.now(),
                ..message(&id.0, seq, vec![text_block("片付けて")])
            };
            if case == "Idea に戻したあとに頼む" {
                h.advance(5);
                h.emit(vec![DeckEvent::MessageAppended(said(
                    MessageRole::User,
                    900,
                ))]);
            }
            // 返答と、サブエージェントの中の発言は、頼みに数えない。頼みが1ページより前にあっても見つける。
            h.advance(5);
            let mut later: Vec<_> = (901..1150)
                .map(|seq| said(MessageRole::Assistant, seq))
                .collect();
            later.push(ConversationMessage {
                parent_tool_use_id: Some("toolu-1".into()),
                ..said(MessageRole::User, 1150)
            });
            h.emit(later.into_iter().map(DeckEvent::MessageAppended).collect());
            let mut asks = h.service.snapshot().unwrap().sessions;
            asks.retain(|s| s.id == id);
            let mut asks = asks.remove(0);
            asks.state = SessionState::WaitingInput;
            asks.role = Some(SessionRole::Work);
            asks.cwd = Some(cwd.clone());
            h.emit(vec![DeckEvent::SessionUpdated(asks)]);
            h.runtime.0.lock().unwrap().silent_start = true;
            h.service.shutdown();
            id
        };
        let h = harness_in_data_dir(dir.path());
        h.service.tick_coordinators();
        let asked = h.sent_to(&id).len();
        assert_eq!(
            asked,
            usize::from(continued),
            "{case}: {:?}",
            h.sent_to(&id)
        );
        let sessions = h.state().await.sessions;
        let found = sessions.into_iter().find(|s| s.id == id).unwrap();
        let handling = found.restart_handling.expect(case);
        let action = match continued {
            true => RestartAction::Resumed,
            false => RestartAction::Left,
        };
        assert_eq!(handling.action, action, "{case}: {}", handling.reason);
        assert_eq!(handling.reason.contains("採用"), !continued, "{case}");
    }
}
