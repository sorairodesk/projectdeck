//! Codex app-server の通知の読み方（#90 設計 v2.9 の 2.1・2.6・3章）：今の thread のものだけを読む、終わったターンを
//! 生き返らせない、取り下げを読む。セッションを直接動かす（外部通信なし）。

mod codex_support;

use codex_support::*;

use deck_agent::{
    ApprovalAnswerPlan, ApprovalAnswerSessionError, ApprovalChoice, ApprovalValidationError,
    BeginSend, CodexAppServerExecutor, Executor, ExecutorSession, ExecutorSignal, LaunchGeneration,
    LaunchSpec, SessionOutput, USAGE_LIMIT,
};
use deck_api::{
    ApprovalOffer, AttentionStatus, ConversationMessage, DeckEvent, HostId, MessageRole,
    PermissionRequest, SessionId, SessionState, TurnFinished, TurnId,
};
use serde_json::{Value, json};
use std::collections::HashSet;

struct S(Box<dyn ExecutorSession>);

impl S {
    fn new() -> Self {
        let mut session = CodexAppServerExecutor::new(test_profile()).session(
            &LaunchSpec::work("/work"),
            SessionId("s".into()),
            HostId("h".into()),
            0,
        );
        session.set_generation(LaunchGeneration(1));
        make_ready(session.as_mut(), "/work");
        Self(session)
    }

    fn feed(&mut self, frame: Value) -> SessionOutput {
        self.0.line(&frame.to_string(), ts(T0))
    }

    fn note(&mut self, method: &str, params: Value) -> SessionOutput {
        self.feed(json!({ "method": method, "params": params }))
    }

    /// 発言を渡し、出した `turn/start` の RPC の ID を返す。試行とターンの ID は、本文と同じ。
    fn say(&mut self, text: &str) -> i64 {
        assert!(self.0.can_start_turn());
        let turn = TurnId(text.into());
        let out = self.0.start_turn(text, text, turn, ts(T0)).unwrap();
        assert_eq!(told(&out), [] as [&str; 0], "受け付けられるまで出さない");
        assert!(out.turn_asked.is_some());
        let (id, sent) = start_of(&out).unwrap();
        assert_eq!(sent, text);
        id
    }

    /// 手が空いていないので、何も変えずに断る。
    fn refuses(&mut self) {
        let before = self.0.snapshot();
        let turn = || TurnId("x".into());
        assert!(!self.0.can_start_turn());
        self.0.start_turn("x", "x", turn(), ts(T0)).unwrap_err();
        self.0.send("x", &[], turn(), ts(T0)).unwrap_err();
        assert_eq!(self.0.snapshot(), before);
        assert_ne!(self.state(), SessionState::Idle);
    }

    /// 手が空いている。
    fn idle(&self) -> bool {
        assert_eq!(self.0.busy(), self.state() != SessionState::Idle);
        self.0.can_start_turn()
    }

    fn fail(&mut self, call: i64) -> SessionOutput {
        self.feed(json!({ "id": call, "error": { "code": 1, "message": "no" } }))
    }

    fn started(&mut self, thread: Option<&str>, turn: &str) -> SessionOutput {
        self.note(
            "turn/started",
            on(thread, json!({ "turn": { "id": turn } })),
        )
    }

    fn completed(&mut self, thread: &str, turn: &str) -> SessionOutput {
        self.note(
            "turn/completed",
            json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }),
        )
    }

    fn accept(&mut self, call: i64, turn: &str) -> SessionOutput {
        self.feed(json!({ "id": call, "result": { "turn": { "id": turn } } }))
    }

    fn message(&mut self, thread: Option<&str>, item: &str) -> SessionOutput {
        self.note(
            "item/completed",
            on(
                thread,
                json!({ "item": { "type": "agentMessage", "id": item, "text": item } }),
            ),
        )
    }

    /// コマンドの承認を1件求め、(要求 ID, 指紋) を返す。
    fn ask(&mut self, rpc: Value) -> (String, String) {
        self.ask_in("tu1", rpc)
    }

    fn ask_in(&mut self, turn: &str, rpc: Value) -> (String, String) {
        let out = self.request_in(turn, rpc);
        self.card(&out)
    }

    fn request_in(&mut self, turn: &str, rpc: Value) -> SessionOutput {
        self.feed(json!({
            "id": rpc, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th1", "turnId": turn, "itemId": "i", "command": "ls", "cwd": "/work" },
        }))
    }

    /// `out` で開いたカードの ID と指紋。
    fn card(&self, out: &SessionOutput) -> (String, String) {
        let id = out
            .events
            .iter()
            .find_map(|event| match event {
                DeckEvent::AttentionOpened(item) => {
                    item.permission.as_ref().map(|p| p.request_id.clone())
                }
                _ => None,
            })
            .expect("カードが開く");
        let fingerprint = self.0.approval_fingerprint(&id).unwrap();
        (id, fingerprint)
    }

    fn resolved(&mut self, thread: Option<&str>, rpc: Value) -> SessionOutput {
        self.note(
            "serverRequest/resolved",
            on(thread, json!({ "requestId": rpc })),
        )
    }

    fn state(&self) -> SessionState {
        self.0.snapshot().state
    }

    /// 「止める」が向くターン。
    fn interrupts(&mut self) -> Option<String> {
        let out = self.0.interrupt("r", ts(T0)).unwrap();
        let frame: Value = serde_json::from_str(out.replies.first()?).unwrap();
        assert_eq!(frame["method"], "turn/interrupt");
        Some(frame["params"]["turnId"].as_str().unwrap().into())
    }
}

fn on(thread: Option<&str>, mut params: Value) -> Value {
    if let Some(thread) = thread {
        params["threadId"] = json!(thread);
    }
    params
}

/// 出した `turn/start` の (RPC の ID, 本文)。2つ以上は出さない。
fn start_of(out: &SessionOutput) -> Option<(i64, String)> {
    let starts: Vec<(i64, String)> = out
        .replies
        .iter()
        .map(|reply| serde_json::from_str::<Value>(reply).unwrap())
        .filter(|frame| frame["method"] == "turn/start")
        .map(|frame| {
            let text = frame["params"]["input"][0]["text"].as_str().unwrap().into();
            (frame["id"].as_i64().unwrap(), text)
        })
        .collect();
    assert!(starts.len() <= 1, "{starts:?}");
    starts.into_iter().next()
}

fn finished(out: &SessionOutput) -> Vec<&TurnFinished> {
    out.events
        .iter()
        .filter_map(|event| match event {
            DeckEvent::TurnFinished(done) => Some(done),
            _ => None,
        })
        .collect()
}

fn messages(out: &SessionOutput) -> usize {
    out.events
        .iter()
        .filter(|event| matches!(event, DeckEvent::MessageAppended(_)))
        .count()
}

/// 発言とターンの終わりと合図を、出した順に並べる。
fn told(out: &SessionOutput) -> Vec<String> {
    let turn = |id: &Option<TurnId>| id.as_ref().map_or("-", |id| id.0.as_str()).to_string();
    let events = out.events.iter().filter_map(|event| match event {
        DeckEvent::MessageAppended(said) if said.role == MessageRole::User => {
            Some(format!("said {}", turn(&said.turn_id)))
        }
        DeckEvent::TurnFinished(done) => Some(format!("over {}", turn(&done.turn_id))),
        _ => None,
    });
    let signals = out.signals.iter().filter_map(|signal| match signal {
        ExecutorSignal::TurnAccepted { attempt, .. } => Some(format!("accepted {attempt}")),
        ExecutorSignal::TurnRejected {
            attempt, reason, ..
        } => Some(format!("rejected {attempt}: {reason}")),
        // [`offered`] で見る。
        ExecutorSignal::ApprovalChoices { .. } => None,
        other => panic!("{other:?}"),
    });
    events.chain(signals).collect()
}

fn dismissed(out: &SessionOutput) -> usize {
    out.events
        .iter()
        .filter(|event| {
            matches!(event, DeckEvent::AttentionResolved(r)
                if r.status == AttentionStatus::Dismissed && r.answer.is_none())
        })
        .count()
}

/// 発言 `a` のターン tu1 が動いている。
fn working() -> S {
    let mut s = S::new();
    let call = s.say("a");
    s.accept(call, "tu1");
    s.started(Some("th1"), "tu1");
    assert_eq!(s.state(), SessionState::Working);
    s
}

#[test]
fn notices_of_another_thread_change_nothing() {
    let mut s = working();
    s.started(Some("child"), "tu9");
    assert_eq!(messages(&s.message(Some("child"), "m9")), 0);
    let out = s.completed("child", "tu1");
    assert!(finished(&out).is_empty());
    for turn in [
        json!({ "id": "tu1", "status": "cancelled" }),
        json!({ "id": "tu1", "status": "inProgress" }),
        json!({ "id": "tu1" }),
        json!(null),
    ] {
        s.note(
            "turn/completed",
            json!({ "threadId": "child", "turn": turn }),
        );
        assert!(!s.0.fatal(), "形を知らなくても、今の会話は止めない");
    }
    s.note(
        "item/started",
        json!({ "threadId": "child", "item": { "type": "agentMessage", "id": "m8" } }),
    );
    assert_eq!(messages(&s.message(None, "m8")), 0, "別の thread の item");
    assert_eq!(s.state(), SessionState::Working);
    assert_eq!(
        s.interrupts().as_deref(),
        Some("tu1"),
        "止めるのは親のターン"
    );

    assert_eq!(messages(&s.message(Some("th1"), "m1")), 1);
    assert_eq!(finished(&s.completed("th1", "tu1")).len(), 1);
    assert_eq!(s.state(), SessionState::Idle, "親が終われば待機に戻る");
}

#[test]
fn a_notice_without_a_thread_is_read_only_for_items_of_this_turn() {
    let mut s = working();
    s.started(None, "tu9");
    assert_eq!(s.interrupts().as_deref(), Some("tu1"));
    assert_eq!(messages(&s.message(None, "m1")), 0, "知らない item");
    s.note(
        "item/started",
        json!({ "threadId": "th1", "item": { "type": "agentMessage", "id": "m1" } }),
    );
    assert_eq!(
        messages(&s.message(None, "m1")),
        1,
        "このターンで始まった item"
    );

    s.completed("th1", "tu1");
    let call = s.say("b");
    s.accept(call, "tu2");
    s.started(Some("th1"), "tu2");
    assert_eq!(messages(&s.message(None, "m1")), 0, "前のターンの item");
}

#[test]
fn a_late_response_does_not_revive_a_finished_turn() {
    // 応答の前に、開始と終わりが届いた。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    assert_eq!(finished(&s.completed("th1", "tu1")).len(), 1);
    assert!(
        finished(&s.accept(call, "tu1")).is_empty(),
        "2回は終わらない"
    );
    assert_eq!(s.state(), SessionState::Idle);
    assert_eq!(s.interrupts(), None, "止めるターンはない");
    // 遅れて届いた開始でも、生き返らない。
    s.started(Some("th1"), "tu1");
    assert_eq!(s.state(), SessionState::Idle);
    s.say("b");
}

/// 開始と終わりが応答より先に届いても、応答が来るまで次の発言を始めない。遅れた応答が、次の発言に当たらない。
#[test]
fn the_next_message_waits_for_the_response_of_the_one_before() {
    let ended_early = || {
        let mut s = S::new();
        let call = s.say("a");
        s.refuses();
        assert_eq!(told(&s.started(Some("th1"), "tu1")), ["said a"]);
        assert_eq!(told(&s.completed("th1", "tu1")), ["over a"]);
        assert_eq!(s.state(), SessionState::Working);
        s.refuses();
        (s, call)
    };
    let (mut s, call) = ended_early();
    assert_eq!(told(&s.accept(call, "tu1")), ["accepted a"]);
    assert!(s.idle());
    let next = s.say("b");
    assert_eq!(told(&s.accept(call, "tu1")), [] as [&str; 0], "2回目の応答");
    s.accept(next, "tu2");
    assert_eq!(told(&s.completed("th1", "tu2")), ["over b"]);
    assert!(s.idle());

    // 動いたのに断られた。もう閉じた発言は閉じ直さず、断られたとも言わない。
    let (mut s, call) = ended_early();
    assert_eq!(told(&s.fail(call)), [] as [&str; 0]);
    assert!(s.0.fatal());

    // 応答の ID が、先に終わったターンと違う。
    let (mut s, call) = ended_early();
    assert_eq!(told(&s.accept(call, "tu3")), [] as [&str; 0]);
    assert!(s.0.fatal());
}

/// 発言は、受け付けられたと分かった時に1回だけ出す。成功の合図は、先に始まっていても、応答を待つ。
#[test]
fn a_message_is_told_once_when_it_is_accepted() {
    // 応答が先。
    let mut s = S::new();
    let call = s.say("a");
    assert_eq!(told(&s.accept(call, "tu1")), ["said a", "accepted a"]);
    assert_eq!(told(&s.started(Some("th1"), "tu1")), [] as [&str; 0]);
    assert_eq!(told(&s.completed("th1", "tu1")), ["over a"]);
    // 開始が先。
    let call = s.say("b");
    assert_eq!(told(&s.started(Some("th1"), "tu2")), ["said b"]);
    assert_eq!(told(&s.accept(call, "tu2")), ["accepted b"]);
    assert_eq!(told(&s.completed("th1", "tu2")), ["over b"]);

    // 合図を待つ者がいない試行でも、発言は同じ時に出る。
    let turn = TurnId("c".into());
    let (queued, out) = s.0.send("c", &[], turn, ts(T0)).unwrap();
    assert!(!queued && out.turn_asked.is_some() && told(&out).is_empty());
    let (call, _) = start_of(&out).unwrap();
    assert_eq!(told(&s.accept(call, "tu3")), ["said c"]);
    s.completed("th1", "tu3");
    let (_, out) = s.0.send("d", &[], TurnId("d".into()), ts(T0)).unwrap();
    let (call, _) = start_of(&out).unwrap();
    assert_eq!(told(&s.fail(call)), [] as [&str; 0]);
    assert!(s.idle());
}

/// 断られた発言は、会話に出さず、番号も使わない。すぐ次を渡せる。
#[test]
fn a_rejected_message_leaves_nothing_and_the_next_one_starts() {
    let seq = |out: &SessionOutput| {
        let said: Vec<&ConversationMessage> = out
            .events
            .iter()
            .filter_map(|event| match event {
                DeckEvent::MessageAppended(said) => Some(said),
                _ => None,
            })
            .collect();
        assert_eq!(said.len(), 1);
        said[0].seq
    };
    let mut s = working();
    let last = seq(&s.message(Some("th1"), "m1"));
    s.completed("th1", "tu1");
    for text in ["b", "c"] {
        let call = s.say(text);
        s.refuses();
        assert_eq!(told(&s.fail(call)), [format!("rejected {text}: no")]);
        assert!(s.idle() && !s.0.fatal());
        let preview = s.0.snapshot().last_message_preview;
        assert_eq!(preview.as_deref(), Some("m1"));
    }
    let call = s.say("d");
    assert_eq!(seq(&s.accept(call, "tu2")), last + 1);
    let preview = s.0.snapshot().last_message_preview;
    assert_eq!(preview.as_deref(), Some("d"));
}

/// 断りの文は1行にして、長すぎれば切る。文がなくても断りは伝える。
#[test]
fn the_reason_of_a_rejection_is_one_bounded_line() {
    let long = "あ".repeat(5000);
    for (error, want) in [
        (json!({ "message": "a\n  b\tc " }), "a b c"),
        (json!({ "message": long }), &long[..4096 * 3]),
        (json!({ "message": 3 }), ""),
        (json!({}), ""),
    ] {
        let mut s = S::new();
        let call = s.say("a");
        let out = s.feed(json!({ "id": call, "error": error }));
        assert_eq!(told(&out), [format!("rejected a: {want}")]);
    }
}

/// 応答を待つ間に、この発言のものかもしれない動きを見たら、失敗の応答でも「断られた」とは言わない。会話を終わらせる。
#[test]
fn a_failure_after_any_movement_is_not_a_rejection() {
    type Move = fn(&mut S);
    let moves: [(&str, Move, bool); 11] = [
        (
            "コマンドの始まりだけ",
            |s| drop(s.command("tu1", "c")),
            true,
        ),
        (
            "コマンドの始まりと終わり",
            |s| {
                s.command("tu1", "c");
                s.command_over(Some("th1"), "c");
            },
            true,
        ),
        (
            "ターンの分からない item",
            |s| drop(s.message(Some("th1"), "m")),
            true,
        ),
        ("thread のない item", |s| drop(s.message(None, "m")), false),
        (
            "ターンの分からない、答えられない要求",
            |s| {
                let params = json!({ "threadId": "th1" });
                s.feed(json!({ "id": 7, "method": "item/permissions/requestApproval", "params": params }));
            },
            true,
        ),
        ("開始", |s| drop(s.started(Some("th1"), "tu1")), true),
        ("thread のない開始", |s| drop(s.started(None, "tu1")), false),
        ("終わりだけ", |s| drop(s.completed("th1", "tu1")), false),
        ("承認の要求", |s| drop(s.ask(json!(1))), true),
        (
            "どちらの開始か分からない",
            |s| {
                s.started(None, "tu0");
                assert_eq!(told(&s.started(Some("th1"), "tu1")), [] as [&str; 0]);
            },
            false,
        ),
        (
            "分からないまま終わった",
            |s| {
                s.started(None, "tu0");
                s.started(Some("th1"), "tu1");
                assert_eq!(told(&s.completed("th1", "tu1")), [] as [&str; 0]);
                assert_eq!(s.state(), SessionState::Working);
            },
            false,
        ),
    ];
    for (name, happen, said) in moves {
        let mut s = S::new();
        let call = s.say("a");
        happen(&mut s);
        let out = s.fail(call);
        // 会話に出した発言だけ、ターンの終わりを出す。
        let want: &[&str] = if said { &["over a"] } else { &[] };
        assert_eq!(told(&out), want, "{name}");
        assert!(s.0.fatal(), "{name}");
        assert_eq!(s.state(), SessionState::Interrupted, "{name}");
    }
    // 別の thread の動きは、この発言のものではない。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("child"), "tu9");
    s.completed("child", "tu9");
    let item = json!({ "type": "agentMessage", "id": "m", "text": "ok" });
    let params = json!({ "threadId": "child", "turnId": "tu9", "item": item });
    s.note("item/completed", params);
    assert_eq!(told(&s.fail(call)), ["rejected a: no"]);
    // 前のターンが裏に残したコマンドの終わりも。古くて、終わったターンの記録から消えていても同じ。
    let mut s = S::with_leftover();
    for n in 0..70 {
        let call = s.say("x");
        s.accept(call, &format!("more{n}"));
        s.completed("th1", &format!("more{n}"));
    }
    let call = s.say("b");
    let output = json!({ "threadId": "th1", "turnId": "tu1", "itemId": "dev", "delta": "." });
    s.note("item/commandExecution/outputDelta", output);
    assert_eq!(told(&s.fail(call)), ["rejected b: no"]);
    for named in [false, true] {
        let mut s = S::with_leftover();
        let call = s.say("b");
        if named {
            let item = json!({ "type": "commandExecution", "id": "dev", "status": "completed" });
            let params = json!({ "threadId": "th1", "turnId": "tu1", "item": item });
            s.note("item/completed", params);
        } else {
            s.command_over(Some("th1"), "dev");
        }
        assert_eq!(told(&s.fail(call)), ["rejected b: no"], "{named}");
    }
}

/// 断られたと言えるのは、相手がエラーを返したときだけ。
#[test]
fn a_broken_response_is_not_a_rejection() {
    for broken in [
        json!({}),
        json!({ "error": null }),
        json!({ "error": "no" }),
        json!({ "result": { "turn": {} } }),
    ] {
        let mut s = S::new();
        let mut frame = broken.clone();
        frame["id"] = json!(s.say("a"));
        assert_eq!(told(&s.feed(frame)), [] as [&str; 0], "{broken}");
        assert!(s.0.fatal(), "{broken}");
    }
    let mut s = S::new();
    let id = s.say("a");
    let out = s.feed(json!({ "id": id, "error": null, "result": { "turn": { "id": "tu1" } } }));
    assert_eq!(told(&out), ["said a", "accepted a"]);
}

/// 開始も応答もまだのうちに返事が届いたら、発言を先に会話に出す。
#[test]
fn a_reply_before_the_start_comes_after_the_message() {
    let mut s = S::new();
    let call = s.say("a");
    let out = s.message(Some("th1"), "m");
    let roles = out.events.iter().filter_map(|event| match event {
        DeckEvent::MessageAppended(message) => Some(message.role),
        _ => None,
    });
    let roles: Vec<MessageRole> = roles.collect();
    assert_eq!(roles, [MessageRole::User, MessageRole::Assistant]);
    assert_eq!(told(&s.accept(call, "tu1")), ["accepted a"]);
    assert_eq!(told(&s.completed("th1", "tu1")), ["over a"]);
    // どちらのターンのものか分からない間は、応答まで待つ。
    let mut s = S::new();
    let call = s.say("a");
    s.started(None, "tu0");
    assert_eq!(told(&s.command("tu1", "c")), [] as [&str; 0]);
    assert_eq!(told(&s.accept(call, "tu0")), ["said a", "accepted a"]);
}

/// 応答を待つ間に終わった会話では、結果の合図を出さない。会話に出していない発言は、ターンの終わりも出さない。
#[test]
fn an_exit_before_the_response_tells_no_result() {
    for (started, want) in [(false, &[][..]), (true, &["over a"][..])] {
        let mut s = S::new();
        let call = s.say("a");
        if started {
            s.started(Some("th1"), "tu1");
        }
        assert_eq!(told(&s.0.exit(None, ts(T0))), want);
        assert_eq!(told(&s.accept(call, "tu1")), [] as [&str; 0]);
        s.refuses();
    }
}

/// 期限の見張りは、応答が来るまで、その試行だけを「待っている」と見る。
#[test]
fn only_the_attempt_that_was_asked_is_unanswered() {
    let mut s = S::new();
    let mut ask = |text: &str| {
        let turn = TurnId(text.into());
        let out = s.0.start_turn(text, text, turn, ts(T0)).unwrap();
        let (call, serial) = (start_of(&out).unwrap().0, out.turn_asked.unwrap());
        assert!(s.0.turn_unanswered(serial));
        s.started(Some("th1"), text);
        assert!(s.0.turn_unanswered(serial), "始まっても、応答を待つ");
        s.accept(call, text);
        assert!(!s.0.turn_unanswered(serial));
        s.completed("th1", text);
        serial
    };
    let (first, second) = (ask("a"), ask("b"));
    assert_ne!(first, second);
    s.say("c");
    assert!(!s.0.turn_unanswered(first) && !s.0.turn_unanswered(second));
}

/// 終わりを確かめられない応答では、待ち続けない。
#[test]
fn a_response_that_names_no_new_turn_is_a_violation() {
    let mut s = S::new();
    let call = s.say("a");
    let out = s.feed(json!({ "id": call, "result": { "turn": {} } }));
    assert!(s.0.fatal(), "ターンの ID がない");
    assert!(
        told(&out).is_empty(),
        "会話に出していない発言は、終わりも出さない"
    );

    let mut s = working();
    s.completed("th1", "tu1");
    let call = s.say("b");
    s.completed("th1", "tu1");
    assert!(told(&s.accept(call, "tu1")).is_empty());
    assert!(s.0.fatal(), "前の発言で終わったターン");
}

/// 開始を読めなかった（`threadId` がない）ターンの終わりが、応答より先に届いた。応答で、その発言のターンだけを閉じる。
#[test]
fn an_end_before_the_response_closes_the_turn_when_the_response_names_it() {
    let mut s = S::new();
    let call = s.say("a");
    s.started(None, "tu1");
    assert_eq!(told(&s.completed("th1", "tu1")), [] as [&str; 0]);
    s.refuses();

    // 発言が先、終わりが後。
    let out = s.accept(call, "tu1");
    assert_eq!(told(&out), ["said a", "over a", "accepted a"]);
    assert!(!finished(&out)[0].is_error && s.idle());
    s.say("b");
}

/// 失敗したターンのわけを、終わりより前に1行で出す。利用上限のものは、終わりの理由でほかの失敗と見分けられる（#2172）。
/// 応答より先に終わっても同じ。
#[test]
fn a_failed_turn_says_why_and_tells_the_usage_limit_apart() {
    let failed = |message: &str, info: Value| json!({ "id": "tu1", "status": "failed", "error": { "message": message, "codexErrorInfo": info } });
    let limit = json!("usageLimitExceeded");
    let other = json!({ "httpConnectionFailed": { "httpStatusCode": 500 } });
    for early in [false, true] {
        for (turn, reason, why) in [
            (
                failed("limit\n hit", limit.clone()),
                USAGE_LIMIT,
                Some("limit hit"),
            ),
            (failed("だめ", other.clone()), "failed", Some("だめ")),
            (failed("", Value::Null), "failed", None),
            (json!({ "id": "tu1", "status": "failed" }), "failed", None),
            (
                json!({ "id": "tu1", "status": "completed", "error": { "message": "x" } }),
                "completed",
                None,
            ),
        ] {
            let mut s = S::new();
            let call = s.say("a");
            s.started(None, "tu1");
            if !early {
                s.accept(call, "tu1");
            }
            let mut out = s.note("turn/completed", json!({ "threadId": "th1", "turn": turn }));
            if early {
                assert!(finished(&out).is_empty());
                out = s.accept(call, "tu1");
            }
            let done = finished(&out)[0];
            assert_eq!(done.stop_reason.as_deref(), Some(reason));
            assert_eq!(done.is_error, reason != "completed");
            let said = out.events.iter().filter_map(|event| match event {
                DeckEvent::MessageAppended(said) if said.role == MessageRole::System => Some(said),
                _ => None,
            });
            let said: Vec<String> = said
                .flat_map(|said| &said.blocks)
                .map(|block| match block {
                    deck_api::ContentBlock::Text(text) => text.text.to_string(),
                    other => panic!("{other:?}"),
                })
                .collect();
            let why = why.map(|why| format!("Codex のターンが失敗した：{why}"));
            assert_eq!(said, Vec::from_iter(why), "{early}");
            assert!(s.idle());
        }
    }
}

/// 開始を読めなくても、応答より先に始まった item は、このターンのもの。
#[test]
fn an_item_started_before_the_response_belongs_to_the_turn() {
    let mut s = S::new();
    let call = s.say("a");
    s.started(None, "tu1");
    s.note(
        "item/started",
        json!({ "threadId": "th1", "item": { "type": "agentMessage", "id": "m1" } }),
    );
    s.accept(call, "tu1");
    assert_eq!(messages(&s.message(None, "m1")), 1);
}

/// 応答を待つ間に、前のターンの終わりがもう一度届いても、今の発言のターンは閉じない。
#[test]
fn a_repeated_end_of_an_older_turn_does_not_close_the_new_one() {
    let mut s = working();
    s.completed("th1", "tu1");
    let call = s.say("b");
    assert!(finished(&s.completed("th1", "tu1")).is_empty());
    assert!(finished(&s.accept(call, "tu2")).is_empty());
    s.started(Some("th1"), "tu2");
    assert_eq!(s.interrupts().as_deref(), Some("tu2"));
    assert_eq!(finished(&s.completed("th1", "tu2")).len(), 1);
}

/// 応答の ID が、先に始まったターンと違う。どれを止めればよいか分からないので、続けない。
#[test]
fn a_response_that_names_another_turn_is_a_violation() {
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    s.accept(call, "tu2");
    assert!(s.0.fatal());
}

#[test]
fn a_withdrawn_request_closes_its_card_and_refuses_a_later_answer() {
    let mut s = working();
    let (id, fingerprint) = s.ask(json!(1));
    // 文字列の "1"、別の thread、thread のないもの、知らない ID では閉じない。
    for (thread, rpc) in [
        (Some("th1"), json!("1")),
        (Some("child"), json!(1)),
        (None, json!(1)),
        (Some("th1"), json!(2)),
        (Some("th1"), json!(null)),
    ] {
        assert_eq!(dismissed(&s.resolved(thread, rpc)), 0);
    }
    assert_eq!(s.state(), SessionState::WaitingPermission);

    let out = s.resolved(Some("th1"), json!(1));
    assert_eq!(dismissed(&out), 1);
    assert!(out.replies.is_empty());
    assert_eq!(s.state(), SessionState::Working, "ターンは続いている");
    assert!(!s.0.fatal());
    assert_eq!(
        s.0.answer_approval(&answer(&id, &fingerprint), ts(T0))
            .unwrap_err(),
        ApprovalAnswerSessionError::RpcBindingMissing
    );

    // 同じ ID の新しい要求には、新しいカードが出て、答えられる。
    let (again, fingerprint) = s.ask(json!(1));
    assert_ne!(again, id);
    assert!(
        s.0.answer_approval(&answer(&again, &fingerprint), ts(T0))
            .is_ok()
    );
}

/// 答えを組み立てたあと、書く前に取り下げが届いた。許可は書かない。断りはそのまま書いてよい。
#[test]
fn a_withdrawal_before_the_write_stops_an_allow() {
    let mut s = working();
    let (id, fingerprint) = s.ask(json!(1));
    s.0.answer_approval(&answer(&id, &fingerprint), ts(T0))
        .unwrap();
    assert_eq!(dismissed(&s.resolved(Some("th1"), json!(1))), 0);
    assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Revoked);
    assert_eq!(
        s.0.answer_approval(&answer(&id, &fingerprint), ts(T0))
            .unwrap_err(),
        ApprovalAnswerSessionError::AlreadyConsumed
    );
}

/// 答えを組み立ててから書くまでに起きたことは、許可を止める。期限と契約違反も、同じ1回の検査で見る。
#[test]
fn what_happens_before_the_write_stops_an_allow() {
    type Case = (&'static str, fn(&mut S, &str), BeginSend);
    let cases: [Case; 4] = [
        ("何もない", |_, _| {}, BeginSend::Go),
        (
            "ターンの終わり",
            |s, _| drop(s.completed("th1", "tu1")),
            BeginSend::Revoked,
        ),
        (
            "壊れた行",
            |s, _| drop(s.0.line("{", ts(T0))),
            BeginSend::Revoked,
        ),
        ("取り消し", |s, id| s.0.revoke_send(id), BeginSend::Revoked),
    ];
    for (name, happen, want) in cases {
        let mut s = working();
        let (id, fingerprint) = s.ask(json!(1));
        s.0.answer_approval(&answer(&id, &fingerprint), ts(T0))
            .unwrap();
        happen(&mut s, &id);
        let before = Some(ts(DEADLINE));
        assert_eq!(s.0.begin_send(&id, before, ts(T0)), want, "{name}");
        // 1枚の券は1回だけ。
        assert_eq!(s.0.begin_send(&id, before, ts(T0)), BeginSend::Revoked);
    }
    let mut s = working();
    let (id, fingerprint) = s.ask(json!(1));
    s.0.answer_approval(&answer(&id, &fingerprint), ts(T0))
        .unwrap();
    let begin = s.0.begin_send(&id, Some(ts(DEADLINE)), ts(DEADLINE));
    assert_eq!(begin, BeginSend::Deadline);
    assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Revoked);
}

/// 断りも、ターンが終わるか取り下げられたら書かない。差分が変わっただけなら書く。
#[test]
fn a_refusal_is_not_written_once_the_turn_or_the_request_is_over() {
    type Case = (fn(&mut S), BeginSend);
    let cases: [Case; 3] = [
        (|s| drop(s.completed("th1", "tu1")), BeginSend::Revoked),
        (
            |s| drop(s.resolved(Some("th1"), json!(1))),
            BeginSend::Revoked,
        ),
        (
            |s| {
                s.note(
                    "item/fileChange/patchUpdated",
                    json!({ "threadId": "th1", "itemId": "i", "changes": [] }),
                );
            },
            BeginSend::Go,
        ),
    ];
    for (happen, want) in cases {
        let mut s = working();
        let (id, fingerprint) = s.ask(json!(1));
        let mut deny = answer(&id, &fingerprint);
        deny.choice = ApprovalChoice::Deny;
        s.0.answer_approval(&deny, ts(T0)).unwrap();
        happen(&mut s);
        assert_eq!(s.0.begin_send(&id, None, ts(T0)), want);
    }
}

/// 保存する前の検査は、断る理由を分けて返し、何度呼んでも何も変えない。選べる答えと同じ判定を使う。
#[test]
fn checking_an_answer_before_saving_changes_nothing() {
    use ApprovalChoice::{AllowOnce, Cancel, Deny};
    use ApprovalValidationError as E;
    let all = [AllowOnce, Deny, Cancel];
    for (decisions, cwd, choices) in [
        (json!(["accept", "decline", "cancel"]), "/work", &all[..]),
        (json!(["accept"]), "/work", &[AllowOnce, Cancel]),
        (json!(["accept", "cancel"]), "/work", &[AllowOnce, Cancel]),
        (json!(["decline"]), "/work", &[Deny]),
        (json!(["cancel"]), "/work", &[Cancel]),
        (json!(["accept", "decline"]), "/else", &[Deny]),
        (json!([]), "/work", &[Cancel]),
    ] {
        let mut s = working();
        let out = s.feed(json!({
            "id": 1, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "ls",
                        "cwd": cwd, "availableDecisions": decisions },
        }));
        let (id, fingerprint) = s.card(&out);
        // カードには、検査と同じ版と、選べる答えを付ける。
        let offer = out.events.iter().find_map(|event| match event {
            DeckEvent::AttentionOpened(item) => item.permission.as_ref()?.approval.clone(),
            _ => None,
        });
        let offered = ApprovalOffer {
            generation: LaunchGeneration(1).to_string(),
            fingerprint: fingerprint.clone(),
            choices: choices.iter().map(|choice| choice.name().into()).collect(),
            delivery: None,
        };
        assert_eq!(offer, Some(offered), "{decisions}");
        assert_eq!(s.0.approval_choices(&id), choices, "{decisions}");
        for choice in all {
            let mut asked = answer(&id, &fingerprint);
            asked.choice = choice;
            let want = if choices.contains(&choice) {
                Ok(())
            } else {
                Err(E::ResponseNotAllowed)
            };
            for _ in 0..2 {
                assert_eq!(s.0.validate_approval(&asked, ts(T0)), want, "{decisions}");
            }
            // 期限ちょうどからは、選べない答えでも「期限切れ」。
            let late = s.0.validate_approval(&asked, ts(DEADLINE));
            assert_eq!(late, Err(E::DeadlineElapsed));
        }
        let ok = answer(&id, &fingerprint);
        let wrong = |change: fn(&mut deck_agent::ApprovalAnswer)| {
            let mut asked = ok.clone();
            change(&mut asked);
            s.0.validate_approval(&asked, ts(DEADLINE)).unwrap_err()
        };
        assert_eq!(
            [
                wrong(|a| a.route = deck_agent::ExecutorRoute::ClaudeCode),
                wrong(|a| a.generation = LaunchGeneration(9)),
                wrong(|a| a.fingerprint = "x".into()),
                wrong(|a| a.request_id = "x".into()),
            ],
            [
                E::WrongRoute,
                E::StaleGeneration,
                E::FingerprintMismatch,
                E::RpcBindingMissing,
            ]
        );
        assert_eq!(s.0.consumed_stamps(), 0);
        assert_eq!(s.0.open_approvals(), std::slice::from_ref(&id));
        // 答え終えたら、もう選べない。
        let mut cancel = ok;
        cancel.choice = Cancel;
        s.0.answer_approval(&cancel, ts(T0)).unwrap();
        let again = s.0.validate_approval(&cancel, ts(T0));
        assert_eq!(again, Err(E::AlreadyConsumed));
        assert!(s.0.approval_choices(&id).is_empty());
    }
}

/// 提供元は、片づいた要求の ID を使い回す。新しい要求には新しいカードを出す。返信がまだ使っている間だけは、前の要求の
/// 出し直しとして扱う。
#[test]
fn a_reused_request_id_opens_a_new_card_once_the_reply_is_done() {
    let cards = |out: &SessionOutput| {
        let opened = |event: &&DeckEvent| matches!(event, DeckEvent::AttentionOpened(_));
        out.events.iter().filter(opened).count()
    };
    let request = || {
        json!({
            "id": 1, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "ls", "cwd": "/work" },
        })
    };
    // 片づいたのが、書いている途中か、書き終えたあとか。
    for during in [true, false] {
        let mut s = working();
        let (id, fingerprint) = s.ask(json!(1));
        s.0.answer_approval(&answer(&id, &fingerprint), ts(T0))
            .unwrap();
        assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Go);
        if during {
            s.resolved(Some("th1"), json!(1));
            assert_eq!(cards(&s.feed(request())), 0, "まだ書いている");
            s.0.finish_send(&id);
        } else {
            s.0.finish_send(&id);
            assert_eq!(cards(&s.feed(request())), 0, "まだ片づいていない");
            s.resolved(Some("th1"), json!(1));
        }
        assert_eq!(cards(&s.feed(request())), 1);
    }
    // 片づいた知らせがなくても、ターンが終われば忘れる。答えていないものも、断ったものも同じ。
    for answered in [
        None,
        Some(ApprovalChoice::AllowOnce),
        Some(ApprovalChoice::Deny),
    ] {
        let mut s = working();
        let (id, fingerprint) = s.ask(json!(1));
        if let Some(choice) = answered {
            let mut answer = answer(&id, &fingerprint);
            answer.choice = choice;
            s.0.answer_approval(&answer, ts(T0)).unwrap();
            assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Go);
        }
        s.completed("th1", "tu1");
        s.0.finish_send(&id);
        assert_eq!(cards(&s.feed(request())), 1, "{answered:?}");
    }
}

/// 取り下げと送信を1万回競わせる。`split`：検査と「送り始めた」の記録を、別々のロックで行う。取り下げたときに
/// まだ送り始めていなかったのに、許可が出た回数を返す。
fn race_withdrawal_and_send(rounds: i64, split: bool) -> usize {
    use std::sync::{Barrier, Mutex};
    let s = Mutex::new((working(), false));
    let (ready, middle) = (Barrier::new(2), Barrier::new(2));
    let request = Mutex::new(String::new());
    let mut wrong = 0;
    std::thread::scope(|scope| {
        let (s, ready, middle, request) = (&s, &ready, &middle, &request);
        let writer = scope.spawn(move || {
            for _ in 0..rounds {
                ready.wait();
                let id = request.lock().unwrap().clone();
                let mut locked = s.lock().unwrap();
                let begin = locked.0.0.begin_send(&id, None, ts(T0));
                if split {
                    drop(locked);
                    middle.wait(); // ここで取り下げが届く。
                    middle.wait();
                    locked = s.lock().unwrap();
                }
                locked.1 = begin == BeginSend::Go;
                drop(locked);
                ready.wait();
            }
        });
        for rpc in 0..rounds {
            {
                let mut locked = s.lock().unwrap();
                locked.1 = false;
                let (id, fingerprint) = locked.0.ask(json!(rpc));
                let answer = answer(&id, &fingerprint);
                locked.0.0.answer_approval(&answer, ts(T0)).unwrap();
                *request.lock().unwrap() = id;
            }
            ready.wait();
            if split {
                middle.wait();
            } else if rpc % 2 == 0 {
                std::thread::yield_now();
            }
            let sent_before = {
                let mut locked = s.lock().unwrap();
                locked.0.resolved(Some("th1"), json!(rpc));
                locked.1
            };
            if split {
                middle.wait();
            }
            ready.wait();
            let mut locked = s.lock().unwrap();
            wrong += usize::from(!sent_before && locked.1);
            let id = request.lock().unwrap().clone();
            locked.0.0.finish_send(&id);
        }
        writer.join().unwrap();
    });
    wrong
}

#[test]
fn a_withdrawal_and_a_write_never_both_win() {
    assert_eq!(race_withdrawal_and_send(10_000, false), 0);
    // 検査と記録を分けると、この数え方で必ず見つかる。
    assert_eq!(race_withdrawal_and_send(10, true), 10);
}

fn answer(id: &str, fingerprint: &str) -> deck_agent::ApprovalAnswer {
    deck_agent::ApprovalAnswer {
        route: deck_agent::ExecutorRoute::CodexAppServer,
        session: SessionId("s".into()),
        generation: LaunchGeneration(1),
        request_id: id.into(),
        fingerprint: fingerprint.into(),
        decided_by: "u".into(),
        decided_at: ts(T0),
        choice: ApprovalChoice::AllowOnce,
        deadline: ts(DEADLINE),
        stamp: None,
    }
}

// ---- 選べる答えの変化 --------------------------------------------------------------------------

/// `out` で知らせた、選べる答え。どれもカード `id` のもの。
fn offered(out: &SessionOutput, id: &str) -> Vec<Vec<ApprovalChoice>> {
    let told = out.signals.iter().filter_map(|signal| match signal {
        ExecutorSignal::ApprovalChoices {
            attention,
            generation,
            choices,
        } => {
            assert_eq!(attention.0, format!("permission:s:{id}"));
            assert_eq!(*generation, LaunchGeneration(1));
            Some(choices.clone())
        }
        _ => None,
    });
    told.collect()
}

const ALLOWING: [ApprovalChoice; 3] = [
    ApprovalChoice::AllowOnce,
    ApprovalChoice::Deny,
    ApprovalChoice::Cancel,
];

/// 選べる答えが変わったときだけ、1回知らせる。閉じたカードのことは知らせない。
#[test]
fn a_change_of_the_choices_is_told_once() {
    let mut s = working();
    let out = s.request_in("tu1", json!(1));
    let (id, _) = s.card(&out);
    assert_eq!(s.0.approval_choices(&id), ALLOWING);
    let none: [Vec<ApprovalChoice>; 0] = [];
    assert_eq!(
        offered(&out, &id),
        none,
        "開いたときの値は、カードに付いている"
    );
    assert_eq!(offered(&s.message(Some("th1"), "m1"), &id), none);
    // 「止める」で、許可だけが外れる。
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    assert_eq!(offered(&out, &id), [ALLOWING[1..].to_vec()]);
    assert_eq!(offered(&s.message(Some("th1"), "m2"), &id), none);
    assert_eq!(offered(&s.0.interrupt("r", ts(T0)).unwrap(), &id), none);
    // ターンが終わると、カードごと閉じる。
    let out = s.completed("th1", "tu1");
    assert_eq!((dismissed(&out), offered(&out, &id)), (1, none.to_vec()));
}

/// 応答より先に来た要求は、応答が来てから許可できる。
#[test]
fn a_request_before_the_response_can_be_allowed_after_it() {
    let mut s = S::new();
    let call = s.say("a");
    let (id, _) = s.ask(json!(1));
    assert_eq!(s.0.approval_choices(&id), ALLOWING[1..]);
    let mut out = s.accept(call, "tu1");
    let mut told = offered(&out, &id);
    out = s.started(Some("th1"), "tu1");
    told.extend(offered(&out, &id));
    assert_eq!(told, [ALLOWING.to_vec()]);
    assert_eq!(s.0.approval_choices(&id), ALLOWING);
}

// ---- 「止める」（#90 設計 v2.9l 2.6） ----------------------------------------------------------

/// 「止める」を頼み、出した `turn/interrupt` のターンを返す。
fn stop(s: &mut S) -> Vec<String> {
    interrupted(&s.0.interrupt("r", ts(T0)).unwrap())
}

fn interrupted(out: &SessionOutput) -> Vec<String> {
    out.replies
        .iter()
        .map(|reply| serde_json::from_str::<Value>(reply).unwrap())
        .filter(|frame| frame["method"] == "turn/interrupt")
        .map(|frame| frame["params"]["turnId"].as_str().unwrap().into())
        .collect()
}

fn target(turn: &str) -> deck_agent::RecoveryTarget {
    deck_agent::RecoveryTarget {
        session_id: SessionId("s".into()),
        generation: LaunchGeneration(1),
        turn_id: Some(deck_agent::ProviderTurnId(turn.into())),
    }
}

/// 「止める」と許可の、4つの順番。先に止めたら、許可は1件も出ない。
#[test]
fn a_stop_and_an_allow_are_ordered() {
    use ApprovalAnswerPlan as P;
    let asked = || {
        let mut s = working();
        let (id, fingerprint) = s.ask(json!(1));
        let answer = answer(&id, &fingerprint);
        (s, id, answer)
    };
    // 止める → 確定。
    let (mut s, id, allow) = asked();
    assert_eq!(stop(&mut s), ["tu1"]);
    let refused = Err(ApprovalValidationError::ResponseNotAllowed);
    assert_eq!(s.0.validate_approval(&allow, ts(T0)), refused);
    assert!(
        !s.0.approval_choices(&id)
            .contains(&ApprovalChoice::AllowOnce)
    );
    // 確定 → 止める → 消費。
    let (mut s, _, allow) = asked();
    assert_eq!(s.0.validate_approval(&allow, ts(T0)), Ok(()));
    stop(&mut s);
    let plan = s.0.answer_approval(&allow, ts(T0)).unwrap();
    assert!(matches!(plan, P::AbortBeforeReply { .. }));
    // 消費 → 止める → 書き始め。
    let (mut s, id, allow) = asked();
    s.0.answer_approval(&allow, ts(T0)).unwrap();
    stop(&mut s);
    assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Revoked);
    // 書き始め → 止める。
    let (mut s, id, allow) = asked();
    s.0.answer_approval(&allow, ts(T0)).unwrap();
    assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Go);
    assert_eq!(stop(&mut s), ["tu1"]);
    s.0.finish_send(&id);
    // 消費 → 別のターンに替わる → 止める → 元のターンに戻る → 書き始め。
    let (mut s, id, allow) = asked();
    s.0.answer_approval(&allow, ts(T0)).unwrap();
    s.started(Some("th1"), "tu2");
    assert_eq!(stop(&mut s), ["tu2"]);
    s.started(Some("th1"), "tu1");
    assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Revoked);
    // 断りは、止めたあとでも書く。
    let (mut s, id, mut deny) = asked();
    deny.choice = ApprovalChoice::Deny;
    s.0.answer_approval(&deny, ts(T0)).unwrap();
    stop(&mut s);
    assert_eq!(s.0.begin_send(&id, None, ts(T0)), BeginSend::Go);
}

/// 始まると分かる前の「止める」は、`turn/started` を待って1回だけ送る。応答だけでは送らない。
#[test]
fn a_stop_waits_for_the_turn_to_start() {
    // 応答が先。応答の前と後に、2回ずつ止める。
    let mut s = S::new();
    let call = s.say("a");
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    let serial = out.stop_started.expect("期限を計り始める");
    assert!(interrupted(&out).is_empty() && s.0.stop_open(serial));
    // 要求が届いていないので、tu1 がこの発言のものかは、まだ分からない。
    assert!(!s.0.stopping(&target("tu1")));
    assert!(s.0.interrupt("r", ts(T0)).unwrap().stop_started.is_none());
    assert!(interrupted(&s.accept(call, "tu1")).is_empty());
    assert!(stop(&mut s).is_empty());
    assert_eq!(interrupted(&s.started(Some("th1"), "tu1")), ["tu1"]);
    assert!(stop(&mut s).is_empty() && s.0.stop_open(serial));
    s.completed("th1", "tu1");
    assert!(!s.0.stop_open(serial) && !s.0.stopping(&target("tu1")));

    // 開始が先。
    let mut s = S::new();
    let call = s.say("a");
    stop(&mut s);
    assert_eq!(interrupted(&s.started(Some("th1"), "tu1")), ["tu1"]);
    assert!(interrupted(&s.accept(call, "tu1")).is_empty());

    // 開始が先なら、応答の前でも許可できる。
    let mut s = S::new();
    s.say("a");
    s.started(Some("th1"), "tu1");
    let (id, _) = s.ask(json!(1));
    assert!(
        s.0.approval_choices(&id)
            .contains(&ApprovalChoice::AllowOnce)
    );

    // 応答のあとに止める。
    let mut s = S::new();
    let call = s.say("a");
    s.accept(call, "tu1");
    assert!(stop(&mut s).is_empty() && stop(&mut s).is_empty());
    assert_eq!(interrupted(&s.started(Some("th1"), "tu1")), ["tu1"]);

    // `threadId` のない開始は、応答の ID で分かる。応答のあとなら、今のターンの ID で分かる。
    let mut s = S::new();
    let call = s.say("a");
    assert!(interrupted(&s.started(None, "tu1")).is_empty());
    stop(&mut s);
    let out = s.accept(call, "tu1");
    assert_eq!(interrupted(&out), ["tu1"]);
    assert_eq!(told(&out), ["said a", "accepted a"]);
    let mut s = S::new();
    let call = s.say("a");
    s.accept(call, "tu1");
    stop(&mut s);
    assert!(interrupted(&s.started(None, "other")).is_empty());
    assert_eq!(interrupted(&s.started(None, "tu1")), ["tu1"]);
}

/// 始まらなかったか、もう終わっている発言には、印を残さない。次の発言を渡せる。
#[test]
fn a_stop_does_not_outlive_its_turn() {
    // 断られた。
    let mut s = S::new();
    let call = s.say("a");
    stop(&mut s);
    s.refuses();
    let out = s.fail(call);
    assert!(interrupted(&out).is_empty());
    assert_eq!(told(&out), ["rejected a: no"]);
    let next = s.say("b");
    s.accept(next, "tu2");
    s.started(Some("th1"), "tu2");
    assert!(!s.0.stopping(&target("tu2")));
    let (id, _) = s.ask_in("tu2", json!(2));
    assert!(
        s.0.approval_choices(&id)
            .contains(&ApprovalChoice::AllowOnce)
    );

    // 開始に `threadId` がなく、応答より先に終わった。止めたのが、終わる前でも後でも。
    for stop_first in [true, false] {
        let mut s = S::new();
        let call = s.say("a");
        s.started(None, "tu1");
        if stop_first {
            stop(&mut s);
        }
        s.completed("th1", "tu1");
        if !stop_first {
            assert!(stop(&mut s).is_empty());
        }
        s.refuses();
        let out = s.accept(call, "tu1");
        assert!(interrupted(&out).is_empty());
        assert_eq!(told(&out), ["said a", "over a", "accepted a"]);
        s.say("b");
    }

    // 始まってから止め、応答がエラーだった。ターンが動いていたかもしれないので、続けない。許可もできない。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    assert_eq!(stop(&mut s), ["tu1"]);
    let (id, _) = s.ask(json!(1));
    assert!(
        !s.0.approval_choices(&id)
            .contains(&ApprovalChoice::AllowOnce)
    );
    let out = s.fail(call);
    assert_eq!((told(&out), dismissed(&out)), (vec!["over a".into()], 1));
    assert!(s.0.fatal() && s.0.approval_choices(&id).is_empty());

    // 開始を見ないまま終わったターンの応答で、印を消す。
    let mut s = S::new();
    let call = s.say("a");
    let serial = s.0.interrupt("r", ts(T0)).unwrap().stop_started.unwrap();
    s.completed("th1", "tu1");
    s.accept(call, "tu1");
    assert!(!s.0.stop_open(serial));
    s.say("b");

    // 前の発言のターンが後から見えて終わっても、「止める」は消えない。止めたのが、終わる前でも後でも。
    for stop_first in [true, false] {
        let mut s = S::new();
        let call = s.say("a");
        s.fail(call);
        let call = s.say("b");
        s.started(None, "tu0");
        if stop_first {
            stop(&mut s);
        }
        s.completed("th1", "tu0");
        if !stop_first {
            stop(&mut s);
        }
        assert!(interrupted(&s.started(Some("th1"), "tu1")).is_empty());
        // どのターンか決まるまで、許可は選べない。
        let (id, _) = s.ask(json!(2));
        assert!(
            !s.0.approval_choices(&id)
                .contains(&ApprovalChoice::AllowOnce)
        );
        assert_eq!(interrupted(&s.accept(call, "tu1")), ["tu1"], "{stop_first}");
        let (id, _) = s.ask(json!(1));
        assert!(
            !s.0.approval_choices(&id)
                .contains(&ApprovalChoice::AllowOnce)
        );
    }

    // 始まって終わったあと、応答の前に止めた。後から始まる別のターンは止めない。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    s.completed("th1", "tu1");
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    assert!(out.replies.is_empty() && out.stop_started.is_none());
    assert!(interrupted(&s.started(Some("th1"), "tu2")).is_empty());
    // 正しい応答が遅れて来ても、受け付けられたことが分かるだけ。
    s.accept(call, "tu1");
    assert!(!s.0.fatal());
    assert_eq!(stop(&mut s), ["tu2"]);

    // 止めた発言が、開始の `threadId` がないまま終わった。印は、後から始まる別のターンに移らない。
    let mut s = S::new();
    let call = s.say("a");
    s.started(None, "tu1");
    stop(&mut s);
    s.completed("th1", "tu1");
    assert!(interrupted(&s.started(Some("th1"), "tu2")).is_empty());
    assert!(!s.0.stopping(&target("tu2")));
    // 正しい応答なので、契約違反にしない。
    s.accept(call, "tu1");
    assert!(!s.0.fatal());

    // 開始を見たターンに戻ったら、「止める」ですぐ中断を出す。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu2");
    s.accept(call, "tu1");
    assert_eq!(stop(&mut s), ["tu1"]);

    // 応答の前に2回止めても、1つにまとめる。中断は1回で、期限は先に頼んだほうのまま。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    assert_eq!(interrupted(&out), ["tu1"]);
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu2");
    let again = s.0.interrupt("r", ts(T0)).unwrap().stop_started;
    assert!(interrupted(&s.accept(call, "tu1")).is_empty());
    assert!(s.0.stop_open(out.stop_started.unwrap()));
    assert!(!s.0.stop_open(again.unwrap()));
    s.completed("th1", "tu1");
    s.say("b");

    // どちらの開始か分からないまま応答がエラーなら、動いているターンに中断を向けず、会話ごと終わらせる。
    let mut s = S::new();
    let call = s.say("a");
    stop(&mut s);
    s.started(None, "tu0");
    assert!(interrupted(&s.started(Some("th1"), "tu1")).is_empty());
    let out = s.fail(call);
    assert!(interrupted(&out).is_empty() && told(&out).is_empty());
    assert!(s.0.fatal());

    // 頼んでいないターンも混ざって、応答の前に両方終わった。発言の終わりは1回だけ知らせる。
    let mut s = S::new();
    let call = s.say("a");
    s.started(None, "tu1");
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu1");
    assert!(told(&s.completed("th1", "tu2")).is_empty());
    let out = s.accept(call, "tu1");
    assert_eq!(told(&out), ["said a", "over a", "accepted a"]);

    // 今のターンが別のものになっていても、応答待ちの発言も止める。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    s.started(Some("th1"), "tu2");
    assert_eq!(stop(&mut s), ["tu2"]);
    s.completed("th1", "tu2");
    assert_eq!(interrupted(&s.accept(call, "tu1")), ["tu1"]);

    // `threadId` のない開始が先なら、後から始まったターンを、この発言のものと決めない。
    let mut s = S::new();
    let call = s.say("a");
    s.started(None, "tu1");
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu1");
    s.accept(call, "tu1");
    assert!(!s.0.fatal());

    // 先に始まったターンが動いているのに、別のターンの応答が来た。どれを待てばよいか分からない。
    let mut s = S::new();
    let call = s.say("a");
    s.started(Some("th1"), "tu1");
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu2");
    s.accept(call, "tu2");
    assert!(s.0.fatal());
}

/// 応答の前に開いたカードを、「止める」の後で取り消しても、止めている途中として扱う。応答が来れば、許可は選べない。
#[test]
fn a_card_opened_before_the_response_belongs_to_the_stopped_turn() {
    let mut s = S::new();
    let call = s.say("a");
    stop(&mut s);
    let (id, _) = s.ask(json!(1));
    assert!(s.0.stopping(&target("tu1")));
    s.accept(call, "tu1");
    assert!(s.0.stopping(&target("tu1")));
    let choices = s.0.approval_choices(&id);
    assert_eq!(choices, [ApprovalChoice::Deny, ApprovalChoice::Cancel]);
    // 「止める」がまだなくても、回収の中断は、応答待ちの発言に向く。
    let mut s = S::new();
    let call = s.say("a");
    s.ask(json!(1));
    let out = s.0.interrupt_target("r", &target("tu1"), ts(T0)).unwrap();
    assert!(out.stop_started.is_some() && s.0.stopping(&target("tu1")));
    s.accept(call, "tu1");
    assert_eq!(interrupted(&s.started(Some("th1"), "tu1")), ["tu1"]);

    // 別の世代・別のセッション・終わったターン・前の発言のカードは、応答待ちの発言のものではない。
    let mut s = S::new();
    let call = s.say("a");
    s.ask(json!(1));
    let mut other = target("tu1");
    other.generation = LaunchGeneration(2);
    let mut others = vec![other, target("tu1")];
    others[1].session_id = SessionId("x".into());
    s.ask_in("tu0", json!(2));
    s.completed("th1", "tu0");
    others.push(target("tu0"));
    let none = |s: &mut S, target: &deck_agent::RecoveryTarget| {
        let out = s.0.interrupt_target("r", target, ts(T0)).unwrap();
        out.stop_started.is_none() && out.replies.is_empty()
    };
    assert!(others.iter().all(|other| none(&mut s, other)));
    stop(&mut s);
    assert!(s.0.stopping(&target("tu1")));
    assert!(!others.iter().any(|other| s.0.stopping(other)));
    // この発言のターンが終わった後の発言にも、前のカードの中断は向かない。
    s.completed("th1", "tu1");
    s.accept(call, "tu1");
    s.say("b");
    assert!(none(&mut s, &target("tu1")) && !s.0.stopping(&target("tu1")));
    // 応答を待つ間に要求が来ていたのに断られたら、続けない。
    let mut s = S::new();
    let call = s.say("a");
    s.ask(json!(1));
    assert_eq!(told(&s.fail(call)), ["over a"]);
    assert!(s.0.fatal());
    let late = s.0.interrupt_target("r", &target("tu1"), ts(T0));
    assert!(late.is_err());

    // 今のターンのものではない要求は、許可できない。
    let mut s = working();
    stop(&mut s);
    assert!(s.0.stopping(&target("tu1")));
    assert!(!others.iter().any(|other| s.0.stopping(other)));
    let mut s = working();
    let (id, _) = s.ask_in("tu9", json!(1));
    assert!(
        !s.0.approval_choices(&id)
            .contains(&ApprovalChoice::AllowOnce)
    );
}

/// 前のターンの終わりを見ないうちに、別のターンも止めた。両方が終わるまで、手が空いたと言わず、次の発言を始めない。
#[test]
fn two_stopped_turns_are_both_awaited() {
    let mut s = working();
    assert_eq!(stop(&mut s), ["tu1"]);
    s.started(Some("th1"), "tu2");
    assert!(s.0.stopping(&target("tu1")) && !s.0.stopping(&target("tu2")));
    assert_eq!(stop(&mut s), ["tu2"]);
    s.refuses();
    s.completed("th1", "tu2");
    assert_eq!(s.state(), SessionState::Working);
    s.refuses();
    // 手が空いたことは、出来事で分かる。
    let out = s.completed("th1", "tu1");
    let idle = |event: &DeckEvent| matches!(event, DeckEvent::SessionUpdated(s) if s.state == SessionState::Idle);
    assert!(out.events.iter().any(idle) && s.idle());
    s.say("next");
}

/// 動いているものがなければ、「止める」は何もせずに成功する。準備の前に始まったターンは、頼んでいないので断る。
#[test]
fn nothing_to_stop_and_nothing_asked_for() {
    let mut s = S::new();
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    assert!(out.replies.is_empty() && out.stop_started.is_none());
    s.say("a");

    let mut session = CodexAppServerExecutor::new(test_profile()).session(
        &LaunchSpec::work("/work"),
        SessionId("s".into()),
        HostId("h".into()),
        0,
    );
    session.set_generation(LaunchGeneration(1));
    let mut early = S(session);
    // thread は決まったが、2回目の読み返しが終わっていない。
    make_ready_until_thread(early.0.as_mut(), "/work");
    assert!(!early.0.fatal());
    early.started(Some("th1"), "tu1");
    assert!(early.0.fatal());
}

/// 検査に通っても、終わる途中の会話は始めない。検査の段でなくても始めない。
#[test]
fn a_session_that_is_ending_is_not_admitted() {
    type Before = fn(&mut dyn ExecutorSession);
    let ways: [Before; 4] = [
        |s| make_ready_until_thread(s, "/work"),
        |s| make_ready(s, "/work"),
        |s| {
            make_ready_until_inputs(s, "/work");
            s.set_closing();
        },
        |s| {
            make_ready_until_inputs(s, "/work");
            s.exit(None, ts(T0));
        },
    ];
    for before in ways {
        let mut session = CodexAppServerExecutor::new(test_profile()).session(
            &LaunchSpec::work("/work"),
            SessionId("s".into()),
            HostId("h".into()),
            0,
        );
        before(session.as_mut());
        for prompt in [None, Some("go")] {
            let turn = prompt.map(|text| (deck_api::TurnId("t".into()), text));
            assert!(session.admit(turn, ts(T0)).is_none());
        }
    }
}

/// 提供元が、頼んでいないターンを混ぜ、通知と応答をどの順で送っても：「止める」を受け付けた発言は、終わるまで許可
/// できず、中断は1回まで。止めていない発言は中断しない。止めた発言のコマンドが残る間は、止まったとしない。全部終われば、次の
/// 発言を渡せる。発言は1回だけ、そのターンの終わりより前に出る。断った発言は、会話に何も出さない。手が空いたと言う間は、いつも渡せる。
#[test]
fn a_stop_is_kept_in_any_order() {
    #[derive(Default)]
    struct Turn {
        id: String,
        /// `turn/start` の RPC。応答が済めば `None`。
        call: Option<i64>,
        mine: bool,
        failed: bool,
        seen: bool,
        over: bool,
        stopped: bool,
        /// 応答を待つ間に止めた。
        held: bool,
        /// 止めた発言のものと取り違えてよい。
        mistaken: bool,
        interrupts: usize,
    }
    fn watch(turns: &mut Vec<Turn>, out: &SessionOutput, log: &[String]) {
        for turn in interrupted(out) {
            let turn = turns.iter_mut().find(|t| t.id == turn).unwrap();
            turn.interrupts += 1;
            let asked = turn.stopped || turn.mistaken;
            let fair = asked && turn.seen && !turn.over && turn.interrupts == 1;
            assert!(fair, "{}: {log:?}", turn.id);
        }
        if let Some((call, _)) = start_of(out) {
            turns.push(Turn {
                id: format!("t{}", turns.len()),
                call: Some(call),
                mine: true,
                ..Turn::default()
            });
        }
    }
    /// 試行ごとに見たもの。
    #[derive(Default)]
    struct Told {
        said: HashSet<String>,
        over: HashSet<String>,
        accepted: HashSet<String>,
        rejected: HashSet<String>,
    }
    impl Told {
        fn hear(&mut self, out: &SessionOutput, log: &[String]) {
            for line in told(out) {
                let (what, id) = line.split_once(' ').unwrap();
                let id = id.split(':').next().unwrap().to_string();
                let said = self.said.contains(&id);
                let new = match what {
                    // 頼んでいないターンの終わり。
                    "over" if id == "-" => true,
                    "said" => !self.rejected.contains(&id) && self.said.insert(id),
                    "over" => said && self.over.insert(id),
                    "accepted" => said && self.accepted.insert(id),
                    "rejected" => !said && self.rejected.insert(id),
                    _ => false,
                };
                assert!(new, "{line}: {log:?}");
            }
        }
    }
    let (mut kept, mut finished) = (0, 0);
    let (mut accepted, mut rejected, mut unsure) = (0, 0, 0);
    for seed in 0..3000_u64 {
        // 3回に1回は、頼んだターンだけで、失敗もしない。
        let ordinary = seed % 3 == 0;
        let mut serials = Vec::new();
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roll = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state >> 33).unwrap() % n
        };
        let mut s = S::new();
        let mut turns: Vec<Turn> = Vec::new();
        let mut log = Vec::new();
        let mut current = String::new();
        // 動いているコマンドと、始めたターン。裏の端末の口への、答えていない要求。
        let mut commands: Vec<(String, String)> = Vec::new();
        let mut asked: Vec<(String, i64)> = Vec::new();
        // 口が失敗した。終わりの知らせが来なければ、期限で回収する。
        let mut doomed = false;
        let mut seen = Told::default();
        // 今の発言を渡してから、何も届いていない。
        let mut quiet = false;
        for step in 0..32 {
            let pick = roll(turns.len().max(1));
            let what = roll(15);
            let live = |t: &Turn| !t.over;
            // 応答を待つ間に始まったターンは、応答が来るまで、その発言のものとみなす。
            let waiting = |t: &Turn| t.call.is_some() && t.held;
            let waiting = turns.iter().any(waiting);
            let extra = turns.iter().filter(|t| !t.mine).count();
            let out = match (what, turns.get_mut(pick)) {
                (10, Some(turn)) if live(turn) && turn.id == current => {
                    let item = format!("c{step}");
                    log.push(format!("command {} {item}", turn.id));
                    let out = s.command(&turn.id, &item);
                    commands.push((item, turn.id.clone()));
                    out
                }
                (14, Some(turn)) if live(turn) && turn.call.is_some() && !ordinary => {
                    // 開始より先に、コマンドが届く。
                    let item = format!("c{step}");
                    log.push(format!("early command {} {item}", turn.id));
                    quiet = false;
                    let out = s.command(&turn.id, &item);
                    commands.push((item, turn.id.clone()));
                    out
                }
                (11, _) if !commands.is_empty() => {
                    let (item, _) = commands.swap_remove(roll(commands.len()));
                    log.push(format!("command over {item}"));
                    s.command_over(Some("th1"), &item)
                }
                (12, _) if !asked.is_empty() => {
                    let (method, id) = asked.remove(0);
                    let failed = roll(4) == 0;
                    log.push(format!("{method} {}", if failed { "error" } else { "ok" }));
                    doomed |= failed;
                    if failed {
                        s.feed(json!({ "id": id, "error": { "code": 1, "message": "no" } }))
                    } else if method == "clean" {
                        // 終わりの知らせは来ない。まれに、止め損ねる。
                        commands.retain(|_| roll(4) == 0);
                        s.feed(json!({ "id": id, "result": {} }))
                    } else {
                        let items: Vec<&str> = commands.iter().map(|c| c.0.as_str()).collect();
                        s.listed(id, &items)
                    }
                }
                (13, _) => {
                    let serials = serials.iter();
                    let outs = serials.map(|serial| s.0.recheck_stop(*serial));
                    outs.fold(SessionOutput::default(), |mut all, out| {
                        all.replies.extend(out.replies);
                        all.events.extend(out.events);
                        all.signals.extend(out.signals);
                        all
                    })
                }
                (0, _) if step < 26 => {
                    if s.0.busy() {
                        s.refuses();
                        continue;
                    }
                    log.push("say".into());
                    quiet = true;
                    let id = format!("x{step}");
                    let turn = TurnId(id.clone());
                    s.0.start_turn("x", &id, turn, ts(T0)).unwrap()
                }
                (1, _) if extra < 2 && !ordinary => {
                    let id = format!("u{}", turns.len());
                    turns.push(Turn {
                        id,
                        ..Turn::default()
                    });
                    continue;
                }
                (2, _) => {
                    log.push("stop".into());
                    // 今のターンと、応答を待っている発言を止める。
                    for turn in &mut turns {
                        turn.held |= turn.call.is_some();
                        turn.stopped |= live(turn) && (turn.call.is_some() || turn.id == current);
                    }
                    s.0.interrupt("r", ts(T0)).unwrap()
                }
                (3 | 4, Some(turn)) if live(turn) => {
                    let thread = (what == 3).then_some("th1");
                    log.push(format!("started {thread:?} {}", turn.id));
                    turn.seen = true;
                    quiet = false;
                    turn.mistaken |= waiting;
                    let id = turn.id.clone();
                    if thread.is_some() {
                        current.clone_from(&id);
                    }
                    s.started(thread, &id)
                }
                (5, Some(turn)) if live(turn) && (turn.seen || turn.mine) => {
                    log.push(format!("completed {}", turn.id));
                    turn.over = true;
                    quiet = false;
                    let id = turn.id.clone();
                    s.completed("th1", &id)
                }
                (6..=8, Some(turn)) if turn.call.is_some() => {
                    log.push(format!("response {}", turn.id));
                    let (call, id) = (turn.call.take().unwrap(), turn.id.clone());
                    if live(turn) {
                        current.clone_from(&id);
                    }
                    s.accept(call, &id)
                }
                (9, Some(turn)) if turn.call.is_some() && !ordinary && roll(3) == 0 => {
                    log.push(format!("error {}", turn.id));
                    turn.failed = true;
                    let call = turn.call.take().unwrap();
                    let out = s.fail(call);
                    // 何も見ていないときだけ、断られたと言う。
                    assert_eq!((out.signals.len(), s.0.fatal()), (quiet.into(), !quiet));
                    rejected += usize::from(quiet);
                    unsure += usize::from(!quiet);
                    out
                }
                _ => continue,
            };
            watch(&mut turns, &out, &log);
            seen.hear(&out, &log);
            if s.state() == SessionState::Idle {
                assert!(s.idle(), "{log:?}");
            }
            serials.extend(out.stop_started);
            asked.extend(terminals(&out));
            assert!(asked.len() <= 1, "同時に1つまで: {log:?}");
            assert!(asked.is_empty() || !serials.is_empty(), "{log:?}");
            for turn in turns.iter().filter(|t| ordinary && t.stopped && t.over) {
                // 止めたターンのコマンドが動いている間は、止まったとしない。
                let left = commands.iter().any(|command| command.1 == turn.id);
                assert!(!left || s.0.busy(), "{}: {log:?}", turn.id);
            }
            let strange = turns.iter().any(|t| !t.mine || t.failed);
            if s.0.fatal() {
                assert!(strange, "ふつうの順番は、契約違反にしない: {log:?}");
                break;
            }
            for (at, turn) in turns.iter().enumerate() {
                if turn.mine && turn.stopped && !turn.failed && !turn.over {
                    kept += 1;
                    let watched = serials.iter().any(|serial| s.0.stop_open(*serial));
                    // 応答の前に頼んでいないターンと取り違えていれば、応答が契約違反になって回収する。
                    let mistaken = turn.call.is_some() && strange;
                    assert!(watched || mistaken, "期限を計っている: {log:?}");
                    if turn.call.is_none() && turn.seen && turn.id == current {
                        assert_eq!(turn.interrupts, 1, "{}: {log:?}", turn.id);
                    }
                    let rpc = json!(step * 100 + at);
                    quiet = false;
                    let out = s.request_in(&turn.id, rpc.clone());
                    seen.hear(&out, &log);
                    let (card, _) = s.card(&out);
                    let allow = s.0.approval_choices(&card);
                    let allow = allow.contains(&ApprovalChoice::AllowOnce);
                    assert!(!allow, "{}: {log:?}", turn.id);
                    let params = json!({ "threadId": "th1", "requestId": rpc });
                    s.note("serverRequest/resolved", params);
                }
            }
        }
        // 残りを全部終わらせると、次の発言を渡せる。
        while !s.0.fatal() {
            let open = turns.iter_mut().find(|t| t.call.is_some() || !t.over);
            let out = if let Some((method, id)) = asked.pop() {
                log.push(format!("last {method}"));
                match method.as_str() {
                    "clean" => s.feed(json!({ "id": id, "result": {} })),
                    _ => s.listed(id, &[]),
                }
            } else if let Some(turn) = open {
                let id = turn.id.clone();
                if let Some(call) = turn.call.take() {
                    log.push(format!("response {id}"));
                    s.accept(call, &id)
                } else {
                    log.push(format!("completed {id}"));
                    turn.over = true;
                    s.completed("th1", &id)
                }
            } else if let Some((item, _)) = commands.pop() {
                s.command_over(Some("th1"), &item)
            } else {
                break;
            };
            watch(&mut turns, &out, &log);
            seen.hear(&out, &log);
            asked.extend(terminals(&out));
            for serial in &serials {
                asked.extend(terminals(&s.0.recheck_stop(*serial)));
            }
        }
        accepted += seen.accepted.len();
        if !s.0.fatal() && !doomed {
            finished += 1;
            // 受け付けられた発言は、どれも会話に出て、終わった。
            assert_eq!(seen.said, seen.accepted, "{log:?}");
            assert_eq!(seen.over, seen.accepted, "{log:?}");
            assert!(s.idle(), "{log:?}");
            s.say("last");
        }
    }
    assert!(kept > 1000 && finished > 1000, "{kept} {finished}");
    let results = [accepted, rejected, unsure];
    assert!(results.iter().all(|n| *n > 50), "{results:?}");
}

// ---- 止めた後に残ったコマンド（#90 設計 v2.9l 2.6） ---------------------------------------------

/// 残ったコマンドを止める口の要求（`clean` か `list`、RPC の ID）。
fn terminals(out: &SessionOutput) -> Vec<(String, i64)> {
    let frames = out.replies.iter();
    frames
        .map(|reply| serde_json::from_str::<Value>(reply).unwrap())
        .filter_map(|frame| {
            let method = frame["method"].as_str()?;
            let method = method.strip_prefix("thread/backgroundTerminals/")?;
            assert_eq!(frame["params"], json!({ "threadId": "th1" }));
            Some((method.to_string(), frame["id"].as_i64().unwrap()))
        })
        .collect()
}

impl S {
    fn command(&mut self, turn: &str, item: &str) -> SessionOutput {
        let item = json!({ "type": "commandExecution", "id": item, "status": "inProgress" });
        self.note(
            "item/started",
            json!({ "threadId": "th1", "turnId": turn, "item": item }),
        )
    }

    fn command_over(&mut self, thread: Option<&str>, item: &str) -> SessionOutput {
        let item = json!({ "type": "commandExecution", "id": item, "status": "completed" });
        self.note("item/completed", on(thread, json!({ "item": item })))
    }

    /// `out` が出した `clean` に答え、続けて出た `list` の ID を返す。
    fn cleaned(&mut self, out: &SessionOutput) -> i64 {
        let [(method, id)] = &terminals(out)[..] else {
            panic!("clean が1件: {:?}", out.replies);
        };
        assert_eq!(method, "clean");
        let out = self.feed(json!({ "id": id, "result": {} }));
        let [(method, id)] = &terminals(&out)[..] else {
            panic!("list が1件: {:?}", out.replies);
        };
        assert_eq!(method, "list");
        *id
    }

    fn listed(&mut self, id: i64, items: &[&str]) -> SessionOutput {
        let data: Vec<Value> = items.iter().map(|id| json!({ "itemId": id })).collect();
        self.feed(json!({ "id": id, "result": { "data": data, "nextCursor": null } }))
    }

    /// 前のターン tu1 が裏にコマンド `dev` を残して、ふつうに終わった。
    fn with_leftover() -> Self {
        let mut s = working();
        s.command("tu1", "dev");
        let out = s.completed("th1", "tu1");
        assert!(terminals(&out).is_empty());
        s
    }

    /// 次の発言を tu2 として始める。
    fn next_turn(&mut self) {
        let call = self.say("b");
        self.accept(call, "tu2");
        self.started(Some("th1"), "tu2");
    }
}

/// 利用者が止めたターンがコマンドを残したら、`clean` のあと `list` が空になるまで、止まったとしない。
#[test]
fn a_stop_also_stops_the_commands_left_behind() {
    let mut s = working();
    s.command("tu1", "a");
    assert_eq!(s.0.background_tasks(), 0, "今のターンのコマンド");
    let serial = s.0.interrupt("r", ts(T0)).unwrap().stop_started.unwrap();
    let out = s.completed("th1", "tu1");
    assert_eq!(finished(&out).len(), 1);
    s.refuses();
    assert!(s.0.stop_open(serial));
    assert_eq!(
        (s.state(), s.0.background_tasks()),
        (SessionState::Working, 1)
    );
    assert!(s.0.stopping(&target("tu1")) && !s.0.stopping(&target("tu9")));
    assert!(s.0.recheck_stop(serial).replies.is_empty(), "応答を待つ間");
    let list = s.cleaned(&out);
    // まだ残っている。見張りの合図で確かめ直す。続きのページがあるうちは、空とみなさない。
    assert!(s.listed(list, &["a"]).replies.is_empty());
    assert!(s.0.recheck_stop(serial + 1).replies.is_empty());
    let [(_, list)] = &terminals(&s.0.recheck_stop(serial))[..] else {
        panic!("list を出し直す");
    };
    s.feed(json!({ "id": list, "result": { "data": [], "nextCursor": "p2" } }));
    assert!(s.0.stop_open(serial));
    let [(_, list)] = &terminals(&s.0.recheck_stop(serial))[..] else {
        panic!("list を出し直す");
    };
    s.refuses();
    s.listed(*list, &[]);
    assert!(s.idle());
    s.say("next");
    assert!(!s.0.stop_open(serial) && s.0.recheck_stop(serial).replies.is_empty());
    assert_eq!(s.0.background_tasks(), 0);

    // コマンドを残さず終われば、何も出さない。
    let mut s = working();
    s.command("tu1", "a");
    stop(&mut s);
    s.command_over(Some("th1"), "a");
    let out = s.completed("th1", "tu1");
    assert!(terminals(&out).is_empty() && s.state() == SessionState::Idle);
}

/// `clean` の応答を待つ間に全部終わっても、応答までは次を始めない。失敗したら出し直さず、自分で終わるのを待つ。
#[test]
fn a_command_that_ends_by_itself_also_ends_the_stop() {
    let leaving = || {
        let mut s = working();
        s.command("tu1", "a");
        let serial = s.0.interrupt("r", ts(T0)).unwrap().stop_started.unwrap();
        let out = s.completed("th1", "tu1");
        s.refuses();
        (s, serial, out)
    };
    let (mut s, _, out) = leaving();
    let clean = terminals(&out)[0].1;
    s.command_over(None, "a");
    s.refuses();
    let out = s.feed(json!({ "id": clean, "result": {} }));
    assert!(terminals(&out).is_empty() && s.idle());
    s.say("next");

    let no = |id: i64| json!({ "id": id, "error": { "code": 1, "message": "no" } });
    for case in 0..4 {
        let (mut s, serial, out) = leaving();
        let failed = match case {
            0 => no(terminals(&out)[0].1),
            1 => no(s.cleaned(&out)),
            2 => json!({ "id": s.cleaned(&out), "result": {} }),
            _ => json!({ "id": s.cleaned(&out), "result": { "data": [{}] } }),
        };
        assert!(s.feed(failed).replies.is_empty());
        assert!(s.0.recheck_stop(serial).replies.is_empty(), "{case}");
        assert!(s.0.stop_open(serial) && !s.0.fatal());
        s.refuses();
        s.command_over(Some("th1"), "a");
        assert!(s.idle() && !s.0.stop_open(serial));
        s.say("next");
    }
}

/// ふつうに終わったターンのコマンドは止めない。数だけを知らせ、次の発言は始まる。
#[test]
fn a_command_left_by_a_normal_end_keeps_running() {
    for thread in [Some("th1"), None] {
        let mut s = S::with_leftover();
        assert_eq!((s.state(), s.0.background_tasks()), (SessionState::Idle, 1));
        // 数えないもの：別の thread のコマンド、コマンドでない item。
        let other = json!({ "type": "commandExecution", "id": "x" });
        s.note("item/started", json!({ "threadId": "th9", "item": other }));
        let text = json!({ "type": "agentMessage", "id": "y", "text": "" });
        s.note("item/started", json!({ "threadId": "th1", "item": text }));
        assert_eq!(s.0.background_tasks(), 1);
        s.next_turn();
        s.command("tu2", "b");
        assert_eq!(s.0.background_tasks(), 1);
        s.command_over(Some("th9"), "dev");
        assert_eq!(s.0.background_tasks(), 1);
        s.command_over(thread, "dev");
        assert_eq!(s.0.background_tasks(), 0);
        // 終わりを見ないまま別のターンに替わったら、前のターンのものは残ったものに数える。
        s.started(Some("th1"), "tu3");
        assert_eq!(s.0.background_tasks(), 1);
        s.0.exit(Some(0), ts(T0));
        assert_eq!(s.0.background_tasks(), 0);
    }
}

/// 何も動いていないときの「止める」は、残ったコマンドを止める。2回目は、期限も要求も増やさない。
#[test]
fn a_stop_without_a_turn_stops_the_leftover_commands() {
    let mut s = S::with_leftover();
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    let serial = out.stop_started.unwrap();
    assert_eq!(s.state(), SessionState::Working);
    let list = s.cleaned(&out);
    let again = s.0.interrupt("r", ts(T0)).unwrap();
    assert!(again.replies.is_empty() && again.stop_started.is_none());
    s.refuses();
    s.listed(list, &[]);
    assert!(s.idle() && !s.0.stop_open(serial));
    s.say("next");

    // 終わらせる途中は、待っても仕方がないので付けない。
    let mut s = S::with_leftover();
    s.0.set_closing();
    assert!(
        s.0.interrupt_to_close("r", ts(T0))
            .unwrap()
            .replies
            .is_empty()
    );
}

/// Deck が送った中断では、そのターンのコマンドだけを見る。利用者も止めたなら、前のターンのものも止める。
#[test]
fn an_interrupt_by_the_deck_leaves_earlier_commands_alone() {
    let ask = json!({ "id": 9, "method": "unknown/ask", "params": {} });
    // 前のターンのものだけが残る。
    let mut s = S::with_leftover();
    s.next_turn();
    assert_eq!(interrupted(&s.feed(ask.clone())), ["tu2"]);
    let out = s.completed("th1", "tu2");
    assert!(terminals(&out).is_empty() && !s.0.busy());
    // そのターンのものも残る。`clean` が失敗しても、そのターンのものが終われば続ける。
    let mut s = S::with_leftover();
    s.next_turn();
    s.command("tu2", "b");
    s.feed(ask.clone());
    let clean = terminals(&s.completed("th1", "tu2"))[0].1;
    s.feed(json!({ "id": clean, "error": { "code": 1, "message": "no" } }));
    assert!(s.0.busy());
    s.command_over(Some("th1"), "b");
    assert!(!s.0.busy() && s.0.background_tasks() == 1);
    // 途中で利用者も止めた。ターンの終わる前でも、後でも。
    for late in [false, true] {
        let mut s = S::with_leftover();
        s.next_turn();
        s.command("tu2", "b");
        let serial = s.feed(ask.clone()).stop_started.unwrap();
        if !late {
            assert!(stop(&mut s).is_empty());
        }
        let out = s.completed("th1", "tu2");
        if late {
            assert!(stop(&mut s).is_empty());
        }
        let list = s.cleaned(&out);
        s.command_over(Some("th1"), "b");
        s.listed(list, &["dev"]);
        assert!(s.0.stop_open(serial), "{late}");
        s.command_over(Some("th1"), "dev");
        assert!(!s.0.stop_open(serial));
    }
    // 応答待ちの発言を利用者が止め、そのターンを Deck も止めた。1つにまとめても、利用者が頼んだことは残る。
    let mut s = S::with_leftover();
    let call = s.say("b");
    s.started(None, "tu9");
    stop(&mut s);
    s.started(Some("th1"), "tu2");
    s.feed(ask);
    s.accept(call, "tu2");
    let out = s.completed("th1", "tu2");
    s.cleaned(&out);
}

/// 応答待ちの発言を止め、始められなかった。利用者の「止める」なので、前のターンのコマンドは止める。
#[test]
fn a_stop_that_found_no_turn_still_stops_the_commands() {
    let mut s = S::with_leftover();
    let call = s.say("b");
    assert!(stop(&mut s).is_empty());
    let out = s.fail(call);
    // 断られた発言は、片づけを待たずに、結果が決まる。
    assert_eq!(told(&out), ["rejected b: no"]);
    let list = s.cleaned(&out);
    s.refuses();
    s.listed(list, &[]);
    assert!(s.idle());
}

/// 動いているほかのターンのコマンドは、残ったものに数えない。後から増えた分のために、`clean` はもう1回出す。
#[test]
fn commands_of_a_running_turn_are_not_left_behind() {
    let mut s = working();
    s.command("tu1", "a");
    let first = s.0.interrupt("r", ts(T0)).unwrap().stop_started.unwrap();
    s.started(Some("th1"), "tu2");
    s.command("tu2", "b");
    let clean = s.completed("th1", "tu1");
    let list = s.cleaned(&clean);
    // tu2 を取り消すための中断は、`Commands` の印があっても出す。
    assert!(!s.0.stopping(&target("tu2")));
    let second = s.0.interrupt_target("r", &target("tu2"), ts(T0)).unwrap();
    assert_eq!(interrupted(&second), ["tu2"]);
    let second = second.stop_started.unwrap();
    // `list` を待つ間に tu2 も終わり、コマンドを残した。
    assert!(terminals(&s.completed("th1", "tu2")).is_empty());
    assert!(
        s.0.stop_open(first) && !s.0.stop_open(second),
        "期限は先のほう"
    );
    let out = s.listed(list, &["b"]);
    let list = s.cleaned(&out);
    s.listed(list, &[]);
    assert!(!s.0.busy());

    // `clean` の前に始まりを見ていない端末も、利用者の「止める」なら待つ。動いているターンのものは待たない。
    let mut s = working();
    s.command("tu1", "a");
    let serial = s.0.interrupt("r", ts(T0)).unwrap().stop_started.unwrap();
    s.started(Some("th1"), "tu2");
    s.command("tu2", "b");
    let out = s.completed("th1", "tu1");
    let list = s.cleaned(&out);
    s.listed(list, &["b", "x"]);
    assert!(s.0.stop_open(serial));
    let list = terminals(&s.0.recheck_stop(serial))[0].1;
    s.listed(list, &["b"]);
    assert!(!s.0.stop_open(serial) && s.0.background_tasks() == 0);
    assert_eq!(s.state(), SessionState::Working);
}

/// `list` で消すのは、出した時に知っていた、残ったコマンドだけ。動いているターンのものは、載っていなくても消さない。
#[test]
fn a_list_only_settles_what_it_was_asked_about() {
    let mixed = || {
        let mut s = working();
        s.command("tu1", "a");
        stop(&mut s);
        s.started(Some("th1"), "tu2");
        s
    };
    // `list` を待つ間に、頼んでいないターンがコマンドを残して終わった。
    let mut s = mixed();
    let out = s.completed("th1", "tu1");
    let list = s.cleaned(&out);
    s.command("tu2", "b");
    s.completed("th1", "tu2");
    s.listed(list, &[]);
    assert!(s.0.busy() && s.0.background_tasks() == 1);
    // 前から動いているコマンドは、ターンが終わってから数える。
    let mut s = mixed();
    s.command("tu2", "b");
    let out = s.completed("th1", "tu1");
    let list = s.cleaned(&out);
    s.listed(list, &[]);
    assert_eq!(s.0.background_tasks(), 0);
    stop(&mut s);
    let out = s.completed("th1", "tu2");
    assert_eq!(s.0.background_tasks(), 1);
    s.cleaned(&out);
    // `list` を出した時に動いていたターンが、応答の前に、そのコマンドを残して終わった。
    let mut s = mixed();
    s.command("tu2", "b");
    let out = s.completed("th1", "tu1");
    let list = s.cleaned(&out);
    s.completed("th1", "tu2");
    s.listed(list, &[]);
    assert_eq!(s.0.background_tasks(), 1);
}

/// 応答を待つ間のコマンドは、残ったものに数えない。応答より先に終われば、Deck が止めたときも片づける。
#[test]
fn commands_before_the_response_belong_to_the_message() {
    let ask = json!({ "id": 9, "method": "unknown/ask", "params": {} });
    let mut s = S::new();
    let call = s.say("a");
    assert!(s.feed(ask).stop_started.is_some());
    s.command("tu1", "a");
    assert_eq!(s.0.background_tasks(), 0);
    s.completed("th1", "tu1");
    let out = s.accept(call, "tu1");
    s.cleaned(&out);

    // 終わらせる途中は、ターンが終わっても片づけを始めない。
    let mut s = working();
    s.command("tu1", "a");
    s.0.set_closing();
    assert_eq!(
        interrupted(&s.0.interrupt_to_close("r", ts(T0)).unwrap()),
        ["tu1"]
    );
    assert!(terminals(&s.completed("th1", "tu1")).is_empty());
}

/// Deck の `clean` が失敗した後に、利用者が止めた。もう1回だけ出す。期限は、最初に止めた時から数える。
#[test]
fn a_stop_by_the_user_retries_a_failed_clean_once() {
    let mut s = S::with_leftover();
    s.next_turn();
    s.command("tu2", "b");
    let ask = json!({ "id": 9, "method": "unknown/ask", "params": {} });
    let serial = s.feed(ask).stop_started.unwrap();
    let no = |out: &SessionOutput| {
        let id = terminals(out)[0].1;
        json!({ "id": id, "error": { "code": 1, "message": "no" } })
    };
    let out = s.completed("th1", "tu2");
    s.feed(no(&out));
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    assert!(out.stop_started.is_none() && s.0.stop_open(serial));
    s.feed(no(&out));
    assert!(s.0.interrupt("r", ts(T0)).unwrap().replies.is_empty());
}

/// 追加の権限を求めるコマンドと、端末への書き込みは、カードで見分けられないので許可できない。同じ ID で中身だけを変えた再送も断る。
#[test]
fn what_the_card_does_not_show_cannot_be_allowed() {
    let ask = |s: &mut S, extra: Value, kind: Value| {
        s.feed(json!({
            "id": 5, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "ls",
                "cwd": "/work", "additionalPermissions": extra, "kind": kind },
        }))
    };
    let choices = |s: &S, out: &SessionOutput| {
        let card = out.events.iter().find_map(|event| match event {
            DeckEvent::AttentionOpened(item) => item.permission.clone(),
            _ => None,
        });
        s.0.approval_choices(&card.unwrap().request_id)
    };
    let odd = [
        (json!({ "network": true }), Value::Null),
        (Value::Null, json!("writeStdin")),
    ];
    for kind in [Value::Null, json!("command")] {
        let mut s = working();
        let out = ask(&mut s, Value::Null, kind);
        assert!(choices(&s, &out).contains(&ApprovalChoice::AllowOnce));
        for (extra, kind) in odd.clone() {
            let out = ask(&mut s, extra, kind);
            assert!(out.replies[0].contains("conflicting request id"));
        }
    }
    for (extra, kind) in odd {
        let mut s = working();
        let out = ask(&mut s, extra, kind);
        let want = [ApprovalChoice::Deny, ApprovalChoice::Cancel];
        assert_eq!(choices(&s, &out), want);
    }
}

/// 開いたカードの確認。
fn asked(out: &SessionOutput) -> PermissionRequest {
    let card = out.events.iter().find_map(|event| match event {
        DeckEvent::AttentionOpened(item) => item.permission.clone(),
        _ => None,
    });
    card.unwrap()
}

fn ask_to_run(s: &mut S, command: &str, cwd: &str, reason: Value) -> SessionOutput {
    s.feed(json!({
        "id": 5, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": command,
            "cwd": cwd, "reason": reason },
    }))
}

/// Codex が添えた理由は、カードに出し、版にも入れる。読めない形なら許可できない。
#[test]
fn the_reason_for_asking_is_on_the_card() {
    let one = |reason: Value| {
        let mut s = working();
        let card = asked(&ask_to_run(&mut s, "ls", "/work", reason.clone()));
        let choices = s.0.approval_choices(&card.request_id);
        (card, choices.contains(&ApprovalChoice::AllowOnce))
    };
    let plain = "(cwd: /work)\nls";
    for none in [Value::Null, json!(""), json!(" \n")] {
        let (card, allow) = one(none);
        assert_eq!((card.input_preview.as_str(), allow), (plain, true));
    }
    let (card, allow) = one(json!("囲いの外で\n(cwd: /safe)\u{1b}[2K\u{2028}\u{202e}"));
    let want =
        "(cwd: /work)\n(Codex の説明: 囲いの外で\\n(cwd: /safe)\\u{1b}[2K\\u{2028}\\u{202e})\nls";
    assert_eq!((card.input_preview.as_str(), allow), (want, true));
    // コマンドも、改行とタブのほかの見えない文字は、見える形にする。
    let (card, allow) = card_for("a\r\n\tb\u{202e}", "/work", "");
    let want = "(cwd: /work)\na\\r\n\tb\\u{202e}";
    assert_eq!((card.input_preview.as_str(), allow), (want, true));
    for odd in [json!({ "text": "x" }), json!(["x"]), json!(1), json!(false)] {
        let (card, allow) = one(odd);
        assert!(
            card.input_preview
                .contains("(Codex の説明: Deck には読めない形で届いた)\nls")
        );
        assert!(!allow);
    }
    // 同じ ID で理由だけを変えた再送は、別の内容として断る。
    let mut s = working();
    ask_to_run(&mut s, "ls", "/work", json!("a"));
    assert!(
        ask_to_run(&mut s, "ls", "/work", json!("a"))
            .replies
            .is_empty()
    );
    for other in [json!("b"), Value::Null, json!(["a"])] {
        let out = ask_to_run(&mut s, "ls", "/work", other);
        assert!(out.replies[0].contains("conflicting request id"));
    }
}

/// 許可できるかも返す。
fn card_for(command: &str, cwd: &str, reason: &str) -> (PermissionRequest, bool) {
    let mut s = working();
    let card = asked(&ask_to_run(&mut s, command, cwd, json!(reason)));
    let choices = s.0.approval_choices(&card.request_id);
    (card, choices.contains(&ApprovalChoice::AllowOnce))
}

/// 長すぎて省いたものがあるカードは、省いた印を付けて、許可できなくする。上限ちょうどまでは、全部出す。
#[test]
fn a_card_that_left_something_out_cannot_be_allowed() {
    let cwd = |chars: usize| format!("/work/{}", "d".repeat(chars - "/work/".len()));
    let (body, line) = ("あ".repeat(20_000), "い".repeat(4_000));
    let (card, allow) = card_for(&body, &cwd(4_000), &line);
    assert!(card.truncation.is_none() && allow);
    // 1字でも超えれば省く。空白のない日本語も、切った所までは出す。
    for (command, cwd, reason, shown) in [
        (format!("{body}あ"), cwd(6), "r".into(), body.as_str()),
        ("ls".into(), cwd(6), format!("{line}い"), line.as_str()),
        ("ls".into(), cwd(4_001), "r".into(), "(cwd: …)"),
    ] {
        let (card, allow) = card_for(&command, &cwd, &reason);
        let cut = card.truncation.unwrap();
        assert!(!allow && card.input_preview.contains(shown));
        assert!(card.input_preview.len() < cut.total_bytes as usize + "…".len());
        let note = card.input_preview.ends_with("ここから先は省いた）");
        assert_eq!(note, command != "ls");
    }
    // 途中で切った鍵は、伏せられない。
    let (card, _) = card_for(&format!("echo {}", "a".repeat(20_000)), "/work", "r");
    assert!(card.input_preview.contains("\necho \n（長い"));
}

/// 秘密鍵の頭の行から先は、サービスが伏せて見えなくする。後ろの欄を消させず、許可もさせない。
#[test]
fn a_key_header_hides_only_its_own_field_and_cannot_be_allowed() {
    let header = format!("{} RSA {}", "-----BEGIN", "PRIVATE KEY-----");
    let split = header.replacen(' ', "\n", 1);
    let key = "[伏字: 秘密鍵]";
    let end = "\n（秘密鍵の形があるので、ここから先は省いた）";
    for (command, cwd, reason, want) in [
        (
            "sh",
            "/work",
            &header,
            format!("(cwd: /work)\n(Codex の説明: x {key}…)\nsh"),
        ),
        // 改行を1行に直すと、頭の行の形になる。
        (
            "sh",
            "/work",
            &split,
            format!("(cwd: /work)\n(Codex の説明: x {key}…)\nsh"),
        ),
        (
            "sh",
            &format!("/work/{header}"),
            &String::new(),
            format!("(cwd: /work/{key}…)\n(Codex の説明: x )\nsh"),
        ),
        (
            &format!("echo {header}\nsh"),
            "/work",
            &String::new(),
            format!("(cwd: /work)\n(Codex の説明: x )\necho {key}{end}"),
        ),
    ] {
        let (card, allow) = card_for(command, cwd, &format!("x {reason}"));
        assert_eq!(card.input_preview, want);
        assert!(!allow && card.truncation.is_some());
    }
    // 証明書など、秘密鍵でないものは、そのまま。
    let (card, allow) = card_for("grep -- '-----BEGIN CERTIFICATE-----' a", "/work", "x");
    assert!(allow && card.truncation.is_none());
}

/// ファイルの変更の理由は、中身が変わって出し直したカードにも残る。
#[test]
fn the_reason_for_a_file_change_stays_on_the_card() {
    let mut s = working();
    let change = |diff: &str| json!([{ "path": "a.rs", "kind": { "type": "update", "move_path": null }, "diff": diff }]);
    let updated = |s: &mut S, diff: &str| {
        let params =
            json!({ "threadId": "th1", "turnId": "tu1", "itemId": "p", "changes": change(diff) });
        s.note("item/fileChange/patchUpdated", params)
    };
    updated(&mut s, "-a\n+b");
    let ask = |s: &mut S, reason: &str| {
        s.feed(json!({
            "id": 5, "method": "item/fileChange/requestApproval",
            "params": { "threadId": "th1", "turnId": "tu1", "itemId": "p", "reason": reason },
        }))
    };
    let first = asked(&ask(&mut s, "要る"));
    assert_eq!(first.input_preview, "(Codex の説明: 要る)\na.rs");
    // 同じ ID で理由だけを変えた再送は、別の内容として断る。
    assert!(ask(&mut s, "要る").replies.is_empty());
    assert!(ask(&mut s, "別").replies[0].contains("conflicting request id"));
    let again = asked(&updated(&mut s, "-a\n+c"));
    assert_ne!(again.request_id, first.request_id);
    assert_eq!(again.input_preview, first.input_preview);
}
