//! 利用枠が切れて止まった会話（#1223）と、版の切り替え（#1237）の重なり。
//!
//! 枠切れで止まった会話を続けるかは、枠切れの側だけが決める。更新で失った裏の作業は、続けないと決めた会話でも、次に
//! 渡る発言に添えて知らせる。Deck の知らせ（PR・作業）との重なり（#1706）も、ここで確かめる。

use std::path::Path;

use deck_agent::{
    BackgroundTask, LimitSignal, LoginState, PauseKind, PauseStop, PauseView, RateLimitKind,
    WaitingMessages,
};
use deck_store::{MarkState, MessageQueue, MessageRef};
use serde_json::json;

use crate::common::*;
use crate::dot::{declined_review, written};
use crate::executor_guards::Place;
use crate::limit_move::{
    HERE, ask_start, deck, enable, fail, finished, in_state, limit, look, said, say_to, sent_to,
    signal, started, starts, stop_by_limit, told, track_id,
};
use crate::limit_resume::{
    BACK, by_user, cancel, lines, move_to, open, sent, show_pr, start_issue, states, stop_again,
    stop_in, switch, two_issues,
};
use crate::send_queue::marks::mark;
use crate::waiting::{dot_queue, waits_again};

/// Deck が送る文の全部にある言葉。
const DECK: &str = "Deck";
/// 更新で閉じたことを bot に知らせる文だけにある言葉。
const CLOSED: &str = "プロセスを閉じました";
/// 続きが途切れたかもしれないことを知らせる文だけにある言葉。
const CUT: &str = "返事の前にサービスが止まりました";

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
    let text = text.replace(r#""ask": false"#, r#""ask": true"#);
    assert!(text.contains(r#""ask": true"#), "{text}");
    std::fs::write(&file, text).unwrap();
    // 見回りが来る前に決める。
    let h = open(dir.path(), Some(3_600));
    assert_eq!(cancel(&h, &id).await.status(), StatusCode::OK);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(sent_to(&h, &id, DECK), 0);
}

/// 更新の準備の間に、裏のサブエージェントが止まった。`own_turn` は、CLI が自分で始めたターンも一緒に止まったか。
fn stop_agent(h: &Harness, id: &SessionId, own_turn: bool) {
    let agent = BackgroundTask {
        id: "a1".into(),
        kind: "local_agent".into(),
        ..command()
    };
    let stop = PauseStop {
        session: id.clone(),
        at: h.clock.now(),
        kind: match own_turn {
            true => PauseKind::Turn,
            false => PauseKind::AgentsOnly,
        },
        tools: Vec::new(),
        agents: vec![agent],
        own_turn,
        stopped_by_other: false,
    };
    h.runtime.0.lock().unwrap().fake.pending_stops.push(stop);
    h.service.pump_runtime();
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
        stop_agent(&h, &id, false);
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

/// 続けないと決めたあとに、裏のコマンドの終わりを受けて CLI が自分で始めたターンが、また枠切れになっても、待つものに
/// 戻さない。
#[tokio::test]
async fn a_declined_conversation_does_not_wait_again() {
    for updated in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut h = open(dir.path(), None);
        let id = limited(&h).await;
        decline(&h, &id, "この会話は続けない").await;
        stop_again(&h, &id, "own");
        leave_command(&h, &id);
        look(&h);
        assert!(states(&h).await.is_empty(), "{updated}");
        if updated {
            h = update(dir.path(), h);
        }
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent_to(&h, &id, DECK), 0, "{updated}");

        // 利用者が進めたあとの枠切れは、ふつうどおり待って続ける。
        say_to(&h, &id, "再開して", "m1").await;
        let turn = format!("fake-turn-{}", h.sent().len());
        stop_again(&h, &id, &turn);
        assert_eq!(states(&h).await, [LimitStopState::Waiting], "{updated}");
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent(&h, &id), 1, "{updated}");
    }
}

/// 枠切れの間に裏のサブエージェントが止まり、そのあと CLI が自分で始めたターンで進んだ会話は、ふつうの作業に戻る。
/// 止まったことは、見送ったときはその場で、更新したときは次の版が、1回だけ知らせる。
#[tokio::test]
async fn a_conversation_that_went_on_by_itself_hears_about_the_lost_work() {
    for put_off in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut h = open(dir.path(), None);
        let id = limited(&h).await;
        h.service.start_drain(600, true).unwrap();
        stop_agent(&h, &id, false);
        h.emit(vec![
            said(&id, 700, MessageRole::Assistant, "次へ進みます"),
            finished(&id, "own", false),
        ]);
        h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        assert_eq!(sent_to(&h, &id, DECK), 0);
        if put_off {
            h.service.stop_drain().unwrap();
            rounds(&h);
        } else {
            h = update(dir.path(), h);
        }
        assert_eq!(sent_to(&h, &id, "サブエージェント `a1`"), 1, "{put_off}");
        assert_eq!(sent_to(&h, &id, DECK), 1, "{put_off}");
    }
}

/// 切り替えの間に枠が戻る時刻を過ぎても、止まったことを見る回が済むまで続きを頼まない。先に頼むと、そのあとの回が
/// bot に「閉じた。自動では始まらない」と知らせる（#1718）。
#[tokio::test]
async fn the_continuation_waits_until_the_stops_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = limited(&h).await;
        h.service.shutdown();
        id
    };
    let h = open(dir.path(), None);
    h.clock
        .0
        .fetch_add(BACK + 600, std::sync::atomic::Ordering::SeqCst);
    h.service.pump_runtime();
    assert_eq!(sent(&h, &id), 0);
    rounds(&h);
    assert_eq!((sent(&h, &id), sent_to(&h, &id, "コマンド `b1`")), (1, 1));
    assert_eq!(told(&h, CLOSED), 0);
}

/// 続けないと決めた会話は、次のアカウントの枠が空いても、そちらで続けない。
#[tokio::test]
async fn a_declined_conversation_is_not_moved_to_the_next_account() {
    let (h, app) = deck(r#"["team", "default"]"#).await;
    let id = started(&h, &app, 1, "opus").await;
    let here = HostId(HERE.into());
    let next = limit(&h, RateLimitKind::Session, 600);
    h.service.note_claude_account_limit(None, &here, next);
    stop_by_limit(&h, &id, "t1");
    look(&h);
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    assert_eq!(cancel(&h, &id).await.status(), StatusCode::OK);
    h.advance(1_200);
    stop_by_limit(&h, &id, "own");
    rounds(&h);
    assert_eq!(starts(&h).len(), 1);
    assert!(states(&h).await.is_empty());
}

/// 枠切れの間に CLI が自分で始めたターンが止まり、更新を見送ったときも、枠が戻るまで待つ。そのあと CLI が自分で
/// 進めば、止まったことを1回だけ知らせる。
#[tokio::test]
async fn a_turn_of_its_own_stopped_while_limited_is_not_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let id = limited(&h).await;
    h.service.start_drain(600, true).unwrap();
    stop_agent(&h, &id, true);
    h.service.stop_drain().unwrap();
    rounds(&h);
    assert_eq!(sent_to(&h, &id, DECK), 0);
    h.emit(vec![
        said(&id, 700, MessageRole::Assistant, "次へ進みます"),
        finished(&id, "own", false),
    ]);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    rounds(&h);
    assert_eq!(sent_to(&h, &id, "サブエージェント `a1`"), 1);
    assert_eq!(sent_to(&h, &id, DECK), 1);
}

/// 前の段の PR が merge 済みの作業は、更新をはさんでも、枠が戻ったあとに1回だけ続ける（#1702 との重なり）。
#[tokio::test]
async fn work_whose_earlier_step_was_merged_goes_on_after_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    show_pr(&h, 1, 7, PrState::Merged);
    let id = limited(&h).await;
    let h = update(dir.path(), h);
    assert_eq!(sent_to(&h, &id, DECK), 0);
    h.advance(BACK);
    h.advance(600);
    assert_eq!((sent_to(&h, &id, DECK), sent(&h, &id)), (1, 1));
    assert_eq!(sent_to(&h, &id, "コマンド `b1`"), 1);
}

/// 裏の作業のない、枠切れで止まった作業でも同じ。起動の裏方では、発言の取り出しが定期整理より先に回る。
#[tokio::test]
async fn the_bot_is_not_told_that_a_continued_conversation_was_closed() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = bot_work(&h).await;
        stop_again(&h, &id, "t1");
        look(&h);
        h.service.shutdown();
        id
    };
    let h = open(dir.path(), None);
    h.clock
        .0
        .fetch_add(BACK + 600, std::sync::atomic::Ordering::SeqCst);
    h.service.pump_runtime();
    rounds(&h);
    assert_eq!(sent(&h, &id), 1);
    assert_eq!(told(&h, CLOSED), 0);
}

/// 更新の準備の間にためた発言が渡る会話を、「閉じた。続きは始まらない」と bot に知らせない。渡るのが知らせの回より
/// 先でも後でも同じ。
#[tokio::test]
async fn the_bot_is_not_told_that_a_conversation_with_a_kept_message_was_closed() {
    for first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let h = open(dir.path(), None);
            let id = bot_work(&h).await;
            h.emit(vec![finished(&id, "t1", false)]);
            h.owned_state(&id, SessionState::Idle, SessionRole::Work);
            h.service.start_drain(600, true).unwrap();
            assert!(say_to(&h, &id, "表も直して", "m1").await.queued);
            h.service.shutdown();
            id
        };
        let h = open(dir.path(), None);
        if first {
            h.service.pump_runtime();
            assert_eq!(sent_to(&h, &id, "表も直して"), 1);
        }
        h.service.tick_coordinators();
        rounds(&h);
        assert_eq!(sent_to(&h, &id, "表も直して"), 1, "{first}");
        assert_eq!(told(&h, CLOSED), 0, "{first}");
    }
}

/// 続きの文が起動の枠を待つうちに切り替わっても、次の版が1回だけ渡し、「途切れた」とは知らせない。
#[tokio::test]
async fn a_continuation_waiting_for_a_process_is_handed_by_the_next_version() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        h.runtime.0.lock().unwrap().queued_sends = true;
        h.advance(BACK);
        assert_eq!(sent(&h, &id), 1);
        let (_, text) = h.sent().pop().unwrap();
        h.runtime.0.lock().unwrap().fake.waiting = vec![WaitingMessages {
            session: id.clone(),
            messages: vec![(text, Vec::new())],
        }];
        h.service.shutdown();
        id
    };
    let h = open(dir.path(), None);
    h.advance(600);
    h.advance(600);
    assert_eq!(sent(&h, &id), 1);
    assert!(states(&h).await.is_empty());
    assert_eq!(lines(&h, CUT).await, 0);
}

/// 続きを頼んだあと、この記録を知らない前の版に戻している間に進んだ会話を、進め直した版が「続いていないことがある」と
/// 知らせない。進んでいなければ、今までどおり知らせる。
#[tokio::test]
async fn an_answer_in_an_older_version_is_seen() {
    for answered in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("limit-stops.json");
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        h.advance(BACK);
        assert_eq!(sent(&h, &id), 1);
        // 止めずに落ちた形。前の版は、この記録を読まず、消さない。
        let file = std::fs::read(&kept).unwrap();
        drop(h);
        std::fs::remove_file(&kept).unwrap();
        {
            let h = open(dir.path(), None);
            if answered {
                let reply = said(&id, 800, MessageRole::Assistant, "続きを終えました");
                h.emit(vec![reply, finished(&id, "t9", false)]);
            }
            h.service.shutdown();
        }
        std::fs::write(&kept, &file).unwrap();
        let h = open(dir.path(), None);
        h.advance(600);
        h.advance(600);
        assert_eq!(sent(&h, &id), 0);
        assert!(states(&h).await.is_empty());
        assert_eq!(lines(&h, CUT).await, usize::from(!answered));
    }
}

/// 続けないと決めた会話のことは、更新しても、あとの枠切れでも、bot に知らせ直さない。
#[tokio::test]
async fn the_bot_is_not_told_again_about_a_declined_conversation() {
    for case in ["この会話は続けない", "全体を切", "24時間より先"] {
        let dir = tempfile::tempdir().unwrap();
        let h = open(dir.path(), None);
        let id = limited(&h).await;
        decline(&h, &id, case).await;
        if case == "全体を切" {
            h.advance(BACK);
        } else {
            stop_again(&h, &id, "own");
        }
        rounds(&h);
        // 続けないことをもう知らせたものは、そのあとの失敗も、今までどおり知らせる。bot も同じ枠なので、戻るまで待つ（#1603）。
        let failed = usize::from(case == "24時間より先");
        let waits = dot_queue(&h).await.messages.into_iter();
        let waits = waits.filter(|m| m.text.contains("失敗しました")).count();
        assert_eq!((told(&h, "失敗しました"), waits), (0, failed), "{case}");
        let h = update(dir.path(), h);
        assert_eq!(told(&h, CLOSED), 0, "{case}");
        assert_eq!(sent_to(&h, &id, DECK), 0, "{case}");
    }
}

/// 枠が戻るのを待つ bot への知らせは、サービスを起動し直しても残り、戻ってから1回だけ渡る（#1603）。
#[tokio::test]
async fn a_notice_waiting_for_the_limit_of_the_bot_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let id = bot_work(&h).await;
    let path = "/v2/coordinators/project-p/messages";
    let said_to = h.say(path, "進めて", "s1").await;
    h.dot_turn(&said_to, 10, "はい", 2);
    let host = HostId(String::new());
    let session = limit(&h, RateLimitKind::Session, 3_600);
    h.service.note_claude_account_limit(None, &host, session);
    fail(&h, &id, "w1");
    look(&h);
    let text = "失敗しました";
    assert_eq!(told(&h, text), 0);
    let h = update(dir.path(), h);
    assert_eq!(told(&h, text), 0);
    assert_eq!(dot_queue(&h).await.hold, Some(WaitHold::UsageLimit));
    for _ in 0..2 {
        h.advance(BACK);
        look(&h);
        assert_eq!(told(&h, text), 1);
    }
}

/// 同じ作業の別の会話が始まって待つのをやめた会話は、bot が「続く」と聞いたままなので、更新で閉じたら知らせる。
#[tokio::test]
async fn the_bot_is_told_about_work_dropped_without_a_word() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let id = limited(&h).await;
    let track = two_issues(&h).await;
    start_issue(&mcp_router(h.service.clone()), &track, 1, "opus").await;
    rounds(&h);
    assert!(states(&h).await.is_empty());
    let h = update(dir.path(), h);
    let about = |h: &Harness| {
        let sent = h.sent().into_iter();
        sent.filter(|(_, text)| text.contains(CLOSED) && text.contains(&id.0))
            .count()
    };
    // 起動し直したあとは bot の枠も切れているので、知らせは戻るまで待つ。
    let kept = dot_queue(&h).await.messages.into_iter();
    let kept = kept.filter(|m| m.text.contains(CLOSED) && m.text.contains(&id.0));
    assert_eq!((about(&h), kept.count()), (0, 1));
    assert_eq!(sent_to(&h, &id, DECK), 0);
    h.advance(BACK);
    look(&h);
    assert_eq!(about(&h), 1);
}

/// 続けないと知らせてあれば、そのあと同じ作業を新しい会話で始めても、前の会話のことは知らせ直さない。
#[tokio::test]
async fn work_told_to_be_left_is_not_told_again_after_a_new_start() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let id = limited(&h).await;
    decline(&h, &id, "24時間より先").await;
    by_user(&h, 1).await;
    rounds(&h);
    assert!(states(&h).await.is_empty());
    let h = update(dir.path(), h);
    let sent = h.sent().into_iter();
    let again = sent.filter(|(_, text)| text.contains(CLOSED) && text.contains(&id.0));
    assert_eq!(again.count(), 0);
}

/// 渡せないまま残る発言のある会話は、いつまでも「渡る」とはみなさず、閉じたことを bot に1回だけ知らせる。
#[tokio::test]
async fn the_bot_is_told_when_the_kept_message_cannot_be_handed() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = bot_work(&h).await;
        h.emit(vec![finished(&id, "t1", false)]);
        h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        h.service.start_drain(600, true).unwrap();
        assert!(say_to(&h, &id, "表も直して", "m1").await.queued);
        h.service.shutdown();
        id
    };
    let h = open(dir.path(), None);
    let sessions = h.state().await.sessions;
    let mut gone = sessions.into_iter().find(|s| s.id == id).unwrap();
    gone.cwd = Some("/nonexistent/deck-1718".into());
    h.runtime.push(DeckEvent::SessionUpdated(gone));
    h.service.pump_runtime();
    rounds(&h);
    assert_eq!(sent_to(&h, &id, "表も直して"), 0);
    assert_eq!(told(&h, CLOSED), 0);
    for _ in 0..3 {
        h.advance(600);
        rounds(&h);
    }
    assert_eq!(told(&h, CLOSED), 1);
}

// ---- Deck の知らせとの重なり（#1706） ----

/// 作業 #1 の PR #7 の CI が `ci` になる。
pub(crate) fn show_ci(h: &Harness, head: &str, ci: CiState) {
    let mut work = work_summary(1, Column::InProgress);
    work.pr = Some(PrRef {
        head_sha: Some(head.into()),
        ci: Some(ci),
        ..pr(PrState::Draft)
    });
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    h.service.advance_merge_queue().unwrap();
}

pub(crate) const CI_FAILED: &str = "の CI が落ちました";
/// Deck の知らせに添える、続きも頼む文だけにある言葉。
const GO_ON_TOO: &str = "途中までの作業を確かめて、続きも進めて";

/// 枠が戻ってから続きを頼むまでの間に、CI の失敗の知らせが先に渡るときは、途中だった作業の続きも一緒に頼む。
#[tokio::test]
async fn a_pr_notice_before_the_continuation_also_asks_to_go_on() {
    for queued in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let h = open(dir.path(), None);
        let id = bot_work(&h).await;
        show_ci(&h, "aaaaaaa111", CiState::Pending);
        stop_again(&h, &id, "t1");
        look(&h);
        h.runtime.0.lock().unwrap().no_room = queued;
        h.advance(3_600 + 30);
        assert_eq!(states(&h).await, [LimitStopState::Waiting]);
        show_ci(&h, "bbbbbbb222", CiState::Failed);
        h.runtime.0.lock().unwrap().no_room = false;
        rounds(&h);
        assert_eq!(sent_to(&h, &id, CI_FAILED), 1, "{queued}");
        assert_eq!(sent_to(&h, &id, GO_ON_TOO), 1, "{queued}");
        let turn = format!("fake-turn-{}", h.sent().len());
        h.emit(vec![
            said(&id, 700, MessageRole::Assistant, "直して続けました"),
            finished(&id, &turn, false),
        ]);
        h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        // そのあとの知らせには添えない。
        show_ci(&h, "ccccccc333", CiState::Failed);
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent_to(&h, &id, CI_FAILED), 2, "{queued}");
        assert_eq!(sent_to(&h, &id, GO_ON_TOO), 1, "{queued}");
        assert_eq!(sent(&h, &id), 0, "{queued}");
    }
}

/// bot 自身の会話でも、枠が戻ってから続きを頼むまでの間に作業の知らせが先に渡れば、途中だったことも一緒に頼む。
#[tokio::test]
async fn a_notice_to_the_limited_bot_also_asks_to_go_on() {
    let (h, app) = deck(r#"["team"]"#).await;
    h.runtime.0.lock().unwrap().sends_as_user = true;
    let worker = started(&h, &app, 1, "opus").await;
    let said_to = h
        .say(
            "/v2/coordinators/project-p/messages",
            "残りも順に始めて",
            "s1",
        )
        .await;
    let id = said_to.session.clone();
    let bot = |state| {
        let DeckEvent::SessionUpdated(mut session) = in_state(&id, state) else {
            unreachable!()
        };
        session.role = Some(SessionRole::Coordinator);
        DeckEvent::SessionUpdated(session)
    };
    let turn = said_to.outcome.turn_id.clone().unwrap().0;
    let hit = LimitSignal::Hit(limit(&h, RateLimitKind::Session, 3_600));
    signal(&h, &id, &turn, hit);
    h.emit(vec![
        bot(SessionState::Working),
        finished(&id, &turn, true),
        bot(SessionState::Idle),
    ]);
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    h.advance(3_600 + 20);
    waits_again(&h);
    fail(&h, &worker, "w1");
    look(&h);
    // 自分も枠が戻るのを待つ会話でも、順番待ちのわけが付いたら配り直す。
    let rev = h.state().await.rev;
    waits_again(&h);
    assert!(h.state().await.rev > rev);
    let too = "途中だったことの続きも進めて";
    let both = |h: &Harness| {
        let sent = h.sent().into_iter();
        sent.filter(|(to, text)| to == &id && text.contains("失敗しました") && text.contains(too))
            .count()
    };
    // 枠が戻ったとみなすまでは渡さない（#1603）。
    assert_eq!(told(&h, "失敗しました"), 0);
    h.advance(BACK - 3_620);
    look(&h);
    assert_eq!(both(&h), 1);
    h.emit(vec![
        said(&id, 900, MessageRole::Assistant, "見て、続けました"),
        finished(&id, "n1", false),
        bot(SessionState::Idle),
    ]);
    h.advance(600);
    h.advance(600);
    assert_eq!(told(&h, too), 1);
    assert_eq!(told(&h, "deck_state で今の様子を見直してから"), 0);
}

/// 写真の頼み（`service/screen/remind.rs` と同じ文）。
const PHOTOS: &str = "［Deck からの知らせ］この作業は画面のファイルを変えて Preview に進みましたが、PC とスマホの\
                   幅の、今の画面の写真が Deck にそろっていません。直した画面を screen_open で開き、screen_photo の \
                   keep で残してください（PR や Issue には貼らない）。もう残したあとのとき、画面を開く道具がないとき、\
                   開けないとき、まだ直している途中のときは、撮らずにそのままターンを終えてかまいません\
                   （撮れなくても、終わりの報告は failed にしない）。この知らせのために、コードは直さないで\
                   ください。この知らせは1回だけです。";

/// 続きの頼みを添えるのは、PR の知らせと写真の頼みにだけ。止まるよう頼む知らせや bot の発言には添えない。続けない設定、
/// 採用を外した Track、同じ Track のほかの会話が動いているときも添えない。
#[tokio::test]
async fn only_notices_that_leave_the_work_going_ask_to_go_on() {
    let photos_too = "写真のことだけで終わらせず、途中までの作業を確かめて";
    for (text, note) in [
        (PHOTOS, Some(photos_too)),
        (
            "［Deck からのぶつかりの知らせ］そこで止まってください",
            None,
        ),
        ("テストも足して", None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let h = open(dir.path(), None);
        let id = bot_work(&h).await;
        stop_again(&h, &id, "t1");
        look(&h);
        h.advance(3_600 + 30);
        assert_eq!(states(&h).await, [LimitStopState::Waiting]);
        set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "say").await;
        let say = json!({ "session": id, "text": text });
        written(&mcp_router(h.service.clone()), "send_to_session", say).await;
        let all = h.sent();
        let (to, last) = all.last().unwrap();
        assert_eq!(to, &id);
        match note {
            Some(note) => assert!(last.starts_with(text) && last.contains(note), "{last}"),
            None => assert_eq!(last, text),
        }
    }
    for case in ["切", "Idea", "ほかの会話"] {
        let dir = tempfile::tempdir().unwrap();
        let h = open(dir.path(), None);
        let id = bot_work(&h).await;
        let mut other = None;
        if case == "ほかの会話" {
            other = Some(by_user(&h, 1).await);
            h.advance(10);
            h.emit(vec![in_state(other.as_ref().unwrap(), SessionState::Idle)]);
        }
        stop_again(&h, &id, "t1");
        look(&h);
        h.advance(3_600 + 30);
        assert_eq!(states(&h).await, [LimitStopState::Waiting], "{case}");
        match case {
            "切" => drop(switch(&h, false).await),
            "Idea" => move_to(&h, &TrackId(track_id(&h, 1).await), Column::Idea).await,
            _ => h.emit(vec![in_state(&other.unwrap(), SessionState::Working)]),
        }
        // PR の知らせは、同じ Track で動いているほうへ行くので、写真の頼みで確かめる。
        set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "say").await;
        let say = json!({ "session": id, "text": PHOTOS });
        let said = written(&mcp_router(h.service.clone()), "send_to_session", say).await;
        // 採用を取り消した作業には、「自動」でも利用者が許可してから届く（#1636）。
        if case == "Idea" {
            assert_eq!(said["status"], "awaiting_approval", "{said}");
            assert_eq!(sent_to(&h, &id, PHOTOS), 0);
            let ask = AttentionId(said["attention"].as_str().unwrap().into());
            let allowed = answer(&h, &ask, allow(), "allow").await;
            assert_eq!(allowed.status(), StatusCode::OK);
        }
        assert_eq!(sent_to(&h, &id, PHOTOS), 1, "{case}");
        assert_eq!(told(&h, photos_too), 0, "{case}");
    }
}

/// 渡す前に会話が終わった CI の失敗の知らせは、節目が残っていれば、引き継いだ会話か企画の bot に1回だけ知らせ直す。
/// 直って CI が動いているか通ったあとや、merge のあとは知らせない。
#[tokio::test]
async fn a_pr_notice_not_delivered_before_the_end_is_told_again() {
    for case in ["失敗のまま", "引き継ぎ", "直した", "通った", "merge"] {
        let dir = tempfile::tempdir().unwrap();
        let h = open(dir.path(), None);
        let id = bot_work(&h).await;
        show_ci(&h, "aaaaaaa111", CiState::Pending);
        show_ci(&h, "bbbbbbb222", CiState::Failed);
        assert_eq!(told(&h, CI_FAILED), 0, "作業中なのでためる");
        let next = match case {
            "引き継ぎ" => Some(by_user(&h, 1).await),
            _ => None,
        };
        match case {
            "直した" => show_ci(&h, "ccccccc333", CiState::Pending),
            "通った" => show_ci(&h, "ccccccc333", CiState::Passed),
            "merge" => show_pr(&h, 1, 7, PrState::Merged),
            _ => {}
        }
        let queue = format!("/v2/sessions/{id}/queue");
        let waiting: QueuedMessageList = read(h.get(&queue).await).await;
        assert!(!waiting.messages.is_empty(), "{case}");
        let path = format!("/v2/sessions/{id}/close");
        assert!(h.post(&path, &json!({})).await.status().is_success());
        for _ in 0..3 {
            rounds(&h);
            h.service.advance_merge_queue().unwrap();
            h.service.tick_coordinators();
        }
        let to_bot = "この PR を書いている作業セッションが見つからないか";
        let kept = usize::from(case == "失敗のまま");
        assert_eq!(told(&h, to_bot), kept, "{case}");
        if let Some(next) = next {
            h.owned_state(&next, SessionState::Idle, SessionRole::Work);
            rounds(&h);
            assert_eq!(sent_to(&h, &next, CI_FAILED), 1);
        }
        assert_eq!(
            told(&h, CI_FAILED),
            kept + usize::from(case == "引き継ぎ"),
            "{case}"
        );
        // 直しの回数は、二重に数えない。
        assert_eq!(told(&h, "2回目です"), 0, "{case}");
    }
}

/// 渡したかもしれない CI の失敗の知らせは、会話が終わっても残し、知らせ直さない。印のない知らせは、行を消す保存に失敗しても、
/// 知らせ済みのまま失わない（#90）。
#[tokio::test]
async fn a_pr_notice_that_may_have_been_handed_is_kept_and_not_told_again() {
    let to_bot = "この PR を書いている作業セッションが見つからないか";
    let marks = [MarkState::Sending, MarkState::Rejected, MarkState::Unknown];
    for state in marks.map(Some).into_iter().chain([None]) {
        let place = Place::new();
        let h = open(place.0.path(), None);
        let id = bot_work(&h).await;
        show_ci(&h, "aaaaaaa111", CiState::Pending);
        show_ci(&h, "bbbbbbb222", CiState::Failed);
        let queue = queue_paths::session(&id);
        let waiting = h.queue(&queue).await.messages;
        assert_eq!(waiting.len(), 1);
        let notice = MessageRef {
            queue: MessageQueue::Bot,
            id: waiting[0].id.clone(),
        };
        match state {
            Some(state) => mark(&place, &notice, "g", state),
            None => place.raw(&format!(
                "CREATE TRIGGER broken BEFORE DELETE ON bot_outbox WHEN OLD.id = '{}'
                 BEGIN SELECT RAISE(ABORT, '試験'); END",
                notice.id
            )),
        }
        let path = format!("/v2/sessions/{id}/close");
        assert!(h.post(&path, &json!({})).await.status().is_success());
        for _ in 0..3 {
            rounds(&h);
            h.service.advance_merge_queue().unwrap();
            h.service.tick_coordinators();
        }
        assert_eq!(h.queue(&queue).await.messages.len(), 1, "{state:?}");
        assert_eq!(told(&h, to_bot) > 0, state.is_none(), "{state:?}");
        if state.is_none() {
            place.raw("DROP TRIGGER broken");
            h.service.tick_coordinators();
            assert!(h.queue(&queue).await.messages.is_empty());
        }
    }
}

/// マージキューで `state` の、PR #7 の件。
fn queued_pr(id: &str, head: &str, state: MergeQueueState, enqueued: i64) -> DeckEvent {
    DeckEvent::MergeQueueUpdated(MergeQueueEntry {
        id: MergeQueueEntryId(id.into()),
        project: ProjectId("p".into()),
        pr: GitHubItem::new(work_summary(1, Column::Todo).work.repo, IssueNumber(7)),
        title: "PR".into(),
        url: String::new(),
        base: "develop".into(),
        head_sha: head.into(),
        state,
        position: 0,
        enqueued_at: at(enqueued),
        updated_at: at(enqueued),
        requested_by: None,
        updating_from: None,
        merge_sha: None,
        message: (state == MergeQueueState::Failed).then(|| "CI が落ちた".into()),
    })
}

/// 差し戻しとキューの失敗は、直ったあとも記録に残る。渡す前に会話が終わったとき、最後の件だけを bot に知らせ直し、あとの
/// レビューやキューの件があるときと、push し直したあとは知らせない。
#[tokio::test]
async fn only_the_last_unsettled_review_or_queue_failure_is_told_again() {
    const OLD: &str = "aaaaaaa111";
    const NEW: &str = "bbbbbbb222";
    let failed = |id, at| queued_pr(id, OLD, MergeQueueState::Failed, at);
    for (kind, first, second, later) in [
        (
            "は、独立レビューで差し戻されました",
            declined_review(OLD, T0),
            declined_review(NEW, T0 + 60),
            None,
        ),
        (
            "は、マージキューで止まりました",
            failed("q1", T0),
            failed("q2", T0 + 60),
            Some(queued_pr("q3", OLD, MergeQueueState::Waiting, T0 + 120)),
        ),
    ] {
        for case in ["残っている", "2件目", "push のあと", "入れ直した"] {
            let dir = tempfile::tempdir().unwrap();
            let h = open(dir.path(), None);
            let id = bot_work(&h).await;
            show_ci(&h, OLD, CiState::Pending);
            h.emit(vec![first.clone()]);
            h.service.advance_merge_queue().unwrap();
            assert_eq!(told(&h, kind), 0, "作業中なのでためる");
            match (case, &later) {
                ("2件目", _) => {
                    h.emit(vec![second.clone()]);
                    if later.is_none() {
                        show_ci(&h, NEW, CiState::Pending);
                    }
                    h.service.advance_merge_queue().unwrap();
                }
                ("push のあと", _) => show_ci(&h, NEW, CiState::Pending),
                ("入れ直した", Some(later)) => h.emit(vec![later.clone()]),
                ("入れ直した", None) => continue,
                _ => {}
            }
            let path = format!("/v2/sessions/{id}/close");
            assert!(h.post(&path, &json!({})).await.status().is_success());
            for _ in 0..3 {
                rounds(&h);
                h.service.advance_merge_queue().unwrap();
                h.service.tick_coordinators();
            }
            let count: usize = h.sent().iter().map(|(_, t)| t.matches(kind).count()).sum();
            let kept = matches!(case, "残っている" | "2件目");
            assert_eq!(count, usize::from(kept), "{kind} {case}");
        }
    }
}

/// 同じ Track のほかの会話が先に進んでいる間に、枠が戻るのを待つ会話。
async fn waiting_while_another_goes_on(h: &Harness) -> (SessionId, SessionId) {
    let id = bot_work(h).await;
    // 偽の会話の ID は起動ごとに1から振る。入れ直したあとの bot の会話と、ほかの会話がぶつからないようにする。
    h.say("/v2/coordinators/project-p/messages", "進めて", "s1")
        .await;
    let other = by_user(h, 1).await;
    h.advance(10);
    h.emit(vec![in_state(&other, SessionState::Idle)]);
    stop_again(h, &id, "t1");
    look(h);
    h.emit(vec![in_state(&other, SessionState::Working)]);
    set_mode(h, DotWriteKind::SendMessage, ApprovalMode::Auto, "say").await;
    (id, other)
}

/// 写真の頼みを渡す。答えるターンを返す。
async fn ask_photos(h: &Harness, id: &SessionId) -> String {
    hand(h, id, PHOTOS).await
}

/// Deck の知らせ `text` を渡す。答えるターンを返す。
async fn hand(h: &Harness, id: &SessionId, text: &str) -> String {
    let say = json!({ "session": id, "text": text });
    written(&mcp_router(h.service.clone()), "send_to_session", say).await;
    assert_eq!(sent_to(h, id, text), 1);
    format!("fake-turn-{}", h.sent().len())
}

/// 止めたターンの終わりにする。
fn interrupt(end: &mut DeckEvent) {
    let DeckEvent::TurnFinished(turn) = end else {
        unreachable!()
    };
    turn.stop_reason = Some("interrupted".into());
}

/// 続きの頼みを添えずに Deck の知らせを渡した会話は、その返事のあとも待ち、ほかの会話が終わったら続きを1回頼む（#1793）。
/// 返事がまた枠切れになっても、待つ間か返事の途中でサービスが入れ直っても（更新の準備で返事を止めたときも）、CLI が自分で
/// 始めたターンが先に終わっても、返事の終わりを取り逃しても、そのあとすぐ次の知らせが渡っても同じ。利用者が発言したか
/// 止めたか、返事が失敗したときは、今までどおり頼まない。
#[tokio::test]
async fn a_notice_without_the_continuation_leaves_it_waiting() {
    const CI: &str = "［Deck からの PR の知らせ］PR #7 の CI が落ちました";
    for (case, asks) in [
        ("返事", 1),
        ("待つ間に入れ直し", 1),
        ("CLI のターンが先", 1),
        ("終わりを取り逃す", 1),
        ("また枠切れ", 1),
        ("返事の途中で入れ直し", 1),
        ("終わりを取り逃して2通め", 1),
        ("ほかの会話の手が空いて2通め", 1),
        ("入れ直しのあとに2通め", 1),
        ("更新の準備で止めて入れ直し", 1),
        ("利用者の発言", 0),
        ("中断", 0),
        ("失敗", 0),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut h = open(dir.path(), None);
        let (id, other) = waiting_while_another_goes_on(&h).await;
        let reopen = |h: Harness| {
            h.service.shutdown();
            drop(h);
            let h = open(dir.path(), None);
            h.emit(vec![in_state(&other, SessionState::Working)]);
            h
        };
        if case == "待つ間に入れ直し" {
            h = reopen(h);
            h.advance(10);
        }
        h.advance(BACK);
        let turn = match case {
            "入れ直しのあとに2通め" => hand(&h, &id, CI).await,
            _ => ask_photos(&h, &id).await,
        };
        // 答えている間は、ほかの会話が終わっても、割り込まない。会話の様子がまだ「待機中」に見えるときも同じ。
        h.emit(vec![in_state(&other, SessionState::Idle)]);
        h.advance(60);
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        if case == "CLI のターンが先" {
            let mut own = finished(&id, "own", false);
            let DeckEvent::TurnFinished(ended) = &mut own else {
                unreachable!()
            };
            ended.turn_id = None;
            h.emit(vec![own]);
        }
        h.emit(vec![said(&id, 700, MessageRole::Assistant, "撮りました")]);
        // 5分たつ前は、返事の終わりを取り逃したとはまだみなさない。
        let soon = case.starts_with("ほかの会話");
        h.advance(if soon { 60 } else { 600 });
        assert_eq!(sent(&h, &id), 0, "{case}");
        h.emit(vec![in_state(&other, SessionState::Working)]);
        let mut end = finished(&id, &turn, case == "失敗");
        match case {
            "また枠切れ" => stop_again(&h, &id, &turn),
            "返事の途中で入れ直し" => h = reopen(h),
            "入れ直しのあとに2通め" | "終わりを取り逃して2通め" | "ほかの会話の手が空いて2通め" =>
            {
                let turn = if case.starts_with("入れ直し") {
                    h = reopen(h);
                    ask_photos(&h, &id).await
                } else {
                    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
                    if soon {
                        h.emit(vec![in_state(&other, SessionState::Idle)]);
                    }
                    let turn = hand(&h, &id, CI).await;
                    h.emit(vec![in_state(&other, SessionState::Working)]);
                    turn
                };
                h.owned_state(&id, SessionState::Working, SessionRole::Work);
                h.emit(vec![finished(&id, &turn, false)]);
                h.owned_state(&id, SessionState::Idle, SessionRole::Work);
            }
            "更新の準備で止めて入れ直し" => {
                h.service.start_drain(600, true).unwrap();
                let stop = PauseStop {
                    session: id.clone(),
                    at: h.clock.now(),
                    kind: PauseKind::Turn,
                    tools: Vec::new(),
                    agents: Vec::new(),
                    own_turn: false,
                    stopped_by_other: false,
                };
                let runtime = &h.runtime;
                runtime.0.lock().unwrap().fake.pending_stops.push(stop);
                interrupt(&mut end);
                h.emit(vec![end.clone()]);
                h.owned_state(&id, SessionState::Interrupted, SessionRole::Work);
                h = reopen(h);
                h.advance(600);
                assert_eq!(sent_to(&h, &id, "Deck"), 0, "更新の続きは頼まない");
            }
            "利用者の発言" => h.emit(vec![said(&id, 701, MessageRole::User, "ここも直して")]),
            "中断" => interrupt(&mut end),
            _ => {}
        }
        let done = [
            "また枠切れ",
            "返事の途中で入れ直し",
            "更新の準備で止めて入れ直し",
        ];
        if !done.contains(&case) && !case.contains("2通め") {
            if case != "終わりを取り逃す" {
                h.emit(vec![end]);
            }
            h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        }
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent(&h, &id), 0, "{case}");
        assert_eq!(states(&h).await.len(), asks, "{case}");
        h.emit(vec![in_state(&other, SessionState::Idle)]);
        for _ in 0..4 {
            h.advance(600);
        }
        assert_eq!(sent(&h, &id), asks, "{case}");
        let failed = usize::from(case == "失敗");
        assert_eq!(told(&h, "失敗しました"), failed, "{case}");
    }
}
