//! 偽の `claude`。本物の代わりに stream-json で話し、課題の手本の解き方（`solution.sh`）を Bash の
//! ツールとして1回だけ流す。権限の確認（`can_use_tool`）を1回出し、答えが許可なら流す。
//!
//! 課題・採点・数え方・比べ方の配線を、費用をかけずに CI で確かめるためのもの。モデルの良し悪しは
//! 測らない（それは本物の `claude` で回す）。

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

/// 偽の `claude` が1ターンで報告する費用（USD）と時間（ミリ秒）。比べの配線を見るための決まった値。
pub const FAKE_COST_USD: f64 = 0.01;
pub const FAKE_DURATION_MS: u64 = 1000;

const REQUEST_ID: &str = "deck-eval-1";
const TOOL_USE_ID: &str = "toolu_deck_eval_1";

/// 偽の `claude` を動かし、終了コードを返す。stdin を読み終わる（閉じられる）まで待つ。
pub fn main(solution: &Path) -> i32 {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut out = std::io::stdout();
    let mut say = |value: Value| {
        let _ = writeln!(out, "{value}");
        let _ = out.flush();
    };

    // 最初の発言（type: user）を待つ。
    loop {
        match lines.next() {
            Some(Ok(line)) => {
                if serde_json::from_str::<Value>(&line).is_ok_and(|value| value["type"] == "user") {
                    break;
                }
            }
            _ => return 0,
        }
    }

    let command = format!("sh {}", solution.display());
    say(json!({ "type": "system", "subtype": "session_state_changed", "state": "running" }));
    say(json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [
            { "type": "text", "text": "手本の解き方を流します。" },
            { "type": "tool_use", "id": TOOL_USE_ID, "name": "Bash", "input": { "command": command } },
        ] },
    }));
    say(json!({
        "type": "control_request", "request_id": REQUEST_ID,
        "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": TOOL_USE_ID,
            "input": { "command": command },
        },
    }));

    // 権限の確認の答えを待つ。
    let allowed = loop {
        match lines.next() {
            Some(Ok(line)) => {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let response = &value["response"];
                if value["type"] == "control_response" && response["request_id"] == REQUEST_ID {
                    break response["response"]["behavior"] == "allow";
                }
            }
            _ => return 0,
        }
    };

    let (text, is_error) = if allowed {
        match Command::new("sh").arg(solution).output() {
            Ok(output) => {
                let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&output.stderr));
                (text, !output.status.success())
            }
            Err(error) => (format!("動かせない: {error}"), true),
        }
    } else {
        ("断られた".to_string(), true)
    };
    say(json!({
        "type": "user",
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": TOOL_USE_ID, "content": text, "is_error": is_error },
        ] },
    }));
    say(json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [
            { "type": "text", "text": if is_error { "うまくいきませんでした。" } else { "終わりました。" } },
        ] },
    }));
    say(json!({
        "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
        "duration_ms": FAKE_DURATION_MS, "total_cost_usd": FAKE_COST_USD,
        "usage": { "input_tokens": 100, "output_tokens": 20 },
    }));
    say(json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }));

    // 閉じられるまで待つ（本物の claude と同じく、stdin が閉じたら終わる）。
    for _ in lines.by_ref() {}
    0
}
