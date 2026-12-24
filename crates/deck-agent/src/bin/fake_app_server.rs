//! 試験用の偽の Codex app-server（外部通信なし）。`cargo test` の統合試験が、設定済みバイナリの代わりに
//! 専用の一時ディレクトリから子プロセスとして起動する（#90 設計 v2.9 §8.1）。
//!
//! stdin／stdout に JSON Lines を流す。環境変数：
//! - `FAKE_APP_SERVER_LOG`：受け取ったフレームを1行ずつ追記するファイル。
//! - `FAKE_APP_SERVER_MODE`：`ok`（既定）／`bad_policy`（thread の応答に承認方針を入れない）／
//!   `crash_after_request`（承認要求を出した直後に異常終了する）。
//! - `FAKE_APP_SERVER_REPLIES`：呼び方ごとの、そのまま返す応答（JSON のオブジェクト。設定の読み返し）。
//! - `FAKE_APP_SERVER_REQUEST_ID`：`turn/start` のあとに出す承認要求の ID（JSON。既定は `7`）。

use std::fs::OpenOptions;
use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    if std::env::args().any(|arg| arg == "--version") {
        println!("codex-cli 0.177.4");
        return;
    }
    let mode = std::env::var("FAKE_APP_SERVER_MODE").unwrap_or_else(|_| "ok".into());
    let request_id: Value = std::env::var("FAKE_APP_SERVER_REQUEST_ID")
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!(7));
    let replies: Value = std::env::var("FAKE_APP_SERVER_REPLIES")
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut log = std::env::var("FAKE_APP_SERVER_LOG")
        .ok()
        .and_then(|path| OpenOptions::new().create(true).append(true).open(path).ok());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut send = |value: Value| {
        writeln!(out, "{value}").unwrap();
        out.flush().unwrap();
    };
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        if let Some(log) = log.as_mut() {
            writeln!(log, "{line}").unwrap();
        }
        let frame: Value = serde_json::from_str(&line).unwrap();
        let id = frame.get("id").cloned();
        match frame.get("method").and_then(Value::as_str) {
            Some(method) if replies.get(method).is_some() => {
                send(json!({ "id": id, "result": replies[method] }));
            }
            Some("initialize") => {
                send(json!({ "id": id, "result": { "userAgent": "codex/0.177.4" } }))
            }
            Some("account/read") => {
                send(json!({ "id": id, "result": { "account": { "type": "chatgpt" } } }));
            }
            Some("thread/start" | "thread/resume") => {
                let mut result = json!({
                    "thread": { "id": "th1" },
                    "cwd": frame.pointer("/params/cwd").cloned().unwrap_or(Value::Null),
                    "sandbox": { "type": "readOnly", "networkAccess": false },
                    "approvalsReviewer": "user",
                });
                if mode != "bad_policy" {
                    result["approvalPolicy"] = json!("on-request");
                }
                send(json!({ "id": id, "result": result }));
            }
            Some("turn/start") => {
                send(json!({ "id": id, "result": { "turn": { "id": "tu1" } } }));
                send(
                    json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": "tu1" } } }),
                );
                send(json!({
                    "id": request_id, "method": "item/commandExecution/requestApproval",
                    "params": { "threadId": "th1", "turnId": "tu1", "itemId": "it1", "command": "ls", "cwd": "/" },
                }));
                if mode == "crash_after_request" {
                    std::process::exit(1);
                }
            }
            Some("turn/interrupt") => send(json!({
                "method": "turn/completed",
                "params": { "threadId": "th1", "turn": { "id": "tu1", "status": "interrupted" } },
            })),
            _ => {}
        }
    }
}
