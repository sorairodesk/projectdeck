//! 利用枠が切れて止まった会話を、枠が戻ったあとに、同じ会話で続ける（#1223）。

use std::path::Path;
use std::sync::Arc;

use axum::extract::ConnectInfo;
use deck_agent::{
    BackgroundTask, LimitSeen, LimitSignal, LoginState, PauseKind, PauseStop, PauseView, RateLimit,
    RateLimitKind,
};
use deck_api::{LIMIT_RESUME_SCREEN, SCHEDULES_SCREEN, SCREEN_HEADER, TOKEN_COOKIE};
use deck_service::{ApiToken, ClaudeAccounts, ClientAddr, TailscaleIdentity};
use serde_json::{Value, json};

use crate::common::*;
use crate::limit_move::{
    FULL, HERE, Login, ask_start, badge, deck, fail, finished, in_state, limit, look,
    own_turn_hits_the_limit, said, say_to, sent_to, signal, started, starts, starts_on_send,
    stop_by_limit, told, track_id,
};

/// 続きを頼む文だけにある言葉。
const TEXT: &str = "枠が戻る時刻を過ぎたので、同じ会話で続けます";
/// 1時間後に戻る枠を試し始めるまでの秒数。
pub(crate) const BACK: i64 = 3_600 + 60;
/// 順番に次のアカウントがない。
const ALONE: &str = r#"["team"]"#;

async fn alone() -> (Harness, Router) {
    let (h, app) = deck(ALONE).await;
    h.runtime.0.lock().unwrap().sends_as_user = true;
    (h, app)
}

pub(crate) fn asked(h: &Harness, id: &SessionId) -> usize {
    sent_to(h, id, TEXT)
}

async fn list(h: &Harness) -> LimitResumeList {
    read(h.get(LIMIT_RESUME_PATH).await).await
}

pub(crate) async fn states(h: &Harness) -> Vec<LimitStopState> {
    list(h)
        .await
        .stops
        .into_iter()
        .map(|stop| stop.state)
        .collect()
}

pub(crate) async fn switch(h: &Harness, enabled: bool) -> LimitResumeList {
    read(
        h.post(LIMIT_RESUME_PATH, &SetLimitResumeRequest { enabled })
            .await,
    )
    .await
}

pub(crate) async fn cancel(h: &Harness, id: &SessionId) -> Response {
    let request = CancelLimitResumeRequest {
        session: id.clone(),
    };
    h.post(LIMIT_RESUME_CANCEL_PATH, &request).await
}

/// dot が始めた作業が、1時間後に戻る枠切れで止まっている。
pub(crate) async fn stopped() -> (Harness, Router, SessionId) {
    let (h, app) = alone().await;
    let id = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &id, "t1");
    look(&h);
    (h, app, id)
}

/// 続きへの返事が始まり、ターンが終わった。
fn answered(h: &Harness, id: &SessionId, turn: &str) {
    h.emit(vec![
        in_state(id, SessionState::Working),
        said(id, 700, MessageRole::Assistant, "続きから進めます"),
        finished(id, turn, false),
        in_state(id, SessionState::Idle),
    ]);
}

/// 戻る時刻のあとに、同じ会話へ1通だけ届く。待つ間は失敗と知らせず、カードと一覧と `deck_state` で分かる。
#[tokio::test]
async fn work_goes_on_in_the_same_conversation_after_the_reset() {
    let (h, app, id) = stopped().await;
    assert_eq!(told(&h, "失敗しました"), 0);
    let label = badge(&h, 1).await.unwrap();
    assert!(label.contains("戻ったら同じ会話で続ける"), "{label}");
    let (_, text) = tool(&app, "project-p", "deck_state", json!({})).await;
    assert!(text.contains("waiting_for_usage_limit"), "{text}");
    let shown = list(&h).await;
    assert!(shown.enabled);
    assert_eq!(shown.stops.len(), 1);
    assert_eq!(shown.stops[0].state, LimitStopState::Waiting);
    assert_eq!(shown.stops[0].session, id);
    let now = h.clock.now().unix_secs();
    assert_eq!(shown.stops[0].stopped_at.unix_secs(), now);
    assert_eq!(shown.stops[0].back_at.unwrap().unix_secs(), now + 3_600);

    h.advance(BACK - 1);
    look(&h);
    assert_eq!(asked(&h, &id), 0, "戻る時刻と余裕の間は待つ");
    h.advance(1);
    assert_eq!(asked(&h, &id), 1);
    assert_eq!(states(&h).await, [LimitStopState::Asked]);
    for _ in 0..5 {
        h.advance(600);
        look(&h);
    }
    assert_eq!(asked(&h, &id), 1, "1回だけ");
    answered(&h, &id, "t2");
    assert!(states(&h).await.is_empty());
    assert_eq!(badge(&h, 1).await, None);
    h.advance(600);
    assert_eq!((asked(&h, &id), starts(&h).len()), (1, 1));
}

/// 枠が戻って続きを頼んだ会話が動いている間は、dot が同じ Issue を頼んでも、2つ目を始めず、待たせもしない。続きが終わるか、
/// 会話が別の頼みに答えているときと、別の Issue の頼みは断らない（#1823）。
#[tokio::test]
async fn work_that_goes_on_is_not_started_beside_itself() {
    for order in [Some(ALONE), None] {
        let (h, app) = match order {
            Some(order) => deck(order).await,
            None => crate::start_queue::open_queue(Devices::none()).await,
        };
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let id = started(&h, &app, 1, "opus").await;
        let track = two_issues(&h).await;
        // 続きの頼みが、最初の指示（50番）よりあとになるようにする。
        h.runtime.0.lock().unwrap().seq = 100;
        stop_by_limit(&h, &id, "t1");
        look(&h);
        h.advance(BACK);
        look(&h);
        assert_eq!(asked(&h, &id), 1, "{order:?}");
        let args = json!({ "track": track, "repo": "o/r", "issue": 1, "prompt": "#1 をやり直す" });
        let refused = async |when: &str| {
            let (is_error, text) =
                tool(&app, "project-p", "start_track_session", args.clone()).await;
            assert!(
                is_error && text.contains("重ねて始めない"),
                "{when}: {text}"
            );
        };
        refused("返事の前").await;
        h.emit(vec![
            in_state(&id, SessionState::Working),
            said(&id, 700, MessageRole::Assistant, "続きから進めます"),
        ]);
        assert!(states(&h).await.is_empty());
        refused("返事が始まったあと").await;
        h.advance(600);
        look(&h);
        assert_eq!(starts(&h).len(), 1, "待たせてもいない");
        assert_eq!(start_issue(&app, &track, 3, "opus").await["status"], "done");
        h.emit(vec![said(&id, 701, MessageRole::User, "別の頼み")]);
        start_issue(&app, &track, 1, "opus").await;
    }
    let (h, app, id) = stopped().await;
    h.advance(BACK);
    look(&h);
    answered(&h, &id, "t2");
    h.advance(600);
    let again = ask_start(&h, &app, 1, "opus").await;
    assert_eq!(again["status"], "done", "{again}");
}

/// 枠の戻りを待っていた時間は、CI の直しの時間の上限（120分）に数えない（#2163）。
#[tokio::test]
async fn the_time_to_fix_ci_does_not_run_while_waiting_for_the_limit() {
    for limited in [true, false] {
        let (h, app) = alone().await;
        let id = started(&h, &app, 1, "opus").await;
        let ci = |head: &str, state: CiState| {
            let mut work = work_summary(1, Column::InProgress);
            let mut found = pr(PrState::Open);
            found.head_sha = Some(head.into());
            found.ci = Some(state);
            work.pr = Some(found);
            h.emit(vec![DeckEvent::WorkUpdated(work)]);
            h.service.advance_merge_queue().unwrap();
        };
        let minutes = |count: i64| {
            for _ in 0..count {
                h.advance(60);
                look(&h);
                h.service.advance_merge_queue().unwrap();
            }
        };
        ci("0000000aaa", CiState::Pending);
        h.emit(vec![in_state(&id, SessionState::Idle)]);
        ci("1111111aaa", CiState::Failed);
        h.emit(vec![in_state(&id, SessionState::Working)]);
        minutes(10);
        if limited {
            stop_by_limit(&h, &id, "t1");
        }
        minutes(BACK / 60 + 1);
        assert_eq!(asked(&h, &id), usize::from(limited));
        minutes(60);
        answered(&h, &id, "t2");
        ci("2222222aaa", CiState::Failed);
        let told = sent_to(&h, &id, "の CI が落ちました");
        let open = h.state().await.attention;
        let stops = open.iter().filter(|a| a.id.0.starts_with("fix-loop:"));
        let expected = if limited { (2, 0) } else { (1, 1) };
        assert_eq!((told, stops.count()), expected);
    }
}

/// 利用者が画面から始めた、採用した Track の作業も続ける。
#[tokio::test]
async fn adopted_work_started_from_the_screen_goes_on() {
    let (h, _app) = alone().await;
    let id = by_user(&h, 1).await;
    stop_by_limit(&h, &id, "t1");
    h.advance(BACK);
    assert_eq!(asked(&h, &id), 1);
}

pub(crate) async fn by_user(h: &Harness, issue: u32) -> SessionId {
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track_id(h, issue).await)),
        ..start_request(SessionRole::Work, &format!("by-user-{issue}"))
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let id = started.session.id;
    h.emit(vec![in_state(&id, SessionState::Working)]);
    id
}

/// だれかが先に進めた・止めた・閉じた会話、作業の終わった会話、始め直した Track の会話には送らない。
#[tokio::test]
async fn nothing_is_sent_when_the_work_moved_on() {
    for case in [
        "利用者が送った",
        "bot が送った",
        "止めた",
        "閉じた",
        "PR が merge された",
        "PR が閉じた",
        "Track が Done",
        "採用を外した",
        "bot が始め直した",
        "取り消した",
    ] {
        let (h, app, id) = stopped().await;
        let track = TrackId(track_id(&h, 1).await);
        match case {
            "利用者が送った" => {
                say_to(&h, &id, "先に進めて", "m1").await;
                answered(&h, &id, "t2");
            }
            "bot が送った" => {
                set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
                let arguments = json!({ "session": id.0, "text": "続けて" });
                let (is_error, text) = tool(&app, "project-p", "send_to_session", arguments).await;
                assert!(!is_error, "{text}");
                answered(&h, &id, "t2");
            }
            "止めた" | "閉じた" => {
                let act = if case == "止めた" {
                    "interrupt"
                } else {
                    "close"
                };
                let path = format!("/v2/sessions/{id}/{act}");
                assert!(h.post(&path, &json!({})).await.status().is_success());
            }
            "PR が merge された" | "PR が閉じた" => {
                let mut work = work_summary(1, Column::InProgress);
                work.pr = Some(pr(match case {
                    "PR が閉じた" => PrState::Closed,
                    _ => PrState::Merged,
                }));
                h.emit(vec![DeckEvent::WorkUpdated(work)]);
            }
            "Track が Done" => move_to(&h, &track, Column::Done).await,
            "採用を外した" => move_to(&h, &track, Column::Idea).await,
            "bot が始め直した" => {
                h.advance(30);
                // 枠が戻ったと分かったので、始められる。
                signal(&h, &id, "t1", LimitSignal::Allowed);
                h.service.pump_runtime();
                let done = ask_start(&h, &app, 1, "sonnet").await;
                assert_eq!(done["status"], "done", "{done}");
            }
            _ => assert!(cancel(&h, &id).await.status().is_success()),
        }
        let before = told(&h, "自動では続けません");
        for _ in 0..3 {
            h.advance(BACK);
            look(&h);
        }
        assert_eq!(asked(&h, &id), 0, "{case}");
        assert!(states(&h).await.is_empty(), "{case}");
        assert_eq!(told(&h, "自動では続けません"), before, "{case}");
        assert_eq!(told(&h, "利用枠が切れてターンの途中で"), 0, "{case}");
        if case == "取り消した" {
            let again = cancel(&h, &id).await;
            assert_eq!(again.status(), StatusCode::NOT_FOUND);
        }
    }
}

/// `issue` の作業の PR `number` が `state` になる。
pub(crate) fn show_pr(h: &Harness, issue: u32, number: u32, state: PrState) {
    let mut work = work_summary(issue, Column::InProgress);
    work.pr = Some(PrRef {
        number,
        url: format!("https://example.invalid/{number}"),
        ..pr(state)
    });
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
}

/// #1 の Track に #3 もつなぐ。
pub(crate) async fn two_issues(h: &Harness) -> TrackId {
    let track = TrackId(track_id(h, 1).await);
    let link = link_request(TrackItem::Issue(item(3)), "link");
    let _: Track = read(h.post(&format!("/v2/tracks/{track}/links"), &link).await).await;
    let more = work_summary(3, Column::InProgress);
    h.emit(vec![DeckEvent::WorkUpdated(more)]);
    track
}

/// 1つの Track に Issue が2つあるとき、PR の CI の失敗は、あとから始めた別の Issue の会話でなく、その PR の Issue の会話に
/// 届く。その会話が終わっていれば、今までどおり Track の会話に届く（#2170）。
#[tokio::test]
async fn a_ci_failure_goes_to_the_work_that_wrote_the_pr() {
    let (h, app) = deck(ALONE).await;
    let first = started(&h, &app, 1, "opus").await;
    let track = two_issues(&h).await;
    let other = start_issue(&app, &track, 3, "opus").await;
    let other = SessionId(other["session"].as_str().unwrap().into());
    let ci = |head: &str, state: CiState| {
        let mut work = work_summary(1, Column::InProgress);
        let mut found = pr(PrState::Open);
        found.head_sha = Some(head.into());
        found.ci = Some(state);
        work.pr = Some(found);
        h.emit(vec![DeckEvent::WorkUpdated(work)]);
        h.service.advance_merge_queue().unwrap();
        [&first, &other].map(|id| sent_to(&h, id, "の CI が落ちました"))
    };
    ci("0000000aaa", CiState::Pending);
    h.emit(vec![
        in_state(&first, SessionState::Idle),
        in_state(&other, SessionState::Idle),
    ]);
    assert_eq!(ci("1111111aaa", CiState::Failed), [1, 0]);
    h.emit(vec![
        in_state(&first, SessionState::Done),
        in_state(&other, SessionState::Idle),
    ]);
    assert_eq!(ci("2222222aaa", CiState::Failed), [1, 1]);
}

/// #1 の Track に PR `number` をつなぐ。
async fn link_pr(h: &Harness, number: u32) {
    let path = format!("/v2/tracks/{}/links", track_id(h, 1).await);
    let link = link_request(TrackItem::Pr(item(number)), &format!("pr-{number}"));
    let _: Track = read(h.post(&path, &link).await).await;
}

/// `track` の `issue` の作業を、dot が始める。
pub(crate) async fn start_issue(app: &Router, track: &TrackId, issue: u32, model: &str) -> Value {
    let arguments = json!({ "track": track, "repo": "o/r", "issue": issue, "model": model,
                            "prompt": format!("#{issue} を実装する") });
    let (is_error, text) = tool(app, "project-p", "start_track_session", arguments).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// 止まる前から終わっていた PR（前の段か、別の Issue のもの）は、この作業の終わりではないので、続ける。止まったあとに
/// この作業の PR が終われば、続けない（#1702）。
#[tokio::test]
async fn only_a_pr_that_ended_after_the_stop_ends_the_wait() {
    for (case, goes_on) in [
        ("前の段の PR が merge 済み", true),
        ("前の段の PR が閉じている", true),
        ("前の段のあと、この段の PR も merge された", false),
        ("別の Issue の PR が merge 済み", true),
        ("待つ間に、別の Issue の PR が merge された", true),
        ("待つ間に、この Issue の PR が merge された", false),
        (
            "別の Issue の PR が開いたまま、この Issue の PR が merge された",
            false,
        ),
        ("待つ間に、Track につないだ PR が merge された", false),
        (
            "つないだ PR は merge されたが、この段の PR は開いたまま",
            true,
        ),
        ("merge 済みの別の Issue を、待つ間に Track から外した", true),
        (
            "つないだ PR は前から終わっていて、待つ間に別の Issue の PR が終わった",
            true,
        ),
    ] {
        let (h, app) = alone().await;
        let id = if case.starts_with("前の段") {
            let before = match case {
                "前の段の PR が閉じている" => PrState::Closed,
                _ => PrState::Merged,
            };
            show_pr(&h, 1, 7, before);
            started(&h, &app, 1, "opus").await
        } else {
            let track = two_issues(&h).await;
            if case.contains("merge 済み") {
                show_pr(&h, 1, 7, PrState::Merged);
            }
            if case.starts_with("つないだ PR は前から") {
                for number in [12, 7] {
                    link_pr(&h, number).await;
                }
                show_pr(&h, 5, 12, PrState::Merged);
                show_pr(&h, 1, 7, PrState::Open);
            }
            let done = start_issue(&app, &track, 3, "opus").await;
            let id = SessionId(done["session"].as_str().unwrap().into());
            h.emit(vec![in_state(&id, SessionState::Working)]);
            id
        };
        stop_by_limit(&h, &id, "t1");
        look(&h);
        assert_eq!(states(&h).await, [LimitStopState::Waiting], "{case}");
        match case {
            "前の段のあと、この段の PR も merge された" => {
                show_pr(&h, 1, 8, PrState::Open);
                look(&h);
                assert_eq!(states(&h).await, [LimitStopState::Waiting], "{case}");
                show_pr(&h, 1, 8, PrState::Merged);
            }
            "待つ間に、別の Issue の PR が merge された"
            | "つないだ PR は前から終わっていて、待つ間に別の Issue の PR が終わった" =>
            {
                show_pr(&h, 1, 7, PrState::Merged);
            }
            "待つ間に、この Issue の PR が merge された" => {
                show_pr(&h, 3, 8, PrState::Merged);
            }
            "別の Issue の PR が開いたまま、この Issue の PR が merge された" => {
                show_pr(&h, 1, 7, PrState::Open);
                show_pr(&h, 3, 8, PrState::Merged);
            }
            "merge 済みの別の Issue を、待つ間に Track から外した" => {
                let path = format!("/v2/tracks/{}/links/remove", track_id(&h, 1).await);
                let link = link_request(TrackItem::Issue(item(1)), "unlink");
                let _: Track = read(h.post(&path, &link).await).await;
            }
            "待つ間に、Track につないだ PR が merge された"
            | "つないだ PR は merge されたが、この段の PR は開いたまま" => {
                if goes_on {
                    show_pr(&h, 3, 8, PrState::Open);
                }
                // PR は、この Track にない Issue の作業にだけ出る。
                link_pr(&h, 12).await;
                show_pr(&h, 5, 12, PrState::Merged);
            }
            _ => {}
        }
        for _ in 0..3 {
            h.advance(BACK);
            look(&h);
        }
        assert_eq!(asked(&h, &id), usize::from(goes_on), "{case}");
        assert_eq!(told(&h, "失敗しました"), 0, "{case}");
        answered(&h, &id, "t2");
        assert!(states(&h).await.is_empty(), "{case}");
    }
}

pub(crate) async fn move_to(h: &Harness, track: &TrackId, column: Column) {
    let change = UpdateTrackRequest {
        column: Some(column),
        ..track_change(&format!("move-{column:?}-{}", h.clock.now().unix_secs()))
    };
    let moved = h.post(&format!("/v2/tracks/{track}"), &change).await;
    assert!(moved.status().is_success(), "{:?}", moved.status());
}

/// 待つ間に送った発言がまた枠切れで止まれば、その発言のあとの会話に、続きを1回だけ頼む。
#[tokio::test]
async fn a_message_that_also_hit_the_limit_is_continued() {
    let (h, _app, id) = stopped().await;
    h.advance(600);
    say_to(&h, &id, "表も直して", "m1").await;
    stop_by_limit(&h, &id, "t2");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    assert_eq!(told(&h, "失敗しました"), 0);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(asked(&h, &id), 1);
}

/// 枠が戻る前にためた発言は、続きの代わりになる。
#[tokio::test]
async fn a_message_waiting_for_room_replaces_the_continuation() {
    let (h, _app, id) = stopped().await;
    h.runtime.0.lock().unwrap().no_room = true;
    h.advance(BACK);
    assert_eq!(asked(&h, &id), 0, "起動の枠を待つ");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    h.runtime.0.lock().unwrap().no_room = false;
    starts_on_send(&h, &id);
    say_to(&h, &id, "先にこれ", "m1").await;
    h.advance(600);
    assert_eq!((sent_to(&h, &id, "先にこれ"), asked(&h, &id)), (1, 0));
}

/// 作業フォルダの守りで起こせない作業は待たせ、起こせないのに、ほかの会話の裏の作業を止めて場所を空けさせない（#90）。
#[tokio::test]
async fn work_in_a_guarded_folder_asks_for_no_room() {
    const FOLDER: &str = "/tmp/deck-guarded";
    let free = "/tmp/deck-test-x";
    for (folder, waits, parked) in [
        (FOLDER, true, false),
        (free, false, false),
        (FOLDER, true, true),
        (free, false, true),
    ] {
        let mut store = MemoryStore::default();
        crate::executor_guards::leave_codex_in(&mut store, FOLDER);
        let (h, app) = crate::limit_move::deck_over(store, ALONE, 4, None).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let id = started(&h, &app, 1, "opus").await;
        stop_by_limit(&h, &id, "t1");
        look(&h);
        // プロセスだけを止めてある会話か、前の実行のものになった会話。
        let state = if parked {
            h.runtime.0.lock().unwrap().fake.parked.push(id.clone());
            SessionState::Idle
        } else {
            let closed = h.runtime.0.lock().unwrap().fake.close(&id);
            closed.unwrap();
            SessionState::Unknown
        };
        let DeckEvent::SessionUpdated(mut left) = in_state(&id, state) else {
            unreachable!()
        };
        left.cwd = Some(folder.into());
        h.emit(vec![DeckEvent::SessionUpdated(left)]);
        h.runtime.0.lock().unwrap().no_room = true;
        h.advance(BACK);
        for _ in 0..3 {
            h.advance(600);
            look(&h);
        }
        let asks = h.runtime.0.lock().unwrap().leftover_asks;
        assert_eq!(asks == 0, waits, "{folder} {parked}");
        assert_eq!(states(&h).await, [LimitStopState::Waiting], "{folder}");
        h.service.show_waits_again().unwrap();
        let held = h.state().await.codex.unwrap().held;
        assert_eq!(held.contains(&id), waits, "{folder} {parked}");
        h.runtime.0.lock().unwrap().no_room = false;
        h.advance(600);
        look(&h);
        assert_eq!(asked(&h, &id), usize::from(!waits), "{folder}");
    }
}

/// 戻るのが24時間より先の枠切れは、その場で続けないと決め、今までどおり失敗と知らせる。カードにも `deck_state` にも、
/// 続けるとは出さない。
#[tokio::test]
async fn work_that_cannot_go_on_within_a_day_is_told_at_once() {
    let (h, app) = alone().await;
    let id = started(&h, &app, 1, "opus").await;
    let weekly = limit(&h, RateLimitKind::Weekly, 2 * 86_400);
    signal(&h, &id, "t1", LimitSignal::Hit(weekly));
    fail(&h, &id, "t1");
    look(&h);
    assert_eq!(states(&h).await, [LimitStopState::Expired]);
    assert_eq!(told(&h, "失敗しました"), 1);
    assert_eq!(badge(&h, 1).await, None);
    let (_, text) = tool(&app, "project-p", "deck_state", json!({})).await;
    assert!(!text.contains("waiting_for_usage_limit"), "{text}");
    for _ in 0..4 {
        h.advance(86_400);
        look(&h);
    }
    assert_eq!((asked(&h, &id), told(&h, "24時間を過ぎた")), (0, 0));
    assert_eq!(states(&h).await, [LimitStopState::Expired]);
    h.advance(7 * 86_400);
    assert!(states(&h).await.is_empty(), "いつまでも残さない");
}

/// 待つうちに24時間を過ぎたら、枠が戻っていなくても、止めていた知らせを dot に1回だけ送る。初めに止まった時刻から
/// 数え、続きが進まないまま止まり直しても延ばさない。
#[tokio::test]
async fn work_still_stopped_after_a_day_is_told_once() {
    let (h, app) = alone().await;
    let id = started(&h, &app, 1, "opus").await;
    // 戻る時刻の分からない枠切れは、回数に数えない。
    let unknown = |h: &Harness, turn: &str| {
        let hit = RateLimit {
            until: None,
            ..limit(h, RateLimitKind::Session, 0)
        };
        signal(h, &id, turn, LimitSignal::Hit(hit));
        fail(h, &id, turn);
    };
    unknown(&h, "t0");
    let mut sent = 0;
    for hour in 1..20 {
        h.advance(3_600);
        if asked(&h, &id) > sent {
            sent = asked(&h, &id);
            unknown(&h, &format!("t{hour}"));
        }
    }
    assert!(sent >= 4, "{sent}");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    assert_eq!(told(&h, "24時間を過ぎた"), 0);
    let late = limit(&h, RateLimitKind::Session, 10 * 3_600);
    let here = HostId(HERE.into());
    h.service
        .note_claude_account_limit(Some("team"), &here, late);
    h.advance(60);
    // まだ24時間はたっていないので、「過ぎた」とは言わない。
    assert_eq!(told(&h, "24時間より先になる"), 1);
    h.advance(3_600);
    assert_eq!(asked(&h, &id), sent);
    assert_eq!(told(&h, "24時間より先になる"), 1);
    assert_eq!(told(&h, "24時間を過ぎた"), 0);
    assert_eq!(told(&h, "失敗しました"), 0);
    assert_eq!(states(&h).await, [LimitStopState::Expired]);
    assert_eq!(badge(&h, 1).await, None);
}

/// 記録では24時間のうちに戻るはずでも、止めている間に24時間を過ぎたら、過ぎたと知らせる。
#[tokio::test]
async fn work_held_past_a_day_is_told() {
    let (h, app) = alone().await;
    let older = by_user(&h, 1).await;
    h.emit(vec![in_state(&older, SessionState::Idle)]);
    h.advance(60);
    let id = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &id, "t1");
    h.emit(vec![in_state(&older, SessionState::Working)]);
    h.advance(23 * 3_600);
    assert_eq!(told(&h, "24時間を過ぎた"), 0);
    h.advance(3_600);
    h.advance(3_600);
    assert_eq!((asked(&h, &id), told(&h, "24時間を過ぎた")), (0, 1));
}

/// 戻る時刻が分からなければ、24時間を過ぎるまでは「24時間より先」と言わずに待つ。
#[tokio::test]
async fn an_unknown_reset_is_not_called_too_far() {
    let (h, app) = alone().await;
    let older = by_user(&h, 1).await;
    h.emit(vec![in_state(&older, SessionState::Idle)]);
    h.advance(60);
    let id = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &id, "t1");
    // ほかの会話が動いている間は、頼まずに待つ。
    h.emit(vec![in_state(&older, SessionState::Working)]);
    h.advance(24 * 3_600 - 300);
    let hit = RateLimit {
        until: None,
        ..limit(&h, RateLimitKind::Session, 0)
    };
    let here = HostId(HERE.into());
    h.service
        .note_claude_account_limit(Some("team"), &here, hit);
    h.advance(60);
    assert_eq!(told(&h, "24時間より先になる"), 0);
    signal(&h, &id, "own", LimitSignal::Hit(hit));
    fail(&h, &id, "own");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    assert_eq!(told(&h, "失敗しました"), 0);
    h.advance(240);
    assert_eq!(told(&h, "24時間を過ぎた"), 1);
}

/// 止まったあとの、裏のサブエージェントの発言と、枠切れの文だけの返事は、だれかが進めたとはみなさない。
#[tokio::test]
async fn words_from_the_background_do_not_count_as_progress() {
    let (h, _app, id) = stopped().await;
    let mut events = Vec::new();
    for seq in 800..1_100 {
        let mut event = said(&id, seq, MessageRole::Assistant, "裏で調べています");
        let DeckEvent::MessageAppended(message) = &mut event else {
            unreachable!()
        };
        message.parent_tool_use_id = Some("toolu_1".into());
        events.push(event);
    }
    events.push(said(&id, 1_100, MessageRole::Assistant, FULL));
    h.emit(events);
    h.advance(BACK);
    assert_eq!(asked(&h, &id), 1);
}

/// 続けないと知らせたあとで、CLI が自分で始めたターンがまた枠切れになっても、続けない。待つ間なら、24時間の数え
/// 始めも、試した回数も変えない。
#[tokio::test]
async fn a_turn_the_cli_began_does_not_start_over() {
    let (h, _app, id) = stopped().await;
    for turn in 1..=3 {
        h.advance(BACK);
        // 枠切れの文は返事としても残る。
        h.emit(vec![said(&id, 700 + turn, MessageRole::Assistant, FULL)]);
        stop_by_limit(&h, &id, &format!("r{turn}"));
    }
    assert_eq!(states(&h).await, [LimitStopState::GaveUp]);
    h.emit(vec![said(&id, 800, MessageRole::Assistant, FULL)]);
    stop_by_limit(&h, &id, "own");
    assert_eq!(states(&h).await, [LimitStopState::GaveUp]);
    h.advance(BACK);
    h.advance(BACK);
    assert_eq!(asked(&h, &id), 3);

    let (h, _app, id) = stopped().await;
    let since = |list: LimitResumeList| list.stops[0].stopped_at;
    let first = since(h.service.limit_resumes().unwrap());
    for turn in 1..=4 {
        h.advance(600);
        stop_by_limit(&h, &id, &format!("own{turn}"));
    }
    assert_eq!(since(h.service.limit_resumes().unwrap()), first);
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
}

/// 次のアカウントへ回すのをやめて bot に任せたら、枠が戻っても Deck からは頼まない。
#[tokio::test]
async fn work_left_to_the_bot_is_not_asked_too() {
    for again in [false, true] {
        let (h, app) = deck(r#"["team", "default"]"#).await;
        let id = started(&h, &app, 1, "opus").await;
        stop_by_limit(&h, &id, "t1");
        h.runtime.0.lock().unwrap().fake.fail_start = true;
        if again {
            // bot の頼み直しが始められず、待ちをやめた。
            let arguments = json!({ "track": track_id(&h, 1).await, "prompt": "続ける" });
            let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
            assert!(is_error, "{text}");
        }
        look(&h);
        h.runtime.0.lock().unwrap().fake.fail_start = false;
        h.advance(600);
        look(&h);
        // 頼み直したものは、わけがその返事で bot に返っている。
        let notices = told(&h, "次のアカウントでは続けられませんでした");
        assert_eq!(notices, usize::from(!again));
        assert!(states(&h).await.is_empty());
        h.advance(BACK);
        h.advance(600);
        assert_eq!(asked(&h, &id), 0);
    }
}

/// 同じ Track のほかの会話が動いている間、ターンの途中の間、自動の開始を待つ間は、送らずに待つ。
#[tokio::test]
async fn the_continuation_waits_for_the_right_moment() {
    // 前からある会話。
    let (h, app) = alone().await;
    let older = by_user(&h, 1).await;
    h.emit(vec![in_state(&older, SessionState::Idle)]);
    h.advance(60);
    let id = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &id, "t1");
    h.emit(vec![in_state(&older, SessionState::Working)]);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(asked(&h, &id), 0, "同じ作業フォルダで2つ動かさない");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    h.emit(vec![in_state(&older, SessionState::Idle)]);
    h.advance(10);
    assert_eq!(asked(&h, &id), 1);

    let (h, _app, id) = stopped().await;
    let see = |view: PauseView| {
        let mut runtime = h.runtime.0.lock().unwrap();
        runtime.fake.views.insert(id.clone(), view);
    };
    see(PauseView {
        in_turn: true,
        ..PauseView::default()
    });
    h.advance(BACK);
    assert_eq!(asked(&h, &id), 0, "ターンの途中");
    see(PauseView::default());
    h.advance(10);
    assert_eq!(asked(&h, &id), 1);

    let (h, _app, id) = stopped().await;
    let create = new_track("先にやるもの", vec![], "before");
    let before: Track = read(h.post("/v2/tracks", &create).await).await;
    let after = SetTrackAfterRequest {
        after: vec![before.id.clone()],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 1).await);
    let set = h.post(&path, &after).await;
    assert!(set.status().is_success(), "{:?}", set.status());
    h.advance(BACK);
    h.advance(600);
    assert_eq!(asked(&h, &id), 0, "順が来たら、自動の開始が送る");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
}

/// dot が同じ Track を頼み直して順番を待っていれば、その頼みを残し、止まった会話には送らない。次のアカウントへ回した
/// 会話にも送らず、続けられないとも知らせない。
#[tokio::test]
async fn a_new_conversation_for_the_track_wins() {
    let (h, app, id) = stopped().await;
    let held = ask_start(&h, &app, 1, "opus").await;
    assert_eq!(held["status"], "waiting", "{held}");
    h.advance(BACK);
    look(&h);
    h.advance(600);
    assert_eq!((asked(&h, &id), starts(&h).len()), (0, 2));
    assert!(states(&h).await.is_empty());

    let (h, app) = deck(r#"["team", "default"]"#).await;
    let id = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &id, "t1");
    assert!(states(&h).await.is_empty(), "回すものは一覧に出さない");
    look(&h);
    h.advance(BACK);
    h.advance(600);
    assert_eq!((asked(&h, &id), starts(&h).len()), (0, 2));
    assert_eq!(told(&h, "利用枠が切れてターンの途中で"), 0);
}

/// 前の書き込みが届いたか分からないプロセスには送らず、知らせる。続けないともう知らせた会話が終わっても、2度は
/// 知らせない。
#[tokio::test]
async fn a_conversation_that_cannot_go_on_is_told_once() {
    let (h, _app, id) = stopped().await;
    {
        let mut runtime = h.runtime.0.lock().unwrap();
        runtime.write_unknown.insert(id.clone());
    }
    h.advance(BACK);
    h.advance(600);
    assert_eq!(asked(&h, &id), 0);
    assert_eq!(told(&h, "前の書き込みが届いたか分からない"), 1);

    let (h, app) = alone().await;
    let id = started(&h, &app, 1, "opus").await;
    switch(&h, false).await;
    stop_by_limit(&h, &id, "t1");
    h.emit(vec![in_state(&id, SessionState::Failed)]);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(told(&h, "失敗しました"), 1);
    assert_eq!(told(&h, "会話が終わっている"), 0);
    assert!(states(&h).await.is_empty());
}

/// bot の停止中と、版の切り替えの準備の間は送らず、解けたら1回だけ送る。
#[tokio::test]
async fn a_pause_and_a_drain_hold_the_continuation() {
    let (h, _app, id) = stopped().await;
    pause_bot(&h);
    h.advance(BACK);
    look(&h);
    assert_eq!(asked(&h, &id), 0, "bot の停止中");
    h.service.start_drain(600, true).unwrap();
    resume_bot(&h);
    h.advance(60);
    look(&h);
    assert_eq!(asked(&h, &id), 0, "切り替えの準備の間");
    h.service.stop_drain().unwrap();
    h.advance(10);
    h.advance(600);
    assert_eq!(asked(&h, &id), 1);
}

/// 戻ったか分からない間は5分に1件、戻ったと分かれば10秒に1件ずつ、優先度の順に続ける。
#[tokio::test]
async fn conversations_go_on_little_by_little_in_order() {
    for known in [false, true] {
        let (h, app) = alone().await;
        let first = started(&h, &app, 1, "opus").await;
        let second = started(&h, &app, 2, "opus").await;
        let urgent = UpdateTrackRequest {
            priority: Some(Priority::P1),
            ..track_change("p1")
        };
        let path = format!("/v2/tracks/{}", track_id(&h, 2).await);
        assert!(h.post(&path, &urgent).await.status().is_success());
        stop_by_limit(&h, &first, "t1");
        stop_by_limit(&h, &second, "t1");
        h.advance(BACK);
        let sent = |h: &Harness| (asked(h, &first), asked(h, &second));
        assert_eq!(sent(&h), (0, 1), "優先度の高いほうから1件");
        if known {
            signal(&h, &second, "t2", LimitSignal::Allowed);
        }
        answered(&h, &second, "t2");
        h.advance(9);
        assert_eq!(sent(&h), (0, 1));
        h.advance(1);
        assert_eq!(sent(&h), (usize::from(known), 1));
        h.advance(290);
        assert_eq!(sent(&h), (1, 1));
    }
}

/// 続きが3回続けて枠切れで止まったら、やめて知らせる。間に進んでいれば、数え直す。
#[tokio::test]
async fn a_continuation_that_keeps_hitting_the_limit_is_given_up() {
    let (h, _app, id) = stopped().await;
    for turn in 1..=3 {
        assert_eq!(told(&h, "失敗しました"), 0, "{turn}");
        h.advance(BACK);
        assert_eq!(asked(&h, &id), turn);
        stop_by_limit(&h, &id, &format!("r{turn}"));
    }
    assert_eq!(states(&h).await, [LimitStopState::GaveUp]);
    assert_eq!(told(&h, "失敗しました"), 1);
    h.advance(BACK);
    h.advance(BACK);
    assert_eq!(asked(&h, &id), 3);
    assert_eq!(told(&h, "失敗しました"), 1);

    let (h, _app, id) = stopped().await;
    for turn in 1..=5 {
        h.advance(BACK);
        assert_eq!(asked(&h, &id), turn);
        h.emit(vec![said(
            &id,
            700 + u32::try_from(turn).unwrap(),
            MessageRole::Assistant,
            "少し進みました",
        )]);
        stop_by_limit(&h, &id, &format!("r{turn}"));
    }
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
}

/// 全体で切ると、待っていた会話も続けず、dot に知らせる。新しく止まったものは、今までどおり失敗と知らせる。知らせた
/// ものは、入れ直しても続けない（bot と二重に続けないため）。知らせる前に入れ直せば続ける。
#[tokio::test]
async fn the_switch_turns_everything_off() {
    let (h, app) = alone().await;
    let id = started(&h, &app, 1, "opus").await;
    let second = started(&h, &app, 2, "opus").await;
    stop_by_limit(&h, &id, "t1");
    assert!(!switch(&h, false).await.enabled);
    assert_eq!(states(&h).await, [LimitStopState::Off]);
    stop_by_limit(&h, &second, "t1");
    assert_eq!(told(&h, "失敗しました"), 1);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(asked(&h, &id) + asked(&h, &second), 0);
    assert_eq!(told(&h, "自動で続ける設定が切"), 1);

    assert!(switch(&h, true).await.enabled);
    h.advance(600);
    h.advance(600);
    assert_eq!(asked(&h, &id) + asked(&h, &second), 0);
    assert_eq!(states(&h).await, [LimitStopState::Off; 2]);

    let (h, _app, id) = stopped().await;
    switch(&h, false).await;
    h.advance(600);
    switch(&h, true).await;
    h.advance(BACK);
    assert_eq!(asked(&h, &id), 1);
}

/// 待つ間に全体の設定を切にするか採用を外したら、カードも bot も一覧も「続ける」とは言わない。枠が戻る前に元に戻せば続ける。
#[tokio::test]
async fn a_wait_that_will_not_go_on_is_not_shown_as_going_on() {
    for (case, state) in [
        ("設定を切", LimitStopState::Off),
        ("Idea に戻す", LimitStopState::NotAdopted),
    ] {
        let (h, app, id) = stopped().await;
        let track = TrackId(track_id(&h, 1).await);
        for goes_on in [true, false, true] {
            h.advance(10);
            match case {
                "設定を切" => {
                    switch(&h, goes_on).await;
                }
                _ => {
                    let column = if goes_on { Column::Todo } else { Column::Idea };
                    move_to(&h, &track, column).await;
                }
            }
            let shown = if goes_on {
                LimitStopState::Waiting
            } else {
                state
            };
            assert_eq!(states(&h).await, [shown], "{case}");
            let label = badge(&h, 1).await.unwrap_or_default();
            assert_eq!(label.contains("続ける"), goes_on, "{case}: {label}");
            let (_, text) = tool(&app, "project-p", "deck_state", json!({})).await;
            let marked = text.contains("waiting_for_usage_limit");
            assert_eq!(marked, goes_on, "{case}: {text}");
        }
        h.advance(BACK);
        assert_eq!(asked(&h, &id), 1, "{case}");
    }
}

/// 続けないと決めた作業は、設定を入れ直しても、サービスを入れ直しても、CLI が自分で始めたターンがまた枠切れになっても続けない。
#[tokio::test]
async fn a_decision_not_to_go_on_survives_another_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = open(dir.path(), None);
    switch(&h, false).await;
    let id = stop_in(&h).await;
    assert_eq!(states(&h).await, [LimitStopState::Off]);
    switch(&h, true).await;
    for turn in ["own1", "own2"] {
        stop_again(&h, &id, turn);
        assert_eq!(states(&h).await, [LimitStopState::Off], "{turn}");
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent(&h, &id), 0, "{turn}");
        h.service.shutdown();
        drop(h);
        h = open(dir.path(), None);
    }
}

/// 続きへの返事を待つ間に利用者が送った発言も枠切れになったら、その発言が止まったものとして、回数も24時間も数え直す。
#[tokio::test]
async fn a_message_after_the_continuation_starts_the_count_over() {
    let (h, _app, id) = stopped().await;
    let first = list(&h).await.stops[0].stopped_at;
    let mut seq = 700;
    for turn in 1..=5 {
        h.advance(BACK);
        assert_eq!(asked(&h, &id), turn);
        // 続きの文そのものは、会話に残っても数え直さない。
        let mut texts = vec![h.sent().pop().unwrap().1];
        if turn == 2 {
            texts.push("表も直して".into());
        }
        for text in texts {
            seq += 1;
            h.emit(vec![said(&id, seq, MessageRole::User, &text)]);
        }
        stop_by_limit(&h, &id, &format!("r{turn}"));
        let left = if turn == 5 {
            LimitStopState::GaveUp
        } else {
            LimitStopState::Waiting
        };
        assert_eq!(states(&h).await, [left], "{turn}");
        let since = list(&h).await.stops[0].stopped_at;
        assert_eq!(since == first, turn < 2, "{turn}");
    }
}

/// 採用していない Track の作業は続けず、一覧に出す。
#[tokio::test]
async fn work_on_an_idea_is_only_listed() {
    let (h, _app) = alone().await;
    let track = TrackId(track_id(&h, 1).await);
    let id = by_user(&h, 1).await;
    move_to(&h, &track, Column::Idea).await;
    stop_by_limit(&h, &id, "t1");
    assert_eq!(states(&h).await, [LimitStopState::NotAdopted]);
    h.advance(BACK);
    h.advance(600);
    assert_eq!(asked(&h, &id), 0);
    assert_eq!(states(&h).await, [LimitStopState::NotAdopted]);
}

/// 失敗が続いて止めた Track（#1052）は、枠が戻っても、利用者が再開するまで続けない。
#[tokio::test]
async fn a_track_stopped_after_failures_waits_for_the_user() {
    let (h, _app) = alone().await;
    let id = by_user(&h, 1).await;
    for turn in ["f1", "f2", "f3"] {
        fail(&h, &id, turn);
    }
    look(&h);
    stop_by_limit(&h, &id, "t1");
    assert_eq!(states(&h).await, [LimitStopState::TrackStopped]);
    h.advance(BACK);
    look(&h);
    assert_eq!(asked(&h, &id), 0);
    let asks = h.state().await.attention;
    let ask = asks.iter().find(|a| a.id.0.starts_with("track-attempts:"));
    let resume = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let done = answer(&h, &ask.expect("判断待ちがない").id, resume, "resume").await;
    assert!(done.status().is_success());
    look(&h);
    h.advance(600);
    assert_eq!(asked(&h, &id), 1);
    // bot には、重ねて始めるよう頼まない（#1593）。
    look(&h);
    assert_eq!(told(&h, "進むもの: 作業のセッション"), 1);
    assert_eq!(told(&h, "send_to_session で続けてください"), 0);
}

/// 待つ間に全体の設定を切にしたら、止めた Track を再開したとき、bot に「頼まなくても進む」とは言わない。
#[tokio::test]
async fn a_wait_that_will_not_go_on_is_left_to_the_bot() {
    for on in [true, false] {
        let (h, _app) = alone().await;
        let id = by_user(&h, 1).await;
        for turn in ["f1", "f2", "f3"] {
            fail(&h, &id, turn);
        }
        look(&h);
        stop_by_limit(&h, &id, "t1");
        switch(&h, on).await;
        let asks = h.state().await.attention;
        let ask = asks.iter().find(|a| a.id.0.starts_with("track-attempts:"));
        let resume = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        });
        let done = answer(&h, &ask.unwrap().id, resume, "resume").await;
        assert!(done.status().is_success());
        look(&h);
        h.advance(600);
        look(&h);
        let going = told(&h, "進むもの: 作業のセッション");
        assert_eq!(going, usize::from(on));
        let start = told(&h, "send_to_session で続けてください");
        assert_eq!(start, usize::from(!on));
    }
}

/// 利用枠切れでない失敗と、利用者が止めたターンには、続きを頼まない。
#[tokio::test]
async fn other_failures_are_not_continued() {
    let (h, app) = alone().await;
    let id = started(&h, &app, 1, "opus").await;
    fail(&h, &id, "t1");
    assert!(states(&h).await.is_empty());
    assert_eq!(told(&h, "失敗しました"), 1);
    let hit = LimitSignal::Hit(limit(&h, RateLimitKind::Session, 3_600));
    signal(&h, &id, "t2", hit);
    let DeckEvent::TurnFinished(turn) = finished(&id, "t2", true) else {
        unreachable!()
    };
    h.emit(vec![DeckEvent::TurnFinished(TurnFinished {
        stop_reason: Some("interrupted".into()),
        ..turn
    })]);
    assert!(states(&h).await.is_empty());
}

/// 届いたか分からない送信は、送り直さずに知らせる。送る前に止まったものは、次に送る。
#[tokio::test]
async fn an_unconfirmed_continuation_is_not_sent_again() {
    let (h, _app, id) = stopped().await;
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::Fenced(deck_agent::FencedWhy::Paused));
    h.advance(BACK);
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    h.advance(10);
    h.advance(600);
    look(&h);
    assert_eq!(asked(&h, &id), 0);
    assert_eq!(told(&h, "届いたか分かりません"), 1);
    assert!(states(&h).await.is_empty());
}

/// bot 自身が枠切れで止まっても、枠が戻ったあとに1回だけ続ける。
#[tokio::test]
async fn the_bot_itself_goes_on() {
    let (h, _app) = alone().await;
    let sent = h
        .say("/v2/coordinators/project-p/messages", "進めて", "s1")
        .await;
    let id = sent.session.clone();
    let mut working = session(&id.0, SessionState::Working);
    working.role = Some(SessionRole::Coordinator);
    working.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    working.host = HostId(HERE.into());
    let mut idle = working.clone();
    idle.state = SessionState::Idle;
    let hit = LimitSignal::Hit(limit(&h, RateLimitKind::Session, 3_600));
    let turn = sent.outcome.turn_id.clone().unwrap().0;
    signal(&h, &id, &turn, hit);
    h.emit(vec![
        DeckEvent::SessionUpdated(working),
        finished(&id, &turn, true),
        DeckEvent::SessionUpdated(idle),
    ]);
    let shown = list(&h).await.stops;
    assert_eq!(shown.len(), 1);
    assert_eq!(
        shown[0].coordinator,
        Some(CoordinatorId("project-p".into()))
    );
    h.advance(BACK - 1);
    let text = "deck_state で今の様子を見直してから";
    assert_eq!(told(&h, text), 0);
    h.advance(1);
    h.advance(600);
    look(&h);
    assert_eq!(told(&h, text), 1);
}

/// `claude` のプロセス（偽物）が枠切れを知らせたら、戻る時刻のあと、同じプロセスの同じ会話に続きを送る。2回目の枠切れは
/// `result` の文だけで届いても分かり、間をあけてもう1回だけ送る。
#[tokio::test(flavor = "multi_thread")]
async fn a_real_process_goes_on_after_two_limits() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let program = dir.path().join("claude");
    let script = format!(
        r#"#!/bin/sh
turn=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*) ;;
    *) continue ;;
  esac
  turn=$((turn + 1))
  printf '%s %s\n' "$$" "$line" >> '{log}'
  printf '%s\n' '{{"type":"system","subtype":"init","model":"claude-opus-x"}}'
  if [ "$turn" = 1 ]; then
    printf '{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","rateLimitType":"five_hour","resetsAt":%s}}}}\n' "$(($(date +%s) + 3600))"
  fi
  if [ "$turn" -le 2 ]; then
    printf '%s\n' '{{"type":"result","subtype":"success","is_error":true,"result":"{full}"}}'
  else
    printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ok"}}'
  fi
  printf '%s\n' '{{"type":"system","subtype":"session_state_changed","state":"idle"}}'
  printf '%s\n' '{{"type":"assistant","parent_tool_use_id":"toolu_1","message":{{"role":"assistant","content":[{{"type":"text","text":"裏の作業"}}]}}}}'
done
"#,
        log = log.display(),
        full = FULL.replace('\'', "’"),
    );
    std::fs::write(&program, script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&program, mode).unwrap();
    let host = || HostId("deck-server".into());
    let launcher = deck_agent::ProcessCliLauncher::default().with_program(&program);
    let runtime = deck_agent::ClaudeRuntime::new(launcher, host());
    let pool = deck_agent::ProcessPool::new(runtime, Default::default(), host());
    let h = harness_on_with_folders(Box::new(pool), true);
    // `claude` の言う戻る時刻は本物の時計なので、Deck の時計を合わせる。
    let real = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let real = i64::try_from(real).unwrap();
    h.clock.0.store(real, Ordering::SeqCst);
    let home = dir.path().join("team");
    std::fs::create_dir_all(&home).unwrap();
    let accounts = format!(
        r#"{{"accounts": {{"team": {{"config_dir": "{}"}}}}, "order": {ALONE}}}"#,
        home.display()
    );
    let accounts = ClaudeAccounts::read(&accounts, &[], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(Login(LoginState::Ready)))
        .unwrap();
    let track = track_id(&h, 1).await;
    adopt(&h, &track, "adopt").await;
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track)),
        prompt: Some("実装する".into()),
        ..start_request(SessionRole::Work, "w")
    };
    let _: SessionResponse = read(h.post("/v2/sessions", &request).await).await;

    let lines = || std::fs::read_to_string(&log).unwrap_or_default();
    let settle = || {
        for _ in 0..40 {
            h.service.tick_coordinators();
            h.service.pump_runtime();
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    };
    settle();
    assert_eq!(states(&h).await, [LimitStopState::Waiting], "{}", lines());
    let counts = || (lines().lines().count(), lines().matches(TEXT).count());
    assert_eq!(counts(), (1, 0));

    h.advance(3_700);
    settle();
    assert_eq!(counts(), (2, 1), "{}", lines());
    assert_eq!(states(&h).await, [LimitStopState::Waiting], "また枠切れ");
    h.advance(30 * 60 + 60);
    settle();
    assert_eq!(counts(), (3, 2), "{}", lines());
    assert!(states(&h).await.is_empty());
    let same = lines();
    let mut processes: Vec<&str> = same.lines().filter_map(|l| l.split(' ').next()).collect();
    processes.dedup();
    assert_eq!(processes.len(), 1, "同じ会話のまま: {same}");
}

// ---- 再起動をまたぐ ----

/// `dir` の Deck を開く。枠切れの記録はこの試験では残していないので、`left` 秒後に戻るものを入れ直す。
pub(crate) fn open(dir: &Path, left: Option<i64>) -> Harness {
    let h = harness_in_data_dir(dir);
    h.runtime.0.lock().unwrap().sends_as_user = true;
    h.service.poll_works().unwrap();
    if let Some(secs) = left {
        let session = limit(&h, RateLimitKind::Session, secs);
        let host = HostId(String::new());
        h.service.note_claude_account_limit(None, &host, session);
    }
    h
}

/// 採用した Track の作業が、枠切れで止まっている。
pub(crate) async fn stop_in(h: &Harness) -> SessionId {
    let track = track_id(h, 1).await;
    adopt(h, &track, "adopt").await;
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track)),
        ..start_request(SessionRole::Work, "w")
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let id = started.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    stop_again(h, &id, "t1");
    id
}

pub(crate) fn stop_again(h: &Harness, id: &SessionId, turn: &str) {
    let seen = LimitSeen {
        session: id.clone(),
        host: HostId(String::new()),
        model: None,
        turn: Some(TurnId(turn.into())),
        signal: LimitSignal::Hit(limit(h, RateLimitKind::Session, 3_600)),
    };
    h.runtime.0.lock().unwrap().fake.pending_limits.push(seen);
    h.runtime.push(finished(id, turn, true));
    h.owned_state(id, SessionState::Idle, SessionRole::Work);
}

pub(crate) fn sent(h: &Harness, id: &SessionId) -> usize {
    asked(h, id)
}

/// 待つ間に再起動しても忘れず、送ったあとに再起動しても、もう送らない。
#[tokio::test]
async fn a_restart_neither_forgets_nor_repeats() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        assert_eq!(states(&h).await, [LimitStopState::Waiting]);
        h.service.shutdown();
        id
    };
    {
        let h = open(dir.path(), Some(3_600));
        h.advance(10);
        assert_eq!(states(&h).await, [LimitStopState::Waiting]);
        h.advance(BACK);
        assert_eq!(sent(&h, &id), 1);
        h.advance(600);
        assert_eq!(sent(&h, &id), 1);
        // 待つ間に起こし直していても、頼んだのは今の実行なので、返事を待つ。
        assert_eq!(states(&h).await, [LimitStopState::Asked]);
        assert_eq!(lines(&h, "サービスが止まりました").await, 0);
        // 答えの前に、ふつうに止める。
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        h.service.shutdown();
    }
    let h = open(dir.path(), None);
    for _ in 0..3 {
        h.advance(600);
    }
    assert_eq!(sent(&h, &id), 0);
    assert!(states(&h).await.is_empty());
    assert_eq!(lines(&h, "サービスが止まりました").await, 0);
}

/// 同じ Track の別の Issue の作業を始めても、順番待ちに入れても、止まった作業は続ける（#1719）。同じ Issue の作業と、
/// Issue を決めずに Track で始めた作業なら、それが続きなので外す。
#[tokio::test]
async fn work_on_another_issue_does_not_end_the_wait() {
    for (how, issue) in [
        ("画面", 3),
        ("Track", 1),
        ("bot", 3),
        ("順番待ち", 3),
        ("bot", 1),
        ("順番待ち", 1),
    ] {
        let case = format!("{how} #{issue}");
        let (h, app) = alone().await;
        let track = two_issues(&h).await;
        let done = start_issue(&app, &track, 1, "opus").await;
        let id = SessionId(done["session"].as_str().unwrap().into());
        let of_opus = |state| {
            let DeckEvent::SessionUpdated(mut session) = in_state(&id, state) else {
                unreachable!()
            };
            session.model = Some("claude-opus-x".into());
            DeckEvent::SessionUpdated(session)
        };
        // Opus だけの枠が切れた。
        h.emit(vec![of_opus(SessionState::Working)]);
        let opus = limit(&h, RateLimitKind::Opus, 3_600);
        signal(&h, &id, "t1", LimitSignal::Hit(opus));
        h.emit(vec![finished(&id, "t1", true), of_opus(SessionState::Idle)]);
        assert_eq!(states(&h).await, [LimitStopState::Waiting], "{case}");
        h.advance(60);

        let other = match how {
            "画面" | "Track" => {
                let request = StartSessionRequest {
                    target: match how {
                        "Track" => BindingTarget::Track(track.clone()),
                        _ => BindingTarget::Work(work_ref(issue)),
                    },
                    model: Some("sonnet".into()),
                    ..start_request(SessionRole::Work, "by-hand")
                };
                let other: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
                Some(other.session.id)
            }
            "bot" => {
                let done = start_issue(&app, &track, issue, "sonnet").await;
                Some(SessionId(done["session"].as_str().unwrap().into()))
            }
            _ => {
                let done = start_issue(&app, &track, issue, "opus").await;
                assert_eq!(done["status"], "waiting", "{done}");
                None
            }
        };
        h.advance(10);
        look(&h);
        let waits = usize::from(issue == 3);
        assert_eq!(states(&h).await.len(), waits, "{case}");
        if let Some(other) = other {
            h.emit(vec![in_state(&other, SessionState::Working)]);
            h.advance(BACK);
            look(&h);
            assert_eq!(asked(&h, &id), 0, "{case}: ほかの会話が動いている");
            h.emit(vec![
                finished(&other, "o1", false),
                in_state(&other, SessionState::Idle),
            ]);
        }
        for _ in 0..3 {
            h.advance(BACK);
            look(&h);
        }
        assert_eq!(asked(&h, &id), waits, "{case}");
        assert_eq!(starts(&h).len(), 2, "{case}");
    }
}

/// 枠の戻りを待つ会話を中断したら、残った裏のコマンドの知らせのターンが枠切れで終わっても、枠が戻ってから続けない
/// （#1720）。利用者が続きを頼めば、そのあとの枠切れは今までどおり続ける。
#[tokio::test]
async fn an_interrupted_conversation_is_not_continued_after_its_own_turn() {
    let (h, app) = alone().await;
    let id = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &id, "t1");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    let path = format!("/v2/sessions/{id}/interrupt");
    let _: SessionResponse = read(h.post(&path, &serde_json::json!({})).await).await;
    own_turn_hits_the_limit(&h, &id);
    assert!(states(&h).await.is_empty());
    for _ in 0..3 {
        h.advance(BACK);
        look(&h);
    }
    assert_eq!(asked(&h, &id), 0);

    say_to(&h, &id, "続けて", "m1").await;
    h.emit(vec![
        in_state(&id, SessionState::Working),
        said(&id, 900, MessageRole::User, "続けて"),
    ]);
    stop_by_limit(&h, &id, "t2");
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
}

/// 続きがまた枠切れで止まっても、初めに止まったときから見る。間にこの段の PR が終わっていれば、もう続けない。
#[tokio::test]
async fn a_pr_that_ended_between_two_stops_ends_the_wait() {
    for ends in [false, true] {
        let (h, app) = alone().await;
        show_pr(&h, 1, 7, PrState::Merged);
        let id = started(&h, &app, 1, "opus").await;
        stop_by_limit(&h, &id, "t1");
        h.advance(BACK);
        assert_eq!(asked(&h, &id), 1);
        if ends {
            show_pr(&h, 1, 8, PrState::Merged);
        }
        stop_by_limit(&h, &id, "t2");
        h.advance(BACK);
        h.advance(600);
        assert_eq!(asked(&h, &id), if ends { 1 } else { 2 });
    }
}

/// 前の段の PR が merge 済みでも、同じ Track のほかの会話が動いている間は待ち、手が空いてから1回だけ頼む。
#[tokio::test]
async fn the_wait_after_a_merged_step_lets_the_other_conversation_finish() {
    let (h, app) = alone().await;
    show_pr(&h, 1, 7, PrState::Merged);
    let other = by_user(&h, 1).await;
    h.advance(10);
    let id = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &id, "t1");
    for _ in 0..3 {
        h.advance(BACK);
        look(&h);
    }
    assert_eq!(asked(&h, &id), 0, "ほかの会話が動いている");
    h.emit(vec![in_state(&other, SessionState::Idle)]);
    h.advance(10);
    look(&h);
    assert_eq!(asked(&h, &id), 1);
}

/// 止まったときに終わっていた PR は、再起動しても覚えている。覚えていない前の版の記録は、今の様子だけで決める。
#[tokio::test]
async fn the_prs_that_had_ended_survive_a_restart() {
    for old_file in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let h = open(dir.path(), None);
            show_pr(&h, 1, 7, PrState::Merged);
            let id = stop_in(&h).await;
            assert_eq!(states(&h).await, [LimitStopState::Waiting]);
            h.service.shutdown();
            id
        };
        let mut file = stops_file(dir.path());
        let stop = file["stops"][0].as_object_mut().unwrap();
        assert_eq!(stop["ended"], json!(["https://example.invalid/7"]));
        if old_file {
            stop.remove("ended");
            std::fs::write(dir.path().join("limit-stops.json"), file.to_string()).unwrap();
        }
        let h = open(dir.path(), Some(3_600));
        show_pr(&h, 1, 7, PrState::Merged);
        h.advance(10);
        h.advance(BACK);
        assert_eq!(sent(&h, &id), usize::from(!old_file));
    }
}

/// 前の版に戻している間に進んだ会話には、進め直しても送らない（前の版は、この記録を読まず、消しもしない）。
#[tokio::test]
async fn a_conversation_that_moved_on_in_an_older_version_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("limit-stops.json");
    let id = {
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        h.service.shutdown();
        id
    };
    let old = std::fs::read(&kept).unwrap();
    {
        let h = open(dir.path(), Some(3_600));
        say_to(&h, &id, "先に進めて", "m1").await;
        h.service.pump_runtime();
        h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        h.emit(vec![said(&id, 700, MessageRole::Assistant, "進めました")]);
        h.service.shutdown();
    }
    std::fs::write(&kept, old).unwrap();
    let h = open(dir.path(), None);
    h.advance(600);
    h.advance(600);
    assert_eq!(sent(&h, &id), 0);
    assert!(states(&h).await.is_empty());
}

/// 前の実行のプロセスが残っている間は、起こさずに待つ。
#[tokio::test]
async fn a_process_left_from_before_is_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut left;
    let id = {
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        h.service.shutdown();
        left = std::process::Command::new("sh")
            .args(["-c", "read _; true", &id.0])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let cmdline = format!("/proc/{}/cmdline", left.id());
        let seen = || std::fs::read(&cmdline).unwrap_or_default();
        while !String::from_utf8_lossy(&seen()).contains(&id.0) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let sessions = h.state().await.sessions;
        let mut kept = sessions.into_iter().find(|s| s.id == id).unwrap();
        kept.cwd = Some(dir.path().to_str().unwrap().into());
        kept.ownership = Ownership::Owned(OwnedProcess { pid: left.id() });
        h.emit(vec![DeckEvent::SessionUpdated(kept)]);
        id
    };
    let h = open(dir.path(), None);
    h.advance(600);
    h.advance(600);
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    // 閉じるのを断られても、続きを待つのはやめない（#1202）。
    assert!(h.service.close_session(&id).is_err());
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    left.kill().unwrap();
    left.wait().unwrap();
    h.advance(10);
    assert_eq!(sent(&h, &id), 1);
}

/// dot のいる作業でも、再起動で「待機中に閉じた」とも、更新の続きの枠切れで「止まった（失敗）」とも知らせず、枠が
/// 戻るのを待つ。
#[tokio::test]
async fn the_bot_is_not_told_while_its_work_waits() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
        adopt(&h, &track_id(&h, 1).await, "adopt").await;
        let app = mcp_router(h.service.clone());
        let done = ask_start(&h, &app, 1, "opus").await;
        let id = SessionId(done["session"].as_str().unwrap().into());
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        stop_again(&h, &id, "t1");
        h.service.shutdown();
        id
    };
    let h = open(dir.path(), Some(3_600));
    let notices = |h: &Harness| told(h, "Deck からの作業の知らせ");
    h.advance(10);
    look(&h);
    assert_eq!(notices(&h), 0, "{:?}", h.sent());
    h.advance(BACK);
    assert_eq!(sent(&h, &id), 1);

    // 返事の途中で更新し、その続きが、返事のないまま枠切れで止まる。
    h.emit(vec![said(&id, 800, MessageRole::Assistant, "続けます")]);
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    pause_and_put_off(&h, &id);
    let turn = format!("fake-turn-{}", h.sent().len());
    stop_again(&h, &id, &turn);
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    h.advance(10);
    assert_eq!(notices(&h), 0, "{:?}", h.sent());
}

/// 続きを送ったあと、返事の前に落ちたら、忘れたままにせず知らせる。
#[tokio::test]
async fn a_crash_before_the_answer_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent(&h, &id), 1);
        id
    };
    let h = open(dir.path(), None);
    h.advance(600);
    h.advance(600);
    assert_eq!(sent(&h, &id), 0);
    assert_eq!(lines(&h, "返事の前にサービスが止まりました").await, 1);
}

/// 全体の流れの、`text` を含む行の数。
pub(crate) async fn lines(h: &Harness, text: &str) -> usize {
    let page: TimelinePage = read(h.get("/v2/timeline?limit=100").await).await;
    let has = |line: &&TimelineEntry| line.summary.contains(text);
    page.entries.iter().filter(has).count()
}

/// 送る前に「頼む」と書いたところで落ちたら、送り直さない。書けなければ、送らない。
#[tokio::test]
async fn a_crash_while_sending_is_told_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        h.service.shutdown();
        id
    };
    let mut file = stops_file(dir.path());
    file["stops"][0]["asked"] = json!({ "at": "2026-12-01T09:30:00Z", "sent": false });
    std::fs::write(dir.path().join("limit-stops.json"), file.to_string()).unwrap();
    {
        let h = open(dir.path(), None);
        h.advance(600);
        h.advance(600);
        assert_eq!(sent(&h, &id), 0);
        assert!(states(&h).await.is_empty());
        assert_eq!(lines(&h, "届いたか分かりません").await, 1);
        say_to(&h, &id, "続けて", "m1").await;
        stop_again(&h, &id, "t2");
        // 一時ファイルの名前をフォルダにして、書けなくする。
        std::fs::create_dir(dir.path().join("limit-stops.json.tmp")).unwrap();
        h.advance(BACK);
        h.advance(600);
        assert_eq!(sent(&h, &id), 0, "残せない間は送らない");
        std::fs::remove_dir(dir.path().join("limit-stops.json.tmp")).unwrap();
        h.advance(600);
        assert_eq!(sent(&h, &id), 1);
    }
}

/// 版の切り替えで止めた作業の続き（#1237）と、二重に頼まない。失った裏の作業の知らせは、1通に添える。
#[tokio::test]
async fn an_update_does_not_wake_a_limited_conversation_twice() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = open(dir.path(), None);
        let id = stop_in(&h).await;
        let background = BackgroundTask {
            id: "b1".into(),
            run_id: None,
            kind: "local_bash".into(),
            description: "CI を待つ".into(),
            since: Some(h.clock.now()),
            ambient: false,
        };
        let view = PauseView {
            background: vec![background],
            turn_ended: Some(h.clock.now()),
            ..PauseView::default()
        };
        h.runtime
            .0
            .lock()
            .unwrap()
            .fake
            .views
            .insert(id.clone(), view);
        h.service.start_drain(600, true).unwrap();
        h.service.pump_runtime();
        h.service.shutdown();
        id
    };
    let h = open(dir.path(), Some(3_600));
    for _ in 0..5 {
        h.advance(60);
    }
    let to = |h: &Harness| sent_to(h, &id, "Deck");
    assert_eq!(to(&h), 0, "枠が戻るまで、更新の続きも頼まない");
    h.advance(BACK);
    h.advance(600);
    assert_eq!((to(&h), sent(&h, &id)), (1, 1));
    assert_eq!(sent_to(&h, &id, "コマンド `b1`"), 1, "知らせも添える");
}

/// 更新の準備で `id` のターンを止め、見送って続きを頼ませる。
fn pause_and_put_off(h: &Harness, id: &SessionId) {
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
    h.runtime.0.lock().unwrap().fake.pending_stops.push(stop);
    h.owned_state(id, SessionState::Interrupted, SessionRole::Work);
    h.service.stop_drain().unwrap();
    h.advance(10);
}

/// 更新で途中で止めた作業に頼んだ続きが枠切れで止まったら、枠が戻ってから、もう1回だけ頼む。
#[tokio::test]
async fn a_continuation_after_an_update_that_hits_the_limit_waits() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path(), None);
    let track = track_id(&h, 1).await;
    adopt(&h, &track, "adopt").await;
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track)),
        ..start_request(SessionRole::Work, "w")
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let id = started.session.id;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    pause_and_put_off(&h, &id);
    let to = |h: &Harness| sent_to(h, &id, "Deck からの自動の知らせ");
    assert_eq!((to(&h), sent(&h, &id)), (1, 0), "更新の続き");
    assert!(states(&h).await.is_empty());

    let turn = format!("fake-turn-{}", h.sent().len());
    stop_again(&h, &id, &turn);
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    h.advance(BACK);
    h.advance(600);
    assert_eq!((to(&h), sent(&h, &id)), (2, 1));
}

/// 壊れた記録は横に残し、続けないだけで始める。設定の切は、再起動しても残る。
#[tokio::test]
async fn a_broken_record_does_not_stop_the_deck() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("limit-stops.json"), "{").unwrap();
    let h = open(dir.path(), None);
    assert!(states(&h).await.is_empty());
    assert!(dir.path().join("limit-stops.json.broken").exists());
    switch(&h, false).await;
    h.service.shutdown();
    drop(h);
    assert!(!list(&open(dir.path(), None)).await.enabled);
}

fn stops_file(dir: &Path) -> Value {
    let path = dir.join("limit-stops.json");
    std::fs::read_to_string(path).map_or(Value::Null, |text| serde_json::from_str(&text).unwrap())
}

/// 全体の設定を変えられるのは、画面を開いている人だけ。会話ごとの「続けない」は減らす側なので、トークンでも
/// できる（#1711）。トークンのない Deck は、ほかの試験の [`switch`] で見ている。
#[tokio::test]
async fn only_a_person_at_the_screen_switches_the_setting() {
    const HOST: &str = "127.0.0.1:18767";
    const ALICE: &str = "alice@example.com";
    let (h, _app, id) = stopped().await;
    let token = "0123456789abcdef".repeat(4);
    h.service
        .enable_api_token(ApiToken::new(&token).unwrap())
        .unwrap();
    h.service
        .enable_tailscale_identity(TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
    let send = async |path: &str, headers: Vec<(&'static str, String)>, body: Value| {
        let mut request = Request::post(path)
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let mut request = request.body(Body::from(body.to_string())).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(ClientAddr::relayed(
                "127.0.0.1:40000".parse().unwrap(),
                "127.0.0.1:50000".parse().unwrap(),
            )));
        h.raw(request).await
    };
    let bearer = ("authorization", format!("Bearer {token}"));
    let cookie = ("cookie", format!("{TOKEN_COOKIE}={token}"));
    let tailscale = ("tailscale-user-login", ALICE.to_owned());
    let mark = (SCREEN_HEADER, LIMIT_RESUME_SCREEN.to_owned());
    let origin = ("origin", format!("http://{HOST}"));

    for person in [&cookie, &tailscale] {
        for enabled in [true, false] {
            let headers = vec![person.clone(), mark.clone(), origin.clone()];
            let body = json!({ "enabled": enabled });
            let shown: LimitResumeList = read(send(LIMIT_RESUME_PATH, headers, body).await).await;
            assert_eq!(shown.enabled, enabled);
        }
    }
    let other = (SCREEN_HEADER, SCHEDULES_SCREEN.to_owned());
    for headers in [
        vec![bearer.clone()],
        vec![bearer.clone(), mark.clone(), origin.clone()],
        vec![cookie.clone()],
        vec![tailscale.clone()],
        vec![tailscale.clone(), mark.clone()],
        vec![tailscale.clone(), origin.clone()],
        vec![tailscale.clone(), other, origin.clone()],
    ] {
        let sent = send(LIMIT_RESUME_PATH, headers, json!({ "enabled": true })).await;
        error(sent, ApiErrorKind::Forbidden).await;
    }
    assert!(!h.service.limit_resumes().unwrap().enabled);

    let body = json!({ "session": id.0 });
    let left: LimitResumeList =
        read(send(LIMIT_RESUME_CANCEL_PATH, vec![bearer], body).await).await;
    assert!(left.stops.is_empty());
}

/// 枠の戻りを待つ作業の会話は、bot の「動いている作業」に数えない。いくつあっても、ほかの Track の取り残しを
/// 知らせる（#1705）。
#[tokio::test]
async fn work_waiting_for_the_limit_does_not_hide_other_stalls() {
    let (h, app) = alone().await;
    h.works
        .lock()
        .unwrap()
        .works
        .extend((3..=6).map(|n| work_summary(n, Column::Todo)));
    h.service.poll_works().unwrap();
    for n in 3..=6 {
        let track = TrackId(track_id(&h, n).await);
        let change = UpdateTrackRequest {
            column: Some(Column::Todo),
            ..track_change(&format!("todo{n}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &change).await).await;
    }
    let mut ids = Vec::new();
    for n in [6, 1, 2, 3] {
        let id = started(&h, &app, n, "opus").await;
        let track = track_id(&h, n).await;
        let change = UpdateTrackRequest {
            column: Some(Column::InProgress),
            ..track_change(&format!("wip{n}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &change).await).await;
        if n == 6 {
            // #6 は、会話が終わって PR もないまま残る。
            h.emit(vec![
                finished(&id, "t", false),
                in_state(&id, SessionState::Idle),
            ]);
        } else {
            ids.push(id);
        }
        h.advance(200);
    }
    for (n, id) in ids.iter().enumerate() {
        stop_by_limit(&h, id, &format!("l{n}"));
    }
    look(&h);
    assert_eq!(states(&h).await, [LimitStopState::Waiting; 3]);
    for _ in 0..8 {
        h.service.watch_stalls().unwrap();
        look(&h);
        h.advance(300);
    }
    assert_eq!(told(&h, "作業が動いていません"), 1);
}

/// bot 自身が利用枠の戻りを待つ間は、「知らせ直しても始まらない」と利用者に聞かない（#1705）。
#[tokio::test]
async fn a_bot_waiting_for_its_limit_is_not_a_stall() {
    let (h, _app) = alone().await;
    let path = "/v2/coordinators/project-p/messages";
    let sent = h.say(path, "進めて", "s1").await;
    let id = sent.session.clone();
    let at = |state| {
        let mut bot = session(&id.0, state);
        bot.role = Some(SessionRole::Coordinator);
        bot.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        bot.host = HostId(HERE.into());
        DeckEvent::SessionUpdated(bot)
    };
    let refused = |turn: &str, left: i64| {
        let hit = LimitSignal::Hit(limit(&h, RateLimitKind::Session, left));
        signal(&h, &id, turn, hit);
        h.emit(vec![
            at(SessionState::Working),
            finished(&id, turn, true),
            at(SessionState::Idle),
        ]);
    };
    const LIMIT: i64 = 4 * 3_600;
    refused(&sent.outcome.turn_id.clone().unwrap().0, LIMIT);
    for n in 1..=20 {
        h.advance(6 * 60);
        let before = h.sent_to(&id).len();
        h.service.notify_todo_tracks().unwrap();
        h.service.watch_stalls().unwrap();
        h.service.tick_coordinators();
        // 枠が戻る前に渡った知らせは断られる。
        if h.sent_to(&id).len() > before {
            refused(&format!("x{n}"), LIMIT - n * 360);
        }
    }
    assert_eq!(states(&h).await, [LimitStopState::Waiting]);
    let open = h.state().await.attention;
    let stalls = open.iter().filter(|a| a.id.0.starts_with("stall:"));
    assert_eq!(stalls.count(), 0, "{open:?}");
}
