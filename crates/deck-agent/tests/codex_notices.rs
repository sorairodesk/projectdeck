//! Codex app-server の通知の読み方（#90 設計 v2.9 の 2.1・2.6・3章）：今の thread のものだけを読む、終わったターンを
//! 生き返らせない、取り下げを読む。セッションを直接動かす（外部通信なし）。

mod codex_support;

use codex_support::*;

use deck_agent::{
    ApprovalAnswerSessionError, ApprovalChoice, CodexAppServerExecutor, Executor, ExecutorSession,
    LaunchGeneration, LaunchSpec, Readiness, SessionOutput,
};
use deck_api::{AttentionStatus, DeckEvent, HostId, SessionId, SessionState, TurnFinished, TurnId};
use serde_json::{Value, json};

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
        session.started(ts(T0));
        let mut s = Self(session);
        s.feed(json!({ "id": 1, "result": { "userAgent": "codex/0.177.4" } }));
        s.feed(json!({ "id": 2, "result": { "account": { "type": "chatgpt" } } }));
        s.feed(json!({ "id": 3, "result": {
            "thread": { "id": "th1" }, "cwd": "/work", "approvalPolicy": "on-request",
            "sandbox": { "type": "readOnly", "networkAccess": false }, "approvalsReviewer": "user",
        } }));
        assert_eq!(s.0.readiness(), Readiness::Ready);
        s
    }

    fn feed(&mut self, frame: Value) -> SessionOutput {
        self.0.line(&frame.to_string(), ts(T0))
    }

    fn note(&mut self, method: &str, params: Value) -> SessionOutput {
        self.feed(json!({ "method": method, "params": params }))
    }

    /// 発言を送り、`turn/start` を出したなら、その RPC の ID を返す。
    fn say(&mut self, text: &str) -> Option<i64> {
        let (_, out) = self.0.send(text, &[], TurnId(text.into()), ts(T0)).unwrap();
        start_of(&out).map(|(id, _)| id)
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
        let out = self.feed(json!({
            "id": rpc, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "ls", "cwd": "/work" },
        }));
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

fn turns(out: &SessionOutput) -> Vec<String> {
    finished(out)
        .iter()
        .map(|done| done.turn_id.clone().unwrap().0)
        .collect()
}

fn messages(out: &SessionOutput) -> usize {
    out.events
        .iter()
        .filter(|event| matches!(event, DeckEvent::MessageAppended(_)))
        .count()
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
    let call = s.say("a").unwrap();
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
    let call = s.say("b").unwrap();
    s.accept(call, "tu2");
    s.started(Some("th1"), "tu2");
    assert_eq!(messages(&s.message(None, "m1")), 0, "前のターンの item");
}

#[test]
fn a_late_response_does_not_revive_a_finished_turn() {
    // 応答の前に、開始と終わりが届いた。
    let mut s = S::new();
    let call = s.say("a").unwrap();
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
    assert!(s.say("b").is_some(), "次の発言がすぐ渡る");
}

/// 開始と終わりが応答より先に届いても、応答が来るまで次の発言を始めない。遅れた応答が、次の発言に当たらない。
#[test]
fn the_next_message_waits_for_the_response_of_the_one_before() {
    let ended_early = || {
        let mut s = S::new();
        let call = s.say("a").unwrap();
        assert_eq!(s.say("b"), None);
        s.started(Some("th1"), "tu1");
        let out = s.completed("th1", "tu1");
        assert_eq!(turns(&out), ["a"]);
        assert!(start_of(&out).is_none(), "応答待ちは1つまで");
        assert_eq!(s.state(), SessionState::Working);
        (s, call)
    };
    let (mut s, call) = ended_early();
    let out = s.accept(call, "tu1");
    assert!(finished(&out).is_empty());
    let (next, text) = start_of(&out).unwrap();
    assert_eq!(text, "b");
    s.accept(next, "tu2");
    assert_eq!(turns(&s.completed("th1", "tu2")), ["b"]);
    assert_eq!(s.state(), SessionState::Idle);

    // 応答がエラーでも、もう閉じた発言は閉じ直さず、次の発言にも当てない。
    let (mut s, call) = ended_early();
    let out = s.feed(json!({ "id": call, "error": { "code": -1, "message": "no" } }));
    assert!(finished(&out).is_empty());
    assert_eq!(start_of(&out).unwrap().1, "b");

    // 応答の ID が、先に終わったターンと違う。
    let (mut s, call) = ended_early();
    assert!(start_of(&s.accept(call, "tu3")).is_none());
    assert!(s.0.fatal());
}

/// 終わりを確かめられない応答では、待ち続けない。
#[test]
fn a_response_that_names_no_new_turn_is_a_violation() {
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.feed(json!({ "id": call, "result": { "turn": {} } }));
    assert!(s.0.fatal(), "ターンの ID がない");

    let mut s = working();
    s.completed("th1", "tu1");
    let call = s.say("b").unwrap();
    s.completed("th1", "tu1");
    s.accept(call, "tu1");
    assert!(s.0.fatal(), "前の発言で終わったターン");
}

/// 開始を読めなかった（`threadId` がない）ターンの終わりが、応答より先に届いた。応答で、その発言のターンだけを閉じる。
#[test]
fn an_end_before_the_response_closes_the_turn_when_the_response_names_it() {
    let mut s = S::new();
    let call = s.say("a").unwrap();
    assert_eq!(s.say("b"), None, "応答を待つ間は、ためる");
    s.started(None, "tu1");
    let out = s.completed("th1", "tu1");
    assert!(finished(&out).is_empty());
    assert!(start_of(&out).is_none(), "応答の前に次を始めない");
    assert_eq!(s.state(), SessionState::Working);

    let out = s.accept(call, "tu1");
    let done = finished(&out);
    assert_eq!(done.len(), 1);
    assert_eq!(
        (done[0].turn_id.clone(), done[0].is_error),
        (Some(TurnId("a".into())), false)
    );
    assert_eq!(start_of(&out).unwrap().1, "b");
}

/// 開始を読めなくても、応答より先に始まった item は、このターンのもの。
#[test]
fn an_item_started_before_the_response_belongs_to_the_turn() {
    let mut s = S::new();
    let call = s.say("a").unwrap();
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
    let call = s.say("b").unwrap();
    assert!(finished(&s.completed("th1", "tu1")).is_empty());
    assert!(finished(&s.accept(call, "tu2")).is_empty());
    assert_eq!(s.interrupts().as_deref(), Some("tu2"));
    assert_eq!(finished(&s.completed("th1", "tu2")).len(), 1);
}

/// 応答の ID が、先に始まったターンと違う。どれを止めればよいか分からないので、続けない。
#[test]
fn a_response_that_names_another_turn_is_a_violation() {
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.started(Some("th1"), "tu1");
    s.accept(call, "tu2");
    assert!(s.0.fatal());
}

#[test]
fn queued_messages_go_on_in_order_after_a_turn_fails_to_start() {
    let mut s = S::new();
    let first = s.say("a").unwrap();
    for text in ["b", "c"] {
        assert_eq!(s.say(text), None);
    }
    let failed = |call: i64| json!({ "id": call, "error": { "code": -1, "message": "no" } });
    let out = s.feed(failed(first));
    assert!(finished(&out)[0].is_error);
    let (second, text) = start_of(&out).unwrap();
    assert_eq!(text, "b");
    assert_eq!(s.say("d"), None, "後から来た発言は追い越さない");
    let out = s.feed(failed(second));
    assert_eq!(start_of(&out).unwrap().1, "c");
    assert_eq!(s.state(), SessionState::Working);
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
    assert!(s.0.writer_scope_ok(&id, true));
    assert_eq!(dismissed(&s.resolved(Some("th1"), json!(1))), 0);
    assert!(!s.0.writer_scope_ok(&id, true));
    assert!(s.0.writer_scope_ok(&id, false));
    assert_eq!(
        s.0.answer_approval(&answer(&id, &fingerprint), ts(T0))
            .unwrap_err(),
        ApprovalAnswerSessionError::AlreadyConsumed
    );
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
    }
}
