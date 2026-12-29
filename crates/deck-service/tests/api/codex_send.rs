//! 利用者と bot の発言を、動いている Codex へ渡す（#90）。本物の [`deck_agent::ProcessPool`] と偽の app-server で動かす。

use std::time::{Duration, Instant};

use deck_store::{ExecutorGuard, MessageQueue, StoreWrite};
use serde_json::{Value, json};

use crate::attachments::{upload, with_images};
use crate::attention_stale::move_to;
use crate::bot_control::pause;
use crate::codex_start::codex_support::World;
use crate::codex_start::{Deck, Disk, idle_codex, on_codex};
use crate::common::*;
use crate::dot::set_up_dot;
use crate::limit_update::CI_FAILED;
use crate::project_registry::removal::register;
use crate::send_queue::marks::put;
use crate::start_queue::wait_after_done;
use crate::ui_pick::{pick_in_deck, to_track};

type Rows = Vec<(String, Option<String>)>;

fn row(text: &str, state: Option<&str>) -> (String, Option<String>) {
    (text.into(), state.map(Into::into))
}

impl World {
    /// `turn/start` で渡った本文。
    pub(crate) fn turns(&self) -> Vec<String> {
        let frames = self.sent();
        let turns = frames.iter().filter(|f| f["method"] == "turn/start");
        turns
            .map(|f| f["params"]["input"][0]["text"].as_str().unwrap().into())
            .collect()
    }

    /// 最後の `method` に答える。
    fn answer(&self, method: &str, mut body: Value) {
        let frames = self.sent();
        let asked = frames.iter().rfind(|f| f["method"] == method).unwrap();
        body["id"] = asked["id"].clone();
        self.push_json(body);
    }

    fn accept(&self, turn: &str) {
        self.answer(
            "turn/start",
            json!({ "result": { "turn": { "id": turn } } }),
        );
        self.note("turn/started", json!({ "id": turn }));
    }

    fn note(&self, method: &str, turn: Value) {
        let params = json!({ "threadId": "th1", "turn": turn });
        self.push_json(json!({ "method": method, "params": params }));
    }

    /// `n` 番目に始めたターンを終える。
    fn finish(&self, n: usize) {
        let turn = json!({ "id": format!("tu{n}"), "status": "completed" });
        self.note("turn/completed", turn);
    }

    fn silent(&self, silent: bool) {
        self.script.lock().unwrap().silent_start = silent;
    }

    /// 止めておいた準備を進める。
    fn prepare(&self) {
        self.answer(
            "initialize",
            json!({ "result": { "userAgent": "codex/0.177.4" } }),
        );
    }
}

impl Deck {
    fn say(&self, id: &SessionId, text: &str) -> Result<SendOutcome, ApiError> {
        self.h.service.send_message(id, say(text, text), true)
    }

    async fn bot_says(&self, app: &Router, id: &SessionId, text: &str) -> (bool, String) {
        let arguments = json!({ "session": id.0, "text": text });
        tool(app, "project-p", "send_to_session", arguments).await
    }

    /// GitHub の、作業 #1 の PR の head と CI を変えて、マージキューの回を1回回す。
    fn show_ci(&self, head: &str, ci: CiState) {
        self.h.works.lock().unwrap().works[0].pr = Some(PrRef {
            head_sha: Some(head.into()),
            ci: Some(ci),
            ..pr(PrState::Draft)
        });
        self.h.service.poll_works().unwrap();
        self.h.service.advance_merge_queue().unwrap();
    }

    /// 「bot の仕事を受けた」と、停止ポートに残っているか。
    fn took_bot_work(&self) -> bool {
        self.port.unproven().iter().any(|run| run.bot_work)
    }

    /// 定期の取り出しだけで、`done` になるまで待つ（10秒ごとの整理は動かさない）。
    pub(crate) fn wait(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what} にならない");
            self.h.service.pump_runtime();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 時間がたっても、何も起きないことを確かめる前に回す。
    pub(crate) fn idle_for_minutes(&self) {
        for _ in 0..4 {
            self.h.advance(60);
            self.h.service.pump_runtime();
        }
        self.world().read_all();
        self.h.service.pump_runtime();
    }

    pub(crate) fn rows(&self, id: &SessionId) -> Rows {
        let rows = self.h.service.session_queue(id).unwrap().messages;
        rows.into_iter().map(|row| (row.text, row.state)).collect()
    }

    fn wait_rows(&self, id: &SessionId, rows: &[(String, Option<String>)]) {
        self.wait(&format!("{rows:?}"), || self.rows(id) == rows);
    }

    fn wait_turns(&self, texts: &[&str]) {
        let world = self.world();
        // 偽の相手が応答と開始を流し終えるまで待つ。先に終わりを流すと、順が入れ替わる。
        let reacted = || world.reacted.load(Ordering::SeqCst) == world.total_frames();
        self.wait(&format!("{texts:?}"), || {
            world.turns() == texts && reacted()
        });
    }

    fn first_row(&self, id: &SessionId) -> QueuedMessage {
        let mut list = self.h.service.session_queue(id).unwrap().messages;
        list.remove(0)
    }

    /// 会話に出た、利用者の発言。
    async fn said(&self, id: &SessionId) -> Vec<String> {
        let path = format!("/v2/sessions/{id}/messages?limit=50");
        let page: MessagePage = read(self.h.get(&path).await).await;
        let mine = page.messages.into_iter();
        let mine = mine.filter(|message| message.role == MessageRole::User);
        mine.flat_map(|message| message.blocks)
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.to_string()),
                _ => None,
            })
            .collect()
    }
}

/// 準備を止めたまま始める。[`World::prepare`] で進む。
fn preparing(disk: &Disk, request: StartSessionRequest) -> (Deck, SessionId) {
    let d = disk.open_with(None, |codex| {
        codex.script.lock().unwrap().no_init_reply = true;
    });
    let id = d.start(request).unwrap().id;
    let asked = || d.world().count_method("initialize") == 1;
    d.wait("準備の始まり", asked);
    (d, id)
}

/// 最初の発言は、準備の後に1回だけ渡る。受け付けられたら行が消え、会話に1つだけ出る。
#[tokio::test]
async fn the_first_message_goes_once_after_the_preparation() {
    let disk = Disk::new("send-first");
    let (d, id) = preparing(&disk, on_codex("k"));
    d.idle_for_minutes();
    assert_eq!(d.rows(&id), [row("実装して", None)]);
    assert!(d.world().turns().is_empty());
    d.world().prepare();
    d.wait_turns(&["実装して"]);
    d.wait_rows(&id, &[]);
    assert_eq!(d.said(&id).await, ["実装して"]);
    d.world().finish(1);
    d.until(&id, SessionState::Idle).await;
    d.idle_for_minutes();
    assert_eq!(d.world().turns(), ["実装して"]);
}

/// 準備の前と作業中に送った発言を、入れた順に、1ターンに1つずつ渡す。「今すぐ伝える」も、後ろに並べる。bot の停止中も渡す。
/// 停止の前から並んでいた bot の行は残し、利用者の発言を待たせない。再開したら渡る。
#[tokio::test]
async fn messages_go_in_order_one_per_turn() {
    let disk = Disk::new("send-order");
    let (d, id) = preparing(&disk, idle_codex("k"));
    let all = ["a", "b", "c", "d", "e"];
    for text in &all[..3] {
        assert!(d.say(&id, text).unwrap().queued);
    }
    d.world().prepare();
    for n in 1..=all.len() {
        d.wait_turns(&all[..n]);
        d.wait("受け付け", || {
            !d.rows(&id).iter().any(|(_, state)| state.is_some())
        });
        if n == 1 {
            put(&mut disk.store(), &id, MessageQueue::Bot, "bot");
            pause(&d.h.service);
            d.h.service.bot_drive().unwrap();
            assert!(d.say(&id, "d").unwrap().queued);
            let now = SendRequest {
                interrupt: true,
                ..say("e", "e")
            };
            assert!(d.h.service.send_message(&id, now, true).unwrap().queued);
        }
        // ターンが終わるまで、次を渡さない。
        d.idle_for_minutes();
        assert_eq!(d.world().turns(), all[..n]);
        d.world().finish(n);
    }
    d.until(&id, SessionState::Idle).await;
    assert_eq!(d.said(&id).await, all);
    assert_eq!(d.rows(&id), [row("bot の文", None)]);
    let hold = d.h.service.session_queue(&id).unwrap().hold;
    assert_eq!(hold, Some(WaitHold::BotStopped));
    assert!(!d.took_bot_work());
    let mut resume = bot_command(&d.h.service, BotOperation::Resume);
    resume.confirm = true;
    run_bot_command(&d.h.service, resume);
    d.h.service.tick_coordinators();
    d.wait_turns(&["a", "b", "c", "d", "e", "bot の文"]);
    assert!(d.took_bot_work());
}

/// bot の発言も、準備中・作業中・手空きのどれでも、10秒ごとの整理を待たずに、入れた順に、1ターンに1つずつ、1回だけ渡る。
/// 利用者の発言と混ざっても、順は変わらない。渡した会話には「bot の仕事を受けた」と残る。
#[tokio::test]
async fn bot_messages_go_in_order_one_per_turn() {
    for (n, at) in ["準備中", "作業中", "手空き"].into_iter().enumerate() {
        let disk = Disk::new(&format!("send-bot-{n}"));
        let (d, id) = preparing(&disk, idle_codex("k"));
        let app = set_up_dot(&d.h, "").await;
        if at != "準備中" {
            d.world().prepare();
            d.until(&id, SessionState::Idle).await;
        }
        if at == "作業中" {
            d.world().note("turn/started", json!({ "id": "tu0" }));
            d.until(&id, SessionState::Working).await;
        }
        let (failed, text) = d.bot_says(&app, &id, "b1").await;
        assert!(!failed && text.contains("queued"), "{at} {text}");
        assert!(!d.took_bot_work(), "{at}");
        if at == "手空き" {
            d.wait_turns(&["b1"]);
        }
        d.say(&id, "u").unwrap();
        assert!(!d.bot_says(&app, &id, "b2").await.0);
        match at {
            "準備中" => d.world().prepare(),
            "作業中" => {
                let turn = json!({ "id": "tu0", "status": "completed" });
                d.world().note("turn/completed", turn);
            }
            _ => {}
        }
        let all = ["b1", "u", "b2"];
        for n in 1..=all.len() {
            d.wait_turns(&all[..n]);
            d.wait("受け付け", || {
                !d.rows(&id).iter().any(|(_, state)| state.is_some())
            });
            d.idle_for_minutes();
            assert_eq!(d.world().turns(), all[..n], "{at}");
            d.world().finish(n);
        }
        d.until(&id, SessionState::Idle).await;
        d.idle_for_minutes();
        assert_eq!(d.world().turns(), all, "{at}");
        assert_eq!(d.said(&id).await, all, "{at}");
        assert!(d.rows(&id).is_empty() && d.took_bot_work(), "{at}");
    }
}

/// bot の発言を受けた会話は、停止の確認に残る。停止中も、利用者の発言は渡り、bot の発言は待つ。
#[tokio::test]
async fn a_codex_that_took_a_bot_message_still_listens_to_the_user_during_a_pause() {
    let disk = Disk::new("send-bot-pause");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    let app = set_up_dot(&d.h, "").await;
    assert!(!d.bot_says(&app, &id, "b1").await.0);
    d.wait_turns(&["b1"]);
    assert!(!d.bot_says(&app, &id, "b2").await.0);
    pause(&d.h.service);
    let drive = || {
        assert_eq!(d.h.service.bot_drive().unwrap(), BotPhase::Pausing);
        let status = d.h.service.bot_status().unwrap();
        let mut items = status.unresolved.iter();
        items.any(|item| item.code == BOT_PAUSE_CODEX_OPEN && item.sessions == [id.clone()])
    };
    assert!(drive());
    d.say(&id, "u").unwrap();
    world.finish(1);
    d.wait_turns(&["b1", "u"]);
    world.finish(2);
    d.until(&id, SessionState::Idle).await;
    d.idle_for_minutes();
    assert_eq!(world.turns(), ["b1", "u"]);
    assert_eq!(d.rows(&id), [row("b2", None)]);
    let hold = d.h.service.session_queue(&id).unwrap().hold;
    assert_eq!(hold, Some(WaitHold::BotStopped));
    let (refused, _) = d.bot_says(&app, &id, "b3").await;
    assert!(refused && drive());
}

/// CI の失敗と、直して通ったことは、手の空いた Codex にも作業中の Codex にも、1回だけ渡る。
#[tokio::test]
async fn pr_notices_go_to_codex_once() {
    for working in [false, true] {
        let disk = Disk::new(&format!("send-pr-{working}"));
        let d = disk.open();
        let (id, world) = d.codex("k").await;
        let _ = set_up_dot(&d.h, "1").await;
        d.show_ci("aaaaaaa111", CiState::Pending);
        if working {
            world.note("turn/started", json!({ "id": "tu0" }));
            d.until(&id, SessionState::Working).await;
        }
        let turn = |n: usize, what: &str| {
            d.wait(what, || world.turns().len() == n);
            assert!(world.turns()[n - 1].contains(what));
            d.wait("受け付け", || d.rows(&id).is_empty());
            for _ in 0..3 {
                d.h.service.advance_merge_queue().unwrap();
            }
            d.idle_for_minutes();
            assert!(d.rows(&id).is_empty());
            world.finish(n);
        };
        d.show_ci("bbbbbbb222", CiState::Failed);
        if working {
            assert_eq!(d.rows(&id).len(), 1);
            let ended = json!({ "id": "tu0", "status": "completed" });
            world.note("turn/completed", ended);
        }
        turn(1, CI_FAILED);
        d.show_ci("ccccccc333", CiState::Passed);
        turn(2, "の CI が通りました");
        assert!(d.took_bot_work());
    }
}

/// ぶつかりそうな作業 #1 を、#2 が終わるまで待たせるかを聞いているところで、開き直す。#1 と #2 の Track と、判断待ちを返す。
async fn asked_to_hold(disk: &Disk) -> (Deck, [TrackId; 2], AttentionId) {
    let d = disk.open();
    let state = d.h.state().await;
    let [later, earlier] = [1, 2].map(|issue| card_of(&state, issue).track);
    for track in [&later, &earlier] {
        let wip = UpdateTrackRequest {
            column: Some(Column::InProgress),
            ..track_change(&format!("wip-{}", track.id))
        };
        let path = format!("/v2/tracks/{}", track.id);
        let _: Track = read(d.h.post(&path, &wip).await).await;
    }
    d.h.service.shutdown();
    drop(d);
    let mut ask = attention(
        &format!("overlap-pair:{}:{}:1", earlier.id, later.id),
        AttentionKind::Decision,
    );
    ask.options = vec!["後から始めた方を、先の Track が終わるまで待たせる".into()];
    let side = |track: &Track| json!({ "project": "p", "track": track.id, "title": track.title, "session": "s", "started": at(T0) });
    let pair = json!({
        "id": ask.id, "earlier": side(&earlier), "later": side(&later), "files": ["shared.rs"],
    });
    let memory = json!({ "version": 1, "asked": { "pair": pair } });
    let file = disk
        .data
        .path()
        .join("data/coordinators/overlap_watch.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, memory.to_string()).unwrap();
    let id = ask.id.clone();
    let opened = StoreWrite {
        events: vec![DeckEvent::AttentionOpened(ask)],
        ..Default::default()
    };
    disk.store().write(at(T0), opened).unwrap();
    (disk.open(), [later.id, earlier.id], id)
}

/// 待たせると決めた作業が Codex なら、止まるようにという知らせと、先の Track が終わった後の続きが、同じ会話に1回ずつ渡る。
/// 版の切り替えの準備中に決めても、切り替えを見送れば伝わる。
#[tokio::test]
async fn a_codex_told_to_wait_goes_on_after_the_earlier_track() {
    for draining in [false, true] {
        let disk = Disk::new(&format!("send-hold-{draining}"));
        let (d, [later, earlier], ask) = asked_to_hold(&disk).await;
        let (id, world) = d.codex("k").await;
        if draining {
            d.h.service.start_drain(600, false).unwrap();
        }
        let hold = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
        });
        let _: AttentionItem = read(answer(&d.h, &ask, hold, "hold").await).await;
        if draining {
            d.idle_for_minutes();
            assert!(world.turns().is_empty());
            assert_eq!(d.rows(&id).len(), 1);
            d.h.service.stop_drain().unwrap();
        }
        let turn = |n: usize, what: &str| {
            d.wait(what, || world.turns().len() == n);
            assert!(world.turns()[n - 1].contains(what));
            d.wait("受け付け", || d.rows(&id).is_empty());
        };
        turn(1, "そこで止まってください");
        world.finish(1);
        d.until(&id, SessionState::Idle).await;
        d.h.service.start_ready_tracks().unwrap();
        d.idle_for_minutes();
        assert_eq!(world.turns().len(), 1, "先の Track は、まだ終わっていない");

        let done = UpdateTrackRequest {
            column: Some(Column::Done),
            ..track_change("done")
        };
        let _: Track = read(d.h.post(&format!("/v2/tracks/{earlier}"), &done).await).await;
        d.h.service.start_ready_tracks().unwrap();
        turn(2, "の作業を続けてください");
        world.finish(2);
        d.until(&id, SessionState::Idle).await;
        d.h.service.start_ready_tracks().unwrap();
        d.idle_for_minutes();
        assert_eq!(world.turns().len(), 2);
        let track = card_of(&d.h.state().await, 1).track;
        assert_eq!(track.id, later);
        let started = track.auto_start.unwrap().started.unwrap();
        assert_eq!((started.session, started.error), (Some(id), None));
        assert_eq!((d.codex_starts(), d.claude_starts()), (1, 0));
    }
}

/// 待たせた作業の続きは、止めたかどうかによらず、書ける会話のうち新しいものに渡す。書ける会話がなく、あとから開いた Codex
/// だけなら、終わるのを待って、新しい会話で始める（#2178）。
#[tokio::test]
async fn the_continuation_of_a_held_work_prefers_a_session_that_can_write() {
    const CLAUDE: Option<Provider> = None;
    const CODEX: Option<Provider> = Some(Provider::Codex);
    let cases = [
        (None, CODEX, "待つ"),
        (Some(CLAUDE), CODEX, "止めたもの"),
        (Some(CLAUDE), CLAUDE, "あとのもの"),
        (Some(CODEX), CLAUDE, "あとのもの"),
    ];
    for (n, (stopped, later, expected)) in cases.into_iter().enumerate() {
        let disk = Disk::new(&format!("send-late-{n}"));
        let (d, [_, earlier], ask) = asked_to_hold(&disk).await;
        let open = async |k: &str, provider: Option<Provider>| {
            let request = StartSessionRequest {
                provider,
                ..idle_codex(k)
            };
            let id = d.start(request).unwrap().id;
            d.until(&id, SessionState::Idle).await;
            d.h.advance(5);
            id
        };
        let stopped = match stopped {
            Some(provider) => Some(open("stopped", provider).await),
            None => None,
        };
        let hold = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
        });
        let _: AttentionItem = read(answer(&d.h, &ask, hold, "hold").await).await;
        if let (Some(id), true) = (&stopped, d.claude_starts() == 1) {
            // 止まるようにという知らせへの返事が終わる。
            d.claude.finish_turn(0);
            d.until(id, SessionState::Idle).await;
        }
        d.h.advance(5);
        let last = open("later", later).await;
        let done = UpdateTrackRequest {
            column: Some(Column::Done),
            ..track_change("done")
        };
        let _: Track = read(d.h.post(&format!("/v2/tracks/{earlier}"), &done).await).await;
        for _ in 0..3 {
            d.h.advance(60);
            d.h.service.start_ready_tracks().unwrap();
        }
        let started = async || {
            let auto = card_of(&d.h.state().await, 1).track.auto_start;
            auto.unwrap().started
        };
        let first = started().await;
        if expected != "待つ" {
            let to = if expected == "あとのもの" {
                Some(last)
            } else {
                stopped
            };
            assert_eq!(first.unwrap().session, to, "{n}");
            continue;
        }
        assert_eq!(first, None);
        let world = d.world();
        assert!(world.turns().is_empty() && d.rows(&last).is_empty());
        world.crash();
        d.until_free(&disk, &last);
        // 調べて変更がないと分かるまでは、取り込み待ち。
        d.h.service.settle_codex_waits();
        d.h.service.start_ready_tracks().unwrap();
        d.h.service.start_ready_tracks().unwrap();
        let session = started().await.unwrap().session;
        assert!(session.is_some_and(|new| new != last));
        assert_eq!((d.codex_starts(), d.claude_starts()), (1, 1));
    }
}

/// 自動の開始は、読むだけの Codex には、手が空いていても渡さずに待ち、わけを札に出す（#2178）。その会話が終わったら、
/// 新しい会話で1つだけ始める。
#[tokio::test]
async fn an_automatic_start_never_waits_inside_codex() {
    for (n, case) in ["準備中", "手すき", "作業中", "断られた発言", "閉じる途中"]
        .into_iter()
        .enumerate()
    {
        let mut disk = Disk::new(&format!("send-auto-{n}"));
        disk.grace = Duration::from_secs(30);
        let (d, id) = preparing(&disk, idle_codex("k"));
        let world = d.world();
        let track = card_of(&d.h.state().await, 1).track.id.0;
        adopt(&d.h, &track, "adopt").await;
        wait_after_done(&d.h, 1).await;
        if case != "準備中" {
            world.prepare();
            d.until(&id, SessionState::Idle).await;
        }
        match case {
            "作業中" => {
                world.note("turn/started", json!({ "id": "tu0" }));
                d.until(&id, SessionState::Working).await;
            }
            "断られた発言" => {
                world.silent(true);
                d.say(&id, "a").unwrap();
                d.wait_turns(&["a"]);
                let error = json!({ "code": -1, "message": "いっぱい" });
                world.answer("turn/start", json!({ "error": error }));
                d.wait_rows(&id, &[row("a", Some("rejected"))]);
            }
            "閉じる途中" => {
                world.stuck.store(true, Ordering::SeqCst);
                let _ = d.h.service.close_session(&id);
            }
            _ => {}
        }
        let (turns, rows) = (world.turns(), d.rows(&id));
        for _ in 0..3 {
            d.h.advance(60);
            d.h.service.start_ready_tracks().unwrap();
        }
        assert_eq!((world.turns(), d.rows(&id)), (turns, rows), "{case}");
        let started = async || {
            let auto = card_of(&d.h.state().await, 1).track.auto_start.unwrap();
            auto.started
        };
        assert_eq!(started().await, None, "{case}");
        assert_eq!(d.claude_starts(), 0, "{case}");
        let badge = card_of(&d.h.state().await, 1).display.order.unwrap().badge;
        let label = badge.unwrap().label;
        assert_eq!(
            label.contains("開いている Codex の会話が終わるのを"),
            case != "閉じる途中",
            "{case}: {label}"
        );

        world.stuck.store(false, Ordering::SeqCst);
        world.crash();
        d.until_free(&disk, &id);
        d.h.service.settle_codex_waits();
        d.h.service.start_ready_tracks().unwrap();
        d.h.service.start_ready_tracks().unwrap();
        let started = started().await.unwrap();
        assert_eq!(started.error, None, "{case}");
        assert!(started.session.is_some_and(|new| new != id), "{case}");
        assert_eq!((d.codex_starts(), d.claude_starts()), (1, 1), "{case}");
    }
}

/// 画面の指示メモは、利用者の発言として1回だけ渡る。bot の停止中でも渡り、「bot の仕事を受けた」とは残さない。
#[tokio::test]
async fn a_ui_note_goes_as_a_message_of_the_user() {
    let disk = Disk::new("send-note");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    pick_in_deck(&d.h).await;
    pause(&d.h.service);
    d.h.service.bot_drive().unwrap();
    let request = to_track("note", &card_of(&d.h.state().await, 1).track.id);
    for _ in 0..2 {
        let note: UiNote = read(d.h.post("/v2/projects/p/ui-notes", &request).await).await;
        let NoteDelivery::Sent(sent) = note.delivery else {
            panic!("{note:?}")
        };
        assert_eq!((sent.session, sent.queued), (id.clone(), true));
    }
    // 手が空いていれば、次の取り出しを待たずに渡し、すぐ「作業中」と見せる。
    assert_eq!(d.session(&id).await.state, SessionState::Working);
    d.wait("受け付け", || d.rows(&id).is_empty());
    world.finish(1);
    d.until(&id, SessionState::Idle).await;
    d.idle_for_minutes();
    assert_eq!(world.turns().len(), 1);
    assert_eq!(d.said(&id).await, world.turns());
    assert!(world.turns()[0].contains("余白を詰める") && !d.took_bot_work());
}

/// 「bot の仕事を受けた」か、渡す印を書けなければ、印を残さずに待ち、30秒たってからやり直す。
#[tokio::test]
async fn a_bot_message_waits_until_its_record_can_be_saved() {
    for table in ["bot_session_origins", "send_queue_marks"] {
        let disk = Disk::new(&format!("send-bot-{table}"));
        let d = disk.open();
        let (id, world) = d.codex("k").await;
        let app = set_up_dot(&d.h, "").await;
        disk.raw(&format!(
            "CREATE TRIGGER full BEFORE INSERT ON {table}
             BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;"
        ));
        assert!(!d.bot_says(&app, &id, "b").await.0, "{table}");
        d.h.service.pump_runtime();
        assert_eq!(d.rows(&id), [row("b", None)], "{table}");
        assert_eq!(d.took_bot_work(), table == "send_queue_marks");
        disk.raw("DROP TRIGGER full;");
        d.h.service.tick_coordinators();
        assert_eq!(d.rows(&id), [row("b", None)], "すぐにはやり直さない");
        d.h.advance(31);
        d.h.service.tick_coordinators();
        d.wait_turns(&["b"]);
        assert!(d.took_bot_work());
        world.finish(1);
        d.until(&id, SessionState::Idle).await;
        d.idle_for_minutes();
        assert_eq!(world.turns(), ["b"], "{table}");
    }
}

/// 受ける途中か、渡す印を書く所で失敗しても、同じ鍵の再送で、行も届く発言も1つになる。印を書けなければ渡さず、
/// しばらくしてからやり直す。
#[tokio::test]
async fn a_failure_while_receiving_never_doubles_a_message() {
    for table in ["send_queue", "send_queue_marks"] {
        for (n, at) in ["準備中", "作業中", "手空き"].into_iter().enumerate() {
            let what = format!("{table} {at}");
            let disk = Disk::new(&format!("send-fail-{table}-{n}"));
            let (d, id) = preparing(&disk, idle_codex("k"));
            if at != "準備中" {
                d.world().prepare();
                d.until(&id, SessionState::Idle).await;
            }
            if at == "作業中" {
                d.world().note("turn/started", json!({ "id": "tu0" }));
                d.until(&id, SessionState::Working).await;
            }
            disk.raw(&format!(
                "CREATE TRIGGER full BEFORE INSERT ON {table}
                 BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;"
            ));
            let first = d.say(&id, "a");
            match table {
                "send_queue" => {
                    assert_eq!(first.unwrap_err().kind, ApiErrorKind::Internal, "{what}");
                    assert!(d.rows(&id).is_empty(), "{what}");
                }
                _ => assert!(!first.unwrap().duplicate, "{what}"),
            }
            d.h.service.pump_runtime();
            assert!(d.world().turns().is_empty(), "{what}");
            disk.raw("DROP TRIGGER full;");
            let again = d.say(&id, "a").unwrap();
            assert!(
                again.queued && again.duplicate == (table != "send_queue"),
                "{what}"
            );
            assert!(d.say(&id, "a").unwrap().duplicate, "{what}");
            match at {
                "準備中" => d.world().prepare(),
                "作業中" => {
                    let turn = json!({ "id": "tu0", "status": "completed" });
                    d.world().note("turn/completed", turn);
                }
                _ if table == "send_queue_marks" => {
                    d.h.service.pump_runtime();
                    assert_eq!(d.rows(&id), [row("a", None)], "すぐにはやり直さない");
                    d.h.advance(31);
                }
                _ => {}
            }
            d.wait_turns(&["a"]);
            d.wait_rows(&id, &[]);
            d.world().finish(1);
            d.until(&id, SessionState::Idle).await;
            d.idle_for_minutes();
            assert_eq!(d.world().turns(), ["a"], "{what}");
            assert_eq!(d.said(&id).await, ["a"], "{what}");
        }
    }
}

/// 手の空いた Codex へ送ったら、定期の取り出しを待たずに、会話が「作業中」と見える。
#[tokio::test]
async fn a_conversation_is_working_as_soon_as_a_message_is_handed_over() {
    let disk = Disk::new("send-working");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    world.silent(true);
    d.say(&id, "a").unwrap();
    assert_eq!(d.session(&id).await.state, SessionState::Working);
    assert_eq!(d.rows(&id), [row("a", Some("sending"))]);
}

/// 返事を待っている間は、書き直しも取り消しもできない。受け付けられた後は、もうない。
#[tokio::test]
async fn a_message_being_handed_over_cannot_be_changed() {
    let disk = Disk::new("send-sending");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    world.silent(true);
    d.say(&id, "a").unwrap();
    d.wait_turns(&["a"]);
    assert_eq!(d.rows(&id), [row("a", Some("sending"))]);
    assert!(d.said(&id).await.is_empty());
    let queued = d.first_row(&id).id;
    let edit = || {
        let request = UpdateQueuedMessageRequest {
            text: "直した".into(),
        };
        d.h.service.update_queued_message(&queued, request, true)
    };
    let cancel = || d.h.service.cancel_queued_message(&queued);
    for refused in [edit(), cancel()] {
        assert_eq!(refused.unwrap_err().kind, ApiErrorKind::Conflict);
    }
    world.accept("tu1");
    d.wait_rows(&id, &[]);
    for refused in [edit(), cancel()] {
        assert_eq!(refused.unwrap_err().kind, ApiErrorKind::NotFound);
    }
    assert_eq!(d.said(&id).await, ["a"]);
}

/// 断られた発言は、わけと一緒に残り、時間がたってもやり直さず、後ろも待たせる。書き直す・もう一度送る・取り消すの
/// どれかで、次の取り出しから先へ進む。
#[tokio::test]
async fn a_refused_message_waits_for_the_user() {
    for (n, texts) in [&["a", "a2", "b"][..], &["a", "a", "b"], &["a", "b"]]
        .into_iter()
        .enumerate()
    {
        let disk = Disk::new(&format!("send-refused-{n}"));
        let d = disk.open();
        let (id, world) = d.codex("k").await;
        world.silent(true);
        d.say(&id, "a").unwrap();
        d.say(&id, "b").unwrap();
        d.wait_turns(&["a"]);
        world.answer(
            "turn/start",
            json!({ "error": { "code": -1, "message": "いっぱい" } }),
        );
        d.wait_rows(&id, &[row("a", Some("rejected")), row("b", None)]);
        world.silent(false);
        let refused = d.first_row(&id);
        assert!(refused.reason.unwrap().contains("いっぱい"));
        // 止まっているわけは、行の状態で分かる。「保護中」とは言わない。
        assert_eq!(d.h.service.session_queue(&id).unwrap().hold, None);
        d.idle_for_minutes();
        assert_eq!(world.turns(), ["a"]);
        assert_eq!(d.session(&id).await.state, SessionState::Idle);
        assert!(d.said(&id).await.is_empty());
        match n {
            0 => {
                let request = UpdateQueuedMessageRequest { text: "a2".into() };
                let service = &d.h.service;
                service
                    .update_queued_message(&refused.id, request, true)
                    .unwrap();
            }
            1 => {
                let request = ResendQueuedMessageRequest {
                    idempotency_key: key("again"),
                };
                d.h.service
                    .resend_queued_message(&refused.id, &request)
                    .unwrap();
            }
            _ => {
                d.h.service.cancel_queued_message(&refused.id).unwrap();
            }
        }
        for n in 2..=texts.len() {
            d.wait_turns(&texts[..n]);
            world.finish(n);
        }
        d.wait_rows(&id, &[]);
        assert_eq!(d.said(&id).await, texts[1..]);
    }
}

/// 返事が期限までに来なければ、会話を終わらせて「届いたか分からない」にする。取り消せて、後ろの発言は未送信のまま残る。
#[tokio::test]
async fn a_message_without_an_answer_is_unknown() {
    let mut disk = Disk::new("send-silent");
    disk.rpc = Duration::from_secs(2);
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    world.silent(true);
    d.say(&id, "a").unwrap();
    d.say(&id, "b").unwrap();
    d.wait_rows(&id, &[row("a", Some("unknown")), row("b", None)]);
    let lost = d.first_row(&id);
    assert_eq!(lost.reason.as_deref(), Some(queued_reasons::EXECUTOR_GONE));
    d.until(&id, SessionState::Failed).await;
    d.idle_for_minutes();
    assert_eq!(world.turns(), ["a"]);
    assert_eq!(d.rows(&id), [row("a", Some("unknown")), row("b", None)]);
    d.h.service.cancel_queued_message(&lost.id).unwrap();
    assert_eq!(d.rows(&id), [row("b", None)]);
}

/// 渡した後、返事の前か、受け付けを書く前に Deck が落ちれば、次の起動で「届いたか分からない」になり、ひとりでに渡し直さない。
#[tokio::test]
async fn a_message_handed_over_before_a_crash_is_unknown() {
    for accepted in [false, true] {
        let disk = Disk::new(&format!("send-crash-{accepted}"));
        let d = disk.open();
        let (id, world) = d.codex("k").await;
        world.silent(true);
        d.say(&id, "a").unwrap();
        d.wait_turns(&["a"]);
        disk.raw(
            "CREATE TRIGGER full BEFORE DELETE ON send_queue_marks
             BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;",
        );
        if accepted {
            world.accept("tu1");
            d.until(&id, SessionState::Working).await;
            world.read_all();
            d.h.service.pump_runtime();
            assert_eq!(d.said(&id).await, ["a"]);
        }
        assert_eq!(d.rows(&id), [row("a", Some("sending"))]);
        drop(d);
        disk.raw("DROP TRIGGER full;");
        let d = disk.open();
        for _ in 0..4 {
            d.h.advance(60);
            d.h.service.pump_runtime();
        }
        assert_eq!(d.rows(&id), [row("a", Some("unknown"))], "{accepted}");
        let why = d.first_row(&id).reason;
        assert_eq!(why.as_deref(), Some(queued_reasons::SERVICE_STOPPED));
        assert_eq!(d.codex_starts(), 0);
    }
}

/// 受け付けられたことを書けない間は、次の発言を渡さない。書けたら、渡し直さずに行を消し、すぐ次を渡す。
#[tokio::test]
async fn an_unsaved_answer_is_written_again() {
    let disk = Disk::new("send-unsaved");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    disk.raw(
        "CREATE TRIGGER full BEFORE DELETE ON send_queue_marks
         BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;",
    );
    d.say(&id, "a").unwrap();
    d.say(&id, "b").unwrap();
    d.wait_turns(&["a"]);
    d.until(&id, SessionState::Working).await;
    world.finish(1);
    d.until(&id, SessionState::Idle).await;
    d.idle_for_minutes();
    assert_eq!(world.turns(), ["a"]);
    assert_eq!(d.rows(&id), [row("a", Some("sending")), row("b", None)]);
    disk.raw("DROP TRIGGER full;");
    d.wait_turns(&["a", "b"]);
    d.wait_rows(&id, &[]);
    assert_eq!(d.said(&id).await, ["a", "b"]);
}

/// 会話が終わり始めたら、子が消えるのを待たずに「届いたか分からない」にする。閉じる途中に返事が来れば、直る。
#[tokio::test]
async fn a_message_is_unknown_as_soon_as_codex_starts_to_end() {
    for closes in [false, true] {
        let mut disk = Disk::new(&format!("send-ending-{closes}"));
        disk.grace = Duration::from_secs(30);
        let d = disk.open();
        let (id, world) = d.codex("k").await;
        world.silent(true);
        d.say(&id, "a").unwrap();
        d.say(&id, "b").unwrap();
        d.wait_turns(&["a"]);
        world.descendants_alive.store(true, Ordering::SeqCst);
        if closes {
            world.stuck.store(true, Ordering::SeqCst);
            let _ = d.h.service.close_session(&id);
        } else {
            world.crash();
        }
        d.wait_rows(&id, &[row("a", Some("unknown")), row("b", None)]);
        assert_eq!(disk.guard(&id), ExecutorGuard::Live);
        if closes {
            world.accept("tu1");
            d.wait_rows(&id, &[row("b", None)]);
            world.stuck.store(false, Ordering::SeqCst);
            world.crash();
        }
        world.descendants_alive.store(false, Ordering::SeqCst);
        d.until_free(&disk, &id);
        assert_eq!(world.turns(), ["a"]);
    }
}

/// 準備の途中の中断は、ためた発言を全部取り消す。会話は残り、後から送った発言は渡る。
#[tokio::test]
async fn an_interrupt_during_the_preparation_drops_the_messages() {
    let disk = Disk::new("send-interrupt");
    let (d, id) = preparing(&disk, on_codex("k"));
    d.say(&id, "a").unwrap();
    d.h.service.interrupt_session(&id).unwrap();
    assert!(d.rows(&id).is_empty());
    d.world().prepare();
    d.until(&id, SessionState::Idle).await;
    d.idle_for_minutes();
    assert!(d.world().turns().is_empty());
    d.say(&id, "b").unwrap();
    d.wait_turns(&["b"]);
}

/// 準備の途中の中断で取り消す bot の発言は、1通で bot に知らせる。知らせを保存できないか、行を消せなければ、どちらもせずに失敗を
/// 返す。
#[tokio::test]
async fn an_interrupt_during_the_preparation_tells_the_bot_what_it_drops() {
    for broken in [None, Some("INSERT"), Some("DELETE")] {
        let disk = Disk::new(&format!("send-interrupt-bot-{broken:?}"));
        let (d, id) = preparing(&disk, idle_codex("k"));
        let project = ProjectId("p".into());
        let create = CreateCoordinatorRequest { project };
        let _: Coordinator = read(d.h.post("/v2/coordinators", &create).await).await;
        for name in ["b", "［Deck からの PR の知らせ］"] {
            put(&mut disk.store(), &id, MessageQueue::Bot, name);
        }
        d.say(&id, "u").unwrap();
        if let Some(on) = broken {
            disk.raw(&format!(
                "CREATE TRIGGER full BEFORE {on} ON bot_outbox
                 BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;",
            ));
            let error = d.h.service.interrupt_session(&id).unwrap_err();
            assert_eq!(error.kind, ApiErrorKind::Internal);
            assert_eq!(d.rows(&id).len(), 3);
            assert!(d.h.coordinator_queue("project-p").await.is_empty());
            disk.raw("DROP TRIGGER full;");
        }
        d.h.service.interrupt_session(&id).unwrap();
        assert!(d.rows(&id).is_empty());
        let told = d.h.coordinator_queue("project-p").await;
        let [text] = &told[..] else {
            panic!("{told:?}")
        };
        for part in ["利用者が中断しました", "（2 件）", "- b の文"] {
            assert!(text.contains(part), "{text}");
        }
    }
}

/// 知らせる bot がいないときに、準備の途中の中断で消した PR の知らせは、続く会話へ、また出さない。
#[tokio::test]
async fn a_pr_notice_dropped_by_an_interrupt_does_not_come_back() {
    let disk = Disk::new("send-interrupt-pr");
    let (d, id) = preparing(&disk, idle_codex("k"));
    d.show_ci("aaaaaaa111", CiState::Pending);
    d.show_ci("bbbbbbb222", CiState::Failed);
    assert_eq!(d.rows(&id).len(), 1);
    d.h.service.interrupt_session(&id).unwrap();
    d.world().prepare();
    d.until(&id, SessionState::Idle).await;
    d.show_ci("bbbbbbb222", CiState::Failed);
    d.idle_for_minutes();
    assert!(d.rows(&id).is_empty());
    assert!(d.world().turns().is_empty());
}

/// 採用を外した作業に並んでいた bot の発言は、次の整理より先に利用者が送っても、渡さない。外せない間は、何も渡さない。
#[tokio::test]
async fn a_message_from_the_user_does_not_push_out_a_withdrawn_one() {
    for broken in [false, true] {
        withdrawn_before_the_user_speaks(broken).await;
    }
}

async fn withdrawn_before_the_user_speaks(broken: bool) {
    let disk = Disk::new(&format!("send-withdrawn-{broken}"));
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    let track = card_of(&d.h.state().await, 1).track.id;
    move_to(&d.h, &track, Column::InProgress, "adopt").await;
    world.note("turn/started", json!({ "id": "tu0" }));
    d.until(&id, SessionState::Working).await;
    put(&mut disk.store(), &id, MessageQueue::Bot, "b");
    d.h.service.start_drain(600, false).unwrap();
    let ended = json!({ "id": "tu0", "status": "completed" });
    world.note("turn/completed", ended);
    d.until(&id, SessionState::Idle).await;
    d.h.advance(5);
    move_to(&d.h, &track, Column::Idea, "withdraw").await;
    d.h.service.stop_drain().unwrap();
    if broken {
        disk.raw(
            "CREATE TRIGGER full BEFORE DELETE ON bot_outbox
             BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;",
        );
    }
    d.say(&id, "u").unwrap();
    if broken {
        d.idle_for_minutes();
        assert!(d.world().turns().is_empty());
        assert_eq!(d.rows(&id).len(), 2);
        disk.raw("DROP TRIGGER full;");
        d.h.service.tick_coordinators();
    }
    d.wait_turns(&["u"]);
}

/// 版の切り替えの準備中、終わる途中、前の実行のもの、終わったものには、利用者にも bot にも、ためずに断り、鍵も残さない。
#[tokio::test]
async fn a_codex_that_is_going_away_takes_no_messages() {
    let cases = ["切り替え", "閉じる途中", "中断", "前の実行", "終わり"];
    for (n, case) in cases.into_iter().enumerate() {
        let mut disk = Disk::new(&format!("send-away-{n}"));
        disk.grace = Duration::from_secs(30);
        let mut d = disk.open();
        let (id, world) = d.codex("k").await;
        world.descendants_alive.store(true, Ordering::SeqCst);
        match case {
            "切り替え" => {
                d.h.service.start_drain(600, false).unwrap();
            }
            "閉じる途中" => {
                world.stuck.store(true, Ordering::SeqCst);
                let _ = d.h.service.close_session(&id);
            }
            "中断" => {
                world.crash();
                d.until(&id, SessionState::Interrupted).await;
            }
            "前の実行" => {
                d.h.service.shutdown();
                drop(d);
                d = disk.open();
                assert_eq!(d.session(&id).await.state, SessionState::Unknown);
            }
            _ => {
                world.descendants_alive.store(false, Ordering::SeqCst);
                let _ = d.h.service.close_session(&id);
                d.until(&id, SessionState::Done).await;
            }
        }
        let app = set_up_dot(&d.h, "").await;
        let (refused, text) = d.bot_says(&app, &id, "b").await;
        assert!(refused, "{case} {text}");
        let error = d.say(&id, "a").unwrap_err();
        let hint = match case {
            "切り替え" => ApiErrorHint::RetryLater,
            _ => ApiErrorHint::NewSession,
        };
        assert_eq!(
            (error.kind, error.hint),
            (ApiErrorKind::Conflict, Some(hint)),
            "{case}"
        );
        assert!(d.rows(&id).is_empty(), "{case}");
        if case == "切り替え" {
            d.h.service.stop_drain().unwrap();
            assert!(!d.say(&id, "a").unwrap().duplicate);
            d.wait_turns(&["a"]);
        }
        world.stuck.store(false, Ordering::SeqCst);
        world.descendants_alive.store(false, Ordering::SeqCst);
        world.crash();
    }
}

/// 添えた画像は、本文に書いた場所で渡す。受けたときの印がなくなっていても、受け付けられたら付け直す。
#[tokio::test]
async fn an_image_is_marked_when_its_message_is_accepted() {
    let disk = Disk::new("send-image");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    world.silent(true);
    let up = upload("up", "image/png", small_png(1));
    let image: AttachmentRef = read(d.h.raw(up).await).await;
    let request = with_images("見て", &[&image], "a");
    d.h.service
        .send_message(&id, request.clone(), true)
        .unwrap();
    let mark_of = |image: &AttachmentRef| {
        let name = format!("data/attachments/{}.sent", image.id.0);
        disk.data.path().join(name)
    };
    let mark = mark_of(&image);
    std::fs::remove_file(&mark).unwrap();
    d.wait("渡す", || world.turns().len() == 1);
    assert!(world.turns()[0].contains(&image.id.0));
    // 応答が届かずに送り直すと、列に残っている間は、印も戻す。
    assert!(
        d.h.service
            .send_message(&id, request, true)
            .unwrap()
            .duplicate
    );
    assert!(mark.exists());
    std::fs::remove_file(&mark).unwrap();
    world.accept("tu1");
    d.wait_rows(&id, &[]);
    assert!(mark.exists());

    // 届いたか分からない発言は、会話に出ているかもしれない。取り消しても、画像は片付けない。
    world.finish(1);
    d.until(&id, SessionState::Idle).await;
    let up = upload("up2", "image/png", small_png(2));
    let image: AttachmentRef = read(d.h.raw(up).await).await;
    let request = with_images("もう1枚", &[&image], "b");
    d.h.service.send_message(&id, request, true).unwrap();
    d.wait("渡す", || world.turns().len() == 2);
    world.crash();
    d.until(&id, SessionState::Failed).await;
    let lost = d.first_row(&id);
    assert_eq!(lost.state.as_deref(), Some("unknown"));
    d.h.service.cancel_queued_message(&lost.id).unwrap();
    assert!(d.rows(&id).is_empty() && mark_of(&image).exists());
}

/// 同じ画像を添えた2つの発言の片方が渡るか、届いたか分からなければ、もう片方を取り消しても、画像は片付けない（#1723）。
#[tokio::test]
async fn an_image_another_message_carried_to_codex_keeps_its_mark() {
    for case in ["渡る", "Codex が落ちる", "Deck が落ちる"] {
        let disk = Disk::new("send-image-twice");
        let mut d = disk.open();
        let (id, world) = d.codex("k").await;
        world.silent(true);
        let up = upload("up", "image/png", small_png(1));
        let image: AttachmentRef = read(d.h.raw(up).await).await;
        let name = format!("data/attachments/{}.sent", image.id.0);
        let mark = disk.data.path().join(name);
        for text in ["1つ目", "2つ目"] {
            let request = with_images(text, &[&image], text);
            d.h.service.send_message(&id, request, true).unwrap();
            if text == "1つ目" {
                std::fs::remove_file(&mark).unwrap();
            }
        }
        d.wait("渡す", || world.turns().len() == 1);
        match case {
            "渡る" => {
                world.accept("tu1");
                d.wait("消す", || d.rows(&id).len() == 1);
            }
            "Codex が落ちる" => {
                world.crash();
                d.until(&id, SessionState::Failed).await;
                assert_eq!(d.first_row(&id).state.as_deref(), Some("unknown"));
            }
            _ => {
                drop(d);
                d = disk.open();
                let lost = d.first_row(&id);
                assert_eq!(lost.state.as_deref(), Some("unknown"));
            }
        }
        while !d.rows(&id).is_empty() {
            let first = d.first_row(&id);
            d.h.service.cancel_queued_message(&first.id).unwrap();
            assert!(mark.exists(), "{case}: {}", first.text);
        }
    }
}

impl Deck {
    /// Codex に `a` を断らせ、後ろを止める。
    async fn refuse(&self, app: &Router, id: &SessionId, world: &World, from_bot: bool) {
        world.silent(true);
        if from_bot {
            assert!(!self.bot_says(app, id, "a").await.0);
        } else {
            self.say(id, "a").unwrap();
        }
        self.wait_turns(&["a"]);
        // 返事を待っている間は、断られたとも、分からないとも言わない。
        assert!(self.note(app, id).await.contains("手が空い"));
        world.answer(
            "turn/start",
            json!({ "error": { "code": -1, "message": "いっぱい" } }),
        );
        self.wait_rows(id, &[row("a", Some("rejected"))]);
        world.silent(false);
    }

    /// `deck_state` の、会話の説明。
    async fn note(&self, app: &Router, id: &SessionId) -> String {
        let only = json!({ "sections": ["sessions"] });
        let (_, state) = tool(app, "project-p", "deck_state", only).await;
        let state: Value = serde_json::from_str(&state).unwrap();
        let mut sessions = state["sessions"].as_array().unwrap().iter();
        let found = sessions.find(|session| session["id"] == id.0.as_str());
        found.unwrap()["note"].as_str().unwrap().to_owned()
    }

    /// `secs` 秒後に、止まりを見張る。
    fn watch_after(&self, secs: i64) {
        self.h.advance(secs);
        self.h.service.watch_stalls().unwrap();
    }

    /// 渡らずに残った発言の、開いている知らせ。
    async fn stuck_notices(&self) -> Vec<AttentionItem> {
        let open = self.h.state().await.attention.into_iter();
        open.filter(|item| item.id.0.starts_with("stall:message:"))
            .collect()
    }
}

/// 断られた発言（利用者のものでも、bot のものでも）の後ろで止まっている会話だと、窓口と bot への返事と `deck_state` が言う。
/// 長く残れば、利用者に1回だけ知らせ、片付けたら閉じる（#2175）。
#[tokio::test]
async fn a_conversation_stuck_behind_a_refused_message_says_so() {
    for by_bot in [false, true] {
        let disk = Disk::new(&format!("send-stuck-{by_bot}"));
        let d = disk.open();
        let app = set_up_dot(&d.h, "").await;
        let _dir = crate::gateway::enable_cloud(&d.h);
        let cloud = deck_service::cloud_router(d.h.service.clone());
        let agent = crate::gateway::agent_token(&d.h, "duet").await;
        let (id, world) = d.codex("k").await;
        let stuck = |text: &str| text.contains("Codex が断った") && !text.contains("手が空い");
        assert!(!stuck(&d.note(&app, &id).await));
        d.refuse(&app, &id, &world, by_bot).await;

        let arguments = json!({ "session": id.0, "text": "窓口から" });
        let (failed, told) =
            crate::gateway::gateway_tool(&cloud, &agent, "send_to_session", arguments).await;
        assert!(!failed && stuck(&told.to_string()), "{told}");
        let (failed, told) = d.bot_says(&app, &id, "bot から").await;
        assert!(!failed && stuck(&told), "{told}");
        assert!(
            stuck(&d.note(&app, &id).await),
            "{}",
            d.note(&app, &id).await
        );

        d.watch_after(50 * 60);
        // 見張りを止めていた間は、数えない。
        d.h.service.start_drain(600, false).unwrap();
        d.watch_after(0);
        d.h.advance(2 * 60 * 60);
        d.h.service.stop_drain().unwrap();
        d.watch_after(0);
        assert!(d.stuck_notices().await.is_empty());
        d.watch_after(11 * 60);
        let first = d.stuck_notices().await;
        let [notice] = &first[..] else {
            panic!("{first:?}")
        };
        assert!(stuck(&notice.ask), "{}", notice.ask);
        assert_eq!(notice.session.as_ref(), Some(&id));
        d.watch_after(60 * 60);
        assert_eq!(d.stuck_notices().await.len(), 1);

        let refused = d.first_row(&id);
        d.h.service.cancel_queued_message(&refused.id).unwrap();
        d.watch_after(5 * 60);
        assert!(d.stuck_notices().await.is_empty());
        assert!(!stuck(&d.note(&app, &id).await));
    }
}

/// 利用者が直せない会話（終わらせている途中）と、使っていない企画の会話は、止まっていても知らせない（#2175）。
#[tokio::test]
async fn a_stuck_conversation_nobody_can_fix_is_not_told() {
    for (case, told) in [("そのまま", 1), ("終わる途中", 0), ("外した企画", 0)] {
        let disk = Disk::new("send-stuck-unfixable");
        let d = disk.open();
        let app = set_up_dot(&d.h, "").await;
        let (id, world) = d.codex("k").await;
        d.refuse(&app, &id, &world, false).await;
        let dir = tempfile::tempdir().unwrap();
        match case {
            "終わる途中" => {
                world.descendants_alive.store(true, Ordering::SeqCst);
                let _ = d.h.service.close_session(&id);
                d.until(&id, SessionState::Interrupted).await;
            }
            "外した企画" => register(&d.h, dir.path(), &[]),
            _ => {}
        }
        d.watch_after(61 * 60);
        assert_eq!(d.stuck_notices().await.len(), told, "{case}");
    }
}
