//! CLI の出力から作るスパン（#160）の試験。時刻はミリ秒の時計を差し替えて決める。

use std::cell::Cell;
use std::path::Path;

use deck_api::{SpanKind, TraceSpan};
use serde_json::{Value, json};

use super::*;

thread_local! {
    static CLOCK_MS: Cell<i64> = const { Cell::new(0) };
}

const T0: i64 = 1_764_581_400_000;

fn clock() -> i64 {
    CLOCK_MS.with(Cell::get)
}

/// 時計を T0 から `ms` 進めたところにする。
fn at(ms: i64) -> Timestamp {
    CLOCK_MS.with(|c| c.set(T0 + ms));
    Timestamp::from_unix_secs((T0 + ms) / 1000).unwrap()
}

fn machine() -> Machine {
    let spec = LaunchSpec::work(Path::new("/work"));
    let mut machine =
        Machine::new(&spec, SessionId("s1".into()), HostId("host".into()), 7).with_ms_clock(clock);
    machine.started(at(0));
    machine
}

fn feed(machine: &mut Machine, ms: i64, line: Value) -> Vec<TraceSpan> {
    machine.line(&line.to_string(), at(ms)).spans
}

fn assistant(id: &str, parent: Option<&str>, content: Value, output_tokens: i64) -> Value {
    json!({
        "type": "assistant",
        "parent_tool_use_id": parent,
        "message": {
            "id": id, "model": "claude-opus-5-5", "role": "assistant", "content": content,
            "usage": {
                "input_tokens": 10, "cache_creation_input_tokens": 5,
                "cache_read_input_tokens": 100, "output_tokens": output_tokens,
            },
        },
    })
}

fn tool_use(id: &str, name: &str) -> Value {
    json!([{ "type": "tool_use", "id": id, "name": name, "input": {} }])
}

fn tool_result(id: &str, parent: Option<&str>, is_error: bool) -> Value {
    json!({
        "type": "user",
        "parent_tool_use_id": parent,
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": id, "content": "done", "is_error": is_error },
        ]},
    })
}

fn result_line() -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
        "duration_ms": 20_000, "total_cost_usd": 0.1,
        "usage": {
            "input_tokens": 2, "cache_creation_input_tokens": 100,
            "cache_read_input_tokens": 1000, "output_tokens": 4,
        },
    })
}

fn last<'a>(spans: &'a [TraceSpan], id: &str) -> &'a TraceSpan {
    spans
        .iter()
        .rev()
        .find(|span| span.span_id == id)
        .unwrap_or_else(|| panic!("{id} がない: {spans:?}"))
}

#[test]
fn a_turn_records_its_llm_calls_and_a_tool_with_the_permission_wait() {
    let mut machine = machine();
    let mut spans = machine
        .send("テストを直して", &[], TurnId("turn-1".into()), at(0))
        .unwrap()
        .1
        .spans;
    spans.extend(feed(
        &mut machine,
        3_000,
        assistant(
            "msg_A",
            None,
            json!([{ "type": "text", "text": "見ます" }]),
            7,
        ),
    ));
    spans.extend(feed(
        &mut machine,
        3_500,
        assistant("msg_A", None, tool_use("toolu_1", "Bash"), 30),
    ));
    spans.extend(feed(
        &mut machine,
        3_600,
        json!({
            "type": "control_request", "request_id": "req-1",
            "request": {
                "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "toolu_1",
                "input": { "command": "touch a.txt" },
            },
        }),
    ));
    spans.extend(
        machine
            .answer_permission(
                "req-1",
                PermissionDecision::Allow {
                    remember: false,
                    updated_input: None,
                },
                at(8_600),
            )
            .unwrap()
            .spans,
    );
    spans.extend(feed(
        &mut machine,
        9_100,
        tool_result("toolu_1", None, false),
    ));
    spans.extend(feed(
        &mut machine,
        12_000,
        assistant(
            "msg_B",
            None,
            json!([{ "type": "text", "text": "直しました" }]),
            12,
        ),
    ));
    spans.extend(feed(&mut machine, 12_200, result_line()));

    let turn = last(&spans, "turn-1");
    assert_eq!(turn.kind, SpanKind::Turn);
    assert_eq!(turn.status, SpanStatus::Ok);
    assert_eq!(turn.started_ms, T0);
    assert_eq!(turn.duration_ms, Some(12_200));
    assert_eq!(turn.tokens.as_ref().map(|t| t.cache_read), Some(1000));

    let first = last(&spans, "llm:msg_A");
    assert_eq!((first.started_ms - T0, first.duration_ms), (0, Some(3_500)));
    assert_eq!(first.name, "claude-opus-5-5");
    assert_eq!(first.parent_id.as_deref(), Some("turn-1"));
    assert_eq!(
        first.tokens.as_ref().map(|t| (t.input, t.output)),
        Some((15, 30))
    );

    let tool = last(&spans, "toolu_1");
    assert_eq!(tool.name, "Bash");
    assert_eq!(
        (tool.started_ms - T0, tool.duration_ms),
        (3_500, Some(5_600))
    );
    assert_eq!(tool.waited_ms, Some(5_000));
    assert_eq!(tool.status, SpanStatus::Ok);
    assert_eq!(tool.turn_id, Some(TurnId("turn-1".into())));

    // 次の呼び出しは、ツールの結果が届いたときから。
    let second = last(&spans, "llm:msg_B");
    assert_eq!(
        (second.started_ms - T0, second.duration_ms),
        (9_100, Some(2_900))
    );

    // 始まりと終わりで1回ずつ出し、同じ応答の続きの行では出さない。
    let first_count = spans.iter().filter(|s| s.span_id == "llm:msg_A").count();
    assert_eq!(first_count, 2);
    assert_eq!(spans[0].status, SpanStatus::Running);
}

#[test]
fn a_subagent_nests_under_the_tool_that_called_it_and_a_failed_tool_is_an_error() {
    let mut machine = machine();
    let mut spans = machine
        .send("調べて", &[], TurnId("turn-1".into()), at(0))
        .unwrap()
        .1
        .spans;
    spans.extend(feed(
        &mut machine,
        1_000,
        assistant("msg_A", None, tool_use("toolu_task", "Agent"), 5),
    ));
    spans.extend(feed(
        &mut machine,
        2_000,
        assistant(
            "msg_S",
            Some("toolu_task"),
            tool_use("toolu_grep", "Grep"),
            5,
        ),
    ));
    spans.extend(feed(
        &mut machine,
        2_400,
        tool_result("toolu_grep", Some("toolu_task"), true),
    ));
    spans.extend(feed(
        &mut machine,
        4_000,
        assistant(
            "msg_S2",
            Some("toolu_task"),
            json!([{ "type": "text", "text": "見つけた" }]),
            5,
        ),
    ));
    spans.extend(feed(
        &mut machine,
        4_500,
        tool_result("toolu_task", None, false),
    ));

    let inner = last(&spans, "llm:msg_S");
    assert_eq!(inner.parent_id.as_deref(), Some("toolu_task"));
    assert_eq!(
        (inner.started_ms - T0, inner.duration_ms),
        (1_000, Some(1_000))
    );
    let grep = last(&spans, "toolu_grep");
    assert_eq!(grep.parent_id.as_deref(), Some("toolu_task"));
    assert_eq!(grep.status, SpanStatus::Error);
    let second = last(&spans, "llm:msg_S2");
    assert_eq!(
        (second.started_ms - T0, second.duration_ms),
        (2_400, Some(1_600))
    );
    let task = last(&spans, "toolu_task");
    assert_eq!(task.parent_id.as_deref(), Some("turn-1"));
    assert_eq!(task.duration_ms, Some(3_500));
}

#[test]
fn a_queued_turn_starts_when_the_previous_one_ends_and_exit_cuts_open_spans() {
    let mut machine = machine();
    let mut spans = machine
        .send("1つ目", &[], TurnId("turn-1".into()), at(0))
        .unwrap()
        .1
        .spans;
    let (queued, out) = machine
        .send("2つ目", &[], TurnId("turn-2".into()), at(500))
        .unwrap();
    assert!(queued);
    assert!(out.spans.is_empty(), "順番待ちの発言はまだ始まらない");
    spans.extend(feed(
        &mut machine,
        2_000,
        assistant("msg_A", None, json!([{ "type": "text", "text": "1" }]), 1),
    ));
    spans.extend(feed(&mut machine, 2_100, result_line()));
    spans.extend(feed(
        &mut machine,
        5_000,
        assistant("msg_B", None, tool_use("toolu_1", "Bash"), 1),
    ));

    let second = last(&spans, "turn-2");
    assert_eq!(second.started_ms - T0, 2_100);
    assert_eq!(second.status, SpanStatus::Running);
    let call = last(&spans, "llm:msg_B");
    assert_eq!(call.started_ms - T0, 2_100);
    assert_eq!(call.turn_id, Some(TurnId("turn-2".into())));

    let spans = machine.exit(Some(1), at(9_000)).spans;
    let tool = last(&spans, "toolu_1");
    assert_eq!(tool.status, SpanStatus::Interrupted);
    assert_eq!(tool.duration_ms, Some(4_000));
    assert_eq!(last(&spans, "llm:msg_B").status, SpanStatus::Ok);
    let turn = last(&spans, "turn-2");
    assert_eq!(turn.status, SpanStatus::Interrupted);
    assert_eq!(turn.duration_ms, Some(6_900));
}

#[test]
fn an_api_error_line_ends_its_call_as_an_error() {
    let mut machine = machine();
    machine
        .send("こんにちは", &[], TurnId("turn-1".into()), at(0))
        .unwrap();
    let mut line = assistant(
        "msg_E",
        None,
        json!([{ "type": "text", "text": "API Error: 529" }]),
        0,
    );
    line["message"]["model"] = json!("<synthetic>");
    line["error"] = json!("overloaded");
    let spans = feed(&mut machine, 30_000, line);
    let call = last(&spans, "llm:msg_E");
    assert_eq!(call.status, SpanStatus::Error);
    assert_eq!(call.error.as_deref(), Some("overloaded"));
    assert_eq!(call.duration_ms, Some(30_000));
    assert_eq!(call.name, "llm");
}

#[test]
fn a_late_line_of_a_closed_call_extends_it_instead_of_reopening() {
    let mut machine = machine();
    machine
        .send("並べて読んで", &[], TurnId("turn-1".into()), at(0))
        .unwrap();
    feed(
        &mut machine,
        1_000,
        assistant("msg_A", None, tool_use("toolu_1", "Read"), 5),
    );
    // 2つ目の呼び出しの行より先に、1つ目の結果が届く。
    feed(&mut machine, 1_200, tool_result("toolu_1", None, false));
    let spans = feed(
        &mut machine,
        1_500,
        assistant("msg_A", None, tool_use("toolu_2", "Read"), 9),
    );
    let call = last(&spans, "llm:msg_A");
    assert_eq!(call.status, SpanStatus::Ok, "閉じた呼び出しを開き直さない");
    assert_eq!(call.started_ms - T0, 0);
    assert_eq!(call.duration_ms, Some(1_500));
    assert_eq!(call.tokens.as_ref().map(|t| t.output), Some(9));
    assert_eq!(last(&spans, "toolu_2").status, SpanStatus::Running);

    // 結果の届いたツールを、同じ ID でまた開かない。
    let spans = feed(
        &mut machine,
        1_600,
        assistant("msg_A", None, tool_use("toolu_1", "Read"), 9),
    );
    assert!(spans.iter().all(|span| span.span_id != "toolu_1"));
}

#[test]
fn a_queued_turn_does_not_start_before_it_was_sent() {
    let mut machine = machine();
    machine
        .send("1つ目", &[], TurnId("turn-1".into()), at(0))
        .unwrap();
    feed(&mut machine, 1_000, result_line());
    // CLI が自分で始めたターンの最中に送ったので、順番待ちになる。
    machine.session.state = SessionState::Working;
    let (queued, _) = machine
        .send("2つ目", &[], TurnId("turn-2".into()), at(90_000))
        .unwrap();
    assert!(queued);
    let spans = feed(
        &mut machine,
        95_000,
        assistant("msg_B", None, json!([{ "type": "text", "text": "2" }]), 1),
    );
    assert_eq!(last(&spans, "turn-2").started_ms - T0, 90_000);
}

#[test]
fn a_queued_turn_that_ends_with_only_a_result_still_gets_a_span() {
    let mut machine = machine();
    machine
        .send("1つ目", &[], TurnId("turn-1".into()), at(0))
        .unwrap();
    machine
        .send("/compact", &[], TurnId("turn-2".into()), at(100))
        .unwrap();
    feed(&mut machine, 1_000, result_line());
    let spans = feed(&mut machine, 1_300, result_line());
    let turn = last(&spans, "turn-2");
    assert_eq!(turn.status, SpanStatus::Ok);
    assert_eq!(turn.started_ms - T0, 1_000);
    assert_eq!(turn.duration_ms, Some(300));
}

#[test]
fn a_turn_without_a_result_closes_its_open_calls_when_the_next_turn_starts() {
    let state = |state: &str| json!({ "type": "system", "subtype": "session_state_changed", "state": state });
    let mut machine = machine();
    let mut spans = machine
        .send("1つ目", &[], TurnId("turn-1".into()), at(0))
        .unwrap()
        .1
        .spans;
    let (queued, _) = machine
        .send("2つ目", &[], TurnId("turn-2".into()), at(500))
        .unwrap();
    assert!(queued);
    spans.extend(feed(&mut machine, 1_000, result_line()));
    // 次の発言のターンが始まり、サブエージェントの中でコマンドが動く。
    spans.extend(feed(
        &mut machine,
        2_000,
        assistant("msg_A", None, tool_use("toolu_task", "Task"), 5),
    ));
    spans.extend(feed(
        &mut machine,
        3_000,
        assistant(
            "msg_S",
            Some("toolu_task"),
            tool_use("toolu_bash", "Bash"),
            5,
        ),
    ));
    // CLI は 2つ目を1つ目の結果に含めて待機に戻り、2つ目の結果は届かない（#562）。
    spans.extend(feed(&mut machine, 4_000, state("idle")));
    let (queued, out) = machine
        .send("3つ目", &[], TurnId("turn-3".into()), at(9_000))
        .unwrap();
    assert!(!queued);
    spans.extend(out.spans);

    let error = Some("ターンの結果が届かなかった");
    for id in ["toolu_task", "toolu_bash", "turn-2"] {
        let span = last(&spans, id);
        assert_eq!(span.status, SpanStatus::Error, "{id}");
        assert_eq!(span.error.as_deref(), error, "{id}");
        let end = span.started_ms + i64::from(span.duration_ms.unwrap()) - T0;
        assert_eq!(end, 9_000, "{id}");
    }
    assert_eq!(last(&spans, "llm:msg_S").status, SpanStatus::Ok);
    assert_eq!(last(&spans, "turn-3").status, SpanStatus::Running);

    // 前のターンの行が遅れて届いても、新しいターンの下に開き直さない。
    let late = feed(
        &mut machine,
        9_500,
        assistant(
            "msg_S",
            Some("toolu_task"),
            tool_use("toolu_bash", "Bash"),
            5,
        ),
    );
    assert!(
        late.iter()
            .all(|s| s.status != SpanStatus::Running && s.turn_id != Some(TurnId("turn-3".into()))),
        "{late:?}"
    );
    let late = feed(
        &mut machine,
        9_600,
        tool_result("toolu_bash", Some("toolu_task"), false),
    );
    assert!(late.iter().all(|s| s.span_id != "toolu_bash"), "{late:?}");
    // 次のターンでは、前のターンのツールを開いたまま持ち越さない。
    let spans = machine.exit(Some(0), at(10_000)).spans;
    assert!(
        spans
            .iter()
            .all(|s| s.span_id != "toolu_task" && s.span_id != "toolu_bash"),
        "{spans:?}"
    );
}

/// 応答の始まりと終わりの `stream_event`。`usage` は `message_delta` の値。
fn message_start(id: &str) -> Value {
    json!({
        "type": "stream_event", "parent_tool_use_id": null,
        "event": { "type": "message_start", "message": {
            "id": id, "model": "claude-opus-5-5", "role": "assistant", "content": [],
            "usage": {
                "input_tokens": 10, "cache_creation_input_tokens": 5,
                "cache_read_input_tokens": 100, "output_tokens": 3,
            },
        }},
    })
}

fn message_delta(usage: Value) -> Value {
    json!({
        "type": "stream_event", "parent_tool_use_id": null,
        "event": {
            "type": "message_delta", "delta": { "stop_reason": "tool_use" }, "usage": usage,
        },
    })
}

fn llm_outputs(spans: &[TraceSpan]) -> Vec<(String, u32)> {
    let mut ids: Vec<&str> = Vec::new();
    for span in spans.iter().filter(|s| s.kind == SpanKind::Llm) {
        if !ids.contains(&span.span_id.as_str()) {
            ids.push(&span.span_id);
        }
    }
    ids.into_iter()
        .map(|id| {
            (
                id.to_string(),
                last(spans, id).tokens.as_ref().unwrap().output,
            )
        })
        .collect()
}

/// 行の順は、本物の CLI（2.1.358）が偽の API に対して出したもの（#825）。`assistant` の行の出力は始まりの
/// 値（3）で、終わりの値は `message_delta` にだけ来る。ツールは `message_delta` より前に動き始める。
#[test]
fn main_calls_record_the_final_tokens_and_add_up_to_the_result() {
    let mut machine = machine();
    let mut spans = machine
        .send("調べて", &[], TurnId("turn-1".into()), at(0))
        .unwrap()
        .1
        .spans;
    let mut result = result_line();
    result["usage"]["output_tokens"] = json!(505);
    for (ms, line) in [
        (900, message_start("msg_1")),
        (
            1_000,
            assistant("msg_1", None, tool_use("toolu_task", "Agent"), 3),
        ),
        (
            1_100,
            message_delta(json!({
                "input_tokens": 10, "cache_creation_input_tokens": 5,
                "cache_read_input_tokens": 100, "output_tokens": 101,
            })),
        ),
        (
            2_000,
            assistant("msg_S", Some("toolu_task"), tool_use("toolu_b", "Bash"), 3),
        ),
        (2_500, tool_result("toolu_b", Some("toolu_task"), false)),
        (3_000, tool_result("toolu_task", None, false)),
        (3_100, message_start("msg_2")),
        (
            4_000,
            assistant("msg_2", None, json!([{ "type": "text", "text": "済" }]), 3),
        ),
        // 出力だけの `message_delta` では、入力は始まりの値のまま。
        (4_200, message_delta(json!({ "output_tokens": 404 }))),
        (4_300, result),
    ] {
        spans.extend(feed(&mut machine, ms, line));
    }
    assert_eq!(
        llm_outputs(&spans),
        [
            ("llm:msg_1".to_string(), 101),
            // サブエージェントには `stream_event` が出ないので、始まりの値のまま。
            ("llm:msg_S".to_string(), 3),
            ("llm:msg_2".to_string(), 404),
        ]
    );
    let main: u32 = spans
        .iter()
        .filter(|s| s.kind == SpanKind::Llm && s.status == SpanStatus::Ok)
        .filter(|s| s.parent_id.as_deref() == Some("turn-1"))
        .map(|s| s.tokens.as_ref().unwrap().output)
        .sum();
    let turn = last(&spans, "turn-1").tokens.clone().unwrap();
    assert_eq!(main, turn.output, "本体の合計が `result` と合う");

    let second = last(&spans, "llm:msg_2");
    let tokens = second.tokens.as_ref().unwrap();
    assert_eq!((tokens.input, tokens.cache_read), (15, 100));
    assert_eq!(second.duration_ms, Some(1_200), "終わりは message_delta");
    assert_eq!(second.name, "claude-opus-5-5");
    // 途中の更新は出さない（始まりと終わりの2回だけ）。
    assert_eq!(spans.iter().filter(|s| s.span_id == "llm:msg_2").count(), 2);
}

#[test]
fn late_lines_and_early_tool_results_do_not_bring_back_the_first_tokens() {
    let mut machine = machine();
    machine
        .send("並べて読んで", &[], TurnId("turn-1".into()), at(0))
        .unwrap();
    let mut spans = Vec::new();
    for (ms, line) in [
        (900, message_start("msg_1")),
        (
            1_000,
            assistant("msg_1", None, tool_use("toolu_1", "Read"), 3),
        ),
        // ツールの結果が `message_delta` より先に届く。閉じた呼び出しを直す。
        (1_050, tool_result("toolu_1", None, false)),
        (1_100, message_delta(json!({ "output_tokens": 70 }))),
        // 同じ応答の行があとから届いても、始まりの値に戻さない。
        (
            1_200,
            assistant("msg_1", None, tool_use("toolu_2", "Read"), 3),
        ),
    ] {
        spans.extend(feed(&mut machine, ms, line));
    }
    assert_eq!(llm_outputs(&spans), [("llm:msg_1".to_string(), 70)]);
    assert_eq!(last(&spans, "llm:msg_1").status, SpanStatus::Ok);

    // 前の応答の終わりの値を、次の応答や、終わりの届かなかった応答に付けない。
    let mut spans = Vec::new();
    for (ms, line) in [
        (2_000, message_start("msg_2")),
        (
            2_100,
            assistant("msg_2", None, tool_use("toolu_3", "Read"), 3),
        ),
        (2_200, tool_result("toolu_3", None, false)),
        (
            3_000,
            assistant("msg_3", None, json!([{ "type": "text", "text": "済" }]), 9),
        ),
        (3_100, result_line()),
    ] {
        spans.extend(feed(&mut machine, ms, line));
    }
    assert_eq!(
        llm_outputs(&spans),
        [("llm:msg_2".to_string(), 3), ("llm:msg_3".to_string(), 9)]
    );
}
