//! bot の書き込みを、いま聞かずに行うかと、聞かずに行ったものの記録（`GET /v2/delegation`、#236）。

use serde_json::{Value, json};

use crate::common::*;
use crate::devices::put_phone;
use crate::start_queue::*;

async fn view(h: &Harness) -> Delegation {
    read(h.get(&format!("{DELEGATION_PATH}?project=p")).await).await
}

fn log(h: &Harness) -> Vec<Value> {
    let file = h.home.path().join("delegated-acts.jsonl");
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn op_of(view: &Delegation, op: BotOp) -> &OpDelegation {
    view.projects[0].ops.iter().find(|o| o.op == op).unwrap()
}

async fn call(app: &Router, name: &str, args: Value) -> Value {
    let (is_error, text) = tool(app, "project-p", name, args).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// 企画の bot と、使っていいよの携帯がある Harness。
async fn open() -> (Harness, Router) {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    (h, app)
}

/// 種類ごとに、いま聞くか、どの決まりか、いつまでか。設定と「使っていいよ」を変えれば変わる。
#[tokio::test]
async fn it_shows_what_is_asked_now_and_by_which_rule() {
    let (h, _) = open().await;
    let kinds = [
        (DotWriteKind::CreateTrack, ApprovalMode::Auto),
        (DotWriteKind::StartSession, ApprovalMode::Manual),
    ];
    for (kind, mode) in kinds {
        set_mode(&h, kind, mode, &format!("{kind:?}")).await;
    }
    let shown = view(&h).await;
    let ops = shown.projects[0].ops.iter().map(|o| o.op);
    assert!(ops.eq(BotOp::ALL));
    let create = op_of(&shown, BotOp::CreateTrack);
    assert_eq!(
        (create.asks, create.basis, create.until),
        (false, Some(ActBasis::ProjectSetting), None)
    );
    for op in [
        BotOp::StartSession,
        BotOp::CreateIssue,
        BotOp::ReportDeckIssue,
        BotOp::EnqueuePr,
    ] {
        let found = op_of(&shown, op);
        assert_eq!((found.asks, found.basis), (true, None), "{op:?}");
        assert_eq!(found.still_asks, None, "どれも聞くので、添えない");
    }
    assert_eq!((shown.go_ahead_until, shown.overnight_until), (None, None));
    assert!(!shown.projects[0].work_autonomy && shown.acts.is_empty());

    put_phone(&h, true).await;
    crate::overnight::night_until(&h, T0 + 3_600);
    let shown = view(&h).await;
    let start = op_of(&shown, BotOp::StartSession);
    assert_eq!((start.asks, start.basis), (false, Some(ActBasis::GoAhead)));
    assert_eq!(start.until, Some(at(T0 + 7 * 24 * 60 * 60)));
    assert_eq!(start.until, shown.go_ahead_until);
    assert!(start.still_asks.is_some());
    assert_eq!(shown.overnight_until, Some(at(T0 + 3_600)));
    // 「使っていいよ」は、作業を始めるときだけ。
    assert!(op_of(&shown, BotOp::EnqueuePr).asks);

    let missing = h.get(&format!("{DELEGATION_PATH}?project=x")).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

/// 聞かずに行ったものだけが、根拠と戻し方つきで残る。聞いたもの、断ったもの、許可して行ったものは残らない。
#[tokio::test]
async fn only_what_was_not_asked_is_recorded() {
    let (h, app) = open().await;
    set_mode(&h, DotWriteKind::CreateTrack, ApprovalMode::Auto, "create").await;
    set_mode(&h, DotWriteKind::MoveTrack, ApprovalMode::Manual, "move").await;
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let made = call(
        &app,
        "create_track",
        json!({ "title": format!("検索を直す {secret}") }),
    )
    .await;
    assert_eq!(made["status"], "done", "{made}");
    let track = made["track"]["id"].as_str().unwrap().to_owned();
    // 聞いて、許可したもの。
    let asked = call(
        &app,
        "move_track",
        json!({ "track": track, "column": "done" }),
    )
    .await;
    assert_eq!(asked["status"], "awaiting_approval", "{asked}");
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let answered = answer(&h, &id, allow(), "allow").await;
    assert!(answered.status().is_success(), "{answered:?}");
    // 断られるもの。
    let (refused, _) = tool(
        &app,
        "project-p",
        "create_track",
        json!({ "title": "x", "column": "todo" }),
    )
    .await;
    assert!(refused);

    let lines = log(&h);
    let [line] = lines.as_slice() else {
        panic!("{lines:?}");
    };
    assert_eq!(line["op"], "create_track");
    assert_eq!(line["basis"], "project_setting");
    assert!(!line.to_string().contains(&secret), "{line}");
    let shown = view(&h).await;
    let [act] = shown.acts.as_slice() else {
        panic!("{shown:?}");
    };
    assert_eq!(act.state, ActState::Done);
    assert_eq!(act.target.track.as_ref().unwrap().0, track);
    assert_eq!(act.projects, [ProjectId("p".into())]);
    assert!(act.undo.as_ref().unwrap().contains("見送り"), "{act:?}");
}

/// 空きを待った作業は、待ちと始まりが1件にまとまり、始まった会話と、待つ前の根拠が付く。待つ間に区画の待ちへ移っても
/// 同じ。指示の本文は残さない。
#[tokio::test]
async fn work_that_waited_is_tied_to_the_session_it_started() {
    for moves_to_lane in [false, true] {
        let (h, app) = one_slot(None).await;
        let first = started_session(&start(&h, &app, 1).await);
        put_state(&h, &first, SessionState::Working);
        assert_eq!(start(&h, &app, 2).await["status"], "waiting");
        let shown = view(&h).await;
        let states = shown.acts.iter().map(|act| act.state);
        assert!(states.eq([ActState::Waiting, ActState::Done]), "{shown:?}");
        assert_eq!(shown.acts[0].undo, None);

        if moves_to_lane {
            for issue in [1, 2] {
                let mut track = card_of(&h.state().await, issue).track;
                track.lanes = vec!["tracks".into()];
                h.emit(vec![DeckEvent::TrackUpdated(track)]);
            }
        }
        h.advance(60);
        put_state(&h, &first, SessionState::Idle);
        h.service.start_ready_tracks().unwrap();
        if moves_to_lane {
            assert_eq!(view(&h).await.acts[0].state, ActState::Waiting);
            let mut done = card_of(&h.state().await, 1).track;
            done.column = Column::Done;
            h.emit(vec![DeckEvent::TrackUpdated(done)]);
            h.service.start_ready_tracks().unwrap();
        }
        let shown = view(&h).await;
        let act = &shown.acts[0];
        assert_eq!(act.state, ActState::Started, "{shown:?}");
        assert!(act.started_at.unwrap() > act.at);
        assert_eq!(act.basis, ActBasis::ProjectSetting);
        assert_eq!(act.target.issues, ["o/r#2"]);
        let session = act.target.session.clone().unwrap();
        assert!(h.state().await.sessions.iter().any(|s| s.id == session));
        assert!(act.undo.is_some());
        let lines = log(&h);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[1]["id"], lines[2]["id"]);
        assert!(!format!("{lines:?}").contains("を実装する"));
    }
}

/// 待つのを利用者がやめたか、利用者が自動の開始を付け直したら、聞かずに受けた頼みは始まらなかったことになる。
#[tokio::test]
async fn a_wait_the_user_replaced_is_not_a_delegated_start() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 1).await)],
        auto_start: true,
        prompt: Some("利用者の指示".into()),
        idempotency_key: key("by-user"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 2).await);
    let _: Track = read(h.post(&path, &after).await).await;
    assert_eq!(view(&h).await.acts[0].state, ActState::Dropped);
    let mut done = card_of(&h.state().await, 1).track;
    done.column = Column::Done;
    h.emit(vec![DeckEvent::TrackUpdated(done)]);
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "利用者の指示").len(), 1);
    assert_eq!(view(&h).await.acts[0].state, ActState::Dropped);
    assert_eq!(log(&h).len(), 2);
}
