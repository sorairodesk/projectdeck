//! 版を切り替える前に作業を一時停止し、切り替えたあとに続きを頼む（#1237、docs/release-switch.md）。

use deck_agent::{
    BackgroundTask, ExecMode, FakeSupervisor, LimitSeen, LimitSignal, PauseKind, PauseStop,
    PauseView, ProcessState, RateLimit, RateLimitKind, RateLimitSource, Registration, RunningTool,
    StartedBy, StopPort, Supervision, TreeState, WaitingMessages, scope_digest,
};
use deck_store::{BotControlStore, MessageQueue};
use serde_json::{Value, json};

use crate::attention_stale::move_to;
use crate::bot_boots::{Host, host, root};
use crate::common::*;
use crate::limit_move::{ask_start, told, track_id};
use crate::send_queue::marks::put;
use crate::send_queue::{harness_failing_keys, image_marked_when_kept};

/// Deck が続きを頼む文の頭。
const NOTICE: &str = "［Deck からの自動の知らせ］";

/// 同じ場所で開き直すと、Deck の切り替え（か再起動）になる。
struct House(tempfile::TempDir);

impl House {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn open(&self) -> Harness {
        let h = harness_in_data_dir(self.0.path());
        h.service.poll_works().unwrap();
        h
    }

    /// `host` の上で開き、`claude` を起こしたことにする（起こしていなければ、残りもない）。
    fn open_on(&self, host: &Arc<Host>) -> Harness {
        let h = harness_in_data_dir_on(self.0.path(), host.clone());
        h.service.poll_works().unwrap();
        let port = StopPort::new(0);
        h.service.set_bot_stop_port(port.clone());
        port.register(Registration {
            execution_id: "someone".into(),
            role: "work".into(),
            started_by: StartedBy::Manual,
            bot_work: false,
            scope_digest: scope_digest(&["/tmp/ws-work", "someone"]),
            supervision: Supervision::ExecutionUnit,
            supervisor: FakeSupervisor::exited(),
        })
        .unwrap();
        h
    }

    fn store(&self) -> SqliteStore {
        SqliteStore::open(StoreLocation {
            database: self.0.path().join("deck.sqlite3"),
            backup_dir: self.0.path().join("backups"),
        })
        .unwrap()
    }

    /// 止まった作業の記録（`interrupted.json`）。なければ `null`。
    fn record(&self) -> Value {
        let path = self.0.path().join("coordinators/interrupted.json");
        std::fs::read_to_string(path)
            .map_or(Value::Null, |text| serde_json::from_str(&text).unwrap())
    }
}

fn agent(id: &str) -> BackgroundTask {
    background(id, "local_agent")
}

fn command(id: &str) -> BackgroundTask {
    background(id, "local_bash")
}

fn background(id: &str, kind: &str) -> BackgroundTask {
    BackgroundTask {
        id: id.into(),
        run_id: None,
        kind: kind.into(),
        description: format!("{id} を流す"),
        since: Some(at(T0)),
        ambient: false,
    }
}

fn idle_with(tasks: &[BackgroundTask]) -> PauseView {
    PauseView {
        background: tasks.to_vec(),
        turn_ended: Some(at(T0)),
        ..PauseView::default()
    }
}

fn in_turn(tools: &[&str]) -> PauseView {
    let tool = |name: &&str| RunningTool {
        tool_use_id: format!("toolu-{name}"),
        name: name.to_string(),
        since: at(T0),
    };
    PauseView {
        in_turn: true,
        tools: tools.iter().map(tool).collect(),
        ..PauseView::default()
    }
}

/// 操作の切れ目で止まった知らせ。
fn stop(id: &SessionId) -> PauseStop {
    PauseStop {
        session: id.clone(),
        at: at(T0),
        kind: PauseKind::Turn,
        tools: Vec::new(),
        agents: Vec::new(),
        own_turn: false,
        stopped_by_other: false,
    }
}

fn finished(id: &SessionId, turn: Option<TurnId>, stop_reason: Option<&str>) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: id.clone(),
        turn_id: turn,
        is_error: false,
        stop_reason: stop_reason.map(Into::into),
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

impl Harness {
    async fn working(&self, k: &str) -> SessionId {
        let id = self.start(SessionRole::Work, k).await.session.id;
        self.see(&id, in_turn(&["Bash"]));
        self.owned_state(&id, SessionState::Working, SessionRole::Work);
        id
    }

    /// 実行の様子を決める。
    fn see(&self, id: &SessionId, view: PauseView) {
        let mut runtime = self.runtime.0.lock().unwrap();
        runtime.fake.views.insert(id.clone(), view);
    }

    fn drain(&self) -> Value {
        self.service.start_drain(600, true).unwrap()
    }

    /// 見送って、定期の処理を1回回す。
    fn put_off(&self) {
        self.service.stop_drain().unwrap();
        self.round();
    }

    fn round(&self) {
        self.service.tick_coordinators();
        self.service.pump_runtime();
    }

    /// 本物の deck-agent と同じように、一時停止で止まった出来事を出す。
    fn halt(&self, stop: PauseStop, left: &[BackgroundTask]) {
        let id = stop.session.clone();
        self.see(&id, idle_with(left));
        let turn = stop.kind == PauseKind::Turn;
        self.runtime.0.lock().unwrap().fake.pending_stops.push(stop);
        if turn {
            self.runtime.push(finished(&id, None, Some("interrupted")));
            self.owned_state(&id, SessionState::Interrupted, SessionRole::Work);
        } else {
            self.owned_state(&id, SessionState::Idle, SessionRole::Work);
        }
    }

    /// `id` に最後に渡した発言のターン。
    fn last_turn(&self, id: &SessionId) -> TurnId {
        let sent = self.sent();
        let at = sent.iter().rposition(|(session, _)| session == id).unwrap();
        TurnId(format!("fake-turn-{}", at + 1))
    }

    /// 最後に渡した発言に、Claude が返事を始めた。
    fn reply(&self, id: &SessionId) {
        let mut reply = message(&id.0, 900, vec![text_block("続けます")]);
        reply.turn_id = Some(self.last_turn(id));
        self.emit(vec![DeckEvent::MessageAppended(reply)]);
    }

    /// `id` に届いた、続きを頼む文（最初の指示は `Start` に入るので、ここには出ない）。
    fn asked(&self, id: &SessionId) -> Vec<String> {
        let mut sent = self.sent_to(id);
        sent.retain(|text| text.contains("Deck"));
        sent
    }

    async fn status(&self) -> Value {
        read(self.get(deck_service::DRAIN_PATH).await).await
    }

    async fn shown(&self, id: &SessionId) -> AgentSession {
        let sessions = self.state().await.sessions;
        sessions.into_iter().find(|s| &s.id == id).unwrap()
    }

    async fn handling(&self, id: &SessionId) -> Option<RestartHandling> {
        self.shown(id).await.restart_handling
    }

    fn set_room(&self, room: bool) {
        self.runtime.0.lock().unwrap().no_room = !room;
    }
}

// ---- 一時停止のドレイン ----

/// 一時停止のドレインは、動いている作業だけに印を付け、待つ数から止まったものと裏の作業だけのものを除く。
#[tokio::test]
async fn a_pausing_drain_marks_work_and_counts_only_what_still_blocks() {
    let h = harness();
    let work = h.working("w").await;
    let chat = h.start(SessionRole::Chat, "c").await.session.id;
    h.see(&chat, in_turn(&[]));
    h.owned_state(&chat, SessionState::Working, SessionRole::Chat);
    let agents = h.start(SessionRole::Work, "g").await.session.id;
    // 裏のサブエージェントだけが動く会話は「作業中」に見える。
    h.see(&agents, idle_with(&[agent("g1"), command("b1")]));
    h.owned_state(&agents, SessionState::Working, SessionRole::Work);
    let asks = h.start(SessionRole::Work, "q").await.session.id;
    h.see(&asks, in_turn(&[]));
    h.owned_state(&asks, SessionState::WaitingInput, SessionRole::Work);

    assert_eq!(h.status().await["can_pause"], true);
    h.drain();
    h.clock.0.fetch_add(5, Ordering::SeqCst);
    let marked = || h.runtime.0.lock().unwrap().fake.pausing.clone();
    assert_eq!(
        marked(),
        [&work, &agents, &asks].into_iter().cloned().collect()
    );
    let status = h.status().await;
    assert_eq!(
        (&status["pausing"], &status["blocking"]),
        (&json!(true), &json!(2))
    );
    let waiting = status["waiting_on"].as_array().unwrap();
    assert!(waiting.contains(&json!({ "session": work, "tool": "Bash", "secs": 5 })));
    assert!(waiting.contains(&json!({ "session": chat, "tool": null, "secs": null })));
    assert_eq!(
        status["background"],
        json!([
            { "kind": "local_agent", "secs": 5, "stopped": false },
            { "kind": "local_bash", "secs": 5, "stopped": false },
        ]),
        "説明の文は出さない"
    );

    h.halt(
        PauseStop {
            agents: vec![agent("g9")],
            ..stop(&work)
        },
        &[],
    );
    h.runtime.0.lock().unwrap().fake.unstarted = vec![SessionId("new".into())];
    let status = h.status().await;
    assert_eq!(status["blocking"], 1);
    assert_eq!(status["paused"], 1);
    assert_eq!(status["unstarted"], 1);
    assert_eq!(status["background"][2]["stopped"], true);
    assert!(h.asked(&work).is_empty(), "ドレインの間は頼まない");

    h.service.stop_drain().unwrap();
    h.service.pump_runtime();
    assert!(marked().is_empty());
}

/// 省けば今までのドレインのまま。
#[tokio::test]
async fn a_drain_without_pause_marks_nothing() {
    let h = harness();
    h.working("w").await;
    let request = json!({ "secs": 600 });
    let status: Value = read(h.post(deck_service::DRAIN_PATH, &request).await).await;
    assert_eq!(status["pausing"], false);
    assert!(h.runtime.0.lock().unwrap().fake.pausing.is_empty());
}

/// bot の停止中は、止めた作業を起こし直せないので、一時停止しない。途中で止められたら、まだ動いている作業の印を外し、
/// 止まったものは再開してから頼む。
#[tokio::test]
async fn nothing_is_paused_while_the_bot_is_stopped() {
    let house = House::new();
    let (stopped, moving);
    {
        let h = house.open();
        (stopped, moving) = (h.working("a").await, h.working("b").await);
        h.drain();
        h.halt(stop(&stopped), &[]);
        assert!(h.runtime.0.lock().unwrap().fake.pausing.contains(&moving));
        pause_bot(&h);
        h.service.pump_runtime();
        assert!(h.runtime.0.lock().unwrap().fake.pausing.is_empty());
        let status = h.status().await;
        assert_eq!(
            (&status["can_pause"], &status["pausing"]),
            (&json!(false), &json!(false))
        );
        assert_eq!(
            (&status["paused"], &status["blocking"]),
            (&json!(1), &json!(1))
        );
        h.service.shutdown();
    }
    let h = house.open();
    h.round();
    assert!(h.asked(&stopped).is_empty(), "起こせないので残す");
    let hold = h.shown(&stopped).await.paused_hold;
    assert_eq!(hold, Some(PausedHold::BotStopped));
    assert_eq!(house.record()["paused"][0]["session"], json!(stopped));
    resume_bot(&h);
    h.round();
    assert_eq!(h.asked(&stopped).len(), 1);
    assert_eq!(h.shown(&stopped).await.paused_hold, None);
}

/// 枠のために止めた手動の作業も、bot の停止中は起こせない。そのわけを出し、再開したら次のドレインの間でも出さない。
#[tokio::test]
async fn parked_work_says_that_the_bot_is_stopped() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    {
        let mut runtime = h.runtime.0.lock().unwrap();
        runtime.fake.owned.clear();
        runtime.fake.parked = vec![id.clone()];
    }
    pause_bot(&h);
    h.put_off();
    assert!(h.asked(&id).is_empty());
    let hold = h.shown(&id).await.paused_hold;
    assert_eq!(hold, Some(PausedHold::BotStopped));

    h.drain();
    assert_eq!(h.shown(&id).await.paused_hold, hold);
    h.service.show_waits_again().unwrap();
    let mut live = h.service.subscribe(None).unwrap().live;
    resume_bot(&h);
    let shown = h.shown(&id).await;
    assert_eq!(shown.paused_for_update, Some(at(T0)));
    assert_eq!(shown.paused_hold, None);
    // 開いたままの画面にも届く（#1690）。変わらなければ、もう配らない。
    let mut seen = Vec::new();
    for _ in 0..3 {
        h.service.show_waits_again().unwrap();
        while let Ok(envelope) = live.try_recv() {
            if let DeckEvent::SessionUpdated(session) = &envelope.event {
                seen.extend((session.id == id).then_some(session.paused_hold));
            }
        }
    }
    assert_eq!(seen, [None]);
    h.put_off();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 守られたフォルダで止めてある作業は、守りが解けてから続ける。起こせない間は、ほかの会話の裏の作業を止めて場所を空け
/// させない（#90）。
#[tokio::test]
async fn parked_work_waits_for_a_guarded_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_string_lossy().into_owned();
    let (guard, h) = crate::executor_guards::Guarded::on(&folder);
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    let mut at_folder = h.shown(&id).await;
    at_folder.cwd = Some(folder);
    h.emit(vec![DeckEvent::SessionUpdated(at_folder)]);
    {
        let mut runtime = h.runtime.0.lock().unwrap();
        runtime.fake.owned.clear();
        runtime.fake.views.clear();
        runtime.fake.parked = vec![id.clone()];
    }
    h.service.stop_drain().unwrap();
    for room in [false, true] {
        h.set_room(room);
        for _ in 0..4 {
            h.advance(600);
            h.round();
        }
    }
    assert!(h.asked(&id).is_empty());
    assert_eq!(h.runtime.0.lock().unwrap().leftover_asks, 0);
    h.service.show_waits_again().unwrap();
    let held = h.state().await.codex.unwrap().held;
    assert_eq!(held, std::slice::from_ref(&id));
    guard.lift(&h);
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 版の切り替えで止めた会話は、bot の停止中も、画面の人の発言が待っていれば、知らせと1つにまとめて続ける。ほかの
/// 発言だけなら、再開を待つ（#1455）。
#[tokio::test]
async fn paused_work_continues_during_a_stop_only_with_the_persons_message() {
    for person in [false, true] {
        let h = harness();
        let id = h.working("w").await;
        h.drain();
        let stopped = PauseStop {
            tools: vec!["Bash".into()],
            ..stop(&id)
        };
        h.halt(stopped, &[]);
        {
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.fake.owned.clear();
            runtime.fake.parked = vec![id.clone()];
        }
        pause_bot(&h);
        h.set_room(false);
        h.put_off();
        let sent = h
            .service
            .send_message(&id, say("こう直して", "m"), person)
            .unwrap();
        assert!(sent.queued);
        h.set_room(true);
        h.round();
        h.round();
        let told = h.sent_to(&id);
        if person {
            assert_eq!(told.len(), 1, "{told:?}");
            assert!(told[0].starts_with("こう直して\n\n（ここから Deck の知らせ）"));
        } else {
            assert!(told.is_empty(), "{told:?}");
        }
    }
}

/// 企画の、今動いている作業の数（`GET /v2/start-stats`）。
async fn running(h: &Harness) -> u32 {
    let stats: StartStats = read(h.get(START_STATS_PATH).await).await;
    stats.projects.iter().map(|project| project.running).sum()
}

/// リポジトリの保護中は、bot の作業に続きを頼まず、そのわけを画面に出す。手動の作業には頼む。
#[tokio::test]
async fn bot_work_in_a_protected_repository_waits_and_says_why() {
    let house = House::new();
    let h = house.open();
    let id = bot_work(&h).await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.advance(120);
    assert_eq!(
        running(&h).await,
        1,
        "すぐ続きを頼むものは、動いているものに数える"
    );
    register_sessions(&h, Some(&id));
    pause_bot(&h);
    cancel_bot_pause(&h);
    let mut live = h.service.subscribe(None).unwrap().live;
    h.put_off();
    assert!(h.asked(&id).is_empty());
    let hold = h.shown(&id).await.paused_hold;
    assert_eq!(hold, Some(PausedHold::RepoProtected));
    assert_eq!(running(&h).await, 0, "頼めないものは、長く残るので数えない");
    // 開いている画面にも、わけが届く。
    let mut seen = Vec::new();
    while let Ok(envelope) = live.try_recv() {
        if let DeckEvent::SessionUpdated(session) = &envelope.event {
            seen.push(session.paused_hold);
        }
    }
    assert_eq!(seen.last(), Some(&hold), "{seen:?}");

    register_sessions(&h, None);
    h.service.bot_drive().unwrap();
    resolve_bot_holds(&h).unwrap();
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
    assert_eq!(h.shown(&id).await.paused_hold, None);
}

// ---- 続きを頼む ----

/// 切り替えのあと、一時停止した全部（手動の作業も）に、1回ずつ続きを頼む。返事が来るまで記録を残し、来たら外す。
#[tokio::test]
async fn every_paused_work_continues_after_the_switch() {
    let house = House::new();
    let mut ids = Vec::new();
    {
        let h = house.open();
        for k in ["a", "b", "c", "d"] {
            ids.push(h.working(k).await);
        }
        h.drain();
        for id in &ids {
            h.halt(stop(id), &[]);
        }
        h.service.shutdown();
        assert!(ids.iter().all(|id| h.asked(id).is_empty()));
    }
    // 前の版が読む形。`paused` を知らなくても、続きを頼める。
    let record = house.record();
    assert_eq!(record["sessions"].as_array().unwrap().len(), 4);
    assert!(record.get("idle").is_none(), "{record}");

    let h = house.open();
    for _ in 0..3 {
        h.round();
    }
    for id in &ids {
        let asked = h.asked(id);
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].starts_with(NOTICE) && asked[0].contains("更新は終わった"));
        let handled = h.handling(id).await.unwrap();
        assert_eq!(handled.action, RestartAction::Resumed);
    }
    let resumed =
        |spec: &LaunchSpec| matches!(&spec.start, StartFrom::Resume(id) if ids.contains(id));
    assert_eq!(h.launched().iter().filter(|spec| resumed(spec)).count(), 4);
    // 手動の作業は、あとの bot の停止の対象に入らない。
    assert!(h.runtime.0.lock().unwrap().bot_work.is_empty());
    // 1つだけ返事が来たところで、もう一度切り替える。
    h.reply(&ids[0]);
    assert_eq!(house.record()["paused"].as_array().unwrap().len(), 3);
    h.service.shutdown();
    drop(h);
    let h = house.open();
    for _ in 0..3 {
        h.round();
    }
    let asked: Vec<usize> = ids.iter().map(|id| h.asked(id).len()).collect();
    assert_eq!(asked, [0, 1, 1, 1]);
    ids[1..].iter().for_each(|id| h.reply(id));
    assert_eq!(house.record(), Value::Null);
}

/// 見送ったときと期限が切れたときは、同じ版の中で続ける。印を外してから渡す。
#[tokio::test]
async fn work_continues_in_the_same_version_when_the_switch_is_put_off() {
    for expires in [false, true] {
        let h = harness();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[command("b1")]);
        if expires {
            h.clock.0.fetch_add(601, Ordering::SeqCst);
            h.round();
        } else {
            h.put_off();
        }
        let asked = h.asked(&id);
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].contains("更新を見送った"));
        assert!(!asked[0].contains("b1"), "動き続けている裏の作業は書かない");
        assert!(h.runtime.0.lock().unwrap().fake.pausing.is_empty());
        assert_eq!(h.launched().len(), 1, "起こし直さない");
        h.reply(&id);
        h.round();
        assert_eq!(h.asked(&id).len(), 1);
    }
}

/// 一時停止した直後にサービスが落ちても、続きを頼む。裏の作業は、前の起動に残りがないと確かめたときだけ
/// 「止まった」と書く。
#[tokio::test]
async fn work_continues_after_a_crash_right_after_the_pause() {
    for ended in [false, true] {
        let house = House::new();
        let first = host("boot-1", ExecMode::Ready, "deck-a.service", 10);
        let second = host("boot-1", ExecMode::Ready, "deck-b.service", 20);
        let id = {
            let h = house.open_on(&first);
            let id = h.working("w").await;
            h.drain();
            h.halt(stop(&id), &[command("b1")]);
            id
        };
        assert_eq!(house.record()["paused"][0]["background"][0]["lost"], "no");
        let tree = if ended {
            TreeState::Gone
        } else {
            TreeState::Unreadable
        };
        second.show(ProcessState::Ended, &root("deck-a.service", 10), tree);
        let h = house.open_on(&second);
        h.round();
        let asked = h.asked(&id);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("コマンド `b1`"));
        assert_eq!(asked[0].contains("止まった裏の作業"), ended, "{}", asked[0]);
        assert_eq!(asked[0].contains("まだ動いているかもしれません"), !ended);
    }
}

/// 枠がなければ残し、空いたら頼む。
#[tokio::test]
async fn work_waits_for_room() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.set_room(false);
    h.put_off();
    h.round();
    assert!(h.asked(&id).is_empty());
    h.set_room(true);
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 返事の前にドレインで中断されたら、もう一度頼む。
#[tokio::test]
async fn an_answerless_continuation_that_is_paused_again_is_asked_again() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.put_off();
    let turn = h.last_turn(&id);
    h.drain();
    h.runtime
        .push(finished(&id, Some(turn), Some("interrupted")));
    h.runtime.0.lock().unwrap().fake.pending_stops = vec![stop(&id)];
    h.service.pump_runtime();
    h.put_off();
    assert_eq!(h.asked(&id).len(), 2);
}

/// 続きの返事の途中で利用者が「今すぐ伝える」を使ったら（#487）、続きは頼み直さない。前の作業へ引き戻してしまう。
#[tokio::test]
async fn a_continuation_overtaken_by_the_user_is_not_asked_again() {
    let house = House::new();
    let h = house.open();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.put_off();
    assert_eq!(h.asked(&id).len(), 1);
    let turn = h.last_turn(&id);
    let over = finished(&id, Some(turn), Some(deck_agent::OVERTAKEN));
    h.emit(vec![over]);
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
    assert_eq!(house.record(), Value::Null);
    let shown = h.shown(&id).await;
    assert_eq!(shown.paused_for_update, None);
    let gave_up = shown.restart_handling.map(|handled| handled.action);
    assert_ne!(gave_up, Some(RestartAction::Left), "あきらめたとは数えない");
}

/// 知らせだけのターン（Deck の発言の ID が付かない）の返事と終わりは、続きへの返事に数えない。
#[tokio::test]
async fn a_turn_the_cli_started_itself_is_not_the_answer() {
    let house = House::new();
    let h = house.open();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.put_off();
    h.emit(vec![
        DeckEvent::MessageAppended(message(&id.0, 901, vec![text_block("裏の結果")])),
        finished(&id, None, None),
    ]);
    h.round();
    assert_eq!(house.record()["paused"].as_array().unwrap().len(), 1);
    assert_eq!(h.asked(&id).len(), 1, "2回は渡さない");
    h.reply(&id);
    assert_eq!(house.record(), Value::Null);
}

/// 返事の前にプロセスが終わったら頼み直し、3回続いたらやめて、わけを残す。
#[tokio::test]
async fn a_process_that_keeps_dying_is_given_up_after_three_times() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.put_off();
    for times in 1..=3 {
        assert_eq!(h.asked(&id).len(), times);
        h.runtime.0.lock().unwrap().fake.owned.retain(|s| s != &id);
        h.owned_state(&id, SessionState::Failed, SessionRole::Work);
        h.round();
    }
    h.round();
    assert_eq!(h.asked(&id).len(), 3);
    let handled = h.handling(&id).await.unwrap();
    assert_eq!(handled.action, RestartAction::Left);
    assert_eq!(h.shown(&id).await.paused_for_update, None);
}

/// 届いたか分からないとき、10分たっても返事がないときは、送り直さず、知らせて外す。
#[tokio::test]
async fn an_unconfirmed_continuation_is_not_sent_again() {
    for silent in [false, true] {
        let house = House::new();
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        if !silent {
            h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
        }
        h.put_off();
        if silent {
            assert_eq!(house.record()["paused"].as_array().unwrap().len(), 1);
            h.advance(10 * 60);
        }
        h.round();
        assert_eq!(h.asked(&id).len(), usize::from(silent));
        assert_eq!(house.record(), Value::Null);
        let handled = h.handling(&id).await.unwrap();
        assert!(handled.reason.contains("届いたか分からない"), "{handled:?}");
    }
}

/// 前の書き込みが届いたか分からない実行には、待っても続きを頼めない。閉じてから送るよう知らせて外す。
#[tokio::test]
async fn a_process_with_an_unknown_write_is_told_and_dropped() {
    let house = House::new();
    let h = house.open();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    let unknown = [id.clone()].into();
    h.runtime.0.lock().unwrap().write_unknown = unknown;
    h.put_off();
    assert!(h.asked(&id).is_empty());
    assert_eq!(house.record(), Value::Null);
    let handled = h.handling(&id).await.unwrap();
    assert!(handled.reason.contains("閉じてから"), "{handled:?}");
}

/// 作業フォルダがないなど、やり直しても直らない失敗は、1回で終わりにする。
#[tokio::test]
async fn a_missing_folder_is_given_up_at_once() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        let mut gone = h.shown(&id).await;
        gone.cwd = Some("/tmp/deck-test-no-such-folder".into());
        h.emit(vec![DeckEvent::SessionUpdated(gone)]);
        id
    };
    let h = house.open();
    h.round();
    h.round();
    assert!(h.asked(&id).is_empty());
    assert_eq!(house.record(), Value::Null);
    let handled = h.handling(&id).await.unwrap();
    assert_eq!(handled.action, RestartAction::Left);
}

/// 前のプロセスが残っている間は待ち、10分たったらやめる。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_previous_process_that_stays_is_given_up_after_ten_minutes() {
    let house = House::new();
    let mut left;
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        left = std::process::Command::new("sh")
            .args(["-c", "sleep 60; true", &id.0])
            .spawn()
            .unwrap();
        let cmdline = format!("/proc/{}/cmdline", left.id());
        let seen = || std::fs::read(&cmdline).unwrap_or_default();
        while !String::from_utf8_lossy(&seen()).contains(&id.0) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut kept = h.shown(&id).await;
        kept.ownership = Ownership::Owned(OwnedProcess { pid: left.id() });
        h.emit(vec![DeckEvent::SessionUpdated(kept)]);
        id
    };
    let h = house.open();
    h.round();
    h.advance(9 * 60);
    assert_eq!(house.record()["paused"].as_array().unwrap().len(), 1);
    h.advance(60);
    assert_eq!(house.record(), Value::Null);
    left.kill().unwrap();
    left.wait().unwrap();
    h.round();
    assert!(h.asked(&id).is_empty());
}

/// 見送りの直後に相手がターンの途中（裏の知らせで動いているなど）なら、終わるのを待つ。
#[tokio::test]
async fn a_busy_conversation_is_asked_after_its_turn() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.see(&id, in_turn(&[]));
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    h.put_off();
    assert!(h.asked(&id).is_empty());
    // 裏のサブエージェントだけが動くようになった（「作業中」のまま）なら、渡せる。
    h.see(&id, idle_with(&[agent("g1")]));
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 枠のために止めた会話への発言は、サービスを止めても消えず、続きの知らせと1つにまとまって届く。
#[tokio::test]
async fn a_message_waiting_for_a_parked_process_survives_the_switch() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        let stopped = PauseStop {
            tools: vec!["Bash".into()],
            ..stop(&id)
        };
        h.halt(stopped, &[]);
        h.owned_state(&id, SessionState::Queued, SessionRole::Work);
        {
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.fake.owned.clear();
            runtime.fake.parked = vec![id.clone()];
            runtime.fake.waiting = vec![WaitingMessages {
                session: id.clone(),
                messages: vec![("こう直して".into(), Vec::new())],
            }];
        }
        h.service.shutdown();
        assert_eq!(h.shown(&id).await.state, SessionState::Unknown);
        id
    };
    let h = house.open();
    h.round();
    h.round();
    let sent = h.sent_to(&id);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("こう直して\n\n（ここから Deck の知らせ）"));
    assert!(sent[0].contains("途中で止めた操作：Bash 1件"));
}

// ---- 利用者が止めた ----

/// 利用者か bot が止めた作業は起こさない。伝えることがあれば、次の発言に添える。
#[tokio::test]
async fn work_stopped_by_the_user_is_not_woken() {
    for (tools, noted) in [(vec!["Edit".to_string()], true), (vec![], false)] {
        let house = House::new();
        let id = {
            let h = house.open();
            let id = h.working("w").await;
            h.drain();
            let stopped = PauseStop {
                stopped_by_other: true,
                tools,
                ..stop(&id)
            };
            h.halt(stopped, &[]);
            assert_eq!(h.shown(&id).await.paused_for_update, None);
            h.service.shutdown();
            id
        };
        let record = house.record();
        assert!(record.get("sessions").is_none_or(|s| s == &json!([])));
        assert_eq!(record.get("paused").is_some(), noted, "{record}");
        let h = house.open();
        h.round();
        assert!(h.sent_to(&id).is_empty());
        let path = format!("/v2/sessions/{id}/messages");
        let _: SendOutcome = read(h.post(&path, &say("再開して", "s")).await).await;
        let sent = h.sent_to(&id);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("再開して"));
        assert_eq!(sent[0].contains("途中で止めた操作：Edit 1件"), noted);
        h.reply(&id);
        assert_eq!(house.record(), Value::Null);
    }
}

/// 閉じる時にターンの途中だった作業も、利用者が止めている途中なら起こさない。
#[tokio::test]
async fn work_cut_by_the_switch_continues_unless_someone_was_stopping_it() {
    for stopping in [false, true] {
        let house = House::new();
        let id = {
            let h = house.open();
            let id = h.working("w").await;
            h.see(
                &id,
                PauseView {
                    stopped_by_other: stopping,
                    ..in_turn(&["Bash"])
                },
            );
            h.service.shutdown();
            id
        };
        let h = house.open();
        h.round();
        let asked = h.asked(&id);
        assert_eq!(asked.len(), usize::from(!stopping), "{asked:?}");
        if !stopping {
            assert!(asked[0].contains("途中で止めた操作：Bash 1件"));
        }
    }
}

/// 続きを待つ間に、利用者が止めるか閉じたら、頼まない。プロセスがなくても、止めるのは成功する。
#[tokio::test]
async fn stopping_or_closing_while_waiting_cancels_the_continuation() {
    for (close, restarted) in [(false, false), (false, true), (true, false)] {
        let house = House::new();
        let mut h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        if restarted {
            h.service.shutdown();
            drop(h);
            h = house.open();
        }
        let what = if close { "close" } else { "interrupt" };
        let path = format!("/v2/sessions/{id}/{what}");
        let request = json!({ "idempotency_key": "x" });
        let done = h.post(&path, &request).await;
        assert_eq!(done.status(), StatusCode::OK, "{what} {restarted}");
        assert_eq!(house.record(), Value::Null);
        let _ = h.service.stop_drain();
        h.round();
        assert!(h.asked(&id).is_empty());
    }
}

/// 閉じる前か、閉じている間（中断の結果が、終わる前に届いた）に止まった作業も、起こさない。終わったものになる。
#[tokio::test]
async fn a_pause_that_arrives_with_a_close_is_dropped() {
    for while_closing in [false, true] {
        let house = House::new();
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        {
            let mut runtime = h.runtime.0.lock().unwrap();
            match while_closing {
                false => runtime.fake.pending_stops = vec![stop(&id)],
                true => runtime.stops_on_close = vec![stop(&id)],
            }
        }
        let path = format!("/v2/sessions/{id}/close");
        let done = h.post(&path, &json!({ "idempotency_key": "x" })).await;
        assert_eq!(done.status(), StatusCode::OK);
        assert_eq!(house.record(), Value::Null);
        assert_eq!(h.shown(&id).await.state, SessionState::Done);
    }
}

// ---- 発言と重なる ----

/// ドレインの間の利用者の発言と、続きの知らせは、1つにまとめて渡す。
#[tokio::test]
async fn a_queued_message_and_the_notice_go_out_as_one() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    let stopped = PauseStop {
        agents: vec![agent("g1")],
        ..stop(&id)
    };
    h.halt(stopped, &[]);
    let path = format!("/v2/sessions/{id}/messages");
    for (text, k) in [("先に試験を直して", "m1"), ("そのあと文書", "m2")] {
        let sent: SendOutcome = read(h.post(&path, &say(text, k)).await).await;
        assert!(sent.queued);
    }
    let mut working = h.shown(&id).await;
    working.state = SessionState::Working;
    let begun = vec![DeckEvent::SessionUpdated(working)];
    h.runtime
        .0
        .lock()
        .unwrap()
        .on_send
        .insert(id.clone(), begun);
    h.put_off();
    h.round();
    let sent = h.sent_to(&id);
    assert_eq!(sent.len(), 1, "2通目は、ターンが終わってから: {sent:?}");
    assert!(sent[0].starts_with("先に試験を直して\n\n（ここから Deck の知らせ）"));
    assert!(sent[0].contains("サブエージェント `g1`") && !sent[0].contains("続きを進めて"));
    h.reply(&id);
    h.emit(vec![finished(&id, Some(h.last_turn(&id)), None)]);
    h.owned_state(&id, SessionState::Idle, SessionRole::Work);
    h.round();
    assert_eq!(h.sent_to(&id)[1..], ["そのあと文書"]);
}

/// 枠を待つ間に利用者が送った発言は、プールでなく保存先で待ち、知らせと1つになる。
#[tokio::test]
async fn a_message_sent_while_waiting_for_room_is_stored() {
    let (h, failing) = harness_failing_keys();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.set_room(false);
    h.put_off();
    let path = format!("/v2/sessions/{id}/messages");
    // 再送の鍵を保存できなければ、断って行も残さない（#804）。
    failing.store(true, Ordering::SeqCst);
    let refused = h.post(&path, &say("こう直して", "m")).await;
    assert!(!refused.status().is_success());
    failing.store(false, Ordering::SeqCst);
    assert!(h.session_queue(&id).await.is_empty());
    let sent: SendOutcome = read(h.post(&path, &say("こう直して", "m")).await).await;
    assert!(sent.queued);
    assert_eq!(h.session_queue(&id).await, ["こう直して"]);
    h.set_room(true);
    h.round();
    h.round();
    // 伝えることがなければ、発言だけを渡す。
    assert_eq!(h.sent_to(&id), ["こう直して"]);
}

/// 枠を待つ間の発言に添えた画像の印も、保存できたときだけ付く（#804）。
#[tokio::test]
async fn an_image_sent_while_waiting_for_room_is_marked_when_kept() {
    let (h, failing) = harness_failing_keys();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.set_room(false);
    h.put_off();
    let path = format!("/v2/sessions/{id}/messages");
    image_marked_when_kept(&h, &failing, &path).await;
    assert_eq!(h.session_queue(&id).await.len(), 1);
}

/// 知らせの付いた発言の返事を待つ間は、続きを別に頼まない。
#[tokio::test]
async fn a_direct_message_replaces_the_continuation() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        id
    };
    let h = house.open();
    let path = format!("/v2/sessions/{id}/messages");
    let sent: SendOutcome = read(h.post(&path, &say("向きを変える", "m")).await).await;
    assert!(!sent.queued);
    h.round();
    assert_eq!(h.sent_to(&id), ["向きを変える"]);
}

// ---- 裏の作業 ----

/// ターンが終わって裏の作業だけが動いていた作業は、切り替えのあと別の文で知らせる。古いものは起こさない。
#[tokio::test]
async fn work_with_only_background_tasks_is_told_after_the_switch() {
    for (ended_ago, asked) in [(60, true), (2 * 60 * 60, false)] {
        let house = House::new();
        let id = {
            let h = house.open();
            let id = h.start(SessionRole::Work, "w").await.session.id;
            h.see(&id, idle_with(&[command("b1")]));
            h.owned_state(&id, SessionState::Idle, SessionRole::Work);
            h.clock.0.fetch_add(ended_ago, Ordering::SeqCst);
            h.drain();
            h.service.pump_runtime();
            assert_eq!(house.record(), Value::Null, "止めるまで記録しない");
            h.service.shutdown();
            id
        };
        let record = house.record();
        assert_eq!(record["paused"][0]["ask"], asked);
        assert_eq!(record["idle"], json!([id]), "前の版は、続きを頼まない");
        assert_eq!(record["sessions"], json!([]));
        let h = house.open();
        h.round();
        h.round();
        let sent = h.asked(&id);
        assert_eq!(sent.len(), usize::from(asked), "{sent:?}");
        if asked {
            assert!(sent[0].contains("裏で動いていた作業が止まりました"));
            assert!(sent[0].contains("コマンド `b1`：「b1 を流す」"));
        } else {
            let path = format!("/v2/sessions/{id}/messages");
            let _: SendOutcome = read(h.post(&path, &say("どう？", "m")).await).await;
            assert!(h.sent_to(&id)[0].contains("コマンド `b1`"));
        }
    }
}

/// 見送ったときは、裏だけ動いていた作業には何も届かない。一時停止が止めたサブエージェントは、見送っても知らせる。
#[tokio::test]
async fn only_what_was_really_lost_is_told_when_the_switch_is_put_off() {
    let h = harness();
    let quiet = h.start(SessionRole::Work, "q").await.session.id;
    h.see(&quiet, idle_with(&[command("b1")]));
    h.owned_state(&quiet, SessionState::Idle, SessionRole::Work);
    let paused = h.working("p").await;
    let crossed = h.working("c").await;
    h.drain();
    let agents = vec![agent("g1")];
    h.halt(
        PauseStop {
            agents: agents.clone(),
            ..stop(&paused)
        },
        &[command("b2")],
    );
    // ターンは普通に終わり、中断がサブエージェントだけを止めた。
    h.halt(
        PauseStop {
            kind: PauseKind::AgentsOnly,
            agents,
            ..stop(&crossed)
        },
        &[],
    );
    h.put_off();
    assert!(h.sent_to(&quiet).is_empty());
    let told = h.asked(&paused);
    assert!(told[0].contains("止まった裏の作業") && told[0].contains("`g1`"));
    assert!(!told[0].contains("b2"), "{}", told[0]);
    let told = h.asked(&crossed);
    assert!(
        told[0].contains("裏で動いていた作業が止まりました"),
        "{told:?}"
    );
    assert!(!told[0].contains("続きを進めて"));
}

/// 裏の作業の知らせで CLI が自分で始めたターンを止めたときは、返事待ちの作業を先へ進めない文にする。
#[tokio::test]
async fn a_turn_started_by_the_cli_gets_a_careful_text() {
    let h = harness();
    let own = h.working("o").await;
    let both = h.working("b").await;
    h.drain();
    let again = |id: &SessionId| PauseStop {
        own_turn: true,
        ..stop(id)
    };
    h.halt(again(&own), &[]);
    // 発言のターンで止まったあと、裏の知らせで起きて、もう一度止まった。
    h.halt(stop(&both), &[]);
    h.halt(again(&both), &[]);
    h.put_off();
    assert!(h.asked(&own)[0].contains("待っていたなら、何もせずに"));
    let asked = h.asked(&both);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("続きを進めてください"), "{asked:?}");
}

/// 同じ版の中で枠のために閉じた会話の裏の作業は、残っていないと確かめたときだけ「止まった」と書く。
#[tokio::test]
async fn a_closed_process_is_called_stopped_only_when_proven() {
    for proven in [false, true] {
        let h = harness();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[command("b1")]);
        {
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.fake.owned.clear();
            runtime.fake.parked = vec![id.clone()];
            runtime.fake.emptied = proven.then(|| id.clone()).into_iter().collect();
        }
        h.put_off();
        let asked = h.asked(&id);
        assert_eq!(asked[0].contains("止まった裏の作業"), proven, "{asked:?}");
        assert_eq!(asked[0].contains("まだ動いているかも"), !proven);
    }
}

/// 許可の答え待ちで閉じた作業は、続きを頼まず、裏の作業のことを再開の文に添える。
#[tokio::test]
async fn work_waiting_for_an_answer_is_told_with_the_resume() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        let view = PauseView {
            background: vec![command("b1")],
            ..in_turn(&["Bash", "Edit"])
        };
        h.see(&id, view);
        h.runtime
            .push(DeckEvent::AttentionOpened(permission("p1", &id.0)));
        h.owned_state(&id, SessionState::WaitingPermission, SessionRole::Work);
        h.service.shutdown();
        id
    };
    let h = house.open();
    h.round();
    assert!(h.sent_to(&id).is_empty());
    let ask = h.state().await.attention.remove(0);
    let resume = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let done = answer(&h, &ask.id, resume, "a").await;
    assert_eq!(done.status(), StatusCode::OK);
    let sent = h.sent_to(&id);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("途中で止めた操作：Edit 1件"), "{sent:?}");
    assert!(sent[0].contains("コマンド `b1`"));
}

// ---- 見せ方と、まわりの処理 ----

/// 「更新のため一時停止中」は、状態・会話1つ・配信の3か所に出て、続きに返事が来たら消える。
#[tokio::test]
async fn the_pause_is_shown_until_the_answer() {
    let h = harness();
    let id = h.working("w").await;
    let response = h.get("/v2/events").await;
    let mut body = response.into_body();
    h.drain();
    h.halt(stop(&id), &[]);
    let one = |h: &Harness| {
        let app = h.app.clone();
        let path = format!("/v2/sessions/{id}");
        async move {
            let request = Request::get(path).body(Body::empty()).unwrap();
            let one: SessionResponse = read(app.oneshot(request).await.unwrap()).await;
            one.session.paused_for_update
        }
    };
    assert_eq!(h.shown(&id).await.paused_for_update, Some(at(T0)));
    assert_eq!(one(&h).await, Some(at(T0)));
    h.put_off();
    assert_eq!(h.shown(&id).await.paused_for_update, Some(at(T0)));
    h.reply(&id);
    assert_eq!(h.shown(&id).await.paused_for_update, None);
    assert_eq!(one(&h).await, None);

    let mut seen = Vec::new();
    loop {
        let next = tokio::time::timeout(Duration::from_millis(300), chunk(&mut body)).await;
        let Ok(text) = next else { break };
        for part in text.split("\n\n").filter(|part| part.contains("data:")) {
            if let DeckEvent::SessionUpdated(session) = envelope(part).event {
                seen.push(session.paused_for_update);
            }
        }
    }
    assert!(seen.contains(&Some(at(T0))), "{seen:?}");
    assert_eq!(seen.last(), Some(&None));
}

/// #1186：順番を待っている「続きを頼む文」は、利用者が進めたら消える。届いたか分からない発言のあとも、続きを頼まない。
#[tokio::test]
async fn a_message_that_may_have_arrived_ends_the_continuation() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        id
    };
    let h = house.open();
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::DeliveryUnknown);
    let path = format!("/v2/sessions/{id}/messages");
    let refused = h.post(&path, &say("こう直して", "m")).await;
    assert_ne!(refused.status(), StatusCode::OK);
    h.round();
    h.round();
    assert!(h.sent_to(&id).is_empty());
    assert_eq!(house.record(), Value::Null);
}

/// `runtime` のロックが空かないときは、待つ数を0件と答えない。
#[tokio::test]
async fn the_status_says_so_when_it_cannot_count() {
    let h = harness();
    let id = h.working("w").await;
    // 定期の処理が、答えない実行を待ってロックを持ったままになる。
    let stuck = h.runtime.0.lock().unwrap();
    let (service, pumping) = (h.service.clone(), Arc::new(AtomicUsize::new(0)));
    let started = pumping.clone();
    let holder = std::thread::spawn(move || {
        started.store(1, Ordering::SeqCst);
        service.pump_runtime();
    });
    while pumping.load(Ordering::SeqCst) == 0 {
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(100));
    let status = h.service.drain_status().unwrap();
    drop(stuck);
    holder.join().unwrap();
    assert_eq!(status["blocking"], Value::Null);
    assert_eq!(status["busy"], json!([id]));
}

/// bot には、一時停止して続けたことを知らせない（「中断した」も「手すきで止まった」も）。bot の作業は、bot の停止の
/// 対象として渡す。
#[tokio::test]
async fn the_bot_is_not_told_about_a_pause() {
    let house = House::new();
    let id = {
        let h = house.open();
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
        let track = card_of(&h.state().await, 1).track.id.0;
        adopt(&h, &track, "adopt").await;
        let app = mcp_router(h.service.clone());
        let start = json!({ "track": track, "prompt": "実装して" });
        let (failed, text) = tool(&app, "project-p", "start_track_session", start).await;
        assert!(!failed, "{text}");
        let started: Value = serde_json::from_str(&text).unwrap();
        let id = SessionId(started["session"].as_str().unwrap().into());
        h.see(&id, in_turn(&["Bash"]));
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        assert!(h.sent().iter().all(|(session, _)| session == &id));
        id
    };
    let store = || {
        deck_store::SqliteStore::open(deck_store::StoreLocation {
            database: house.0.path().join("deck.sqlite3"),
            backup_dir: house.0.path().join("backups"),
        })
        .unwrap()
    };
    // 起動元の行がない会話でも、続きを頼むときに、bot の仕事を受けたと残す（#1455）。
    let origins = deck_store::BotTable::SessionOrigins;
    store()
        .bot_control_commit(&deck_store::BotControlCommit {
            at: at(T0),
            expected_revision: 0,
            control: None,
            audit: vec![],
            docs: vec![],
            remove: vec![(origins, id.0.clone())],
            boots: vec![],
        })
        .unwrap();
    let h = house.open();
    h.round();
    h.round();
    let row = store().bot_doc(origins, &id.0).unwrap().unwrap();
    assert!(row.contains(r#""bot_work":true"#), "{row}");
    assert_eq!(h.asked(&id).len(), 1);
    assert_eq!(h.sent().len(), 1, "{:?}", h.sent());
    assert_eq!(
        h.runtime.0.lock().unwrap().bot_work,
        std::slice::from_ref(&id)
    );
    h.reply(&id);
    h.round();
    assert_eq!(h.sent().len(), 1);
}

/// 枠を待つ間にもう一度切り替えても、次の版が起動してすぐ落ちても、続きは残る。
#[tokio::test]
async fn a_continuation_survives_versions_that_never_ask() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        id
    };
    {
        let h = house.open();
        h.set_room(false);
        h.round();
        assert!(h.asked(&id).is_empty());
        h.service.shutdown();
    }
    drop(house.open());
    let h = house.open();
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 起こした起動から今まで（A→B→A の戻しも）の、どれかに残りがあり得るなら、「止まった」と書かない。
#[tokio::test]
async fn every_boot_since_the_launch_must_be_empty() {
    let house = House::new();
    let id = {
        let h = house.open_on(&host("boot-1", ExecMode::Ready, "deck-a.service", 10));
        let id = h.working("w").await;
        h.halt(stop(&id), &[command("b1")]);
        id
    };
    let second = host("boot-1", ExecMode::Ready, "deck-b.service", 20);
    drop(house.open_on(&second));
    let third = host("boot-1", ExecMode::Ready, "deck-a.service", 30);
    third.show(
        ProcessState::Ended,
        &root("deck-b.service", 20),
        TreeState::Gone,
    );
    let h = house.open_on(&third);
    h.round();
    let asked = h.asked(&id);
    assert!(
        asked[0].contains("まだ動いているかもしれません"),
        "{asked:?}"
    );
}

/// 別の端末で動かす作業は、手元の `ssh` が終わっても、向こうの裏の作業が止まったとは言えない。
#[tokio::test]
async fn background_work_on_another_machine_is_never_called_stopped() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let id = h.working("w").await;
    let mut away = h.shown(&id).await;
    away.host = HostId("macbook".into());
    h.emit(vec![DeckEvent::SessionUpdated(away.clone())]);
    h.drain();
    let halted = PauseStop {
        agents: vec![agent("g1")],
        ..stop(&id)
    };
    h.see(&id, idle_with(&[command("b1")]));
    away.state = SessionState::Interrupted;
    {
        let mut runtime = h.runtime.0.lock().unwrap();
        runtime.fake.pending_stops = vec![halted];
        runtime.pending.push_back(DeckEvent::SessionUpdated(away));
    }
    h.service.pump_runtime();
    {
        let mut runtime = h.runtime.0.lock().unwrap();
        runtime.fake.owned.clear();
        runtime.fake.parked = vec![id.clone()];
        runtime.fake.emptied = vec![id.clone()];
    }
    h.put_off();
    let asked = h.asked(&id);
    let (stopped, unknown) = asked[0].split_once("止まったか確かめられない").unwrap();
    assert!(stopped.contains("`g1`") && !stopped.contains("`b1`"));
    assert!(unknown.contains("`b1`"));
}

/// 枠待ちの会話のために、一時停止した作業のプロセスがすぐ閉じられても、枠が空いたら続きを頼む。
#[tokio::test]
async fn work_parked_for_another_conversation_right_after_the_pause_continues() {
    let limits = PoolLimits {
        max_live_processes: Some(1),
        idle_stop_secs: None,
    };
    let h = harness_with_limits(
        MemoryStore::default(),
        None,
        true,
        Some(limits),
        Devices::none(),
        GhAccounts::default(),
        DefaultModels::default(),
    );
    h.service.poll_works().unwrap();
    let id = h.working("w").await;
    let next = h.start(SessionRole::Work, "n").await.session.id;
    assert_eq!(h.shown(&next).await.state, SessionState::Queued);
    h.drain();
    h.halt(stop(&id), &[]);
    h.clock.0.fetch_add(5, Ordering::SeqCst);
    h.service.pump_runtime();
    let closed = |h: &Harness| {
        let calls = h.runtime.calls();
        calls.contains(&RuntimeCall::Close(id.clone()))
    };
    assert!(closed(&h), "枠を譲る");
    h.see(&next, in_turn(&[]));
    h.owned_state(&next, SessionState::Working, SessionRole::Work);
    h.put_off();
    assert!(h.asked(&id).is_empty(), "枠がない");
    h.see(&next, idle_with(&[]));
    h.owned_state(&next, SessionState::Idle, SessionRole::Work);
    h.clock.0.fetch_add(5, Ordering::SeqCst);
    h.round();
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 前の起動の裏の作業を確かめられないまま、今の起動のプロセスが空で終わっても、前の分まで「止まった」とは書かない。
#[tokio::test]
async fn an_empty_process_proves_nothing_about_an_earlier_boot() {
    let house = House::new();
    let id = {
        let h = house.open_on(&host("boot-1", ExecMode::Ready, "deck-a.service", 10));
        let id = h.working("w").await;
        h.halt(stop(&id), &[command("b1")]);
        id
    };
    {
        let h = house.open_on(&host("boot-1", ExecMode::Ready, "deck-b.service", 20));
        h.round();
        assert_eq!(h.asked(&id).len(), 1);
        h.see(&id, idle_with(&[command("b2")]));
        h.halt(stop(&id), &[command("b2")]);
        h.runtime.0.lock().unwrap().fake.emptied = vec![id.clone()];
        h.service.shutdown();
    }
    let lost = |id: &str| {
        let record = house.record();
        let tasks = record["paused"][0]["background"]
            .as_array()
            .unwrap()
            .clone();
        let task = tasks.iter().find(|t| t["id"] == id).unwrap().clone();
        task["lost"].as_str().unwrap().to_string()
    };
    assert_eq!(
        (lost("b1"), lost("b2")),
        ("unknown".into(), "stopped".into())
    );
}

/// 返事の前に、停止の強制の中断（画面の「止める」を通らない）で止められた続きは、もう頼まない。
#[tokio::test]
async fn a_continuation_cut_by_a_forced_stop_is_not_asked_again() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.put_off();
    let stopped = PauseView {
        stopped_by_other: true,
        ..idle_with(&[])
    };
    h.see(&id, stopped);
    let turn = h.last_turn(&id);
    h.emit(vec![finished(&id, Some(turn), Some("interrupted"))]);
    h.owned_state(&id, SessionState::Interrupted, SessionRole::Work);
    h.round();
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
    assert_eq!(h.shown(&id).await.paused_for_update, None);
}

/// 続きを頼まない記録だけの会話に、枠がないとき発言しても、知らせと1つになって届き、返事で記録が外れる。
#[tokio::test]
async fn a_note_waiting_for_room_is_delivered_once() {
    let house = House::new();
    let h = house.open();
    let id = h.working("w").await;
    h.drain();
    let stopped = PauseStop {
        stopped_by_other: true,
        tools: vec!["Edit".into()],
        ..stop(&id)
    };
    h.halt(stopped, &[]);
    h.set_room(false);
    h.put_off();
    let path = format!("/v2/sessions/{id}/messages");
    let sent: SendOutcome = read(h.post(&path, &say("再開して", "m")).await).await;
    assert!(sent.queued);
    h.round();
    assert!(h.sent_to(&id).is_empty());
    h.set_room(true);
    h.round();
    assert_eq!(h.sent_to(&id).len(), 1);
    assert!(h.sent_to(&id)[0].contains("Edit 1件"));
    h.reply(&id);
    assert_eq!(house.record(), Value::Null);
}

/// 続きの頼みを待つ会話 `id` と、置き忘れの開発サーバーを残して枠を持つ会話。
async fn continuation_behind_a_server() -> (Harness, SessionId, SessionId) {
    let limits = PoolLimits {
        max_live_processes: Some(1),
        idle_stop_secs: None,
    };
    let h = harness_with_limits(
        MemoryStore::default(),
        None,
        true,
        Some(limits),
        Devices::none(),
        GhAccounts::default(),
        DefaultModels::default(),
    );
    h.service.poll_works().unwrap();
    let id = h.working("w").await;
    let server = h.start(SessionRole::Work, "s").await.session.id;
    h.drain();
    h.halt(stop(&id), &[]);
    h.clock.0.fetch_add(5, Ordering::SeqCst);
    h.service.pump_runtime();
    // 枠を譲られた会話は、開発サーバーを残してターンを終える。
    h.runtime.0.lock().unwrap().background = vec![server.clone()];
    h.see(&server, idle_with(&[command("dev")]));
    h.owned_state(&server, SessionState::Idle, SessionRole::Work);
    (h, id, server)
}

/// 枠が置き忘れの裏の作業で埋まっていても、しばらく待ったら空けて、続きを頼む。
#[tokio::test]
async fn a_leftover_background_task_does_not_block_continuations_forever() {
    let (h, id, server) = continuation_behind_a_server().await;
    h.put_off();
    h.advance(29 * 60);
    h.round();
    assert!(h.asked(&id).is_empty(), "まだ使っているかもしれない");
    // bot の停止中は、止めても起こせないので止めない。
    pause_bot(&h);
    h.advance(10 * 60);
    assert!(h.asked(&id).is_empty());
    let closed = RuntimeCall::Close(server.clone());
    assert!(!h.runtime.calls().contains(&closed));
    // 停止していた時間は、枠を待った長さに数えない（#1722）。
    resume_bot(&h);
    h.advance(60);
    h.round();
    assert!(!h.runtime.calls().contains(&closed), "停止中も数えた");
    h.advance(5 * 60);
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
    assert!(h.runtime.calls().contains(&closed));
}

/// 切り替えの準備の間は、枠を待った長さに数えない。見送ったあと、また5分待ってから裏の作業を止める（#1550）。
#[tokio::test]
async fn the_wait_for_room_starts_over_after_a_put_off_switch() {
    let (h, id, server) = continuation_behind_a_server().await;
    h.put_off();
    h.advance(4 * 60);
    h.round();
    // 裏の作業が置き忘れに見える長さまで、準備を続ける。
    for _ in 0..4 {
        h.drain();
        h.round();
        h.advance(9 * 60);
    }
    h.put_off();
    let closed = RuntimeCall::Close(server);
    assert!(!h.runtime.calls().contains(&closed), "準備の間も数えた");
    h.advance(5 * 60);
    h.round();
    assert!(h.runtime.calls().contains(&closed));
    assert_eq!(h.asked(&id).len(), 1);
}

/// 裏のサブエージェントだけが動く会話（「作業中」に見える）は、続きを進める文でなく、失ったことの知らせを受ける。
#[tokio::test]
async fn work_with_only_background_agents_is_not_told_to_go_on() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.start(SessionRole::Work, "w").await.session.id;
        h.see(&id, idle_with(&[agent("g1")]));
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        h.runtime.0.lock().unwrap().fake.emptied = vec![id.clone()];
        h.service.shutdown();
        id
    };
    let record = house.record();
    assert_eq!(
        (&record["idle"], &record["sessions"]),
        (&json!([id]), &json!([]))
    );
    assert_eq!(record["paused"][0]["background"][0]["lost"], "stopped");
    let h = house.open();
    h.round();
    assert!(h.asked(&id)[0].contains("裏で動いていた作業が止まりました"));
}

/// 後の版が足した値で1件読めなくても、ほかの記録は使う。
#[tokio::test]
async fn an_unreadable_entry_does_not_hide_the_others() {
    let house = House::new();
    let (lost, kept);
    {
        let h = house.open();
        (lost, kept) = (h.working("a").await, h.working("b").await);
        h.drain();
        h.halt(stop(&lost), &[]);
        h.halt(stop(&kept), &[]);
        h.service.shutdown();
    }
    let mut record = house.record();
    record["paused"][0]["kind"] = json!("later");
    let path = house.0.path().join("coordinators/interrupted.json");
    std::fs::write(path, record.to_string()).unwrap();
    let h = house.open();
    h.round();
    assert_eq!(h.asked(&kept).len(), 1);
}

/// 知らせを添えた発言がプールの順番待ちに入ったら、ターンの ID がなくても、最初の返事で記録を外す。待っている間に
/// 版を切り替えたら、保存先に移した発言が知らせを持つので、記録は外す。
#[tokio::test]
async fn a_noted_message_in_the_pool_keeps_one_note() {
    for switched in [false, true] {
        let house = House::new();
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        let stopped = PauseStop {
            tools: vec!["Edit".into()],
            ..stop(&id)
        };
        h.halt(stopped, &[]);
        h.runtime.0.lock().unwrap().queued_sends = true;
        h.service.stop_drain().unwrap();
        let path = format!("/v2/sessions/{id}/messages");
        let _: SendOutcome = read(h.post(&path, &say("再開して", "m")).await).await;
        let text = h.sent_to(&id).remove(0);
        assert!(text.starts_with("再開して") && text.contains("Edit 1件"));
        if !switched {
            h.reply(&id);
            assert_eq!(house.record(), Value::Null);
            continue;
        }
        h.runtime.0.lock().unwrap().fake.waiting = vec![WaitingMessages {
            session: id.clone(),
            messages: vec![(text.clone(), Vec::new())],
        }];
        h.see(&id, idle_with(&[]));
        h.service.shutdown();
        drop(h);
        let h = house.open();
        h.round();
        h.round();
        assert_eq!(h.sent_to(&id), [text]);
    }
}

/// 起こした直後にプロセスが終わっても、1回で諦めずに頼み直す。
#[tokio::test]
async fn a_process_that_ends_before_the_send_is_tried_again() {
    let h = harness();
    let id = h.working("w").await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.runtime.0.lock().unwrap().fail_send = Some(AgentError::Exited { code: Some(1) });
    h.put_off();
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 一時停止したあとに停止の強制の中断が届いた作業は、版を切り替えても起こさない。
#[tokio::test]
async fn a_pause_followed_by_a_forced_stop_is_not_continued() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        let stopped = PauseView {
            stopped_by_other: true,
            ..idle_with(&[])
        };
        h.see(&id, stopped);
        h.service.shutdown();
        id
    };
    assert_eq!(house.record()["paused"], Value::Null);
    let h = house.open();
    h.round();
    assert!(h.asked(&id).is_empty());
}

// ---- 失敗が続いた Track（#1052） ----

/// bot が始めて、ターンの途中の作業。
async fn bot_work(h: &Harness) -> SessionId {
    let app = crate::dot::set_up_dot(h, "bot-work").await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = json!({ "track": track, "prompt": "実装して" });
    let started = crate::dot::written(&app, "start_track_session", start).await;
    let id = SessionId(started["session"].as_str().unwrap().into());
    h.see(&id, in_turn(&["Bash"]));
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    id
}

fn failed_turn(id: &SessionId, turn: Option<TurnId>, stop_reason: &str) -> DeckEvent {
    let DeckEvent::TurnFinished(turn) = finished(id, turn, Some(stop_reason)) else {
        unreachable!()
    };
    DeckEvent::TurnFinished(TurnFinished {
        is_error: true,
        ..turn
    })
}

impl House {
    fn failures(&self) -> u64 {
        let Ok(text) = std::fs::read_to_string(self.0.path().join("track-attempts.json")) else {
            return 0;
        };
        let file: Value = serde_json::from_str(&text).unwrap();
        let tracks = file["tracks"].as_object().unwrap();
        tracks.values().map(|t| t["count"].as_u64().unwrap()).sum()
    }
}

/// 頼んだ続きが失敗したら、終わりの知らせと、続きをあきらめたことを、合わせて1回と数える。枠切れなら数えない。
#[tokio::test]
async fn a_failed_continuation_is_counted_once() {
    for limited in [false, true] {
        let house = House::new();
        let h = house.open();
        let id = bot_work(&h).await;
        h.drain();
        h.halt(stop(&id), &[]);
        h.put_off();
        assert_eq!(h.asked(&id).len(), 1);
        let turn = h.last_turn(&id);
        if limited {
            let seen = LimitSeen {
                session: id.clone(),
                host: HostId("h".into()),
                model: None,
                turn: Some(turn.clone()),
                signal: LimitSignal::Hit(RateLimit {
                    kind: RateLimitKind::Session,
                    until: None,
                    source: RateLimitSource::Event,
                    overage: false,
                }),
            };
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.fake.pending_limits.push(seen);
        }
        // 1回の落ち方で、待っていた発言の終わりも一緒に届く。
        h.emit(vec![
            failed_turn(&id, Some(turn), "error_during_execution"),
            failed_turn(&id, Some(TurnId("waiting".into())), "process_exited"),
        ]);
        h.round();
        assert_eq!(house.failures(), u64::from(!limited));
        assert_eq!(house.record(), Value::Null);
    }
}

/// 続きの返事の前にプロセスが終わるうちは頼み直し、あきらめたときに1回と数える。
#[tokio::test]
async fn a_continuation_that_keeps_dying_is_counted_once() {
    let house = House::new();
    let h = house.open();
    let id = bot_work(&h).await;
    h.drain();
    h.halt(stop(&id), &[]);
    h.put_off();
    for times in 1..=3 {
        assert_eq!(h.asked(&id).len(), times);
        h.runtime.0.lock().unwrap().fake.owned.retain(|s| s != &id);
        let mut gone = h.shown(&id).await;
        gone.state = SessionState::Failed;
        gone.cwd = Some("/tmp".into());
        let turn = Some(h.last_turn(&id));
        h.emit(vec![
            failed_turn(&id, turn, "process_exited"),
            DeckEvent::SessionUpdated(gone),
        ]);
        assert_eq!(house.failures(), u64::from(times == 3), "{times}回目");
        h.round();
    }
}

/// 失敗が続いて止めている Track の作業には、切り替えのあとも、利用者が再開するまで続きを頼まない。
#[tokio::test]
async fn a_stopped_track_is_not_continued_until_the_user_resumes_it() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = bot_work(&h).await;
        for _ in 0..3 {
            h.emit(vec![failed_turn(&id, None, "error_during_execution")]);
        }
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        id
    };
    let h = house.open();
    h.round();
    h.round();
    assert!(h.asked(&id).is_empty(), "{:?}", h.asked(&id));
    assert_eq!(house.record()["paused"].as_array().unwrap().len(), 1);
    h.service.start_ready_tracks().unwrap();
    let asks = h.state().await.attention;
    let ask = asks.iter().find(|a| a.id.0.starts_with("track-attempts:"));
    let resume = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let answered = answer(&h, &ask.unwrap().id, resume, "resume").await;
    assert_eq!(answered.status(), StatusCode::OK);
    h.service.start_ready_tracks().unwrap();
    h.round();
    assert_eq!(h.asked(&id).len(), 1);
}

/// 利用者が画面から始めた、Issue #1 の作業。
async fn by_hand(h: &Harness, k: &str) -> SessionId {
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(1)),
        ..start_request(SessionRole::Work, k)
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    started.session.id
}

/// 止めている間に採用を外したら、切り替えのあとも、見送ったときも、続きを頼まない（#1709）。止まったターンの間に取り消して
/// いたものも同じ（#2162）。採用していないまま利用者が進めていた作業と、取り消したあとの頼みで進めていた作業には、頼む。
#[tokio::test]
async fn work_withdrawn_while_paused_is_not_continued() {
    for (case, continued) in [
        ("止めている間に Idea へ戻す", 0),
        ("止めている間に見送る", 0),
        ("切り替えてから Idea へ戻す", 0),
        ("採用していない作業", 1),
        ("止める前に Idea へ戻す", 0),
        ("止める前に見送る", 0),
        ("Idea へ戻したあとに利用者が頼む", 1),
    ] {
        let house = House::new();
        let mut h = house.open();
        h.service.poll_works().unwrap();
        let track = card_of(&h.state().await, 1).track.id;
        if case != "採用していない作業" {
            adopt(&h, &track.0, "adopt").await;
        }
        let id = by_hand(&h, "w").await;
        h.see(&id, in_turn(&["Bash"]));
        h.owned_state(&id, SessionState::Working, SessionRole::Work);
        h.emit(vec![prompt(&id, 1, h.clock.now())]);
        let before = case.starts_with("止める前に") || case.ends_with("利用者が頼む");
        if before {
            h.advance(5);
            move_to(&h, &track, Column::Idea, "back").await;
        }
        if case.ends_with("利用者が頼む") {
            h.advance(5);
            h.emit(vec![prompt(&id, 2, h.clock.now())]);
        }
        if case == "止める前に見送る" {
            crate::withdrawn::decline(&h, &track).await;
        }
        if case != "切り替えてから Idea へ戻す" {
            h.advance(5);
        }
        h.drain();
        let stopped = PauseStop {
            at: h.clock.now(),
            ..stop(&id)
        };
        h.halt(stopped, &[]);
        if case == "切り替えてから Idea へ戻す" {
            h.service.shutdown();
            drop(h);
            // 開き直すと、試験の時計は始めに戻る。
            h = house.open();
        }
        if continued == 0 && !before {
            move_to(&h, &track, Column::Idea, "back").await;
        }
        if case == "止めている間に見送る" {
            crate::withdrawn::decline(&h, &track).await;
        }
        h.put_off();
        h.round();
        assert_eq!(h.asked(&id).len(), continued, "{case}: {:?}", h.asked(&id));
        let waits = h.shown(&id).await.paused_for_update.is_some();
        assert_eq!(waits, continued == 1, "{case}: 返事を待つ印");
        // 利用者が送れば、ふつうに届く。
        let path = format!("/v2/sessions/{id}/messages");
        let _: SendOutcome = read(h.post(&path, &say("再開して", "m")).await).await;
        assert!(
            h.sent_to(&id)
                .iter()
                .any(|text| text.starts_with("再開して")),
            "{case}"
        );
    }
}

/// 会話に届いた頼み。
fn prompt(id: &SessionId, seq: u32, at: Timestamp) -> DeckEvent {
    DeckEvent::MessageAppended(ConversationMessage {
        role: MessageRole::User,
        at,
        ..message(&id.0, seq, vec![text_block("進めて")])
    })
}

/// 画面から始めた作業にも、止めている間は続きを頼まない。画面から新しく始めたら、待っていた会話の続きは頼まない
/// （2つの会話が、同じ作業を同時に進めないように）。
#[tokio::test]
async fn starting_from_the_screen_replaces_a_held_continuation() {
    let house = House::new();
    let h = house.open();
    let id = by_hand(&h, "w").await;
    h.see(&id, in_turn(&["Bash"]));
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    for _ in 0..3 {
        h.emit(vec![failed_turn(&id, None, "error_during_execution")]);
    }
    assert_eq!(house.failures(), 3);
    h.drain();
    h.halt(stop(&id), &[]);
    h.put_off();
    h.round();
    assert!(h.asked(&id).is_empty(), "{:?}", h.asked(&id));
    by_hand(&h, "again").await;
    assert_eq!(house.failures(), 0);
    h.round();
    h.round();
    assert!(h.asked(&id).is_empty(), "{:?}", h.asked(&id));
    assert_eq!(h.shown(&id).await.paused_for_update, None);
}

/// 利用者が終わらせた会話は、プロセスが消えないまま版を切り替えても、次の版が続きを頼まない。終わらせていない
/// 会話は、今までどおり再開できる形で残る。
#[tokio::test]
async fn a_closed_chat_whose_process_remains_is_not_continued_by_the_next_version() {
    for closed in [true, false] {
        let limits = PoolLimits {
            max_live_processes: Some(2),
            idle_stop_secs: None,
        };
        let h = harness_with_limits(
            MemoryStore::default(),
            None,
            true,
            Some(limits),
            Devices::none(),
            GhAccounts::default(),
            DefaultModels::default(),
        );
        h.service.poll_works().unwrap();
        let id = h.working("w").await;
        h.runtime.0.lock().unwrap().stuck = vec![id.clone()];
        h.drain();
        if closed {
            // 閉じている間に、切り替えの準備の一時停止で止まる。
            h.runtime.0.lock().unwrap().stops_on_close = vec![stop(&id)];
            let path = format!("/v2/sessions/{id}/close");
            let closing = h.post(&path, &serde_json::json!({})).await;
            error(closing, ApiErrorKind::Conflict).await;
        }
        h.service.shutdown();
        let sessions = h.state().await.sessions;
        let left = sessions.iter().find(|s| s.id == id).unwrap().state;
        let expected = match closed {
            true => SessionState::Done,
            false => SessionState::Unknown,
        };
        assert_eq!(left, expected);
    }
}

/// 終わらせたのにプロセスが消えない会話が、あとで消えたときに止まった知らせを出しても、起きない。
#[tokio::test]
async fn a_late_pause_does_not_wake_a_closed_chat() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.runtime.0.lock().unwrap().stuck = vec![id.clone()];
        h.drain();
        let path = format!("/v2/sessions/{id}/close");
        let closing = h.post(&path, &json!({})).await;
        error(closing, ApiErrorKind::Conflict).await;
        // 消えた。`settle_kills` は、終わりと一緒に「サブエージェントだけ止めた」を出す。
        {
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.stuck.clear();
            runtime.fake.views.remove(&id);
            runtime.fake.owned.clear();
            runtime.fake.pending_stops.push(PauseStop {
                kind: PauseKind::AgentsOnly,
                agents: vec![agent("a1")],
                ..stop(&id)
            });
        }
        h.owned_state(&id, SessionState::Done, SessionRole::Work);
        assert_eq!(h.shown(&id).await.state, SessionState::Done);
        assert_eq!(house.record(), Value::Null);
        h.service.shutdown();
        id
    };
    let h = house.open();
    for _ in 0..3 {
        h.round();
    }
    assert!(h.asked(&id).is_empty());
}

/// 終わらせようとしてプロセスが消えなかった会話も、起こし直したあとに止まれば、次の版が続きを頼む。
#[tokio::test]
async fn a_chat_revived_after_a_failed_close_is_continued_again() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.start(SessionRole::Work, "w").await.session.id;
        h.owned_state(&id, SessionState::Idle, SessionRole::Work);
        h.service.shutdown();
        id
    };
    let h = house.open();
    assert_eq!(h.shown(&id).await.state, SessionState::Unknown);
    h.runtime.0.lock().unwrap().stuck = vec![id.clone()];
    let path = format!("/v2/sessions/{id}/close");
    let closing = h.post(&path, &json!({})).await;
    error(closing, ApiErrorKind::Conflict).await;
    h.runtime.0.lock().unwrap().stuck.clear();
    let path = format!("/v2/sessions/{id}/messages");
    let _: SendOutcome = read(h.post(&path, &say("続けて", "m1")).await).await;
    h.owned_state(&id, SessionState::Working, SessionRole::Work);
    h.drain();
    h.halt(stop(&id), &[]);
    assert_eq!(house.record()["paused"][0]["session"], json!(id));
}

// ---- 前の実行のもののまま残った会話を閉じる（#1202） ----

/// 閉じると終わった扱いになり、続きも頼まない。開き直しても、終わったまま。渡していない利用者の発言があれば、わけを返して
/// 断り、続きの頼みも残す。
#[tokio::test]
async fn closing_a_chat_left_by_the_previous_run_ends_it() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        let sent = h.service.send_message(&id, say("あとで", "m1"), true);
        assert!(sent.unwrap().queued);
        h.service.shutdown();
        id
    };
    let paused = house.record();
    assert_eq!(paused["paused"][0]["session"], json!(id));

    let h = house.open();
    let path = format!("/v2/sessions/{id}/close");
    let refused = error(h.post(&path, &json!({})).await, ApiErrorKind::Conflict).await;
    assert!(refused.message.contains("順番待ち"), "{}", refused.message);
    assert_eq!(h.shown(&id).await.state, SessionState::Unknown);
    assert_eq!(house.record(), paused, "断ったのに、続きの頼みを外した");

    let waiting = h.queue(&queue_paths::session(&id)).await.messages;
    let cancel = queue_paths::message(&waiting[0].id);
    read::<QueuedMessage>(h.delete(&cancel).await).await;
    let closed: SessionResponse = read(h.post(&path, &json!({})).await).await;
    assert_eq!(closed.session.state, SessionState::Done);
    assert_eq!(house.record(), Value::Null);
    // もう一度閉じても同じ。
    let again: SessionResponse = read(h.post(&path, &json!({})).await).await;
    assert_eq!(again.session.state, SessionState::Done);
    h.round();
    h.service.shutdown();

    let h = house.open();
    h.round();
    assert_eq!(h.shown(&id).await.state, SessionState::Done);
    assert!(h.asked(&id).is_empty() && h.launched().is_empty());
}

/// 続きを頼むために起こした `claude` が自分で終わり、また「不明」に戻った会話も、1回で閉じられる。本物の
/// [`deck_agent::ProcessPool`] で動かす。
#[tokio::test]
async fn a_chat_whose_revived_process_died_is_closed_at_once() {
    let house = House::new();
    let id = {
        let h = house.open();
        let id = h.working("w").await;
        h.drain();
        h.halt(stop(&id), &[]);
        h.service.shutdown();
        id
    };
    let folder = tempfile::tempdir().unwrap();
    let mut store = house.store();
    let sessions = store.state().unwrap().sessions;
    let mut left = sessions.into_iter().find(|s| s.id == id).unwrap();
    left.cwd = Some(folder.path().display().to_string());
    let left = vec![DeckEvent::SessionUpdated(left)];
    store.commit(at(T0), left).unwrap();
    let host = || HostId("deck-server".into());
    // 起きると、続きの文を読んですぐに終わる。
    let program = folder.path().join("claude");
    let script = "#!/bin/sh\nwhile read -r line; do\n  case \"$line\" in *'\"type\":\"user\"'*) echo x >> died; exit 1;; esac\ndone\n";
    std::fs::write(&program, script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&program, mode).unwrap();
    let launcher = deck_agent::ProcessCliLauncher::default().with_program(&program);
    let runtime = deck_agent::ClaudeRuntime::new(launcher, host());
    let pool = deck_agent::ProcessPool::new(runtime, Default::default(), host());
    let h = harness_kept_on(store, house.0.path().to_path_buf(), Box::new(pool));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let died = folder.path().join("died");
    while !died.exists() || h.shown(&id).await.state != SessionState::Unknown {
        assert!(std::time::Instant::now() < deadline, "起きて終わらない");
        h.round();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let closed = h.service.close_session(&id).unwrap();
    assert_eq!(closed.session.state, SessionState::Done);
    h.round();
    assert_eq!(h.shown(&id).await.state, SessionState::Done);
}

/// bot が始めた作業を、止まったことを bot に知らせる前に閉じたら、「頼めば再開する」と知らせない。渡すのを待つ bot の発言
/// があっても閉じられ、発言は片付く。統括 bot の今の会話は、Deck が再開するので断る。
#[tokio::test]
async fn a_bot_is_not_told_to_resume_work_that_was_closed() {
    for closes in [false, true] {
        let house = House::new();
        let (id, dot) = {
            let h = house.open();
            let create = CreateCoordinatorRequest {
                project: ProjectId("p".into()),
            };
            let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
            set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
            adopt(&h, &track_id(&h, 1).await, "adopt").await;
            let messages = "/v2/coordinators/project-p/messages";
            let dot = h.say(messages, "相談", "w1").await.session;
            h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
            let app = mcp_router(h.service.clone());
            let started = ask_start(&h, &app, 1, "opus").await;
            let id = SessionId(started["session"].as_str().unwrap().into());
            h.owned_state(&id, SessionState::Idle, SessionRole::Work);
            h.service.shutdown();
            (id, dot)
        };
        assert_eq!(house.record()["idle"], json!([id]));

        let h = house.open();
        let refused = h.service.close_session(&dot).unwrap_err();
        assert!(refused.message.contains("再開する"), "{}", refused.message);
        assert_eq!(h.shown(&dot).await.state, SessionState::Unknown);
        if closes {
            let store = &mut house.store();
            put(store, &id, MessageQueue::Bot, "b");
            let closed = h.service.close_session(&id).unwrap();
            assert_eq!(closed.session.state, SessionState::Done);
            assert_eq!(house.record(), Value::Null);
        }
        for _ in 0..3 {
            h.round();
        }
        let resumes = "同じ会話を再開します";
        assert_eq!(told(&h, resumes), usize::from(!closes));
        if closes {
            let handling = h.handling(&id).await.unwrap();
            assert!(handling.reason.contains("閉じた"), "{}", handling.reason);
            assert!(h.session_queue(&id).await.is_empty());
        }
    }
}
