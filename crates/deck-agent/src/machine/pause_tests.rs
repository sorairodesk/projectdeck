//! 操作の切れ目での一時停止と、結果・返事を発言の ID で結ぶこと（#1237）。行の形と順番は、本物の
//! Claude Code 2.1.357 で見たもの。

use std::path::Path;

use serde_json::{Value, json};

use super::*;

fn at(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
}

fn machine() -> Machine {
    let spec = LaunchSpec::work(Path::new("/work"));
    let mut machine = Machine::new(&spec, SessionId("s1".into()), HostId("host".into()), 7);
    machine.started(at(0));
    machine
}

fn feed(machine: &mut Machine, line: Value) -> Output {
    machine.line(&line.to_string(), at(1))
}

fn send(machine: &mut Machine, turn: &str) -> Output {
    let turn = TurnId(turn.into());
    machine.send("頼む", &[], turn, at(0)).unwrap().1
}

fn state(name: &str) -> Value {
    json!({ "type": "system", "subtype": "session_state_changed", "state": name })
}

/// 返事の1行。`turn` があれば、CLI が付ける発言の ID。
fn says(turn: Option<&str>, content: Value) -> Value {
    let mut line = json!({ "type": "assistant", "uuid": "u", "parent_tool_use_id": null,
        "message": { "content": content } });
    if let Some(turn) = turn {
        line["user_message_uuid"] = json!(turn);
        line["user_message_uuids"] = json!([turn]);
    }
    line
}

fn text() -> Value {
    json!([{ "type": "text", "text": "はい" }])
}

fn tool(id: &str) -> Value {
    json!([{ "type": "tool_use", "id": id, "name": "Bash", "input": {} }])
}

fn tool_result(id: &str) -> Value {
    json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user", "content": [
        { "type": "tool_result", "tool_use_id": id, "is_error": false, "content": "ok" }] } })
}

fn result(turns: &[&str], cost: f64) -> Value {
    json!({ "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
        "terminal_reason": "completed", "num_turns": 1, "total_cost_usd": cost, "duration_ms": 10,
        "user_message_uuid": turns.last(), "user_message_uuids": turns,
        "usage": { "input_tokens": 1, "output_tokens": 1 } })
}

/// CLI が自分で始めたターン（裏の作業の知らせ）の結果。`num_turns` が 0 なら中身がない。
fn own_result(num_turns: u32, cost: f64) -> Value {
    json!({ "type": "result", "subtype": "success", "is_error": false, "stop_reason": null,
        "num_turns": num_turns, "total_cost_usd": cost, "duration_ms": 0,
        "origin": { "kind": "task-notification" }, "usage": {} })
}

fn aborted() -> Value {
    json!({ "type": "result", "subtype": "error_during_execution", "is_error": true,
        "terminal_reason": "aborted_tools", "num_turns": 1 })
}

fn agent(id: &str) -> Value {
    json!({ "task_id": id, "run_id": format!("run-{id}"), "task_type": "local_agent",
        "description": "調べる", "start_time": 1_800_000_000_500_i64 })
}

fn bash_task() -> Value {
    json!({ "task_id": "b1", "run_id": "run-b1", "task_type": "local_bash", "description": "build" })
}

fn background(tasks: Value) -> Value {
    json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks })
}

fn notification(id: &str, status: &str) -> Value {
    json!({ "type": "system", "subtype": "task_notification", "task_id": id,
        "run_id": format!("run-{id}"), "status": status, "summary": "調べる" })
}

fn killed(id: &str) -> Value {
    json!({ "type": "system", "subtype": "task_updated", "task_id": id,
        "run_id": format!("run-{id}"), "patch": { "status": "killed" } })
}

fn received(request_id: &str) -> Value {
    json!({ "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id } })
}

/// 出した中断の `request_id`。
fn interrupt_of(out: &Output) -> Option<String> {
    out.replies.iter().find_map(|line| {
        let line: Value = serde_json::from_str(line).unwrap();
        (line["request"]["subtype"] == "interrupt")
            .then(|| line["request_id"].as_str().unwrap().to_string())
    })
}

fn finished(out: &Output) -> Vec<&TurnFinished> {
    out.events
        .iter()
        .filter_map(|event| match event {
            DeckEvent::TurnFinished(finished) => Some(finished),
            _ => None,
        })
        .collect()
}

fn turn(id: &str) -> Option<TurnId> {
    Some(TurnId(id.into()))
}

/// 発言を渡し、CLI が扱い始めて、操作を1つ始めたところ。
fn with_a_tool() -> Machine {
    let mut machine = machine();
    send(&mut machine, "t1");
    feed(&mut machine, state("running"));
    feed(&mut machine, says(Some("t1"), tool("a")));
    machine
}

#[test]
fn a_pause_interrupts_in_the_same_line_that_ends_the_last_tool() {
    let mut machine = with_a_tool();
    assert!(machine.set_pausing(true, at(1)).replies.is_empty());
    // 並んだ操作は、最後の1つが終わるまで待つ。
    let out = feed(&mut machine, says(None, tool("b")));
    assert!(interrupt_of(&out).is_none());
    assert_eq!(machine.pause_view().tools.len(), 2);
    assert!(interrupt_of(&feed(&mut machine, tool_result("a"))).is_none());
    let out = feed(&mut machine, tool_result("b"));
    assert!(interrupt_of(&out).is_some());
    // 二度は出さない。
    assert!(machine.set_pausing(true, at(1)).replies.is_empty());

    let out = feed(&mut machine, aborted());
    assert_eq!(finished(&out)[0].turn_id, turn("t1"));
    assert_eq!(
        finished(&out)[0].stop_reason.as_deref(),
        Some("interrupted")
    );
    assert_eq!(machine.snapshot().state, SessionState::Interrupted);
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Interrupted);
    let stops = machine.take_stops();
    assert_eq!(
        stops,
        [PauseStop {
            session: SessionId("s1".into()),
            at: at(1),
            kind: PauseKind::Turn,
            tools: vec![],
            agents: vec![],
            own_turn: false,
            stopped_by_other: false,
        }]
    );
    assert!(machine.take_stops().is_empty(), "同じ知らせは二度返さない");
}

#[test]
fn a_tool_inside_a_subagent_is_not_a_boundary() {
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    let mut inner = says(None, tool("inner"));
    inner["parent_tool_use_id"] = json!("a");
    feed(&mut machine, inner);
    let mut done = tool_result("inner");
    done["parent_tool_use_id"] = json!("a");
    assert!(interrupt_of(&feed(&mut machine, done)).is_none());
    assert_eq!(machine.pause_view().tools.len(), 1);
}

#[test]
fn a_pause_while_thinking_interrupts_at_once_but_never_before_the_first_reply() {
    // 起こしたばかりのプロセスは、最初の返事を待つ。
    let mut machine = machine();
    send(&mut machine, "t1");
    assert!(machine.set_pausing(true, at(1)).replies.is_empty());
    feed(&mut machine, state("running"));
    assert!(machine.set_pausing(true, at(1)).replies.is_empty());
    let out = feed(&mut machine, says(Some("t1"), text()));
    assert!(interrupt_of(&out).is_some());

    // 2つ目のターンからは、考えている途中ならすぐ止める。
    let mut machine = self::machine();
    send(&mut machine, "t1");
    feed(&mut machine, state("running"));
    feed(&mut machine, says(Some("t1"), text()));
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, state("idle"));
    send(&mut machine, "t2");
    assert!(
        machine.set_pausing(true, at(1)).replies.is_empty(),
        "渡したばかりの発言は、CLI が扱い始めるまで待つ"
    );
    feed(&mut machine, state("running"));
    let out = machine.set_pausing(true, at(1));
    assert!(interrupt_of(&out).is_some());
}

#[test]
fn a_pause_waits_for_a_permission_answer() {
    let mut machine = with_a_tool();
    feed(
        &mut machine,
        json!({ "type": "control_request", "request_id": "r1", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "a", "input": {} } }),
    );
    assert!(machine.set_pausing(true, at(1)).replies.is_empty());
    assert!(machine.pause_view().in_turn);
    let allow = PermissionDecision::Allow {
        remember: false,
        updated_input: None,
    };
    let out = machine.answer_permission("r1", allow, at(1)).unwrap();
    assert!(interrupt_of(&out).is_none(), "許した操作は最後まで動かす");
    assert!(interrupt_of(&feed(&mut machine, tool_result("a"))).is_some());
}

#[test]
fn taking_the_mark_off_lets_the_turn_go_on() {
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    machine.set_pausing(false, at(1));
    assert!(interrupt_of(&feed(&mut machine, tool_result("a"))).is_none());
}

#[test]
fn a_turn_that_ends_before_the_interrupt_is_not_paused_and_the_next_one_can_be() {
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    let id = interrupt_of(&feed(&mut machine, tool_result("a"))).unwrap();
    feed(&mut machine, received(&id));
    // 普通の終わりとすれ違った。
    let out = feed(&mut machine, result(&["t1"], 0.1));
    assert_eq!(finished(&out)[0].stop_reason.as_deref(), Some("end_turn"));
    feed(&mut machine, state("idle"));
    assert!(machine.take_stops().is_empty());
    assert_eq!(machine.snapshot().state, SessionState::Idle);

    // `pausing` のまま始まった次のターンも止まる。
    feed(&mut machine, state("running"));
    let out = feed(&mut machine, says(None, text()));
    assert!(interrupt_of(&out).is_some());
    feed(&mut machine, aborted());
    let stops = machine.take_stops();
    assert_eq!((stops.len(), stops[0].own_turn), (1, true));
}

#[test]
fn an_interrupt_that_reaches_the_next_turn_pauses_that_one() {
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, result(&["t1"], 0.1));
    // `idle` をはさまずに、裏の知らせのターンが始まって中断が当たった。
    feed(&mut machine, state("running"));
    let mut line = aborted();
    line["origin"] = json!({ "kind": "task-notification" });
    let out = feed(&mut machine, line);
    assert_eq!(
        finished(&out)[0].stop_reason.as_deref(),
        Some("interrupted")
    );
    let stops = machine.take_stops();
    assert_eq!((stops.len(), stops[0].own_turn), (1, true));
}

#[test]
fn idle_may_come_before_the_result() {
    // 一時停止のとき。
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, state("idle"));
    assert!(machine.take_stops().is_empty());
    feed(&mut machine, aborted());
    assert_eq!(machine.take_stops()[0].kind, PauseKind::Turn);
    assert_eq!(machine.snapshot().state, SessionState::Interrupted);

    // CLI が自分で始めたターン。4つ目の形（サブエージェントだけ）と取り違えない。
    let mut machine = with_a_tool();
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, background(json!([agent("g1")])));
    feed(&mut machine, state("idle"));
    machine.set_pausing(true, at(1));
    feed(&mut machine, state("running"));
    let id = interrupt_of(&feed(&mut machine, says(None, text()))).unwrap();
    feed(&mut machine, killed("g1"));
    feed(&mut machine, background(json!([])));
    feed(&mut machine, received(&id));
    feed(&mut machine, state("idle"));
    assert!(machine.take_stops().is_empty());
    feed(&mut machine, aborted());
    let stops = machine.take_stops();
    assert_eq!(stops.len(), 1);
    assert_eq!((stops[0].kind, stops[0].own_turn), (PauseKind::Turn, true));
    assert_eq!(stops[0].agents.len(), 1);

    // 普通の終わり。
    let mut machine = with_a_tool();
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Working);
    feed(&mut machine, result(&["t1"], 0.1));
    assert_eq!(machine.snapshot().state, SessionState::Idle);
    assert!(!machine.pause_view().in_turn);
}

#[test]
fn a_stop_by_the_user_is_never_a_pause() {
    // 一時停止の中断の結果を待つ間に、利用者が止めた。
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    feed(&mut machine, tool_result("a"));
    let out = machine.interrupt("user", at(1)).unwrap();
    assert_eq!(interrupt_of(&out).as_deref(), Some("user"));
    feed(&mut machine, received("user"));
    feed(&mut machine, aborted());
    feed(&mut machine, state("idle"));
    assert!(machine.take_stops().is_empty());
    assert!(machine.pause_view().stopped_by_other);
    assert_eq!(machine.snapshot().state, SessionState::Interrupted);
    // 裏の作業の知らせで起きても消えない。一時停止になっても、止めたのは利用者のまま。
    feed(&mut machine, state("running"));
    feed(&mut machine, says(None, text()));
    feed(&mut machine, aborted());
    assert!(machine.take_stops()[0].stopped_by_other);
    // Deck が発言を渡すと消える。
    send(&mut machine, "t2");
    assert!(!machine.pause_view().stopped_by_other);

    // 一時停止になったあと、取り出す前に止めた。
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, aborted());
    machine.interrupt("user", at(2)).unwrap();
    assert!(machine.take_stops()[0].stopped_by_other);
}

#[test]
fn closing_does_not_count_as_a_stop_by_the_user() {
    let mut machine = with_a_tool();
    machine.closing = true;
    let out = machine.interrupt_to_close("close", at(1)).unwrap();
    assert!(interrupt_of(&out).is_some());
    assert!(!machine.pause_view().stopped_by_other);
    // もう一時停止で止めている途中でも送り、一時停止として終わる。
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    feed(&mut machine, tool_result("a"));
    machine.closing = true;
    let out = machine.interrupt_to_close("close", at(1)).unwrap();
    assert!(interrupt_of(&out).is_some());
    feed(&mut machine, aborted());
    let stops = machine.take_stops();
    assert_eq!((stops.len(), stops[0].stopped_by_other), (1, false));
}

/// 順番待ちの発言があると、CLI は `idle` も `running` も出さずに次のターンを始める。普通の終わりとすれ違った
/// 中断を、そこへ持ち越さない。
#[test]
fn an_interrupt_used_up_by_a_plain_end_does_not_block_the_next_turn() {
    // 一時停止：次のターンも切れ目で止まる。
    let mut machine = with_a_tool();
    send(&mut machine, "t2");
    machine.set_pausing(true, at(1));
    let id = interrupt_of(&feed(&mut machine, tool_result("a"))).unwrap();
    feed(&mut machine, received(&id));
    feed(&mut machine, result(&["t1"], 0.1));
    let out = feed(&mut machine, says(Some("t2"), text()));
    assert!(interrupt_of(&out).is_some());
    let out = feed(&mut machine, aborted());
    assert_eq!(finished(&out)[0].turn_id, turn("t2"));
    assert_eq!(machine.take_stops().len(), 1);

    // 利用者の「止める」のあとに閉じる：動いているターンを止める。
    let mut machine = with_a_tool();
    send(&mut machine, "t2");
    machine.interrupt("user", at(1)).unwrap();
    feed(&mut machine, received("user"));
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, says(Some("t2"), text()));
    assert!(machine.interrupting.is_none());
    machine.closing = true;
    let out = machine.interrupt_to_close("close", at(1)).unwrap();
    assert!(interrupt_of(&out).is_some());
}

/// `idle` と受け取りの間に発言を渡しても、使い終わった中断を次のターンに残さない。
#[test]
fn a_message_sent_before_the_interrupt_is_received_does_not_keep_it() {
    let mut machine = with_a_tool();
    machine.interrupt("user", at(1)).unwrap();
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, state("idle"));
    send(&mut machine, "t2");
    feed(&mut machine, received("user"));
    feed(&mut machine, state("running"));
    assert!(interrupt_of(&machine.set_pausing(true, at(1))).is_some());
}

/// 一時停止の中断の結果を読む前に利用者が止め、2つ目が順番待ちのターンに当たる。誤りの終わりにしない。
#[test]
fn a_second_interrupt_can_hit_the_next_turn() {
    let mut machine = with_a_tool();
    send(&mut machine, "t2");
    machine.set_pausing(true, at(1));
    let id = interrupt_of(&feed(&mut machine, tool_result("a"))).unwrap();
    feed(&mut machine, received(&id));
    machine.interrupt("user", at(1)).unwrap();
    feed(&mut machine, aborted());
    feed(&mut machine, received("user"));
    let out = feed(&mut machine, aborted());
    let ended = finished(&out);
    assert_eq!(ended[0].turn_id, turn("t2"));
    assert_eq!(
        (ended[0].is_error, ended[0].stop_reason.as_deref()),
        (false, Some("interrupted"))
    );
    assert!(machine.take_stops().is_empty(), "どちらも利用者が止めた");
    assert!(machine.interrupting.is_none());
}

/// 受け取りの前に `idle` まで来たら、中断は次に始まったターンに当たる。
#[test]
fn an_interrupt_not_yet_received_waits_for_the_turn_it_hits() {
    let crossed = || {
        let mut machine = with_a_tool();
        machine.set_pausing(true, at(1));
        let id = interrupt_of(&feed(&mut machine, tool_result("a"))).unwrap();
        feed(&mut machine, result(&["t1"], 0.1));
        feed(&mut machine, state("idle"));
        (machine, id)
    };
    let (mut machine, id) = crossed();
    feed(&mut machine, state("running"));
    feed(&mut machine, received(&id));
    let mut line = aborted();
    line["origin"] = json!({ "kind": "task-notification" });
    let out = feed(&mut machine, line);
    assert_eq!(
        finished(&out)[0].stop_reason.as_deref(),
        Some("interrupted")
    );
    assert_eq!(machine.take_stops().len(), 1);

    // 受け取りを言わない CLI でも、2つ目のターンが普通に終われば待つのをやめる。
    let (mut machine, _) = crossed();
    feed(&mut machine, state("running"));
    feed(&mut machine, own_result(1, 0.2));
    assert!(machine.interrupting.is_none());

    // 何にも当たらなければ、受け取りで片付く。
    let (mut machine, id) = crossed();
    feed(&mut machine, received(&id));
    assert!(machine.interrupting.is_none());
    assert!(machine.take_stops().is_empty());
}

#[test]
fn a_tool_cut_by_the_interrupt_is_named() {
    let mut machine = with_a_tool();
    machine.set_pausing(true, at(1));
    feed(&mut machine, tool_result("a"));
    // 中断とすれ違って、次の操作が始まった。
    feed(&mut machine, says(None, tool("b")));
    let mut cut = tool_result("b");
    cut["message"]["content"][0]["is_error"] = json!(true);
    feed(&mut machine, cut);
    feed(&mut machine, says(None, tool("c")));
    feed(&mut machine, aborted());
    assert_eq!(machine.take_stops()[0].tools, ["Bash", "Bash"]);
}

/// 裏の作業が動いたまま閉じた会話を再開すると、発言への返事より先に、知らせだけの結果が来る。
#[test]
fn a_result_without_a_body_does_not_end_the_message_just_sent() {
    let mut machine = machine();
    let out = send(&mut machine, "t1");
    assert_eq!(out.spans.len(), 1);
    feed(&mut machine, notification("b1", "stopped"));
    feed(&mut machine, state("running"));
    let out = feed(&mut machine, own_result(0, 0.0));
    assert!(out.events.is_empty() && out.spans.is_empty(), "{out:?}");
    // 続きの前に `idle` が来ても、まだ読まれていない発言を捨てない。
    feed(&mut machine, state("idle"));
    assert!(machine.pause_view().in_turn);
    assert_eq!(machine.snapshot().state, SessionState::Working);
    let out = feed(&mut machine, says(Some("t1"), text()));
    assert!(matches!(&out.events[0], DeckEvent::MessageAppended(m) if m.turn_id == turn("t1")));
    let out = feed(&mut machine, result(&["t1"], 0.3));
    assert_eq!(finished(&out)[0].turn_id, turn("t1"));
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Idle);
}

/// 裏の作業の知らせで CLI が自分で始めたターン。渡してある発言の終わりにも返事にもしないが、終わりと費用は
/// 今までどおり伝える。
#[test]
fn a_turn_the_cli_started_is_told_without_a_message() {
    let mut machine = machine();
    send(&mut machine, "t1");
    feed(&mut machine, state("running"));
    feed(&mut machine, says(Some("t1"), text()));
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, state("idle"));

    feed(&mut machine, state("running"));
    let view = machine.pause_view();
    assert!(view.in_turn && view.own_turn, "返事の前から途中と数える");
    send(&mut machine, "t2");
    let out = feed(&mut machine, says(None, text()));
    assert!(matches!(&out.events[0], DeckEvent::MessageAppended(m) if m.turn_id.is_none()));
    let out = feed(&mut machine, own_result(1, 0.3));
    let ended = finished(&out);
    assert_eq!((ended.len(), &ended[0].turn_id), (1, &None));
    assert!((ended[0].usage.cost_usd - 0.2).abs() < 1e-9);
    assert_eq!(machine.turns, [TurnId("t2".into())]);

    let out = feed(&mut machine, says(Some("t2"), text()));
    assert!(matches!(&out.events[0], DeckEvent::MessageAppended(m) if m.turn_id == turn("t2")));
    let out = feed(&mut machine, result(&["t2"], 0.4));
    assert_eq!(finished(&out)[0].turn_id, turn("t2"));
    assert!((finished(&out)[0].usage.cost_usd - 0.1).abs() < 1e-9);
}

#[test]
fn a_message_can_end_without_a_reply_and_several_can_end_together() {
    // `/context` などは `num_turns` が 0 でも、発言の ID が付く。
    let mut machine = machine();
    send(&mut machine, "t1");
    feed(&mut machine, state("running"));
    let mut line = result(&["t1"], 0.0);
    line["num_turns"] = json!(0);
    let out = feed(&mut machine, line);
    assert_eq!(finished(&out)[0].turn_id, turn("t1"));
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Idle);

    send(&mut machine, "t2");
    send(&mut machine, "t3");
    feed(&mut machine, state("running"));
    // まとめて答えるときの行。今の発言（後ろ）と、答える発言の一覧が付く。
    let mut line = says(Some("t3"), text());
    line["user_message_uuids"] = json!(["t2", "t3"]);
    let out = feed(&mut machine, line);
    assert!(matches!(&out.events[0], DeckEvent::MessageAppended(m) if m.turn_id == turn("t2")));
    let out = feed(&mut machine, result(&["t2", "t3"], 0.2));
    let ended = finished(&out);
    assert_eq!((ended.len(), &ended[0].turn_id), (1, &turn("t2")));
    assert!(machine.turns.is_empty());
}

/// 組み込みのコマンドの返事の行には、発言の ID が付かない。その前の `init` で決める。
#[test]
fn the_reply_of_a_built_in_command_belongs_to_its_message() {
    let mut machine = with_a_tool();
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, state("idle"));
    send(&mut machine, "t2");
    feed(&mut machine, state("running"));
    feed(
        &mut machine,
        json!({ "type": "system", "subtype": "init", "user_message_uuids": ["t2"] }),
    );
    let out = feed(&mut machine, says(None, text()));
    assert!(matches!(&out.events[0], DeckEvent::MessageAppended(m) if m.turn_id == turn("t2")));
    let out = feed(&mut machine, result(&["t2"], 0.1));
    assert_eq!(finished(&out)[0].turn_id, turn("t2"));
}

/// 裏のサブエージェントだけが動く間は、今までと同じく「作業中」に見せるが、ターンの途中とは数えない。
#[test]
fn background_agents_keep_the_session_working_outside_a_turn() {
    let mut machine = with_a_tool();
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, background(json!([agent("g1"), bash_task()])));
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, state("idle"));
    let view = machine.pause_view();
    assert!(!view.in_turn && !view.own_turn);
    assert_eq!(view.turn_ended, Some(at(1)));
    assert_eq!(view.background[0].since, Some(at(0)));
    assert_eq!(machine.background_tasks(), 2);
    assert_eq!(machine.snapshot().state, SessionState::Working);
    // ターンの外では、一時停止は中断を出さない。
    assert!(machine.set_pausing(true, at(1)).replies.is_empty());
    machine.set_pausing(false, at(1));

    // 普通に終わったら、続きのターンを待つ間も「作業中」のまま。
    feed(&mut machine, notification("g1", "completed"));
    feed(&mut machine, background(json!([bash_task()])));
    assert_eq!(machine.snapshot().state, SessionState::Working);
    machine.tick(at(10));
    assert_eq!(machine.snapshot().state, SessionState::Working);
    feed(&mut machine, state("running"));
    feed(&mut machine, own_result(1, 0.2));
    feed(&mut machine, state("idle"));
    assert_eq!(
        machine.snapshot().state,
        SessionState::Idle,
        "裏の Bash だけなら待機"
    );

    // 続きのターンが来なければ、10秒で待機に戻る。
    feed(&mut machine, background(json!([agent("g2")])));
    feed(&mut machine, background(json!([])));
    assert_eq!(machine.snapshot().state, SessionState::Working);
    let out = machine.tick(at(11));
    assert!(
        matches!(&out.events[..], [DeckEvent::SessionUpdated(s)] if s.state == SessionState::Idle)
    );
}

/// `CLAUDE_CODE_BG_TASKS_REPORT_RUNNING` を知らない CLI は、裏のサブエージェントが終わるまで `idle` を出さない。
#[test]
fn a_cli_that_stays_running_still_becomes_idle_in_the_end() {
    let mut machine = with_a_tool();
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, background(json!([agent("g1")])));
    feed(&mut machine, result(&["t1"], 0.1));
    machine.set_pausing(true, at(1));
    assert!(machine.interrupting.is_none(), "止めるターンはもうない");
    feed(&mut machine, background(json!([])));
    assert_eq!(machine.snapshot().state, SessionState::Working);
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Idle);
}

/// 利用者は、裏のサブエージェントだけが動く会話も止められる。ターンの外の中断には `result` が来ない。
#[test]
fn the_user_can_stop_background_agents_and_the_next_turn_is_not_affected() {
    let mut machine = with_a_tool();
    feed(&mut machine, tool_result("a"));
    feed(&mut machine, background(json!([agent("g1")])));
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, state("idle"));
    let out = machine.interrupt("user", at(1)).unwrap();
    assert!(interrupt_of(&out).is_some());
    feed(&mut machine, killed("g1"));
    feed(&mut machine, notification("g1", "stopped"));
    feed(&mut machine, background(json!([])));
    feed(&mut machine, received("user"));
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Idle);
    assert!(machine.take_stops().is_empty(), "Deck が止めたのではない");
    // 次のターンは一時停止できる。中断の取り残しがない。
    send(&mut machine, "t2");
    feed(&mut machine, state("running"));
    assert!(interrupt_of(&machine.set_pausing(true, at(1))).is_some());
}

/// 一時停止の中断は、裏のサブエージェントも止める。止まったものだけを覚える。
#[test]
fn a_pause_remembers_the_agents_it_stopped() {
    let mut machine = with_a_tool();
    feed(
        &mut machine,
        background(json!([agent("g1"), agent("g2"), agent("g3"), bash_task()])),
    );
    machine.set_pausing(true, at(1));
    let id = interrupt_of(&feed(&mut machine, tool_result("a"))).unwrap();
    feed(&mut machine, killed("g1"));
    feed(&mut machine, notification("g1", "stopped"));
    feed(&mut machine, notification("g2", "completed"));
    let mut inner = notification("b9", "stopped");
    inner["owned_by_subagent"] = json!(true);
    feed(&mut machine, inner);
    feed(&mut machine, notification("b1", "stopped"));
    feed(&mut machine, background(json!([agent("g3"), bash_task()])));
    // 途中で見ても、サブエージェントだけが止まったことにはしない。
    assert!(machine.take_stops().is_empty());
    feed(&mut machine, received(&id));
    feed(&mut machine, notification("g3", "stopped"));
    assert!(machine.take_stops().is_empty());
    feed(&mut machine, aborted());
    let stops = machine.take_stops();
    assert_eq!(stops.len(), 1);
    let ids: Vec<_> = stops[0].agents.iter().map(|task| &task.id).collect();
    assert_eq!(ids, ["g1"]);
    assert_eq!(stops[0].agents[0].description, "調べる");
}

/// 普通の終わりとすれ違った中断は、ターンの外に当たり、サブエージェントだけを止める。
#[test]
fn an_interrupt_after_the_turn_reports_only_the_agents() {
    let paused_late = |agents: Value| {
        let mut machine = with_a_tool();
        feed(&mut machine, background(agents));
        machine.set_pausing(true, at(1));
        let id = interrupt_of(&feed(&mut machine, tool_result("a"))).unwrap();
        feed(&mut machine, result(&["t1"], 0.1));
        feed(&mut machine, state("idle"));
        (machine, id)
    };
    let (mut machine, id) = paused_late(json!([agent("g1")]));
    feed(&mut machine, killed("g1"));
    feed(&mut machine, background(json!([])));
    assert!(machine.take_stops().is_empty());
    feed(&mut machine, received(&id));
    feed(&mut machine, state("idle"));
    let stops = machine.take_stops();
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].kind, PauseKind::AgentsOnly);
    assert_eq!(stops[0].agents.len(), 1);

    // 止めたサブエージェントがなければ、知らせにしない。
    let (mut machine, id) = paused_late(json!([bash_task()]));
    feed(&mut machine, received(&id));
    feed(&mut machine, state("idle"));
    assert!(machine.take_stops().is_empty());

    // 受け取りの前に終わったら、終わりのところで知らせにする。
    let (mut machine, _) = paused_late(json!([agent("g1")]));
    feed(&mut machine, notification("g1", "stopped"));
    machine.exit(None, at(2));
    assert_eq!(machine.take_stops()[0].kind, PauseKind::AgentsOnly);
}

/// 再開したときの「前に終わらなかった」は、止まったと確かめた知らせではない。
#[test]
fn an_unfinished_task_told_at_resume_is_not_proof_of_a_stop() {
    let mut machine = with_a_tool();
    feed(&mut machine, background(json!([agent("g1")])));
    machine.set_pausing(true, at(1));
    feed(&mut machine, tool_result("a"));
    let mut line = notification("g1", "stopped");
    line["reason"] = json!("unfinished_at_resume");
    feed(&mut machine, line);
    feed(&mut machine, aborted());
    assert!(machine.take_stops()[0].agents.is_empty());
}

// ---- 今すぐ伝える（#487） ----

fn send_now(machine: &mut Machine, turn: &str) -> (bool, Output) {
    let turn = TurnId(turn.into());
    machine
        .send_now("方針を変えて", &[], turn, "now", at(1))
        .unwrap()
}

/// 中断した操作の結果。文は 2.1.357 が返したもの。
fn rejected(id: &str) -> Value {
    let mut line = tool_result(id);
    line["message"]["content"][0]["is_error"] = json!(true);
    line["message"]["content"][0]["content"] =
        json!("The user doesn't want to proceed with this tool use.");
    line
}

fn aborted_for(turn: &str) -> Value {
    let mut line = aborted();
    line["user_message_uuid"] = json!(turn);
    line["user_message_uuids"] = json!([turn]);
    line
}

/// Deck が会話に足した文。
fn notes(out: &Output) -> Vec<String> {
    out.events
        .iter()
        .filter_map(|event| match event {
            DeckEvent::MessageAppended(message) if message.role == MessageRole::System => {
                Some(message.text())
            }
            _ => None,
        })
        .filter(|text| !text.is_empty())
        .collect()
}

/// 操作の途中：中断と発言を続けて書き、会話は止まらずに、渡した発言のターンへ進む。何を止めたかが会話に残る。
#[test]
fn telling_now_cuts_the_tool_and_goes_on_with_the_message() {
    let mut machine = with_a_tool();
    assert!(machine.can_send_now());
    let (queued, out) = send_now(&mut machine, "t2");
    assert!(!queued);
    assert_eq!(out.replies.len(), 2);
    assert_eq!(interrupt_of(&out).as_deref(), Some("now"));
    let message: Value = serde_json::from_str(&out.replies[1]).unwrap();
    assert_eq!(
        (&message["type"], &message["uuid"]),
        (&json!("user"), &json!("t2"))
    );
    // 結果が来る前の、次の「今すぐ」は、渡したばかりの発言を止めてしまう。
    assert!(!machine.can_send_now());

    feed(&mut machine, received("now"));
    feed(&mut machine, rejected("a"));
    let out = feed(&mut machine, aborted_for("t1"));
    let ended = finished(&out);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].turn_id, turn("t1"));
    assert_eq!(
        (ended[0].is_error, ended[0].stop_reason.as_deref()),
        (false, Some(crate::OVERTAKEN))
    );
    let said = notes(&out);
    assert!(said.len() == 1 && said[0].contains("Bash"), "{said:?}");
    assert_eq!(machine.snapshot().state, SessionState::Working);
    assert!(!machine.can_send_now(), "まだ扱われていない発言は止めない");

    feed(&mut machine, says(Some("t2"), text()));
    assert!(machine.can_send_now());
    let out = feed(&mut machine, result(&["t2"], 0.1));
    assert_eq!(finished(&out)[0].stop_reason.as_deref(), Some("end_turn"));
    assert!(notes(&out).is_empty());
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Idle);
}

/// 更新のための一時停止とも、利用者の停止とも数えない。
#[test]
fn telling_now_is_neither_a_pause_nor_a_stop() {
    let mut machine = with_a_tool();
    send_now(&mut machine, "t2");
    feed(&mut machine, received("now"));
    feed(&mut machine, aborted_for("t1"));
    assert!(machine.take_stops().is_empty());
    assert!(!machine.pause_view().stopped_by_other);

    // そのあとの一時停止は、割り込んだ発言のターンを切れ目で止める。
    machine.set_pausing(true, at(1));
    assert!(!machine.can_send_now());
    let out = feed(&mut machine, says(Some("t2"), text()));
    assert!(interrupt_of(&out).is_some());
    let out = feed(&mut machine, aborted_for("t2"));
    assert_eq!(
        finished(&out)[0].stop_reason.as_deref(),
        Some("interrupted")
    );
    assert_eq!(machine.take_stops().len(), 1);

    // 割り込んだあとの「止める」は、止めたことになる。
    let mut machine = with_a_tool();
    send_now(&mut machine, "t2");
    machine.interrupt("user", at(1)).unwrap();
    feed(&mut machine, received("now"));
    feed(&mut machine, aborted_for("t1"));
    feed(&mut machine, received("user"));
    let out = feed(&mut machine, aborted_for("t2"));
    assert_eq!(
        finished(&out)[0].stop_reason.as_deref(),
        Some("interrupted")
    );
    assert!(machine.pause_view().stopped_by_other);
    assert_eq!(machine.snapshot().state, SessionState::Interrupted);
}

/// 中断は裏のサブエージェントも止める。止まったものだけを数え、ターンの途中でなければ中断を送らない。
#[test]
fn telling_now_says_which_background_agents_stopped() {
    let mut machine = with_a_tool();
    feed(
        &mut machine,
        background(json!([agent("x"), agent("y"), bash_task()])),
    );
    send_now(&mut machine, "t2");
    feed(&mut machine, background(json!([agent("y"), bash_task()])));
    let said = notes(&feed(&mut machine, aborted_for("t1")));
    assert!(said[0].contains("サブエージェント 1 件"), "{said:?}");

    feed(&mut machine, says(Some("t2"), text()));
    feed(&mut machine, result(&["t2"], 0.1));
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Working);
    let (queued, out) = send_now(&mut machine, "t3");
    assert!(!queued && interrupt_of(&out).is_none());
}

/// 途中のターンが先に普通に終わっていれば、途中で止めたとは言わない。
#[test]
fn telling_now_after_the_turn_ended_is_an_ordinary_message() {
    let mut machine = with_a_tool();
    send_now(&mut machine, "t2");
    let out = feed(&mut machine, result(&["t1"], 0.1));
    assert!(notes(&out).is_empty());
    assert_eq!(finished(&out)[0].stop_reason.as_deref(), Some("end_turn"));
    feed(&mut machine, received("now"));
    let out = feed(&mut machine, says(Some("t2"), text()));
    assert!(notes(&out).is_empty());
    let out = feed(&mut machine, result(&["t2"], 0.2));
    assert_eq!(finished(&out)[0].turn_id, turn("t2"));
    feed(&mut machine, state("idle"));
    assert_eq!(machine.snapshot().state, SessionState::Idle);
    assert!(machine.can_send_now());
}

/// CLI がまだ扱っていないターンと、文脈をまとめている間は、割り込まない。
#[test]
fn telling_now_waits_while_the_cli_is_not_ready_for_it() {
    let mut machine = machine();
    send(&mut machine, "t1");
    assert!(!machine.can_send_now());
    let (queued, out) = send_now(&mut machine, "t2");
    assert!(queued && interrupt_of(&out).is_none());

    let mut machine = with_a_tool();
    let status = |status: Value| json!({ "type": "system", "subtype": "status", "status": status });
    feed(&mut machine, status(json!("compacting")));
    assert!(!machine.can_send_now());
    feed(&mut machine, status(json!(null)));
    assert!(machine.can_send_now());
    machine.set_pausing(true, at(1));
    assert!(!machine.can_send_now());
    machine.set_pausing(false, at(1));
    assert!(machine.can_send_now());
    let ask = json!({ "type": "control_request", "request_id": "r", "request": {
        "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "rm -rf x" } } });
    feed(&mut machine, ask);
    assert_eq!(machine.snapshot().state, SessionState::WaitingPermission);
    assert!(!machine.can_send_now());
    machine.exit(Some(0), at(2));
    assert!(!machine.can_send_now());
}

/// 前のターンの普通の終わりとすれ違っても、渡した発言を捨てない。使い終わった印は、返事が来たら下ろす。
#[test]
fn telling_now_as_the_turn_ends_keeps_the_message() {
    for idle_first in [false, true] {
        let mut machine = with_a_tool();
        send_now(&mut machine, "t2");
        let mut lines = [result(&["t1"], 0.1), state("idle")];
        if idle_first {
            lines.reverse();
        }
        for line in lines {
            feed(&mut machine, line);
            assert_eq!(machine.snapshot().state, SessionState::Working);
        }
        feed(&mut machine, received("now"));
        feed(&mut machine, state("running"));
        feed(&mut machine, says(Some("t2"), tool("b")));
        assert!(machine.can_send_now());
        // 返事のターンが本当に失敗したら、割り込みと取り違えない。
        let out = feed(&mut machine, aborted_for("t2"));
        let ended = finished(&out);
        assert_eq!(ended[0].turn_id, turn("t2"));
        assert!(ended[0].is_error && notes(&out).is_empty());
    }
}

/// `idle` が来ないすれ違い。
#[test]
fn telling_now_does_not_mark_the_next_turn_without_an_idle() {
    let mut machine = with_a_tool();
    send_now(&mut machine, "t2");
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, received("now"));
    feed(&mut machine, says(Some("t2"), tool("b")));
    assert!(machine.can_send_now());
    let out = feed(&mut machine, aborted_for("t2"));
    assert!(finished(&out)[0].is_error && notes(&out).is_empty());
}

/// CLI が自分で始めたターンに割り込み、結果に出所がなくても、渡した発言を終わったことにしない。
#[test]
fn telling_now_into_a_turn_of_the_cli_keeps_the_message() {
    let mut machine = with_a_tool();
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, state("idle"));
    feed(&mut machine, state("running"));
    feed(&mut machine, says(None, tool("b")));
    let (_, out) = send_now(&mut machine, "t2");
    assert!(interrupt_of(&out).is_some());
    feed(&mut machine, received("now"));
    let out = feed(&mut machine, aborted());
    assert_eq!(finished(&out)[0].turn_id, None);
    assert_eq!(machine.snapshot().state, SessionState::Working);
    feed(&mut machine, says(Some("t2"), text()));
    let out = feed(&mut machine, result(&["t2"], 0.2));
    assert_eq!(finished(&out)[0].turn_id, turn("t2"));
}

/// 割り込みの結果を待つ間に閉じても、割り込んだ発言のターンまで「今すぐ伝える」で止めたとは残さない。
#[test]
fn closing_after_telling_now_leaves_one_note() {
    let mut machine = with_a_tool();
    send_now(&mut machine, "t2");
    machine.set_pausing(true, at(1));
    machine.closing = true;
    machine.interrupt_to_close("close", at(1)).unwrap();
    let mut said = Vec::new();
    for line in [
        received("now"),
        aborted_for("t1"),
        received("close"),
        aborted_for("t2"),
    ] {
        said.extend(notes(&feed(&mut machine, line)));
    }
    assert!(said.len() <= 1, "{said:?}");
}

/// 本物の CLI は、受け取りのあとに、止めたターンの書きかけの返事を ID 付きで出す。そこで印を下ろさない。
#[test]
fn telling_now_in_the_middle_of_a_reply_still_cuts_that_turn() {
    let mut machine = with_a_tool();
    feed(&mut machine, tool_result("a"));
    send_now(&mut machine, "t2");
    feed(&mut machine, received("now"));
    feed(&mut machine, says(Some("t1"), text()));
    let out = feed(&mut machine, aborted_for("t1"));
    assert_eq!(
        finished(&out)[0].stop_reason.as_deref(),
        Some(crate::OVERTAKEN)
    );
    let said = notes(&out);
    assert!(
        said.len() == 1 && said[0].contains("返事の途中"),
        "{said:?}"
    );
}

/// 前の発言が CLI の中で待っていて、中断がそちらに当たっても、失敗と数えない。
#[test]
fn telling_now_may_cut_a_message_that_waited_in_the_cli() {
    let mut machine = with_a_tool();
    send(&mut machine, "x");
    send_now(&mut machine, "t2");
    feed(&mut machine, result(&["t1"], 0.1));
    feed(&mut machine, received("now"));
    feed(&mut machine, says(Some("x"), text()));
    let out = feed(&mut machine, aborted_for("x"));
    assert!(!finished(&out)[0].is_error);
    assert_eq!(
        finished(&out)[0].stop_reason.as_deref(),
        Some(crate::OVERTAKEN)
    );
}
