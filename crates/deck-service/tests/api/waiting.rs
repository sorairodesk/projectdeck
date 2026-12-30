//! 待っている会話が、待っていても進まないわけを画面に渡す（#1699）。

use deck_agent::{LimitSignal, RateLimitKind};
use deck_store::{MarkState, MessageQueue, MessageRef};
use serde_json::json;

use crate::codex_messages::as_codex;
use crate::common::*;
use crate::executor_guards::Place;
use crate::limit_move::{
    HERE, badge, deck, fail, finished, in_state, look, started, stop_by_limit, told,
};
use crate::limit_resume::BACK;
use crate::send_queue::marks::mark;

/// 順番に次のアカウントがない。
const ALONE: &str = r#"["team"]"#;

async fn queue(h: &Harness, id: &SessionId) -> QueuedMessageList {
    read(h.get(&format!("/v2/sessions/{id}/queue")).await).await
}

/// bot が始めた作業中の会話。
pub(crate) async fn working() -> (Harness, Router, SessionId) {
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

/// `session` が動いているまま停止して取り消し、そのリポジトリを保護する。
fn protect(h: &Harness, session: &SessionId) {
    register_sessions(h, Some(session));
    pause_bot(h);
    cancel_bot_pause(h);
}

pub(crate) fn waits_again(h: &Harness) {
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
    fail(&h, &id, "f3");
    look(&h);
    let list = queue(&h, &id).await;
    assert_eq!(list.messages.len(), 1);
    assert_eq!(list.hold, Some(WaitHold::TrackStopped));
    let rev = h.state().await.rev;
    waits_again(&h);
    assert!(h.state().await.rev > rev);
    // bot も止めると、判断待ちで再開を選んでも、bot を再開するまで渡らない。
    pause_bot(&h);
    let both = Some(WaitHold::TrackAndBotStopped);
    assert_eq!(queue(&h, &id).await.hold, both);
    let open = h.state().await.attention;
    let ask = open.iter().find(|a| a.id.0.starts_with("track-attempts:"));
    let ask = ask.expect("失敗が続いたときの判断待ち").id.clone();
    let resume = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let answered = answer(&h, &ask, resume, "resume").await;
    assert!(answered.status().is_success());
    look(&h);
    assert_eq!(queue(&h, &id).await.hold, both);
    resume_bot(&h);
    look(&h);
    let list = queue(&h, &id).await;
    assert!(list.messages.is_empty() || list.hold.is_none(), "{list:?}");
}

/// リポジトリの保護中は、保護を解くまで渡らない。枠を待つ会話も同じ。
#[tokio::test]
async fn a_protected_repository_is_named_as_the_reason() {
    let (h, app, id) = working().await;
    from_bot(&app, &id).await;
    protect(&h, &id);
    assert_eq!(queue(&h, &id).await.hold, Some(WaitHold::RepoProtected));
    let (h, _app, id) = working().await;
    stop_by_limit(&h, &id, "t1");
    look(&h);
    protect(&h, &id);
    let waits = h.state().await.limit_waits;
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].hold, Some(WaitHold::RepoProtected));
}

/// 「枠が戻ったら自動で続ける」を切にしたら、続けるとは言わない。入に戻せば、また言う。
#[tokio::test]
async fn a_limited_session_does_not_wait_while_the_setting_is_off() {
    let (h, _app, id) = working().await;
    stop_by_limit(&h, &id, "t1");
    look(&h);
    waits_again(&h);
    assert_eq!(h.state().await.limit_waits.len(), 1);
    for (enabled, waits) in [(false, 0), (true, 1)] {
        let request = SetLimitResumeRequest { enabled };
        h.service.set_limit_resume(request).unwrap();
        let rev = h.state().await.rev;
        waits_again(&h);
        let state = h.state().await;
        assert_eq!(state.limit_waits.len(), waits);
        assert!(state.rev > rev);
    }
}

/// 待つわけが変わったことは、だれも呼ばなくても、定期の処理が会話を配り直して知らせる（#1764）。
#[tokio::test]
async fn a_changed_wait_is_shown_again_by_the_background_work() {
    let (h, _app, id) = working().await;
    stop_by_limit(&h, &id, "t1");
    look(&h);
    // 1回目は覚えるだけなので、先に済ませる。
    waits_again(&h);
    let hour = Duration::from_secs(60 * 60);
    let tasks = deck_service::spawn_background(
        h.service.clone(),
        deck_service::Intervals {
            runtime: hour,
            freshness: hour,
            agents: hour,
            owned: hour,
            works: hour,
            coordinators: Duration::from_millis(50),
            outbox: hour,
            boards: hour,
            merge_queue: hour,
            work_prs: None,
        },
    );
    // どの処理も1回は回り、版が動かなくなるまで待つ。
    let mut rev = h.state().await.rev;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = h.state().await.rev;
        if now == rev {
            break;
        }
        rev = now;
    }
    for enabled in [false, true] {
        let request = SetLimitResumeRequest { enabled };
        h.service.set_limit_resume(request).unwrap();
        let shown = async {
            while h.state().await.rev == rev {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let shown = tokio::time::timeout(Duration::from_secs(10), shown).await;
        assert!(shown.is_ok(), "{enabled} に変えても、会話を配り直さない");
        rev = h.state().await.rev;
    }
    for task in tasks {
        task.abort();
    }
}

/// bot 自身の会話は、どのリポジトリの保護でも止まらない。順番待ちが空なら、わけは付けない。
#[tokio::test]
async fn the_bots_own_session_is_not_held_by_a_protected_repository() {
    let (h, _app, work) = working().await;
    let sent = h
        .say("/v2/coordinators/project-p/messages", "進めて", "s1")
        .await;
    let id = sent.session.clone();
    let mut own = session(&id.0, SessionState::Working);
    own.role = Some(SessionRole::Coordinator);
    own.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    own.host = HostId(crate::limit_move::HERE.into());
    let mut idle = own.clone();
    idle.state = SessionState::Idle;
    let turn = sent.outcome.turn_id.clone().unwrap().0;
    let hit = LimitSignal::Hit(crate::limit_move::limit(&h, RateLimitKind::Session, 3_600));
    crate::limit_move::signal(&h, &id, &turn, hit);
    h.emit(vec![
        DeckEvent::SessionUpdated(own),
        finished(&id, &turn, true),
        DeckEvent::SessionUpdated(idle),
    ]);
    protect(&h, &work);
    let waits = h.state().await.limit_waits;
    assert_eq!(
        waits,
        [LimitWaiting {
            session: id,
            hold: None
        }]
    );
    assert_eq!(queue(&h, &work).await.hold, None);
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

/// Codex の会話でも、同じわけを返す。渡そうとした発言が残っているか、終わる途中なら、わけは付けない（行と会話の状態が
/// 言う。#90）。
#[tokio::test]
async fn a_queue_of_codex_says_why_it_waits() {
    let place = Place::new();
    let (h, app) = crate::dot::dot_harness(place.store()).await;
    let id = started(&h, &app, 1, "opus").await;
    let codex = |state| h.emit(vec![as_codex(&id, state)]);
    codex(SessionState::Idle);
    from_bot(&app, &id).await;
    assert_eq!(queue(&h, &id).await.hold, None);
    for turn in ["f1", "f2", "f3"] {
        h.emit(vec![finished(&id, turn, true)]);
        codex(SessionState::Idle);
    }
    assert_eq!(queue(&h, &id).await.hold, Some(WaitHold::TrackStopped));
    let arguments = json!({ "session": id.0, "text": "もう1つ" });
    assert!(
        tool(&app, "project-p", "send_to_session", arguments)
            .await
            .0
    );
    pause_bot(&h);
    let both = Some(WaitHold::TrackAndBotStopped);
    let list = queue(&h, &id).await;
    assert_eq!((list.messages.len(), list.hold), (1, both));
    for (state, hold) in [
        (SessionState::Interrupted, None),
        (SessionState::Idle, both),
    ] {
        codex(state);
        assert_eq!(queue(&h, &id).await.hold, hold, "{state:?}");
    }
    let row = MessageRef {
        queue: MessageQueue::Bot,
        id: list.messages[0].id.clone(),
    };
    mark(&place, &row, "g", MarkState::Rejected);
    assert_eq!(queue(&h, &id).await.hold, None);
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
    // 前の実行の会話は、起こし直せるのが bot を再開してからなので、利用者の発言も待つ。
    // 本物のプールは、停止中の起動をこう断る。
    h.runtime.0.lock().unwrap().fail_send = Some(deck_agent::AgentError::Fenced(
        deck_agent::FencedWhy::Paused,
    ));
    h.emit(vec![in_state(&id, SessionState::Unknown)]);
    let list = queue(&h, &id).await;
    let held = Some(WaitHold::BotStopped);
    assert_eq!((list.messages.len(), list.hold), (2, held));
}

/// 統括 bot への利用者の発言は、bot を止めている間は渡らない。
#[tokio::test]
async fn a_message_to_the_bot_waits_until_it_resumes() {
    let (h, _app, _id) = working().await;
    let path = "/v2/coordinators/project-p/messages";
    let dot = h.say(path, "進めて", "s1").await.session;
    h.owned_state(&dot, SessionState::Working, SessionRole::Coordinator);
    assert!(h.say(path, "これも", "s2").await.outcome.queued);
    let queue = async || -> QueuedMessageList {
        read(h.get("/v2/coordinators/project-p/queue").await).await
    };
    assert_eq!(queue().await.hold, None);
    pause_bot(&h);
    let list = queue().await;
    let held = Some(WaitHold::BotStopped);
    assert_eq!((list.messages.len(), list.hold), (1, held));
}

const DOT: &str = "/v2/coordinators/project-p/messages";

pub(crate) async fn dot_queue(h: &Harness) -> QueuedMessageList {
    read(h.get("/v2/coordinators/project-p/queue").await).await
}

/// 手の空いた bot と、作業中の会話。どちらも同じ PC の別のログインで動く。
async fn idle_bot() -> (Harness, SessionId, CoordinatorSendOutcome) {
    let (h, _app, work) = working().await;
    let sent = h.say(DOT, "進めて", "s1").await;
    h.dot_turn_on(HERE, &sent, 10, "進めます", 2);
    look(&h);
    (h, work, sent)
}

/// bot のプロセスが `model` で動いていた記録。止まったあとも残る。
fn bot_ran(h: &Harness, id: &SessionId, model: &str) {
    let DeckEvent::SessionUpdated(mut own) = bot_in(id, SessionState::Idle) else {
        unreachable!()
    };
    own.model = Some(model.into());
    h.emit(vec![DeckEvent::SessionUpdated(own)]);
}

fn bot_in(id: &SessionId, state: SessionState) -> DeckEvent {
    let mut own = session(&id.0, state);
    own.role = Some(SessionRole::Coordinator);
    own.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    own.host = HostId(HERE.into());
    DeckEvent::SessionUpdated(own)
}

/// 既定のログイン（bot が使う）の、1時間後に戻る枠切れ。
fn bot_limit(h: &Harness, kind: RateLimitKind, known: bool) {
    let mut hit = crate::limit_move::limit(h, kind, 3_600);
    hit.until = hit.until.filter(|_| known);
    let here = HostId(HERE.into());
    h.service.note_claude_account_limit(None, &here, hit);
}

/// 作業のターンが終わる（bot に知らせが出る）。
fn work_ends(h: &Harness, id: &SessionId, turn: &str) {
    h.emit(vec![
        in_state(id, SessionState::Working),
        finished(id, turn, false),
        in_state(id, SessionState::Idle),
    ]);
    look(h);
}

fn notices(h: &Harness) -> usize {
    told(h, "Deck からの作業の知らせ")
}

/// bot の枠が切れている間は、bot への知らせをためて待ち、戻ったら1回だけ渡す。利用者の発言は待たせない（#1603）。
#[tokio::test]
async fn notices_wait_until_the_limit_of_the_bot_is_back() {
    for known in [true, false] {
        let (h, work, sent) = idle_bot().await;
        waits_again(&h);
        bot_limit(&h, RateLimitKind::Session, known);
        work_ends(&h, &work, "t1");
        assert_eq!(notices(&h), 0, "{:?}", h.sent());
        let list = dot_queue(&h).await;
        let held = Some(WaitHold::UsageLimit);
        assert_eq!((list.messages.len(), list.hold), (1, held));
        // 版が進むので、画面が取り直す。
        let rev = h.state().await.rev;
        waits_again(&h);
        assert!(h.state().await.rev > rev);

        // 利用者の発言は、先にためた知らせを追い越して、すぐ渡る。
        let said = h.say(DOT, "急ぎ", "s2").await;
        assert!(!said.outcome.queued);
        assert_eq!(said.session, sent.session);
        // bot の手がふさがっていても、空いたら先に渡る。
        h.emit(vec![bot_in(&said.session, SessionState::Working)]);
        assert!(h.say(DOT, "次に急ぎ", "s3").await.outcome.queued);
        let list = dot_queue(&h).await;
        assert_eq!((list.messages.len(), list.hold), (2, None));
        h.dot_turn_on(HERE, &said, 10, "はい", 4);
        look(&h);
        assert_eq!((told(&h, "次に急ぎ"), notices(&h)), (1, 0));
        assert_eq!(dot_queue(&h).await.hold, held);

        let turn = format!("fake-turn-{}", h.sent().len());
        h.emit(vec![
            bot_in(&said.session, SessionState::Working),
            finished(&said.session, &turn, false),
            bot_in(&said.session, SessionState::Idle),
        ]);
        look(&h);
        assert_eq!(notices(&h), 0);

        // 時刻が分からなければ、30分後に試す。
        let back = if known { BACK } else { 30 * 60 + 60 };
        h.advance(back - 1);
        look(&h);
        assert_eq!(notices(&h), 0);
        h.advance(1);
        look(&h);
        assert_eq!(notices(&h), 1, "{:?}", h.sent());
        let list = dot_queue(&h).await;
        assert!(list.messages.is_empty() && list.hold.is_none());
        h.advance(BACK);
        look(&h);
        assert_eq!(notices(&h), 1);
    }
}

/// 別の端末で動かす設定に替えた bot は、前の端末のログインの枠では待たない。次に起こす PC の枠で見る（#2365）。
#[tokio::test]
async fn a_stopped_bot_does_not_wait_for_the_limit_of_its_former_device() {
    for (limited, waits) in [("macbook", false), (HERE, true)] {
        let h = harness_full(MemoryStore::default(), None, true, None, devices());
        h.service.poll_works().unwrap();
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        // Todo の知らせは、作業の開始を自動で通す企画にだけ出る。
        set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
        let sent = h.say(DOT, "進めて", "s1").await;
        h.dot_turn_on(HERE, &sent, 10, "進めます", 2);
        look(&h);
        // 前は MacBook で動いていた会話が、止まっている。今の設定で起こすのは、サービスの PC。
        let DeckEvent::SessionUpdated(mut own) = bot_in(&sent.session, SessionState::Idle) else {
            unreachable!()
        };
        own.host = HostId("macbook".into());
        h.emit(vec![DeckEvent::SessionUpdated(own)]);
        let parked = sent.session.clone();
        h.runtime.0.lock().unwrap().fake.parked.push(parked);
        let hit = crate::limit_move::limit(&h, RateLimitKind::Session, 3_600);
        h.service
            .note_claude_account_limit(None, &HostId(limited.into()), hit);
        let track = crate::limit_move::track_id(&h, 1).await;
        adopt(&h, &track, "adopt-1").await;
        h.service.notify_todo_tracks().unwrap();
        look(&h);
        let got = told(&h, "［Deck からの Todo の知らせ］");
        assert_eq!(got, usize::from(!waits), "{limited} {:?}", h.sent());
    }
}

/// bot にまだ会話がなくても、次に起こすモデルと PC の枠が戻るまで待ち、戻ったら1回だけ渡す（#2365）。
#[tokio::test]
async fn notices_wait_for_the_limit_before_the_bot_has_a_conversation() {
    for (kind, known, waits) in [
        (RateLimitKind::Session, true, true),
        (RateLimitKind::Session, false, true),
        // 起こすモデル（Opus）に当たらない枠では、待たない。
        (RateLimitKind::Haiku, true, false),
    ] {
        let case = format!("{kind:?} {known}");
        let (h, _app, work) = working().await;
        bot_limit(&h, kind, known);
        work_ends(&h, &work, "t1");
        assert_eq!(notices(&h), usize::from(!waits), "{case} {:?}", h.sent());
        if !waits {
            continue;
        }
        let list = dot_queue(&h).await;
        let held = Some(WaitHold::UsageLimit);
        assert_eq!((list.messages.len(), list.hold), (1, held), "{case}");
        // 時刻が分からなければ、30分後に試す。
        h.advance(if known { BACK } else { 30 * 60 + 60 });
        look(&h);
        assert_eq!(notices(&h), 1, "{case} {:?}", h.sent());
        assert!(dot_queue(&h).await.messages.is_empty(), "{case}");
        h.advance(BACK);
        look(&h);
        assert_eq!(notices(&h), 1, "{case}");
    }
}

/// bot の会話が使わないアカウントとモデルの枠では、待たない。
#[tokio::test]
async fn notices_do_not_wait_for_a_limit_the_bot_does_not_use() {
    let (h, work, sent) = idle_bot().await;
    bot_ran(&h, &sent.session, "claude-opus-x");
    bot_limit(&h, RateLimitKind::Haiku, true);
    let hit = crate::limit_move::limit(&h, RateLimitKind::Session, 3_600);
    let here = HostId(HERE.into());
    h.service
        .note_claude_account_limit(Some("team"), &here, hit);
    work_ends(&h, &work, "t1");
    assert_eq!(notices(&h), 1, "{:?}", h.sent());
}

/// モデルごとの枠は、プロセスが動いている間はそのモデルで、止まっていれば次に起こすモデルで見る。利用者が bot の
/// モデルを替えたら、前のモデルの枠が戻るのを待たない。
#[tokio::test]
async fn notices_wait_for_the_limit_of_the_model_the_bot_runs_next() {
    for (parked, chosen, waits) in [
        (false, "sonnet", true),
        (true, "sonnet", false),
        (true, "opus", true),
    ] {
        let (h, work, sent) = idle_bot().await;
        let id = &sent.session;
        bot_ran(&h, id, "claude-opus-x");
        bot_limit(&h, RateLimitKind::Opus, true);
        let target = SettingsTarget::Session(id.clone());
        h.set(target, Some(chosen), None, "model").await;
        if parked {
            h.runtime.0.lock().unwrap().fake.parked.push(id.clone());
        }
        work_ends(&h, &work, "t1");
        let case = format!("{parked} {chosen}");
        assert_eq!(notices(&h), usize::from(!waits), "{case}");
        let held = waits.then_some(WaitHold::UsageLimit);
        assert_eq!(dot_queue(&h).await.hold, held, "{case}");
        // 替えたあとに止まっても、待っていた分が渡る。
        if !parked {
            h.runtime.0.lock().unwrap().fake.parked.push(id.clone());
            h.advance(10);
            assert_eq!(notices(&h), 1, "{case}");
        }
    }
}

/// 保護も重なっていれば、利用者が解ける保護のほうを言う。
#[tokio::test]
async fn a_protected_notice_names_the_protection_even_while_the_limit_is_reached() {
    let (h, work, _sent) = idle_bot().await;
    bot_limit(&h, RateLimitKind::Session, true);
    work_ends(&h, &work, "t1");
    assert_eq!(dot_queue(&h).await.hold, Some(WaitHold::UsageLimit));
    protect(&h, &work);
    let list = dot_queue(&h).await;
    let held = Some(WaitHold::RepoProtected);
    assert_eq!((list.messages.len(), list.hold), (1, held), "{list:?}");
}

/// 採用を外した Track の会話は、枠が戻っても続けないので、待っているとは言わない。
#[tokio::test]
async fn a_limited_session_does_not_wait_after_its_track_goes_back_to_idea() {
    let (h, _app, id) = working().await;
    stop_by_limit(&h, &id, "t1");
    assert_eq!(h.state().await.limit_waits.len(), 1);
    let track = crate::limit_move::track_id(&h, 1).await;
    let change = UpdateTrackRequest {
        column: Some(Column::Idea),
        ..track_change("idea")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &change).await).await;
    assert!(h.state().await.limit_waits.is_empty());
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
