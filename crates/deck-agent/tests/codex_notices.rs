//! Codex app-server の通知の読み方（#90 設計 v2.9 の 2.1・2.6・3章）：今の thread のものだけを読む、終わったターンを
//! 生き返らせない、取り下げを読む。セッションを直接動かす（外部通信なし）。

mod codex_support;

use codex_support::*;

use deck_agent::{
    ApprovalAnswerPlan, ApprovalAnswerSessionError, ApprovalChoice, ApprovalValidationError,
    BeginSend, CodexAppServerExecutor, Executor, ExecutorSession, LaunchGeneration, LaunchSpec,
    SessionOutput,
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
        make_ready(session.as_mut(), "/work");
        Self(session)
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
        self.ask_in("tu1", rpc)
    }

    fn ask_in(&mut self, turn: &str, rpc: Value) -> (String, String) {
        let out = self.feed(json!({
            "id": rpc, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th1", "turnId": turn, "itemId": "i", "command": "ls", "cwd": "/work" },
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
    s.started(Some("th1"), "tu2");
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
        (json!(["decline"]), "/work", &[Deny, Cancel]),
        (json!(["cancel"]), "/work", &[Deny, Cancel]),
        (json!(["accept", "decline"]), "/else", &[Deny, Cancel]),
        (json!([]), "/work", &[Cancel]),
    ] {
        let mut s = working();
        s.feed(json!({
            "id": 1, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "ls",
                        "cwd": cwd, "availableDecisions": decisions },
        }));
        let id = s.0.open_approvals().pop().unwrap();
        let fingerprint = s.0.approval_fingerprint(&id).unwrap();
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
        // 取消は、返信で表せなくてもいつでも選べる。答え終えたら、もう選べない。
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
    }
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
    let call = s.say("a").unwrap();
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
    let call = s.say("a").unwrap();
    stop(&mut s);
    assert_eq!(interrupted(&s.started(Some("th1"), "tu1")), ["tu1"]);
    assert!(interrupted(&s.accept(call, "tu1")).is_empty());

    // 開始が先なら、応答の前でも許可できる。
    let mut s = S::new();
    s.say("a").unwrap();
    s.started(Some("th1"), "tu1");
    let (id, _) = s.ask(json!(1));
    assert!(
        s.0.approval_choices(&id)
            .contains(&ApprovalChoice::AllowOnce)
    );

    // 応答のあとに止める。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.accept(call, "tu1");
    assert!(stop(&mut s).is_empty() && stop(&mut s).is_empty());
    assert_eq!(interrupted(&s.started(Some("th1"), "tu1")), ["tu1"]);

    // `threadId` のない開始は、応答の ID で分かる。応答のあとなら、今のターンの ID で分かる。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    assert!(interrupted(&s.started(None, "tu1")).is_empty());
    stop(&mut s);
    assert_eq!(interrupted(&s.accept(call, "tu1")), ["tu1"]);
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.accept(call, "tu1");
    stop(&mut s);
    assert!(interrupted(&s.started(None, "other")).is_empty());
    assert_eq!(interrupted(&s.started(None, "tu1")), ["tu1"]);
}

/// 始まらなかったか、もう終わっている発言には、印を残さない。待っていた発言は進む。
#[test]
fn a_stop_does_not_outlive_its_turn() {
    // 断られた。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    stop(&mut s);
    assert!(s.say("b").is_none());
    let out = s.feed(json!({ "id": call, "error": { "code": 1, "message": "no" } }));
    assert!(interrupted(&out).is_empty());
    let (next, _) = start_of(&out).expect("次の発言が始まる");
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
        let call = s.say("a").unwrap();
        s.started(None, "tu1");
        if stop_first {
            stop(&mut s);
        }
        s.completed("th1", "tu1");
        if !stop_first {
            assert!(stop(&mut s).is_empty());
        }
        s.say("b");
        let out = s.accept(call, "tu1");
        assert!(interrupted(&out).is_empty());
        assert_eq!(start_of(&out).unwrap().1, "b", "{stop_first}");
    }

    // 始まってから止め、応答がエラーだった。ターンは動いているので、止めたままにする。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.started(Some("th1"), "tu1");
    assert_eq!(stop(&mut s), ["tu1"]);
    s.feed(json!({ "id": call, "error": { "code": 1, "message": "no" } }));
    let (id, _) = s.ask(json!(1));
    assert!(
        !s.0.approval_choices(&id)
            .contains(&ApprovalChoice::AllowOnce)
    );

    // 開始を見ないまま終わったターンの応答で、印を消す。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    let serial = s.0.interrupt("r", ts(T0)).unwrap().stop_started.unwrap();
    s.completed("th1", "tu1");
    s.accept(call, "tu1");
    assert!(!s.0.stop_open(serial));
    assert!(s.say("b").is_some());

    // 前の発言のターンが後から見えて終わっても、「止める」は消えない。止めたのが、終わる前でも後でも。
    for stop_first in [true, false] {
        let mut s = S::new();
        let call = s.say("a").unwrap();
        s.say("b");
        let out = s.feed(json!({ "id": call, "error": { "code": 1, "message": "no" } }));
        let (call, _) = start_of(&out).unwrap();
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
    let call = s.say("a").unwrap();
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
    let call = s.say("a").unwrap();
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
    let call = s.say("a").unwrap();
    s.started(Some("th1"), "tu1");
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu2");
    s.accept(call, "tu1");
    assert_eq!(stop(&mut s), ["tu1"]);

    // 応答の前に2回止めても、1つにまとめる。中断は1回で、期限は先に頼んだほうのまま。
    let mut s = S::new();
    let call = s.say("a").unwrap();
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
    assert!(s.say("b").is_some());

    // 応答がエラーでも、動いているターンがあれば、「止める」はそちらに付く。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    stop(&mut s);
    s.started(None, "tu0");
    assert!(interrupted(&s.started(Some("th1"), "tu1")).is_empty());
    let out = s.feed(json!({ "id": call, "error": { "code": 1, "message": "no" } }));
    assert_eq!(interrupted(&out), ["tu1"]);

    // 頼んでいないターンも混ざって、応答の前に両方終わった。発言の終わりは1回だけ知らせる。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.started(None, "tu1");
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu1");
    let outs = [s.completed("th1", "tu2"), s.accept(call, "tu1")];
    assert_eq!(outs.iter().map(|out| finished(out).len()).sum::<usize>(), 1);

    // 今のターンが別のものになっていても、応答待ちの発言も止める。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.started(Some("th1"), "tu1");
    s.started(Some("th1"), "tu2");
    assert_eq!(stop(&mut s), ["tu2"]);
    s.completed("th1", "tu2");
    assert_eq!(interrupted(&s.accept(call, "tu1")), ["tu1"]);

    // `threadId` のない開始が先なら、後から始まったターンを、この発言のものと決めない。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.started(None, "tu1");
    s.started(Some("th1"), "tu2");
    s.completed("th1", "tu1");
    s.accept(call, "tu1");
    assert!(!s.0.fatal());

    // 先に始まったターンが動いているのに、別のターンの応答が来た。どれを待てばよいか分からない。
    let mut s = S::new();
    let call = s.say("a").unwrap();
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
    let call = s.say("a").unwrap();
    stop(&mut s);
    let (id, _) = s.ask(json!(1));
    assert!(s.0.stopping(&target("tu1")));
    s.accept(call, "tu1");
    assert!(s.0.stopping(&target("tu1")));
    let choices = s.0.approval_choices(&id);
    assert_eq!(choices, [ApprovalChoice::Deny, ApprovalChoice::Cancel]);
    // 「止める」がまだなくても、回収の中断は、応答待ちの発言に向く。
    let mut s = S::new();
    let call = s.say("a").unwrap();
    s.ask(json!(1));
    let out = s.0.interrupt_target("r", &target("tu1"), ts(T0)).unwrap();
    assert!(out.stop_started.is_some() && s.0.stopping(&target("tu1")));
    s.accept(call, "tu1");
    assert_eq!(interrupted(&s.started(Some("th1"), "tu1")), ["tu1"]);

    // 別の世代・別のセッション・終わったターン・前の発言のカードは、応答待ちの発言のものではない。
    let mut s = S::new();
    let call = s.say("a").unwrap();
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
    s.say("b");
    s.feed(json!({ "id": call, "error": { "code": 1, "message": "no" } }));
    assert!(none(&mut s, &target("tu1")));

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

/// 前のターンの終わりを見ないうちに、別のターンも止めた。両方が終わるまで、次の発言を始めない。
#[test]
fn two_stopped_turns_are_both_awaited() {
    let mut s = working();
    assert_eq!(stop(&mut s), ["tu1"]);
    s.started(Some("th1"), "tu2");
    assert!(s.0.stopping(&target("tu1")) && !s.0.stopping(&target("tu2")));
    assert_eq!(stop(&mut s), ["tu2"]);
    assert!(s.say("next").is_none());
    assert!(start_of(&s.completed("th1", "tu2")).is_none());
    assert_eq!(start_of(&s.completed("th1", "tu1")).unwrap().1, "next");
}

/// 動いているものがなければ、「止める」は何もせずに成功する。準備の前に始まったターンは、頼んでいないので断る。
#[test]
fn nothing_to_stop_and_nothing_asked_for() {
    let mut s = S::new();
    let out = s.0.interrupt("r", ts(T0)).unwrap();
    assert!(out.replies.is_empty() && out.stop_started.is_none());
    assert!(s.say("a").is_some());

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

/// 提供元が、頼んでいないターンを混ぜ、通知と応答をどの順で送っても：「止める」を受け付けた発言は、終わるまで許可
/// できず、中断は1回まで。止めていない発言は中断しない。全部終われば、次の発言が進む。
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
    let (mut kept, mut finished) = (0, 0);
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
        for step in 0..24 {
            let pick = roll(turns.len().max(1));
            let what = roll(10);
            let live = |t: &Turn| !t.over;
            // 応答を待つ間に始まったターンは、応答が来るまで、その発言のものとみなす。
            let waiting = |t: &Turn| t.call.is_some() && t.held;
            let waiting = turns.iter().any(waiting);
            let extra = turns.iter().filter(|t| !t.mine).count();
            let out = match (what, turns.get_mut(pick)) {
                (0, _) if step < 18 => {
                    log.push("say".into());
                    s.0.send("x", &[], TurnId("x".into()), ts(T0)).unwrap().1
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
                    let held = turn.held;
                    let call = turn.call.take().unwrap();
                    // 動いているターンがあれば、「止める」はそちらに移る。
                    for turn in turns.iter_mut().filter(|t| t.id == current) {
                        turn.mistaken |= held;
                    }
                    s.feed(json!({ "id": call, "error": { "code": 1, "message": "no" } }))
                }
                _ => continue,
            };
            watch(&mut turns, &out, &log);
            serials.extend(out.stop_started);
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
                    let (card, _) = s.ask_in(&turn.id, rpc.clone());
                    let allow = s.0.approval_choices(&card);
                    let allow = allow.contains(&ApprovalChoice::AllowOnce);
                    assert!(!allow, "{}: {log:?}", turn.id);
                    let params = json!({ "threadId": "th1", "requestId": rpc });
                    s.note("serverRequest/resolved", params);
                }
            }
        }
        // 残りを全部終わらせると、次の発言が始まる。
        while !s.0.fatal()
            && let Some(turn) = turns.iter_mut().find(|t| t.call.is_some() || !t.over)
        {
            let id = turn.id.clone();
            let out = if let Some(call) = turn.call.take() {
                log.push(format!("response {id}"));
                s.accept(call, &id)
            } else {
                log.push(format!("completed {id}"));
                turn.over = true;
                s.completed("th1", &id)
            };
            watch(&mut turns, &out, &log);
        }
        if !s.0.fatal() {
            finished += 1;
            assert!(s.say("last").is_some(), "{log:?}");
        }
    }
    assert!(kept > 1000 && finished > 1000, "{kept} {finished}");
}
