use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::{LimitSignal, RateLimitKind};

fn now() -> Timestamp {
    Timestamp::parse_rfc3339("2026-12-01T09:30:00Z").unwrap()
}

fn machine_for(spec: LaunchSpec) -> Machine {
    let mut machine = Machine::new(&spec, SessionId("s1".into()), HostId("host".into()), 7);
    machine.started(now());
    machine
}

fn machine() -> Machine {
    machine_for(LaunchSpec::work(Path::new("/work")))
}

fn feed(machine: &mut Machine, line: Value) -> Output {
    machine.line(&line.to_string(), now())
}

fn state_line(state: &str) -> Value {
    json!({ "type": "system", "subtype": "session_state_changed", "state": state })
}

fn result_line(total_cost: f64) -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
        "duration_ms": 1500, "total_cost_usd": total_cost,
        "usage": {
            "input_tokens": 2, "cache_creation_input_tokens": 100,
            "cache_read_input_tokens": 1000, "output_tokens": 4,
        },
    })
}

fn can_use_tool(request_id: &str, tool: &str) -> Value {
    json!({
        "type": "control_request", "request_id": request_id,
        "request": {
            "subtype": "can_use_tool", "tool_name": tool, "tool_use_id": "toolu_1",
            "input": { "command": "touch a.txt" },
            "permission_suggestions": [
                { "type": "addRules", "behavior": "allow", "destination": "localSettings",
                  "rules": [{ "toolName": "Bash", "ruleContent": "touch *" }] },
                { "type": "setMode", "mode": "bypassPermissions", "destination": "session" },
            ],
        },
    })
}

fn send(machine: &mut Machine, text: &str, turn: &str) -> (bool, Output) {
    machine.send(text, &[], TurnId(turn.into()), now()).unwrap()
}

fn session_of(out: &Output) -> &AgentSession {
    out.events
        .iter()
        .rev()
        .find_map(|event| match event {
            DeckEvent::SessionUpdated(session) => Some(session),
            _ => None,
        })
        .expect("SessionUpdated がない")
}

fn turn_finished(out: &Output) -> &TurnFinished {
    out.events
        .iter()
        .find_map(|event| match event {
            DeckEvent::TurnFinished(finished) => Some(finished),
            _ => None,
        })
        .expect("TurnFinished がない")
}

fn reply(out: &Output) -> Value {
    serde_json::from_str(&out.replies[0]).unwrap()
}

#[test]
fn send_writes_user_line_and_records_message() {
    let mut machine = machine();
    let (queued, out) = send(&mut machine, "こんにちは", "t1");
    assert!(!queued);
    assert_eq!(reply(&out)["message"]["content"], "こんにちは");
    assert_eq!(reply(&out)["uuid"], "t1");
    let DeckEvent::MessageAppended(message) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!((message.seq, message.role), (1, MessageRole::User));
    assert_eq!(session_of(&out).state, SessionState::Working);
    assert!(send(&mut machine, "もう1つ", "t2").0, "作業中は queued");
}

#[test]
fn message_with_images_sends_content_blocks() {
    let mut machine = machine();
    let images = [ImageInput {
        media_type: "image/png".into(),
        bytes: b"\x89PNG".to_vec(),
    }];
    let (_, out) = machine
        .send("直す", &images, TurnId("t1".into()), now())
        .unwrap();
    assert_eq!(
        reply(&out)["message"]["content"],
        json!([
            { "type": "text", "text": "直す" },
            {
                "type": "image",
                "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw==" },
            },
        ])
    );
    let DeckEvent::MessageAppended(message) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    let [ContentBlock::Text(_), ContentBlock::Attachment(attachment)] = &message.blocks[..] else {
        panic!("{:?}", message.blocks);
    };
    assert_eq!(
        (attachment.media_type.as_str(), attachment.total_bytes),
        ("image/png", 4)
    );
}

#[test]
fn resumed_session_continues_seq() {
    let mut spec = LaunchSpec::work(Path::new("/work"));
    spec.first_seq = 41;
    let mut machine = machine_for(spec);
    let (_, out) = send(&mut machine, "続き", "t1");
    let DeckEvent::MessageAppended(message) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(message.seq, 41);
}

#[test]
fn stream_assistant_and_result_become_events() {
    let mut machine = machine();
    send(&mut machine, "hi", "t1");
    let out = feed(
        &mut machine,
        json!({ "type": "system", "subtype": "init", "model": "claude-haiku",
                "permissionMode": "default", "claude_code_version": "2.1.333" }),
    );
    assert_eq!(session_of(&out).cli_version.as_deref(), Some("2.1.333"));

    let delta = json!({ "type": "stream_event", "parent_tool_use_id": null,
        "event": { "type": "content_block_delta", "delta": { "type": "text_delta", "text": "O" } } });
    let out = feed(&mut machine, delta);
    assert!(matches!(&out.events[..], [DeckEvent::MessageDelta(d)]
        if d.text == "O" && d.turn_id == Some(TurnId("t1".into()))));

    let thinking = json!({ "type": "assistant", "uuid": "u0",
        "message": { "content": [{ "type": "thinking", "thinking": "秘密" }] } });
    assert!(feed(&mut machine, thinking).events.is_empty());

    let out = feed(
        &mut machine,
        json!({ "type": "assistant", "uuid": "u1", "parent_tool_use_id": null,
            "message": {
                "content": [
                    { "type": "text", "text": "OK" },
                    { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "ls" } },
                ],
                "usage": { "input_tokens": 1, "cache_read_input_tokens": 20,
                           "cache_creation_input_tokens": 300, "output_tokens": 4000 },
            } }),
    );
    let DeckEvent::MessageAppended(message) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(message.seq, 2);
    assert_eq!(message.blocks.len(), 2);
    assert_eq!(session_of(&out).context_tokens, Some(4321));

    let out = feed(
        &mut machine,
        json!({ "type": "user", "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "toolu_1", "is_error": true,
              "content": [{ "type": "text", "text": "失敗" }] } ] } }),
    );
    assert!(matches!(&out.events[0], DeckEvent::MessageAppended(m)
        if m.role == MessageRole::System
        && matches!(&m.blocks[0], ContentBlock::ToolResult(r) if r.is_error && r.preview == "失敗")));

    let out = feed(&mut machine, result_line(0.010));
    let finished = turn_finished(&out);
    assert_eq!(finished.turn_id, Some(TurnId("t1".into())));
    assert_eq!(finished.usage.input_tokens, 102);
    assert_eq!(finished.duration_ms, 1500);
    let out = feed(&mut machine, state_line("idle"));
    assert_eq!(session_of(&out).state, SessionState::Idle);
}

#[test]
fn a_turn_keeps_the_models_that_replied_with_the_main_one_first() {
    fn said(model: &str, parent: Value) -> Value {
        json!({ "type": "assistant", "parent_tool_use_id": parent,
            "message": { "model": model, "content": [{ "type": "text", "text": "OK" }] } })
    }
    let mut machine = machine();
    send(&mut machine, "1", "t1");
    for line in [
        said("helper", json!("toolu_1")),
        said("helper", json!("toolu_1")),
        said("main", Value::Null),
        said("<synthetic>", Value::Null),
    ] {
        feed(&mut machine, line);
    }
    let out = feed(&mut machine, result_line(0.010));
    assert_eq!(turn_finished(&out).models, ["main", "helper"]);

    // 次のターンに持ち越さない。応答の前にプロセスが終われば、分からないまま。
    feed(&mut machine, state_line("idle"));
    send(&mut machine, "2", "t2");
    let out = machine.exit(Some(1), now());
    assert!(turn_finished(&out).models.is_empty());
}

#[test]
fn usage_accumulates_and_cost_is_difference() {
    let mut machine = machine();
    send(&mut machine, "1", "t1");
    feed(&mut machine, result_line(0.010));
    feed(&mut machine, state_line("idle"));
    send(&mut machine, "2", "t2");
    let out = feed(&mut machine, result_line(0.025));
    assert!((turn_finished(&out).usage.cost_usd - 0.015).abs() < 1e-9);
    let total = session_of(&out).usage.clone().unwrap();
    assert_eq!(total.input_tokens, 204);
    assert_eq!(total.cache_read_tokens, 2000);
    assert!((total.cost_usd - 0.025).abs() < 1e-9);
}

#[test]
fn resumed_cost_is_difference_from_prior_total() {
    let old = SessionId("old".into());
    let mut spec = LaunchSpec::work(Path::new("/work"));
    spec.start = StartFrom::Resume(old.clone());
    spec.prior_usage = Some(UsageTotal {
        input_tokens: 5_000_000_000,
        output_tokens: 10,
        cache_read_tokens: 0,
        cost_usd: 1.0,
    });
    let mut machine = machine_for(spec.clone());
    send(&mut machine, "x", "t1");
    let out = feed(&mut machine, result_line(1.25));
    assert!((turn_finished(&out).usage.cost_usd - 0.25).abs() < 1e-9);
    let total = session_of(&out).usage.clone().unwrap();
    assert_eq!(total.input_tokens, 5_000_000_102);
    assert!((total.cost_usd - 1.25).abs() < 1e-9);

    // 元の累計が分からなければ、最初のターンの費用に過去の分を入れない。
    spec.prior_usage = None;
    let mut machine = machine_for(spec);
    send(&mut machine, "x", "t1");
    let out = feed(&mut machine, result_line(1.25));
    assert_eq!(turn_finished(&out).usage.cost_usd, 0.0);
    assert!((session_of(&out).usage.as_ref().unwrap().cost_usd - 1.25).abs() < 1e-9);
    feed(&mut machine, state_line("idle"));
    send(&mut machine, "y", "t2");
    let out = feed(&mut machine, result_line(1.5));
    assert!((turn_finished(&out).usage.cost_usd - 0.25).abs() < 1e-9);
}

#[test]
fn queued_message_runs_after_interrupt() {
    let mut machine = machine();
    send(&mut machine, "長い作業", "t1");
    send(&mut machine, "次", "t2");
    machine.interrupt("int-1", now()).unwrap();
    let aborted =
        json!({ "type": "result", "subtype": "error_during_execution", "is_error": true });
    feed(&mut machine, aborted);
    assert_eq!(machine.session.state, SessionState::Working);
    let out = feed(&mut machine, result_line(0.01));
    assert_eq!(turn_finished(&out).turn_id, Some(TurnId("t2".into())));
    feed(&mut machine, state_line("idle"));
    assert_eq!(machine.session.state, SessionState::Idle);
}

#[test]
fn permission_allow_with_remember_stays_in_session() {
    let mut machine = machine();
    send(&mut machine, "touch", "t1");
    let out = feed(&mut machine, can_use_tool("req-1", "Bash"));
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.kind, AttentionKind::Permission);
    assert_eq!(item.permission.as_ref().unwrap().request_id, "req-1");
    assert_eq!(session_of(&out).state, SessionState::WaitingPermission);

    let out = machine
        .answer_permission(
            "req-1",
            PermissionDecision::Allow {
                remember: true,
                updated_input: None,
            },
            now(),
        )
        .unwrap();
    let response = &reply(&out)["response"];
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["behavior"], "allow");
    assert_eq!(
        response["response"]["updatedInput"]["command"],
        "touch a.txt"
    );
    let rules = response["response"]["updatedPermissions"]
        .as_array()
        .unwrap();
    assert_eq!(rules.len(), 1, "モードの切り替えは返さない");
    assert_eq!(
        rules[0]["destination"], "session",
        "設定ファイルは書き換えない"
    );
    assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
        if r.status == AttentionStatus::Answered && r.id == item.id));
    assert_eq!(session_of(&out).state, SessionState::Working);

    assert_eq!(
        machine
            .answer_permission(
                "req-1",
                PermissionDecision::Allow {
                    remember: false,
                    updated_input: None
                },
                now()
            )
            .unwrap_err(),
        AgentError::UnknownRequest("req-1".into()),
        "二重には答えない"
    );
}

#[test]
fn permission_allowed_with_edits_runs_the_edited_input_and_is_not_remembered() {
    let mut machine = machine();
    send(&mut machine, "touch", "t1");
    let out = feed(&mut machine, can_use_tool("req-1", "Bash"));
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    let edited = json!({ "command": "touch b.txt" });
    let out = machine
        .answer_permission(
            "req-1",
            PermissionDecision::Allow {
                remember: true,
                updated_input: Some(edited.clone()),
            },
            now(),
        )
        .unwrap();
    let response = &reply(&out)["response"]["response"];
    assert_eq!(response["behavior"], "allow");
    assert_eq!(response["updatedInput"], edited, "直した入力で行わせる");
    assert!(
        response.get("updatedPermissions").is_none(),
        "直した入力は以後の許しにしない"
    );
    assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
    if r.id == item.id
        && r.answer == Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(edited.to_string()),
            edited_risk: None,
        }))));
}

#[test]
fn mode_and_directory_suggestions_are_not_remembered() {
    let mut machine = machine();
    send(&mut machine, "x", "t1");
    let mut line = can_use_tool("req-1", "Edit");
    line["request"]["permission_suggestions"] = json!([
        { "type": "setMode", "mode": "acceptEdits", "destination": "session" },
        { "type": "addDirectories", "directories": ["/home"], "destination": "session" },
    ]);
    line["request"]["input"] = json!({ "content": "あ".repeat(10_000) });
    let out = feed(&mut machine, line);
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    let shown = &item.permission.as_ref().unwrap().input_preview;
    assert_eq!(shown.matches('あ').count(), 10_000, "全文を見せる");

    let out = machine
        .answer_permission(
            "req-1",
            PermissionDecision::Allow {
                remember: true,
                updated_input: None,
            },
            now(),
        )
        .unwrap();
    assert!(
        reply(&out)["response"]["response"]
            .get("updatedPermissions")
            .is_none()
    );
    assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
        if r.answer == Some(AttentionAnswer::Allow(AllowAnswer { remember: false, edited_input: None, edited_risk: None }))));
}

#[test]
fn turn_finished_before_interrupt_is_not_marked_interrupted() {
    let mut machine = machine();
    send(&mut machine, "A", "t1");
    send(&mut machine, "B", "t2");
    machine.interrupt("int-1", now()).unwrap();
    let out = feed(&mut machine, result_line(0.01));
    assert_eq!(turn_finished(&out).stop_reason.as_deref(), Some("end_turn"));
    let out = feed(
        &mut machine,
        json!({ "type": "result", "subtype": "error_during_execution", "is_error": true,
                "terminal_reason": "aborted_streaming" }),
    );
    assert_eq!(turn_finished(&out).turn_id, Some(TurnId("t2".into())));
    assert_eq!(
        turn_finished(&out).stop_reason.as_deref(),
        Some("interrupted")
    );
    assert!(!turn_finished(&out).is_error);
}

#[test]
fn remember_is_ignored_when_cli_forbids_it() {
    let mut machine = machine();
    send(&mut machine, "x", "t1");
    let mut line = can_use_tool("req-1", "Bash");
    line["request"]["suppress_always_allow_rule"] = json!(true);
    feed(&mut machine, line);
    let out = machine
        .answer_permission(
            "req-1",
            PermissionDecision::Allow {
                remember: true,
                updated_input: None,
            },
            now(),
        )
        .unwrap();
    assert!(
        reply(&out)["response"]["response"]
            .get("updatedPermissions")
            .is_none()
    );
}

#[test]
fn permission_gets_a_deadline_and_expiry_denies_without_allowing() {
    let mut machine = machine();
    send(&mut machine, "touch", "t1");
    let out = feed(&mut machine, can_use_tool("req-1", "Bash"));
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    // 期限で許可はせず、期限が来たら断る。
    assert_eq!(
        item.deadline.map(|d| now().secs_until(d)),
        Some(deck_api::PERMISSION_WAIT_SECS)
    );
    assert_eq!(item.on_timeout, deck_api::TimeoutDefault::Cancel);
    let out = machine
        .answer_permission(
            "req-1",
            PermissionDecision::Expire {
                message: "期限".into(),
            },
            now(),
        )
        .unwrap();
    assert_eq!(reply(&out)["response"]["response"]["behavior"], "deny");
    assert_eq!(reply(&out)["response"]["response"]["message"], "期限");
    assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
        if r.resolution == Some(deck_api::AttentionResolution::Expired)));
}

#[test]
fn permission_deny_and_cancel() {
    let mut machine = machine();
    send(&mut machine, "touch", "t1");
    feed(&mut machine, can_use_tool("req-1", "Bash"));
    let out = machine
        .answer_permission(
            "req-1",
            PermissionDecision::Deny {
                message: "だめ".into(),
            },
            now(),
        )
        .unwrap();
    assert_eq!(reply(&out)["response"]["response"]["behavior"], "deny");
    assert_eq!(reply(&out)["response"]["response"]["message"], "だめ");

    feed(&mut machine, can_use_tool("req-2", "Bash"));
    let out = feed(
        &mut machine,
        json!({ "type": "control_cancel_request", "request_id": "req-2" }),
    );
    assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
        if r.status == AttentionStatus::Dismissed));
}

/// 空の `message` は、CLI が空の失敗の `tool_result` として会話に残し、その会話が以後ずっと API に断られる。
#[test]
fn denying_without_a_reason_never_sends_an_empty_message() {
    let mut machine = machine();
    send(&mut machine, "touch", "t1");
    let decisions: [fn(String) -> PermissionDecision; 2] = [
        |message| PermissionDecision::Deny { message },
        |message| PermissionDecision::Expire { message },
    ];
    for (n, decision) in decisions.into_iter().enumerate() {
        for (m, blank) in ["", " \n\t", "\u{3000}"].into_iter().enumerate() {
            let id = format!("req-{n}-{m}");
            feed(&mut machine, can_use_tool(&id, "Bash"));
            let out = machine
                .answer_permission(&id, decision(blank.into()), now())
                .unwrap();
            let response = reply(&out)["response"]["response"].clone();
            assert_eq!(response["behavior"], "deny");
            assert_eq!(response["message"], DENIED_WITHOUT_REASON);
            // 答えの記録には、送られたままを残す（画面は「拒否」とだけ出す）。
            assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
                if matches!(&r.answer, Some(AttentionAnswer::Deny(d)) if d.message == blank)));
        }
    }
}

#[test]
fn chat_session_and_questions_are_denied_without_asking() {
    for (mut machine, tool) in [
        (machine_for(LaunchSpec::chat(Path::new("/work"))), "Write"),
        (machine(), "AskUserQuestion"),
        (
            machine_for(LaunchSpec::coordinator(Path::new("/dot"))),
            "Bash",
        ),
    ] {
        send(&mut machine, "x", "t1");
        let out = feed(&mut machine, can_use_tool("req-1", tool));
        assert_eq!(reply(&out)["response"]["response"]["behavior"], "deny");
        assert!(
            !out.events
                .iter()
                .any(|e| matches!(e, DeckEvent::AttentionOpened(_)))
        );
    }
}

#[test]
fn unknown_control_request_gets_error_response() {
    let mut machine = machine();
    let out = feed(
        &mut machine,
        json!({ "type": "control_request", "request_id": "h1",
                "request": { "subtype": "hook_callback" } }),
    );
    assert_eq!(reply(&out)["response"]["subtype"], "error");
    assert_eq!(reply(&out)["response"]["request_id"], "h1");
}

#[test]
fn interrupt_stops_turn_and_session_continues() {
    let mut machine = machine();
    assert!(
        machine
            .interrupt("int-0", now())
            .unwrap()
            .replies
            .is_empty(),
        "止めるものがなければ何も書かない"
    );
    send(&mut machine, "sleep", "t1");
    feed(&mut machine, can_use_tool("req-1", "Bash"));
    let out = machine.interrupt("int-1", now()).unwrap();
    assert_eq!(reply(&out)["request"]["subtype"], "interrupt");
    assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
        if r.status == AttentionStatus::Dismissed));

    let out = feed(
        &mut machine,
        json!({ "type": "result", "subtype": "error_during_execution", "is_error": true,
                "terminal_reason": "aborted_tools", "duration_ms": 10 }),
    );
    let finished = turn_finished(&out);
    assert!(!finished.is_error);
    assert_eq!(finished.stop_reason.as_deref(), Some("interrupted"));
    // 中断の前に何もキューに入れていないので、中断のまま待つ。
    feed(&mut machine, state_line("requires_action"));
    feed(&mut machine, state_line("idle"));
    assert_eq!(machine.session.state, SessionState::Interrupted);

    let (queued, out) = send(&mut machine, "次", "t2");
    assert!(!queued);
    assert_eq!(session_of(&out).state, SessionState::Working);
    let out = feed(&mut machine, result_line(0.01));
    assert_eq!(turn_finished(&out).stop_reason.as_deref(), Some("end_turn"));
}

#[test]
fn idle_drops_turns_absorbed_into_the_previous_one_only() {
    let mut machine = machine();
    send(&mut machine, "1", "t1");
    send(&mut machine, "2", "t2");
    feed(&mut machine, result_line(0.01));
    // result のあとに送った発言は残す。
    send(&mut machine, "3", "t3");
    feed(&mut machine, state_line("idle"));
    assert_eq!(machine.turns, [TurnId("t3".into())]);
}

#[test]
fn exit_reports_failure_unless_closing() {
    for (closing, code, state) in [
        (false, Some(1), SessionState::Failed),
        (false, None, SessionState::Failed),
        (false, Some(0), SessionState::Done),
        (true, None, SessionState::Done),
    ] {
        let mut machine = machine();
        send(&mut machine, "x", "t1");
        feed(&mut machine, can_use_tool("req-1", "Bash"));
        machine.closing = closing;
        let out = machine.exit(code, now());
        assert_eq!(session_of(&out).state, state, "{closing} {code:?}");
        assert_eq!(turn_finished(&out).is_error, !closing);
        assert!(matches!(out.events[0], DeckEvent::AttentionResolved(_)));
        assert!(
            machine.exit(code, now()).events.is_empty(),
            "2回目は何もしない"
        );
        assert_eq!(
            machine
                .send("y", &[], TurnId("t2".into()), now())
                .unwrap_err(),
            AgentError::Exited { code }
        );
    }
}

#[test]
fn broken_and_unknown_lines_are_ignored() {
    let mut machine = machine();
    for line in ["", "not json", "[1]", r#"{"type":"rate_limit_event"}"#] {
        let out = machine.line(line, now());
        assert!(out.events.is_empty() && out.replies.is_empty(), "{line}");
    }
}

#[test]
fn preview_truncates_on_char_boundary() {
    let (text, truncation) = preview(&"あ".repeat(121), 120);
    assert_eq!(text.chars().count(), 120);
    assert_eq!(truncation.unwrap().total_bytes, 363);
}

/// リスクの段階の設定を入れた作業用のセッション。作業フォルダは本物の一時フォルダ（リンクの先を確かめる）。
fn machine_with_policy(dir: &crate::testing::TempDir, policy: crate::RiskPolicy) -> Machine {
    let mut spec = LaunchSpec::work(dir.path());
    spec.risk_policy = policy;
    // `auto` は CLI が毎回聞くモードでだけ効く。
    spec.permission_mode = Some("default".into());
    machine_for(spec)
}

fn can_use(request_id: &str, tool: &str, input: Value) -> Value {
    json!({
        "type": "control_request", "request_id": request_id,
        "request": {
            "subtype": "can_use_tool", "tool_name": tool, "tool_use_id": "toolu_1",
            "input": input,
        },
    })
}

#[test]
fn permission_carries_its_risk_and_default_policy_still_asks() {
    let dir = crate::testing::TempDir::new();
    let mut machine = machine_with_policy(&dir, crate::RiskPolicy::default());
    send(&mut machine, "read", "t1");
    let file = dir.path().join("README.md").display().to_string();
    let out = feed(
        &mut machine,
        can_use("req-1", "Read", json!({ "file_path": file })),
    );
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::Read));
    assert_eq!(item.by_policy, None);
    assert!(out.replies.is_empty(), "既定では聞く");
    assert_eq!(session_of(&out).state, SessionState::WaitingPermission);
    // 期限と期限切れの既定も、カードだけで判断できるように入る。
    assert!(item.deadline.is_some());
    assert_eq!(item.on_timeout, deck_api::TimeoutDefault::Cancel);
    let out = feed(&mut machine, can_use_tool("req-2", "Bash"));
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::Irreversible));
}

#[test]
fn auto_tier_is_answered_at_once_and_recorded() {
    let dir = crate::testing::TempDir::new();
    let policy = crate::RiskPolicy {
        read: crate::TierAction::Auto,
        ..crate::RiskPolicy::default()
    };
    let mut machine = machine_with_policy(&dir, policy);
    send(&mut machine, "read", "t1");
    let file = dir.path().join("README.md").display().to_string();
    let out = feed(
        &mut machine,
        can_use("req-1", "Read", json!({ "file_path": file })),
    );
    let response = &reply(&out)["response"];
    assert_eq!(response["request_id"], "req-1");
    assert_eq!(response["response"]["behavior"], "allow");
    assert_eq!(response["response"]["updatedInput"]["file_path"], file);
    assert!(response["response"].get("updatedPermissions").is_none());
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::Read));
    assert_eq!(item.by_policy, Some(true));
    assert!(matches!(&out.events[1], DeckEvent::AttentionResolved(r)
        if r.id == item.id
            && r.status == AttentionStatus::Answered
            && r.answer == Some(AttentionAnswer::Allow(AllowAnswer { remember: false, edited_input: None, edited_risk: None }))));
    assert_ne!(machine.session.state, SessionState::WaitingPermission);
    // 答えたので、あとから答えることはできない。
    assert!(
        machine
            .answer_permission(
                "req-1",
                PermissionDecision::Allow {
                    remember: false,
                    updated_input: None
                },
                now()
            )
            .is_err()
    );

    // 同じ設定でも、元に戻せない操作は聞く。
    let out = feed(
        &mut machine,
        can_use("req-2", "Bash", json!({ "command": "git push" })),
    );
    assert!(out.replies.is_empty());
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::Irreversible));
    assert_eq!(item.by_policy, None);
    assert_eq!(session_of(&out).state, SessionState::WaitingPermission);
}

#[test]
fn irreversible_is_never_auto_and_deny_tier_is_refused_and_recorded() {
    let dir = crate::testing::TempDir::new();
    let policy = crate::RiskPolicy {
        read: crate::TierAction::Auto,
        reversible_write: crate::TierAction::Auto,
        // 設定の読み込みが断る値が紛れ込んでも、聞く。
        irreversible: crate::TierAction::Auto,
    };
    let mut machine = machine_with_policy(&dir, policy);
    send(&mut machine, "x", "t1");
    let out = feed(&mut machine, can_use_tool("req-1", "Bash"));
    assert!(out.replies.is_empty(), "元に戻せない操作は自動で許可しない");

    let policy = crate::RiskPolicy {
        irreversible: crate::TierAction::Deny,
        ..crate::RiskPolicy::default()
    };
    let mut machine = machine_with_policy(&dir, policy);
    send(&mut machine, "x", "t1");
    let out = feed(&mut machine, can_use_tool("req-1", "Bash"));
    let response = &reply(&out)["response"]["response"];
    assert_eq!(response["behavior"], "deny");
    let message = response["message"].as_str().unwrap();
    // どの設定で断ったかと、次にどうすればよいかを渡す（#1845）。
    for part in [
        "risk_policy",
        deck_api::RiskTier::Irreversible.label(),
        "もう一度出しても断ります",
        "別の書き方やスクリプトを通して",
        "許されている操作で足りるとき",
        "ターンを終えて",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.by_policy, Some(true));
    assert!(matches!(&out.events[1], DeckEvent::AttentionResolved(r)
        if matches!(r.answer, Some(AttentionAnswer::Deny(_)))));
}

/// 断った道具そのものを、「これで進めて」の例に出さない（#1845）。
#[test]
fn a_refused_write_is_not_told_to_use_the_same_tool() {
    let dir = crate::testing::TempDir::new();
    let file = dir.path().join("a.rs").display().to_string();
    let policy = crate::RiskPolicy {
        reversible_write: crate::TierAction::Deny,
        ..crate::RiskPolicy::default()
    };
    let mut machine = machine_with_policy(&dir, policy);
    send(&mut machine, "x", "t1");
    let edit = json!({ "file_path": file, "old_string": "a", "new_string": "b" });
    let out = feed(&mut machine, can_use("req-1", "Edit", edit));
    let response = &reply(&out)["response"]["response"];
    assert_eq!(response["behavior"], "deny");
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains("許されている操作で足りるときは"),
        "{message}"
    );
    assert!(!message.contains("Edit"), "{message}");
}

#[test]
fn auto_is_ignored_unless_the_cli_asks_every_time() {
    let dir = crate::testing::TempDir::new();
    let file = dir.path().join("README.md").display().to_string();
    let policy = crate::RiskPolicy {
        read: crate::TierAction::Auto,
        reversible_write: crate::TierAction::Auto,
        ..crate::RiskPolicy::default()
    };
    let asks = |machine: &mut Machine, id: &str| {
        let out = feed(machine, can_use(id, "Read", json!({ "file_path": file })));
        let DeckEvent::AttentionOpened(item) = &out.events[0] else {
            panic!("{:?}", out.events);
        };
        out.replies.is_empty() && item.by_policy.is_none()
    };
    // 起動のモードが auto・bypassPermissions・分からないときは、auto でも聞く。
    for mode in [Some("auto"), Some("bypassPermissions"), Some("plan"), None] {
        let mut spec = LaunchSpec::work(dir.path());
        spec.risk_policy = policy;
        spec.permission_mode = mode.map(String::from);
        let mut machine = machine_for(spec);
        send(&mut machine, "x", "t1");
        assert!(asks(&mut machine, "req-1"), "{mode:?}");
    }
    // 起動では default でも、CLI が今は別のモードだと言えばそちらに従う。
    let mut machine = machine_with_policy(&dir, policy);
    feed(
        &mut machine,
        json!({ "type": "system", "subtype": "init", "permissionMode": "auto" }),
    );
    send(&mut machine, "x", "t1");
    assert!(asks(&mut machine, "req-1"));
    // default・acceptEdits なら自動で答える。
    for mode in ["default", "acceptEdits"] {
        let mut machine = machine_with_policy(&dir, policy);
        feed(
            &mut machine,
            json!({ "type": "system", "subtype": "init", "permissionMode": mode }),
        );
        send(&mut machine, "x", "t1");
        assert!(!asks(&mut machine, "req-1"), "{mode}");
    }
    // ターンの途中でモードが変わったと `status` が言えば、次の `init` を待たずに従う。
    let mut machine = machine_with_policy(&dir, policy);
    feed(
        &mut machine,
        json!({ "type": "system", "subtype": "init", "permissionMode": "default" }),
    );
    send(&mut machine, "x", "t1");
    let status = |mode: &str| json!({ "type": "system", "subtype": "status", "status": null, "permissionMode": mode });
    feed(&mut machine, status("plan"));
    assert!(asks(&mut machine, "req-1"), "plan に入ったあとは聞く");
    feed(&mut machine, status("default"));
    assert!(!asks(&mut machine, "req-2"), "default に戻れば自動で答える");
    // 断るのはどのモードでも効く。
    let mut spec = LaunchSpec::work(dir.path());
    spec.risk_policy = crate::RiskPolicy {
        irreversible: crate::TierAction::Deny,
        ..crate::RiskPolicy::default()
    };
    spec.permission_mode = Some("auto".into());
    let mut machine = machine_for(spec);
    send(&mut machine, "x", "t1");
    let out = feed(&mut machine, can_use_tool("req-1", "Bash"));
    assert_eq!(reply(&out)["response"]["response"]["behavior"], "deny");
}

#[test]
fn remote_sessions_never_auto_approve_paths() {
    let dir = crate::testing::TempDir::new();
    let mut spec = LaunchSpec::work(dir.path());
    spec.risk_policy = crate::RiskPolicy {
        read: crate::TierAction::Auto,
        reversible_write: crate::TierAction::Auto,
        ..crate::RiskPolicy::default()
    };
    spec.remote = Some(crate::RemoteHost {
        host: HostId("laptop".into()),
        ssh: "user@laptop".into(),
        program: "/usr/local/bin/claude".into(),
        keys: crate::SshKeys::default(),
    });
    let mut machine = machine_for(spec);
    send(&mut machine, "x", "t1");
    let file = dir.path().join("a.rs").display().to_string();
    let out = feed(
        &mut machine,
        can_use("req-1", "Edit", json!({ "file_path": file })),
    );
    assert!(out.replies.is_empty());
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::Irreversible));
}

fn allow_edited(
    machine: &mut Machine,
    request_id: &str,
    input: Value,
) -> Result<Output, AgentError> {
    machine.answer_permission(
        request_id,
        PermissionDecision::Allow {
            remember: false,
            updated_input: Some(input),
        },
        now(),
    )
}

#[test]
fn edits_that_raise_the_tier_are_refused_and_the_question_stays_open() {
    let dir = crate::testing::TempDir::new();
    let mut machine = machine_with_policy(&dir, crate::RiskPolicy::default());
    send(&mut machine, "edit", "t1");
    let file = dir.path().join("src.rs").display().to_string();
    let edit = |path: &str| json!({ "file_path": path, "old_string": "a", "new_string": "b" });
    let out = feed(&mut machine, can_use("req-1", "Edit", edit(&file)));
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::ReversibleWrite));

    // 作業フォルダの中の編集を、`.git/hooks` の下や作業フォルダの外へ向ける修正は段階が上がる。
    let hook = dir
        .path()
        .join(".git/hooks/pre-commit")
        .display()
        .to_string();
    for path in [hook.as_str(), "/etc/passwd"] {
        let error = allow_edited(&mut machine, "req-1", edit(path)).unwrap_err();
        assert!(
            matches!(&error, AgentError::EditRefused(m) if m.contains("段階が上がる修正はできません")),
            "{path}: {error:?}"
        );
    }
    assert!(
        machine.permissions.contains_key("req-1"),
        "断っても開いたまま"
    );
    assert_eq!(machine.session.state, SessionState::WaitingPermission);

    // 同じ段階の修正は受けて、段階は記録しない（見せた入力と同じ）。
    let other = dir.path().join("lib.rs").display().to_string();
    let out = allow_edited(&mut machine, "req-1", edit(&other)).unwrap();
    assert_eq!(
        reply(&out)["response"]["response"]["updatedInput"],
        edit(&other)
    );
    assert!(matches!(&out.events[0], DeckEvent::AttentionResolved(r)
        if r.id == item.id
            && matches!(&r.answer, Some(AttentionAnswer::Allow(a)) if a.edited_risk.is_none())));
}

#[test]
fn editing_a_read_command_into_a_destructive_one_is_refused() {
    let dir = crate::testing::TempDir::new();
    let mut machine = machine_with_policy(&dir, crate::RiskPolicy::default());
    send(&mut machine, "ls", "t1");
    let out = feed(
        &mut machine,
        can_use("req-1", "Bash", json!({ "command": "ls" })),
    );
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::Read));
    let error = allow_edited(&mut machine, "req-1", json!({ "command": "rm -rf x" })).unwrap_err();
    assert!(matches!(error, AgentError::EditRefused(_)), "{error:?}");
    assert!(machine.permissions.contains_key("req-1"));
    // 同じ段階（読み取り）への修正は受ける。
    allow_edited(&mut machine, "req-1", json!({ "command": "pwd" })).unwrap();
    assert!(machine.permissions.is_empty());
}

#[test]
fn edits_that_lower_the_tier_record_it_and_denied_tiers_are_refused() {
    let dir = crate::testing::TempDir::new();
    let mut machine = machine_with_policy(&dir, crate::RiskPolicy::default());
    send(&mut machine, "x", "t1");
    let out = feed(
        &mut machine,
        can_use("req-1", "Bash", json!({ "command": "touch a.txt" })),
    );
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.risk, Some(deck_api::RiskTier::Irreversible));
    let out = allow_edited(&mut machine, "req-1", json!({ "command": "ls" })).unwrap();
    assert!(
        matches!(&out.events[0], DeckEvent::AttentionResolved(r)
        if r.answer == Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(json!({ "command": "ls" }).to_string()),
            edited_risk: Some(deck_api::RiskTier::Read),
        }))),
        "実際に行った入力の段階を残す"
    );

    // 設定で断る段階になる修正は、段階が下がっても受けない。
    let policy = crate::RiskPolicy {
        read: crate::TierAction::Deny,
        ..crate::RiskPolicy::default()
    };
    let mut machine = machine_with_policy(&dir, policy);
    send(&mut machine, "x", "t1");
    feed(
        &mut machine,
        can_use("req-1", "Bash", json!({ "command": "touch a.txt" })),
    );
    let error = allow_edited(&mut machine, "req-1", json!({ "command": "ls" })).unwrap_err();
    assert!(
        matches!(&error, AgentError::EditRefused(m) if m.contains("risk_policy")),
        "{error:?}"
    );
    assert!(machine.permissions.contains_key("req-1"));
}

/// 許可待ちで止めない決まり（#810）を渡した作業用のセッション。
fn autonomous_machine(dir: &crate::testing::TempDir, policy: crate::RiskPolicy) -> Machine {
    let mut spec = LaunchSpec::work(dir.path());
    spec.risk_policy = policy;
    // CLI に渡すモードは `default` になるので、利用者の設定のモードは効かない。
    spec.permission_mode = Some("bypassPermissions".into());
    spec.autonomy = Some(crate::WorkAutonomy::new(Some("develop")).unwrap());
    machine_for(spec)
}

fn bash(request_id: &str, command: &str) -> Value {
    can_use(request_id, "Bash", json!({ "command": command }))
}

fn behavior(out: &Output) -> String {
    reply(out)["response"]["response"]["behavior"]
        .as_str()
        .unwrap()
        .to_string()
}

/// 箱を使う企画（#840）で聞いた操作は、許すと箱の外で動く。それを問いに書く。
#[test]
fn a_question_says_that_allowing_runs_outside_the_box() {
    let dir = crate::testing::TempDir::new();
    let mut spec = LaunchSpec::work(dir.path());
    let autonomy = crate::WorkAutonomy::new(Some("develop")).unwrap();
    spec.autonomy = Some(autonomy.with_sandbox(crate::Sandbox::unusable("bwrap がない")));
    let mut machine = machine_for(spec);
    send(&mut machine, "work", "t1");
    for (at, command) in ["cargo test --locked", "git push origin main"]
        .iter()
        .enumerate()
    {
        let out = feed(&mut machine, bash(&format!("r{at}"), command));
        assert!(out.replies.is_empty());
        let DeckEvent::AttentionOpened(item) = &out.events[0] else {
            panic!("{:?}", out.events);
        };
        assert!(
            item.ask.contains("許すと、OS の囲いの外で動きます"),
            "{}",
            item.ask
        );
        assert_eq!(item.ask.contains("bwrap がない"), at == 0);
    }
}

/// 作業フォルダの道のりに `(` などがあると、`claudeMdExcludes` が効かないので、箱を使わせない。
#[test]
fn a_worktree_with_an_odd_name_gets_no_box() {
    let dir = crate::testing::TempDir::new();
    let root = dir.path().join("wt (1)");
    std::fs::create_dir(&root).unwrap();
    let mut spec = LaunchSpec::work(&root);
    let sandbox = crate::Sandbox::new(&["target".into()], &[], &[]).unwrap();
    spec.autonomy = Some(
        crate::WorkAutonomy::new(None)
            .unwrap()
            .with_sandbox(sandbox),
    );
    let mut machine = machine_for(spec);
    send(&mut machine, "work", "t1");
    let out = feed(&mut machine, bash("r1", "cargo test --locked"));
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert!(item.ask.contains("などの文字がある"), "{}", item.ask);
}

/// 許した試験は、箱の引数を差し込んだ文にして返す。記録には、頼まれた文を残す。
#[cfg(target_os = "linux")]
#[test]
#[ignore = "bwrap が要る"]
fn real_box_command_is_returned_to_claude() {
    let dir = crate::testing::TempDir::new();
    let git = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(dir.path())
        .status();
    assert!(git.unwrap().success());
    std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
    let mut spec = LaunchSpec::work(dir.path());
    let sandbox = crate::Sandbox::new(&["target".into()], &[], &[]).unwrap();
    let mut autonomy = crate::WorkAutonomy::new(None)
        .unwrap()
        .with_sandbox(sandbox);
    assert_eq!(autonomy.try_sandbox(), None);
    spec.autonomy = Some(autonomy);
    spec.env.push(("DECK_PORT".into(), "10010".into()));
    let mut machine = machine_for(spec);
    send(&mut machine, "work", "t1");
    let asked = json!({ "command": "cargo test --locked | tail -3", "description": "試験" });
    let out = feed(&mut machine, can_use("r1", "Bash", asked.clone()));
    let answer = &reply(&out)["response"]["response"];
    assert_eq!(answer["behavior"], "allow");
    assert_eq!(answer["updatedInput"]["description"], "試験");
    let command = answer["updatedInput"]["command"].as_str().unwrap();
    assert!(
        command.starts_with("/usr/bin/env -i /usr/bin/bwrap "),
        "{command}"
    );
    assert!(
        command.ends_with(" -- cargo test --locked | tail -3"),
        "{command}"
    );
    assert!(command.contains(" --setenv DECK_PORT 10010 "), "{command}");
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert!(item.ask.contains("OS の囲いの中"), "{}", item.ask);
    let shown = &item.permission.as_ref().unwrap().input_preview;
    assert_eq!(*shown, asked.to_string());

    // 記録を残さずに許す、読むだけのものも。
    std::fs::write(dir.path().join("target/x"), "").unwrap();
    for (at, command) in ["cat target/x", "cargo --version"].iter().enumerate() {
        let out = feed(&mut machine, bash(&format!("q{at}"), command));
        assert!(out.events.is_empty(), "{command}");
        let ran = reply(&out)["response"]["response"]["updatedInput"]["command"].to_string();
        assert!(
            ran.contains("/usr/bin/bwrap") && ran.contains(command),
            "{ran}"
        );
    }
}

#[test]
fn an_autonomous_session_goes_on_and_asks_only_what_it_cannot_undo() {
    let dir = crate::testing::TempDir::new();
    let mut machine = autonomous_machine(&dir, crate::RiskPolicy::default());
    send(&mut machine, "work", "t1");

    // 読むだけのものは、記録も残さずに許す。
    let out = feed(&mut machine, bash("r1", "git status && ls"));
    assert_eq!(behavior(&out), "allow");
    assert!(out.events.is_empty(), "{:?}", out.events);

    // 書くものは許して、記録を残す。利用者は待たせない。
    let out = feed(&mut machine, bash("r2", "mkdir -p docs"));
    assert_eq!(behavior(&out), "allow");
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.by_policy, Some(true));
    assert_eq!(item.risk, Some(deck_api::RiskTier::ReversibleWrite));
    assert!(matches!(out.events[1], DeckEvent::AttentionResolved(_)));

    // 読めない書き方は、実行せずに書き直し方を返す。
    let out = feed(&mut machine, bash("r3", "cargo test"));
    assert_eq!(behavior(&out), "deny");
    let message = reply(&out)["response"]["response"]["message"].to_string();
    assert!(message.contains("--locked"), "{message}");

    // 戻せないものは、理由を添えて聞く。「以後も許可」は出さない。
    let mut line = bash("r4", "ls && git push origin main");
    line["request"]["permission_suggestions"] = json!([{
        "type": "addRules", "behavior": "allow", "destination": "session",
        "rules": [{ "toolName": "Bash", "ruleContent": "git push:*" }],
    }]);
    let out = feed(&mut machine, line);
    assert!(out.replies.is_empty());
    let DeckEvent::AttentionOpened(item) = &out.events[0] else {
        panic!("{:?}", out.events);
    };
    assert_eq!(item.by_policy, None);
    assert_eq!(item.risk, Some(deck_api::RiskTier::Irreversible));
    assert!(
        item.ask.starts_with("Bash を使ってよいですか（"),
        "{}",
        item.ask
    );
    assert_eq!(session_of(&out).state, SessionState::WaitingPermission);
    let out = machine
        .answer_permission(
            "r4",
            PermissionDecision::Allow {
                remember: true,
                updated_input: None,
            },
            now(),
        )
        .unwrap();
    let response = &reply(&out)["response"]["response"];
    assert_eq!(response["behavior"], "allow");
    assert!(response.get("updatedPermissions").is_none(), "{response}");
}

/// 答えがないとき保留にしてよいのは、`work-autonomy` の会話で Deck が中身を読めた確認だけ（#841）。
#[test]
fn only_a_question_the_deck_could_read_may_be_held() {
    let dir = crate::testing::TempDir::new();
    let mut machine = autonomous_machine(&dir, crate::RiskPolicy::default());
    send(&mut machine, "work", "t1");
    feed(&mut machine, bash("r1", "npm install x"));
    assert!(machine.may_hold("r1"));
    assert!(!machine.may_hold("other"));
    machine
        .answer_permission(
            "r1",
            PermissionDecision::Expire {
                message: "x".into(),
            },
            now(),
        )
        .unwrap();
    assert!(!machine.may_hold("r1"), "もう答えた");
    // 言い直しが続いて聞いたもの。
    let mut asked = None;
    for n in 0..10 {
        let id = format!("again-{n}");
        feed(
            &mut machine,
            json!({ "type": "assistant", "message": { "id": id, "role": "assistant", "content": [] } }),
        );
        if feed(&mut machine, bash(&id, "npm install $X"))
            .replies
            .is_empty()
        {
            asked = Some(id);
            break;
        }
    }
    assert!(!machine.may_hold(&asked.unwrap()));

    let mut plain = machine_with_policy(&dir, crate::RiskPolicy::default());
    send(&mut plain, "work", "t1");
    feed(&mut plain, bash("r1", "npm install x"));
    assert!(plain.permissions.contains_key("r1") && !plain.may_hold("r1"));
}

#[test]
fn an_autonomous_session_that_changed_its_mode_asks_again() {
    let dir = crate::testing::TempDir::new();
    let mut machine = autonomous_machine(&dir, crate::RiskPolicy::default());
    feed(
        &mut machine,
        json!({ "type": "system", "subtype": "init", "permissionMode": "auto" }),
    );
    send(&mut machine, "work", "t1");
    let out = feed(&mut machine, bash("r1", "ls"));
    assert!(out.replies.is_empty(), "毎回聞くモードでなければ許さない");
}

#[test]
fn the_risk_policy_still_refuses_in_an_autonomous_session() {
    let dir = crate::testing::TempDir::new();
    let policy = crate::RiskPolicy {
        irreversible: crate::TierAction::Deny,
        ..crate::RiskPolicy::default()
    };
    let mut machine = autonomous_machine(&dir, policy);
    send(&mut machine, "work", "t1");
    assert_eq!(behavior(&feed(&mut machine, bash("r1", "ls"))), "allow");
    assert_eq!(
        behavior(&feed(&mut machine, bash("r2", "cargo install x"))),
        "deny"
    );
}

/// 言い直しの上限で聞くはずのものを設定で断るときも、書き直し方を返す。「別の書き方を避けて」とは言わない（#1845）。
#[test]
fn a_refused_rephrase_limit_still_says_how_to_rewrite() {
    let dir = crate::testing::TempDir::new();
    let policy = crate::RiskPolicy {
        irreversible: crate::TierAction::Deny,
        ..crate::RiskPolicy::default()
    };
    let mut machine = autonomous_machine(&dir, policy);
    send(&mut machine, "work", "t1");
    let messages: Vec<String> = (1..=4)
        .map(|n| {
            feed(
                &mut machine,
                json!({ "type": "assistant", "message": { "id": format!("m{n}"), "role": "assistant", "content": [] } }),
            );
            let out = feed(&mut machine, bash(&format!("r{n}"), "cargo test"));
            assert_eq!(behavior(&out), "deny");
            let response = &reply(&out)["response"]["response"];
            response["message"].as_str().unwrap().to_string()
        })
        .collect();
    assert!(messages[3].contains("書き直しが続いた"), "{messages:?}");
    for message in &messages {
        assert!(message.contains("--locked"), "{message}");
        assert!(message.contains("直した形でもう一度"), "{message}");
        assert!(!message.contains("避けて"), "{message}");
    }
    assert_eq!(
        behavior(&feed(&mut machine, bash("r5", "cargo test --locked"))),
        "allow"
    );
}

/// 答えを直して許すときも、同じ決まりで段階を見る。
#[test]
fn editing_an_autonomous_question_cannot_raise_the_tier() {
    let dir = crate::testing::TempDir::new();
    let policy = crate::RiskPolicy {
        irreversible: crate::TierAction::Deny,
        ..crate::RiskPolicy::default()
    };
    let mut machine = autonomous_machine(&dir, policy);
    // 毎回聞くモードでなくして、読むだけの操作を開いたままにする。
    feed(
        &mut machine,
        json!({ "type": "system", "subtype": "init", "permissionMode": "auto" }),
    );
    send(&mut machine, "work", "t1");
    feed(&mut machine, bash("r1", "ls"));
    let error = allow_edited(
        &mut machine,
        "r1",
        json!({ "command": "ls && cargo install x" }),
    )
    .unwrap_err();
    assert!(matches!(error, AgentError::EditRefused(_)), "{error:?}");
}

fn limit_event(info: Value) -> Value {
    json!({ "type": "rate_limit_event", "rate_limit_info": info })
}

fn failed_result(turn: &str, text: &str) -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": true, "num_turns": 1,
        "result": text, "user_message_uuids": [turn],
    })
}

/// 枠切れの行が出るのは1回目だけで、同じプロセスの2回目は失敗の文だけになる。どちらも知らせにする。
#[test]
fn a_second_limit_in_the_same_process_is_seen_from_the_result_text() {
    let mut machine = machine();
    feed(
        &mut machine,
        json!({ "type": "system", "subtype": "init", "model": "claude-opus-x" }),
    );
    let reset = now().unix_secs() + 3600;
    let text = "You've hit your session limit · resets 7pm (Asia/Tokyo)";
    send(&mut machine, "1つ目", "t1");
    let event = json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": reset });
    let mut limits = feed(&mut machine, limit_event(event)).limits;
    let out = feed(&mut machine, failed_result("t1", text));
    assert!(turn_finished(&out).is_error);
    limits.extend(out.limits);
    send(&mut machine, "2つ目", "t2");
    limits.extend(feed(&mut machine, failed_result("t2", text)).limits);

    let found: Vec<_> = limits
        .iter()
        .map(|seen| {
            let LimitSignal::Hit(limit) = seen.signal else {
                panic!("{seen:?}");
            };
            assert_eq!(seen.session.0, "s1");
            assert_eq!(seen.host.0, "host");
            assert_eq!(seen.model.as_deref(), Some("claude-opus-x"));
            assert_eq!(limit.kind, RateLimitKind::Session);
            let turn = seen.turn.as_ref().map(|turn| turn.0.as_str());
            (turn, limit.until.map(|at| at.unix_secs()))
        })
        .collect();
    assert_eq!(
        found,
        [
            (Some("t1"), Some(reset)),
            (Some("t1"), None),
            (Some("t2"), None)
        ]
    );
}

#[test]
fn ordinary_lines_give_no_limit_and_allowed_ones_say_so() {
    let mut machine = machine();
    send(&mut machine, "お願い", "t1");
    assert!(feed(&mut machine, result_line(0.1)).limits.is_empty());
    send(&mut machine, "お願い", "t2");
    let out = feed(&mut machine, failed_result("t2", "API Error: 500"));
    assert!(out.limits.is_empty());
    let limits = feed(&mut machine, limit_event(json!({ "status": "allowed" }))).limits;
    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0].signal, LimitSignal::Allowed);
}

/// `assistant` の行の出力の数は途中の値なので、`message_delta` の確定した数で数え直す。
#[test]
fn the_context_size_takes_the_final_output_count() {
    let mut machine = machine();
    feed(
        &mut machine,
        json!({ "type": "assistant", "message": { "role": "assistant", "content": [],
            "usage": { "input_tokens": 1, "cache_read_input_tokens": 20,
                       "cache_creation_input_tokens": 300, "output_tokens": 1 } } }),
    );
    let delta = |parent: Option<&str>, output: i64| {
        json!({ "type": "stream_event", "parent_tool_use_id": parent,
            "event": { "type": "message_delta", "usage": { "output_tokens": output } } })
    };
    // サブエージェントの返事の数は入れない。
    feed(&mut machine, delta(Some("toolu_sub"), 9000));
    let out = feed(&mut machine, delta(None, 4000));
    assert_eq!(session_of(&out).context_tokens, Some(4321));
}
