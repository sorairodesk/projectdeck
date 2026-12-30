//! bot の書き込みを、いま聞かずに行うかと、聞かずに行ったものの記録（`GET /v2/delegation`、#236）。

use deck_agent::RateLimitKind;
use deck_service::QueueRepo;
use serde_json::{Value, json};

use crate::common::*;
use crate::devices::put_phone;
use crate::limit_move::{HERE, TEAM_FIRST, deck, finished, in_state, limit, look, stop_by_limit};
use crate::limit_resume::{start_issue, two_issues};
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
    user_auto(&h, "by-user").await;
    h.service.start_ready_tracks().unwrap();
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

/// #2 を、#1 のあとに自動で始める設定にする（利用者の操作）。
async fn user_auto(h: &Harness, k: &str) {
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(h, 1).await)],
        auto_start: true,
        prompt: Some("利用者の指示".into()),
        idempotency_key: key(k),
    };
    let path = format!("/v2/tracks/{}/after", track_id(h, 2).await);
    let _: Track = read(h.post(&path, &after).await).await;
}

async fn move_to(h: &Harness, issue: u32, column: Column, k: &str) {
    let update = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let path = format!("/v2/tracks/{}", track_id(h, issue).await);
    assert!(h.post(&path, &update).await.status().is_success());
}

fn states(shown: &Delegation) -> Vec<ActState> {
    shown.acts.iter().map(|act| act.state).collect()
}

/// 利用者の自動の開始と bot の頼みが同じ Track で待ち、bot の頼みだけが外れたら、利用者の指示の始まりは記録しない。
#[tokio::test]
async fn the_users_start_is_not_taken_for_the_bots() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    user_auto(&h, "by-user").await;
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    assert_eq!(states(&view(&h).await), [ActState::Waiting, ActState::Done]);
    move_to(&h, 2, Column::Idea, "idea").await;
    h.service.start_ready_tracks().unwrap();
    assert_eq!(states(&view(&h).await), [ActState::Dropped, ActState::Done]);
    move_to(&h, 2, Column::Todo, "todo").await;
    move_to(&h, 1, Column::Done, "done").await;
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "利用者の指示").len(), 1);
    assert_eq!(states(&view(&h).await), [ActState::Dropped, ActState::Done]);
    assert_eq!(log(&h).len(), 2);
}

/// 作業の会話を `id` で置く（前の版が始めた分は、この版の記録に載らない）。
fn conversation(h: &Harness, id: &str) {
    put_state(h, id, SessionState::Idle);
}

/// 会話を、`issue` の作業と `track_of` の Issue の Track につなぐ。
async fn bind(h: &Harness, id: &str, issue: u32, track_of: u32) {
    let track = TrackId(track_id(h, track_of).await);
    let targets = [
        BindingTarget::Work(work_ref(issue)),
        BindingTarget::Track(track),
    ];
    h.emit(
        targets
            .map(|target| {
                DeckEvent::BindingAdded(WorkBinding {
                    target,
                    session: SessionId(id.into()),
                })
            })
            .to_vec(),
    );
}

/// 待っていた頼みを前の版が始めると、この版には始まった記録がない。待ちのあとで始まった同じ Track と Issue の会話が
/// あれば始まったものとし、なければ始めずにやめたままにする（#2169）。
#[tokio::test]
async fn a_wait_the_previous_version_started_is_not_dropped() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    conversation(&h, "before");
    h.advance(60);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    // 前の版は、待ちの控えを残さない。
    move_to(&h, 2, Column::Idea, "idea").await;
    h.service.start_ready_tracks().unwrap();
    assert_eq!(states(&view(&h).await), [ActState::Dropped, ActState::Done]);

    // 待ちより前からある会話と、別の Issue の会話は、この頼みの始まりではない。
    h.advance(60);
    bind(&h, "before", 2, 2).await;
    conversation(&h, "other-issue");
    bind(&h, "other-issue", 1, 2).await;
    assert_eq!(states(&view(&h).await), [ActState::Dropped, ActState::Done]);

    conversation(&h, "old-version");
    bind(&h, "old-version", 2, 2).await;
    let shown = view(&h).await;
    assert_eq!(states(&shown), [ActState::Started, ActState::Done]);
    let act = &shown.acts[0];
    assert_eq!(act.target.session, Some(SessionId("old-version".into())));
    assert_eq!(act.target.issues, ["o/r#2"]);
    assert!(act.started_at.unwrap() > act.at);
    assert!(act.undo.is_some());
    assert_eq!(log(&h).len(), 2, "読むだけで、書き足さない");
}

/// 区画を待つ頼みを残したまま、頼み直しが先に始まっても、残った頼みが届いたら、その待ちの行と結ぶ。
#[tokio::test]
async fn an_older_wait_that_is_delivered_later_is_recorded() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    monitor(&h, ROOMY);
    let app = crate::dot::set_up_dot(&h, "").await;
    let ask = async |issue: u32, prompt: &str, lanes: Value| {
        let track = track_id(&h, issue).await;
        let args = json!({ "track": track, "prompt": prompt, "lanes": lanes });
        call(&app, "start_track_session", args).await
    };
    assert_eq!(ask(1, "先", json!(["tracks"])).await["status"], "done");
    let held = ask(2, "古い頼み", json!(["tracks"])).await;
    assert_eq!(held["status"], "waiting", "{held}");
    let again = ask(2, "新しい頼み", json!([])).await;
    let session = started_session(&again);
    let shown = view(&h).await;
    assert_eq!(
        states(&shown),
        [ActState::Done, ActState::Waiting, ActState::Done]
    );
    put_state(&h, &session, SessionState::Idle);
    move_to(&h, 1, Column::Done, "done").await;
    h.service.start_ready_tracks().unwrap();
    let shown = view(&h).await;
    assert_eq!(
        states(&shown),
        [ActState::Done, ActState::Started, ActState::Done]
    );
    let delivered = shown.acts[1].target.session.as_ref().unwrap();
    assert_eq!(delivered.0, session, "動いている会話に届く");
}

/// 聞かずに受けて待っていた頼みに、利用者が許可した頼みが代わったら、その始まりは記録しない。
#[tokio::test]
async fn an_approved_start_replaces_the_unasked_wait() {
    let (h, app) = one_slot(None).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    set_mode(
        &h,
        DotWriteKind::StartSession,
        ApprovalMode::Manual,
        "manual",
    )
    .await;
    let asked = start(&h, &app, 2).await;
    assert_eq!(asked["status"], "awaiting_approval", "{asked}");
    put_state(&h, &first, SessionState::Idle);
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let answered = answer(&h, &id, allow(), "allow").await;
    assert!(answered.status().is_success(), "{answered:?}");
    assert_eq!(starts(&h, "#2 を実装する").len(), 1);
    assert_eq!(states(&view(&h).await), [ActState::Dropped, ActState::Done]);
    assert_eq!(log(&h).len(), 2);
}

/// 頼み直しが断られて前の頼みが待ち続けるなら、前の頼みは待ったまま。
#[cfg(unix)]
#[tokio::test]
async fn a_refused_retry_leaves_the_older_wait_recorded() {
    let away = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (h, app) = open_queue(failing_mac(away.clone(), Some(1))).await;
    choose_mac(&h).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_on_mac(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["status"], "waiting");
    away.store(true, Ordering::SeqCst);
    put_on_mac(&h, &first, SessionState::Idle);
    let args = json!({ "track": track_id(&h, 2).await, "prompt": "#2 を実装する" });
    let (refused, _) = tool(&app, "project-p", "start_track_session", args).await;
    assert!(refused);
    assert_eq!(states(&view(&h).await), [ActState::Waiting, ActState::Done]);
    assert_eq!(log(&h).len(), 2);
}

/// 作業を始める以外も、対象つきで残る。
#[tokio::test]
async fn the_other_writes_are_recorded_with_their_targets() {
    let (h, app) = crate::dot::dot_harness(MemoryStore::default()).await;
    h.set_mode(ApprovalMode::Auto, "ideas").await;
    let session = started_session(&start(&h, &app, 1).await);
    let send = json!({ "session": session, "text": "続けて" });
    call(&app, "send_to_session", send).await;
    let issue = json!({ "title": "通知を減らす", "body": "詳しく" });
    call(&app, "create_issue", issue).await;
    move_to(&h, 2, Column::Idea, "idea").await;
    let idea = track_id(&h, 2).await;
    let review = json!({ "track": idea, "recommend": "adopt", "text": "良い点: 早い" });
    call(&app, "review_idea", review).await;
    let shown = view(&h).await;
    let found: Vec<_> = shown
        .acts
        .iter()
        .rev()
        .map(|act| (act.op, act.basis, act.state, act.undo.is_some()))
        .collect();
    let by = |op| (op, ActBasis::ProjectSetting, ActState::Done, true);
    assert_eq!(
        found,
        [
            by(BotOp::StartSession),
            by(BotOp::SendMessage),
            by(BotOp::CreateIssue),
            by(BotOp::ReviewIdea),
        ]
    );
    let target = |op| &shown.acts.iter().find(|act| act.op == op).unwrap().target;
    let sent = target(BotOp::SendMessage).session.as_ref().unwrap();
    assert_eq!(sent.0, session);
    let one = [ProjectId("p".into())];
    assert!(shown.acts.iter().all(|act| act.projects == one));
    let made = format!("o/r#{FIRST_NUMBER}");
    assert_eq!(target(BotOp::CreateIssue).issues, [made]);
    assert_eq!(target(BotOp::ReviewIdea).issues, ["o/r#2"]);
    assert!(!format!("{:?}", log(&h)).contains("続けて"));
}

/// 種類ごとに、見る設定だけで変わる。キューは、リポジトリごとの設定を見る。
#[tokio::test]
async fn each_kind_follows_its_own_setting() {
    let (h, _) = open().await;
    for kind in DotWriteKind::ALL {
        set_mode(&h, kind, ApprovalMode::Manual, &format!("off-{kind:?}")).await;
    }
    let unasked = async || -> Vec<BotOp> {
        let shown = view(&h).await;
        let ops = shown.projects[0].ops.iter().filter(|o| !o.asks);
        ops.map(|o| o.op).collect()
    };
    assert_eq!(unasked().await, []);
    for (kind, op) in [
        (DotWriteKind::CreateTrack, BotOp::CreateTrack),
        (DotWriteKind::MoveTrack, BotOp::MoveTrack),
        (DotWriteKind::StartSession, BotOp::StartSession),
        (DotWriteKind::SendMessage, BotOp::SendMessage),
    ] {
        set_mode(&h, kind, ApprovalMode::Auto, &format!("on-{kind:?}")).await;
        assert_eq!(unasked().await, [op]);
        set_mode(&h, kind, ApprovalMode::Manual, &format!("back-{kind:?}")).await;
    }
    h.set_mode(ApprovalMode::Auto, "ideas").await;
    assert_eq!(unasked().await, [BotOp::CreateIssue, BotOp::ReviewIdea]);

    let auto = QueueRepo {
        dot_enqueue_auto: true,
        ..crate::external_prs::queue_repo("o", "develop")
    };
    let asks = crate::external_prs::queue_repo("o2", "develop");
    crate::external_prs::with_queue(&h, vec![auto, asks]);
    let shown = view(&h).await;
    let queue = op_of(&shown, BotOp::EnqueuePr);
    assert_eq!(
        (queue.asks, queue.basis),
        (false, Some(ActBasis::DotEnqueue))
    );
    assert_eq!(queue.still_asks.as_deref(), Some("o2/r の PR は聞く"));
    assert!(!shown.bot_paused);
    crate::bot_control::pause(&h.service);
    assert!(view(&h).await.bot_paused);

    // 記録を読めなくても、決まりは出す。
    std::fs::create_dir(h.home.path().join("delegated-acts.jsonl")).unwrap();
    let broken = view(&h).await;
    assert!(broken.acts_error.is_some() && broken.projects.len() == 1);
}

/// 頼み直しが待つ間に、同じ Track の別の Issue の作業が始まっても、頼み直しは待ったままで、始まれば結び付く。待つ間に
/// 利用者が画面から始めたら、その会話は記録しない（#1719）。
#[tokio::test]
async fn a_start_asked_again_after_a_limit_keeps_its_own_record() {
    for by_user in [false, true] {
        let (h, app) = deck(TEAM_FIRST).await;
        let track = two_issues(&h).await;
        let first = started_session(&start_issue(&app, &track, 1, "opus").await);
        let first = SessionId(first);
        stop_by_limit(&h, &first, "t1");
        let opus = limit(&h, RateLimitKind::Opus, 3_600);
        h.service
            .note_claude_account_limit(None, &HostId(HERE.into()), opus);
        let held = start_issue(&app, &track, 1, "opus").await;
        assert_eq!(held["status"], "waiting", "{held}");
        h.advance(1);
        if by_user {
            let request = StartSessionRequest {
                target: BindingTarget::Work(work_ref(1)),
                model: Some("sonnet".into()),
                ..start_request(SessionRole::Work, "by-hand")
            };
            assert!(h.post("/v2/sessions", &request).await.status().is_success());
            look(&h);
            let shown = view(&h).await;
            assert_eq!(states(&shown), [ActState::Dropped, ActState::Done]);
            assert_eq!(log(&h).len(), 2);
            continue;
        }
        let other = SessionId(started_session(
            &start_issue(&app, &track, 3, "sonnet").await,
        ));
        let kept = [ActState::Done, ActState::Waiting, ActState::Done];
        assert_eq!(states(&view(&h).await), kept);
        h.emit(vec![
            finished(&other, "o1", false),
            in_state(&other, SessionState::Idle),
        ]);
        h.advance(3_700);
        look(&h);
        let shown = view(&h).await;
        assert_eq!(
            states(&shown),
            [ActState::Done, ActState::Started, ActState::Done]
        );
        assert_eq!(shown.acts[1].target.issues, ["o/r#1"]);
    }
}

/// 「使っていいよ」で通ったものは、それが根拠として残る。
#[tokio::test]
async fn a_start_under_the_go_ahead_names_it() {
    let (h, app) = open().await;
    monitor(&h, ROOMY);
    let track = track_id(&h, 1).await;
    adopt(&h, &track, "adopt").await;
    put_phone(&h, true).await;
    started_session(&start(&h, &app, 1).await);
    assert_eq!(view(&h).await.acts[0].basis, ActBasis::GoAhead);
}

/// 区画を待つ頼みと同じ指示で、利用者が自動の開始を付け直したら、利用者のもの。Done に入れてから Todo に戻した
/// ものは、同じ頼みのまま始まる。
#[tokio::test]
async fn a_lane_wait_belongs_to_whoever_set_it_last() {
    for (by_user, while_done) in [(false, false), (true, false), (true, true)] {
        let h = harness_full(MemoryStore::default(), None, true, None, devices());
        monitor(&h, ROOMY);
        let app = crate::dot::set_up_dot(&h, "").await;
        for issue in [1, 2] {
            let track = track_id(&h, issue).await;
            let args = json!({ "track": track, "prompt": "同じ指示", "lanes": ["tracks"] });
            call(&app, "start_track_session", args).await;
        }
        assert_eq!(states(&view(&h).await)[0], ActState::Waiting);
        if while_done {
            move_to(&h, 2, Column::Done, "done-2").await;
        }
        if by_user {
            let path = format!("/v2/tracks/{}/after", track_id(&h, 2).await);
            for auto_start in [false, true] {
                let again = SetTrackAfterRequest {
                    after: vec![TrackId(track_id(&h, 1).await)],
                    auto_start,
                    prompt: auto_start.then(|| "同じ指示".into()),
                    idempotency_key: key(&format!("by-user-{auto_start}")),
                };
                let _: Track = read(h.post(&path, &again).await).await;
            }
            if while_done {
                move_to(&h, 2, Column::Todo, "todo-2").await;
            }
        } else {
            move_to(&h, 2, Column::Done, "done-2").await;
            h.service.start_ready_tracks().unwrap();
            assert_eq!(states(&view(&h).await)[0], ActState::Dropped);
            move_to(&h, 2, Column::Todo, "todo-2").await;
            assert_eq!(states(&view(&h).await)[0], ActState::Waiting);
        }
        move_to(&h, 1, Column::Done, "done-1").await;
        h.service.start_ready_tracks().unwrap();
        assert_eq!(starts(&h, "同じ指示").len(), 2);
        let expected = match by_user {
            true => ActState::Dropped,
            false => ActState::Started,
        };
        assert_eq!(states(&view(&h).await)[0], expected);
    }
}
