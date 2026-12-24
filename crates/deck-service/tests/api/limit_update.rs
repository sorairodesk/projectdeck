//! 利用枠が切れて止まった会話（#1223）と、版の切り替え（#1237）の重なり。
//!
//! 枠切れで止まった会話を続けるかは、枠切れの側だけが決める。更新で失った裏の作業は、続けないと決めた会話でも、次に
//! 渡る発言に添えて知らせる。

use std::path::Path;

use deck_agent::{BackgroundTask, LoginState, PauseKind, PauseStop, PauseView, RateLimitKind};

use crate::common::*;
use crate::limit_move::{
    HERE, ask_start, enable, finished, limit, look, said, say_to, sent_to, starts, stop_by_limit,
    track_id,
};
use crate::limit_resume::{BACK, by_user, cancel, move_to, open, sent, states, stop_again, switch};

/// Deck が送る文の全部にある言葉。
const DECK: &str = "Deck";

fn command() -> BackgroundTask {
    BackgroundTask {
        id: "b1".into(),
        run_id: None,
        kind: "local_bash".into(),
        description: "dev server".into(),
        since: Some(at(T0)),
        ambient: false,
    }
}

/// `id` は手が空いていて、裏でコマンドが動いている。
fn leave_command(h: &Harness, id: &SessionId) {
    let view = PauseView {
        background: vec![command()],
        turn_ended: Some(h.clock.now()),
        ..PauseView::default()
    };
    let mut runtime = h.runtime.0.lock().unwrap();
    runtime.fake.views.insert(id.clone(), view);
}

/// bot が始めた #1 の作業が動いている。
async fn bot_work(h: &Harness) -> SessionId {
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    adopt(h, &track_id(h, 1).await, "adopt").await;
    let done = ask_start(h, &mcp_router(h.service.clone()), 1, "opus").await;
    let id = SessionId(done["session"].as_str().unwrap().into());
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    id
}

/// 枠切れで止まり、裏でコマンドが動いている作業。
async fn limited(h: &Harness) -> SessionId {
    let id = bot_work(h).await;
    stop_again(h, &id, "t1");
    leave_command(h, &id);
    look(h);
    id
}

/// 今の版を止めて、次の版を起こす。枠は、あと1時間切れている。
fn update(dir: &Path, h: Harness) -> Harness {
    let now = h.clock.now();
    h.service.shutdown();
    drop(h);
    let next = open(dir, None);
    let passed = next.clock.now().secs_until(now);
    next.clock
        .0
        .fetch_add(passed, std::sync::atomic::Ordering::SeqCst);
    let session = limit(&next, RateLimitKind::Session, 3_600);
    let host = HostId(String::new());
    next.service.note_claude_account_limit(None, &host, session);
    rounds(&next);
    next
}

fn rounds(h: &Harness) {
    for _ in 0..3 {
        h.advance(10);
        look(h);
    }
}

/// 枠切れの続きをやめるわけ。
async fn decline(h: &Harness, id: &SessionId, case: &str) {
    match case {
        "この会話は続けない" => {
            assert_eq!(cancel(h, id).await.status(), StatusCode::OK);
        }
        "全体を切" => {
            switch(h, false).await;
        }
        "採用を外す" => {
            let track = TrackId(track_id(h, 1).await);
            move_to(h, &track, Column::Idea).await;
        }
        "24時間より先" => {
            let weekly = limit(h, RateLimitKind::Weekly, 2 * 86_400);
            let host = HostId(String::new());
            h.service.note_claude_account_limit(None, &host, weekly);
        }
        _ => unreachable!("{case}"),
    }
    rounds(h);
}

/// 続けないと決めた会話には、更新の前に決めても後に決めても、Deck から何も届かない。失った裏の作業は、利用者が
/// 話しかけたときに1回だけ添える（#1698）。
#[tokio::test]
async fn a_declined_conversation_hears_nothing_after_an_update() {
    for case in [
        "この会話は続けない",
        "全体を切",
        "採用を外す",
        "24時間より先",
    ] {
        for first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let h = open(dir.path(), None);
            let id = limited(&h).await;
            if first {
                decline(&h, &id, case).await;
            }
            let h = update(dir.path(), h);
            if !first {
                assert_eq!(states(&h).await, [LimitStopState::Waiting]);
                decline(&h, &id, case).await;
            }
            for _ in 0..3 {
                h.advance(BACK);
                look(&h);
            }
            let name = format!("{case}、先に決めた：{first}");
            assert_eq!(sent_to(&h, &id, DECK), 0, "{name}");

            say_to(&h, &id, "再開して", "m1").await;
            rounds(&h);
            say_to(&h, &id, "表も直して", "m2").await;
            rounds(&h);
            assert_eq!(sent_to(&h, &id, "再開して"), 1, "{name}");
            assert_eq!(sent_to(&h, &id, "コマンド `b1`"), 1, "{name}");
            assert_eq!(sent_to(&h, &id, "自動の知らせ"), 0, "{name}");
        }
    }
}

/// 3回続けて止まって bot に任せた会話も、更新で起こさない。
#[tokio::test]
async fn a_conversation_given_up_is_not_woken_by_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let id = limited(&h).await;
    for turn in 1..=3 {
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent(&h, &id), turn);
        let turn = format!("fake-turn-{}", h.sent().len());
        stop_again(&h, &id, &turn);
    }
    assert_eq!(states(&h).await, [LimitStopState::GaveUp]);
    leave_command(&h, &id);
    let h = update(dir.path(), h);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(sent_to(&h, &id, DECK), 0);
    assert_eq!(states(&h).await, [LimitStopState::GaveUp]);
}

/// この直しの前の版が残した記録（続きを頼む形）でも、続けないと決めたら頼まない。
#[tokio::test]
async fn a_record_of_an_older_version_is_not_asked_either() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("coordinators/interrupted.json");
    let h = open(dir.path(), None);
    let id = limited(&h).await;
    h.service.shutdown();
    drop(h);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(r#""ask": false"#), "{text}");
    std::fs::write(&file, text.replace(r#""ask": false"#, r#""ask": true"#)).unwrap();
    // 見回りが来る前に決める。
    let h = open(dir.path(), Some(3_600));
    assert_eq!(cancel(&h, &id).await.status(), StatusCode::OK);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(sent_to(&h, &id, DECK), 0);
}

/// 更新を見送ったときも同じ。止めたサブエージェントの知らせは、枠が戻ったあとの1通に添えるか、続けないなら
/// 次の発言に添える。
#[tokio::test]
async fn a_put_off_update_does_not_wake_a_limited_conversation() {
    for declined in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let h = open(dir.path(), None);
        let id = limited(&h).await;
        if declined {
            decline(&h, &id, "この会話は続けない").await;
        }
        h.service.start_drain(600, true).unwrap();
        let stop = PauseStop {
            session: id.clone(),
            at: h.clock.now(),
            kind: PauseKind::AgentsOnly,
            tools: Vec::new(),
            agents: vec![BackgroundTask {
                id: "a1".into(),
                kind: "local_agent".into(),
                ..command()
            }],
            own_turn: false,
            stopped_by_other: false,
        };
        h.runtime.0.lock().unwrap().fake.pending_stops.push(stop);
        h.service.pump_runtime();
        h.service.stop_drain().unwrap();
        rounds(&h);
        assert_eq!(sent_to(&h, &id, DECK), 0, "{declined}");
        h.advance(BACK);
        h.advance(600);
        let asked = usize::from(!declined);
        assert_eq!((sent_to(&h, &id, DECK), sent(&h, &id)), (asked, asked));
        say_to(&h, &id, "再開して", "m1").await;
        rounds(&h);
        assert_eq!(sent_to(&h, &id, "サブエージェント `a1`"), 1, "{declined}");
    }
}

/// 続けないと決めたあとで、だれかが先に進めた会話は、ふつうの作業に戻る。更新で止まれば、続きを頼む。
#[tokio::test]
async fn a_conversation_that_moved_on_is_continued_as_usual() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let id = limited(&h).await;
    decline(&h, &id, "この会話は続けない").await;
    say_to(&h, &id, "やっぱり進めて", "m1").await;
    let turn = format!("fake-turn-{}", h.sent().len());
    h.emit(vec![
        said(&id, 700, MessageRole::Assistant, "進めました"),
        finished(&id, &turn, false),
    ]);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    leave_command(&h, &id);
    let h = update(dir.path(), h);
    assert_eq!(sent_to(&h, &id, "裏で動いていた作業"), 1);
}

/// 同じ Track の作業を利用者が始め直したら、枠が戻っても、更新で止まった前の会話は起こさない。
#[tokio::test]
async fn a_new_conversation_wins_over_the_old_one_after_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let id = limited(&h).await;
    let h = update(dir.path(), h);
    let new = by_user(&h, 1).await;
    assert_ne!(new, id);
    rounds(&h);
    h.owned_state(&new, SessionState::Idle, SessionRole::Work);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(sent_to(&h, &id, DECK), 0);
}

/// 次のアカウントへ回すのを待つ会話には、更新のあとも続きを頼まず、新しい会話で続ける。
#[tokio::test]
async fn a_conversation_waiting_to_move_is_not_asked_after_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let location = deck_store::StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let open = || {
        let devices = Devices::in_memory(Vec::new()).serving(HostId(HERE.into()), Vec::new());
        let store = deck_store::SqliteStore::open(location.clone()).unwrap();
        let dots = Some(dir.path().join("dots"));
        let h = harness_full(store, dots, true, None, devices);
        h.service.poll_works().unwrap();
        enable(&h, r#"["team", "default"]"#, LoginState::Ready);
        h
    };
    let h = open();
    let id = bot_work(&h).await;
    stop_by_limit(&h, &id, "t1");
    leave_command(&h, &id);
    h.service.shutdown();
    drop(h);

    let h = open();
    let session = limit(&h, RateLimitKind::Session, 3_600);
    let here = HostId(HERE.into());
    h.service
        .note_claude_account_limit(Some("team"), &here, session);
    rounds(&h);
    assert_eq!(sent_to(&h, &id, DECK), 0);
    assert_eq!(starts(&h).len(), 1);
}
