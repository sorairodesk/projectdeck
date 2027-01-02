//! 会話の CLI が持つ技能と独自のコマンドの一覧（#2431）。作業の会話の CLI に `initialize` を送り、
//! 返る名前と説明から、組み込み（`builtin` の印）を除いて持つ。
//!
//! 答えは待たない。失敗・読めない応答・返事なしは「一覧がまだない」のままで、会話の進み方は変えない。

use deck_api::SessionSkill;
use serde_json::{Value, json};

/// `initialize` の要求の ID。プロセスごとに1回だけ送る。
const REQUEST_ID: &str = "deck-skills";

/// CLI の stdin に書く `initialize` の行。
pub(crate) fn request() -> String {
    json!({
        "type": "control_request",
        "request_id": REQUEST_ID,
        "request": { "subtype": "initialize" },
    })
    .to_string()
}

/// `control_response` の行が [`request`] への答えなら、読めた一覧。ほかの行、失敗の答え、形が違う答えは
/// `None`。
pub(crate) fn read(line: &Value) -> Option<Vec<SessionSkill>> {
    let response = &line["response"];
    if response["request_id"] != REQUEST_ID || response["subtype"] != "success" {
        return None;
    }
    response["response"]["commands"]
        .as_array()?
        .iter()
        .filter(|command| command["builtin"] != true)
        .map(|command| {
            Some(SessionSkill {
                name: command["name"].as_str()?.to_owned(),
                description: command["description"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(commands: Value) -> Value {
        json!({ "type": "control_response", "response": {
            "subtype": "success",
            "request_id": REQUEST_ID,
            "response": { "commands": commands },
        } })
    }

    fn skill(name: &str, description: &str) -> SessionSkill {
        SessionSkill {
            name: name.into(),
            description: description.into(),
        }
    }

    #[test]
    fn builtin_commands_are_left_out() {
        let line = answer(json!([
            { "name": "compact", "description": "まとめる", "builtin": true },
            { "name": "review", "description": "見直す" },
            { "name": "dev:check" },
        ]));
        assert_eq!(
            read(&line),
            Some(vec![skill("review", "見直す"), skill("dev:check", "")])
        );
        assert_eq!(read(&answer(json!([]))), Some(Vec::new()));
    }

    #[test]
    fn failed_or_unreadable_answers_give_no_list() {
        let mut failed = answer(json!([]));
        failed["response"]["subtype"] = json!("error");
        let mut other = answer(json!([]));
        other["response"]["request_id"] = json!("another");
        for line in [
            failed,
            other,
            answer(json!("compact")),
            answer(json!([{ "description": "名前がない" }])),
        ] {
            assert_eq!(read(&line), None, "{line}");
        }
    }
}
