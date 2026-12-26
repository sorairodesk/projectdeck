//! 「変更」の頭に出す、作業の要約と PR の結果（#483）。変更（diff）と合わせて、1つの画面で見て直しを頼めるようにする。
//!
//! 要約は会話の最後の返答から作る。作業の終わりの報告（`docs/worker-report.md`）が付いていればその欄を、
//! なければ返答の先頭を出す。どちらも会話の画面でそのまま見えているもので、新しく取りに行かない。
//! 形どおりでない報告は、中身を落としたまま要約に見せないよう、返答の先頭にする（bot への知らせと同じ）。
//!
//! PR と CI の結果は、Track のカードと同じ値（[`deck_api::CardDisplay::pr`]）。

use std::sync::Arc;

use deck_api::{ConversationMessage, MessageRole, SessionId, StateSnapshot};
use serde_json::Value;

use crate::agent_list::card_of;
use crate::cards::card_tone_class;

/// 作業の終わりの報告のコードブロックの始まり。
const REPORT_OPEN: &str = "```deck-report";
/// 欄ごと・返答の先頭に出す長さ（文字数）。
const FIELD_CHARS: usize = 400;

/// 最後の返答。
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    message: Arc<ConversationMessage>,
    /// この返答のあとに、相手へ文を送っているか。
    followed: bool,
}

/// 会話の中の最後の返答。サブエージェントの返答と、本文のない（ツールだけの）返答は数えない。
pub fn last_reply<'a>(
    messages: impl Iterator<Item = &'a Arc<ConversationMessage>>,
) -> Option<Reply> {
    let mut last = None;
    for message in messages {
        if message.parent_tool_use_id.is_some() || message.role == MessageRole::System {
            continue;
        }
        let user = message.role == MessageRole::User;
        // ツールの結果も User の発言で届くので、本文か写真のあるものだけを、送った文と数える。
        let said = !message.text().trim().is_empty() || user && !message.attachments.is_empty();
        match &mut last {
            _ if !said => {}
            Some(Reply { followed, .. }) if user => *followed = true,
            None if user => {}
            last => {
                *last = Some(Reply {
                    message: Arc::clone(message),
                    followed: false,
                });
            }
        }
    }
    last
}

/// 要約の中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Summary {
    Report {
        /// 結果の札と、色を選ぶクラス。
        result: (&'static str, &'static str),
        /// 書いてある欄の、名前と中身。
        rows: Vec<(&'static str, String)>,
    },
    /// 返答の先頭（Markdown）。
    Text {
        text: String,
        /// 報告は付いているが、読めない。
        broken: bool,
    },
}

impl Reply {
    pub fn summary(&self) -> Summary {
        let text = self.message.text();
        let Some(at) = text.rfind(REPORT_OPEN) else {
            return Summary::Text {
                text: head(&text),
                broken: false,
            };
        };
        let report = fenced(&text[at..])
            .and_then(|block| serde_json::from_str::<Value>(block).ok())
            .and_then(|value| report(&value));
        match report {
            Some(report @ Summary::Report { .. }) => report,
            read => {
                // 報告だけの返答なら、報告の文字のまま出す。
                let before = text[..at].trim();
                Summary::Text {
                    text: head(if before.is_empty() { &text } else { before }),
                    broken: read.is_none(),
                }
            }
        }
    }

    /// いつの返答かの断り。今の作業の終わりの返答なら `None`。`in_turn` は、相手が作業の途中か。
    pub fn note(&self, in_turn: bool) -> Option<&'static str> {
        match (in_turn, self.followed) {
            (true, true) => Some("今の作業を始める前の返答です。"),
            (true, false) => Some("作業の途中の返答です。終わると新しくなります。"),
            (false, true) => Some("このあとに送った文への返答は、まだありません。"),
            (false, false) => None,
        }
    }
}

/// コードブロックの中身。閉じる行がなければ `None`。
fn fenced(block: &str) -> Option<&str> {
    let (_, body) = block.split_once('\n')?;
    if body.starts_with("```") {
        return Some("");
    }
    body.find("\n```").map(|end| &body[..end])
}

/// 上限までの頭の部分。
fn cut(text: &str) -> (&str, bool) {
    match text.char_indices().nth(FIELD_CHARS) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
    }
}

/// 返答の先頭。長ければ、なるべく行の終わりで切る。コードブロックの途中で切れたら閉じておく。
fn head(text: &str) -> String {
    let (mut text, more) = cut(text.trim());
    if !more {
        return text.to_owned();
    }
    if let Some(end) = text.rfind('\n').filter(|end| *end > text.len() / 2) {
        text = &text[..end];
    }
    let fences = text
        .lines()
        .filter(|line| line.trim_start().starts_with("```"));
    let close = if fences.count() % 2 == 1 { "\n```" } else { "" };
    format!("{text}{close}\n\n…")
}

/// 何も書いていない値か。
fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => ["", "-", "なし", "特になし"].contains(&text.trim()),
        Value::Array(items) => items.iter().all(is_blank),
        Value::Object(map) => map.values().all(is_blank),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// 欄の中身。並びは1行ずつにし、`{"command": …, "result": …}` も読む。中身があるのに読めない形なら `None`。
fn field(value: &Value) -> Option<String> {
    fn one(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => Some(text.trim().to_owned()),
            Value::Object(map) if map.keys().all(|key| key == "command" || key == "result") => {
                let command = value["command"].as_str()?;
                Some(match &value["result"] {
                    Value::Null => command.to_owned(),
                    Value::String(result) => format!("{command} → {result}"),
                    result => format!("{command} → {result}"),
                })
            }
            _ => None,
        }
    }
    if is_blank(value) {
        return Some(String::new());
    }
    let text = match value {
        Value::Array(items) => {
            let lines: Option<Vec<String>> =
                items.iter().filter(|v| !is_blank(v)).map(one).collect();
            lines?.join("\n")
        }
        other => one(other)?,
    };
    Some(match cut(&text) {
        (head, true) => format!("{head}…"),
        (whole, false) => whole.to_owned(),
    })
}

/// 知らない欄に中身が書いてあるか。黙って落とさないために見る。
fn has_unknown(value: &Value, known: &[&str]) -> bool {
    value.as_object().is_some_and(|map| {
        map.iter()
            .any(|(key, value)| !known.contains(&key.as_str()) && !is_blank(value))
    })
}

/// 報告を読む。形どおりでなければ `None`。形どおりでも結果のほかに何も書いていなければ、
/// 要約にならないので空の [`Summary::Text`]。
fn report(value: &Value) -> Option<Summary> {
    if has_unknown(value, &["result", "did", "checks", "left", "question"]) {
        return None;
    }
    let result = match value["result"].as_str()?.trim() {
        "done" => ("できた", "ses-working"),
        "failed" => ("できなかった", "ses-failed"),
        "question" => ("質問がある", "ses-waiting"),
        _ => return None,
    };
    let question = &value["question"];
    let (ask, rest) = match question {
        Value::Object(_) if has_unknown(question, &["ask", "options", "recommended"]) => {
            return None;
        }
        Value::Object(_) => (&question["ask"], question),
        other => (other, &Value::Null),
    };
    // 問いがないのに選択肢だけがあるか、「質問がある」のに問いがなければ、読めたことにしない。
    if is_blank(ask) && !(is_blank(rest) && result.0 != "質問がある") {
        return None;
    }
    let mut rows = Vec::new();
    for (name, value) in [
        ("したこと", &value["did"]),
        ("確かめたこと", &value["checks"]),
        ("残りと未確認", &value["left"]),
        ("質問", ask),
        ("選択肢", &rest["options"]),
        ("おすすめ", &rest["recommended"]),
    ] {
        let text = field(value)?;
        if !text.is_empty() {
            rows.push((name, text));
        }
    }
    Some(if rows.is_empty() {
        Summary::Text {
            text: String::new(),
            broken: false,
        }
    } else {
        Summary::Report { result, rows }
    })
}

/// PR と CI の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrResult {
    /// Track に結び付いていない会話。
    NoTrack,
    NoPr,
    Pr {
        /// PR の状態と番号（`Draft #12` など）。
        label: String,
        url: String,
        ci: Ci,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ci {
    /// 結果の札と、色を選ぶクラス。
    Known(String, &'static str),
    /// 検査がないか、まだ分からない。
    Nothing,
    /// サービスとつながっておらず、手元の値が古い。
    Stale,
}

/// `session` の作業の PR の結果。`current` は、手元の状態を今の事実として出してよいか。
pub fn pr_result(state: &StateSnapshot, session: &SessionId, current: bool) -> PrResult {
    let Some(card) = card_of(state, session) else {
        return PrResult::NoTrack;
    };
    let Some(pr) = &card.display.pr else {
        return PrResult::NoPr;
    };
    PrResult::Pr {
        label: pr.label.clone(),
        url: pr.url.clone(),
        ci: match &pr.ci {
            _ if !current => Ci::Stale,
            Some(ci) => Ci::Known(ci.label.clone(), card_tone_class(ci.tone)),
            None => Ci::Nothing,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(seq: u32, role: &str, blocks: Value) -> Arc<ConversationMessage> {
        Arc::new(
            serde_json::from_value(json!({
                "session": "s", "seq": seq, "role": role, "blocks": blocks,
                "at": "2001-09-09T01:46:40Z",
            }))
            .unwrap(),
        )
    }

    fn said(seq: u32, role: &str, text: &str) -> Arc<ConversationMessage> {
        message(
            seq,
            role,
            json!([{ "kind": "text", "data": { "text": text } }]),
        )
    }

    fn summary(text: &str) -> Summary {
        last_reply([said(1, "assistant", text)].iter())
            .unwrap()
            .summary()
    }

    fn with_report(before: &str, report: &str) -> Summary {
        summary(&format!("{before}\n```deck-report\n{report}\n```"))
    }

    fn broken(text: &str) -> Summary {
        Summary::Text {
            text: text.into(),
            broken: true,
        }
    }

    #[test]
    fn the_last_reply_skips_tools_and_subagents() {
        let tools = |seq, role: &str| {
            message(
                seq,
                role,
                match role {
                    "user" => json!([{ "kind": "tool_result", "data": {
                        "block_id": "b", "tool_use_id": "u", "preview": "ok", "is_error": false } }]),
                    _ => json!([{ "kind": "tool_use", "data": {
                        "block_id": "b", "tool_use_id": "u", "name": "Bash", "input_preview": "ls" } }]),
                },
            )
        };
        let mut inner = (*said(4, "assistant", "中の返答")).clone();
        inner.parent_tool_use_id = Some("u".into());
        let mut list = vec![
            said(1, "user", "直して"),
            said(2, "assistant", "直しました"),
            tools(3, "assistant"),
            Arc::new(inner),
            tools(5, "user"),
        ];
        let reply = last_reply(list.iter()).unwrap();
        assert_eq!(reply.message.seq, 2);
        // 終わった作業の返答には断りを付けず、途中のものはそう言う。
        assert_eq!(reply.note(false), None);
        assert!(reply.note(true).unwrap().starts_with("作業の途中"));
        // 次の文を送ったら、前の返答だと言う。
        list.push(said(6, "user", "ここも直して"));
        let reply = last_reply(list.iter()).unwrap();
        assert!(reply.note(true).unwrap().contains("始める前"));
        assert!(reply.note(false).unwrap().contains("まだありません"));
        list.push(said(7, "assistant", "そこも直しました"));
        assert_eq!(last_reply(list.iter()).unwrap().note(false), None);
        assert_eq!(last_reply([said(1, "user", "直して")].iter()), None);
    }

    #[test]
    fn a_report_becomes_rows() {
        let read = with_report(
            "長い説明",
            r#"{"result":"done","did":"順番を入れ替えた","checks":["cargo test → exit 0",{"command":"npm test","result":0}],"left":"なし","question":null}"#,
        );
        assert_eq!(
            read,
            Summary::Report {
                result: ("できた", "ses-working"),
                rows: vec![
                    ("したこと", "順番を入れ替えた".into()),
                    ("確かめたこと", "cargo test → exit 0\nnpm test → 0".into()),
                ],
            }
        );
        let asked = with_report(
            "",
            r#"{"result":"question","question":{"ask":"どちら？","options":["案A","案B"],"recommended":"案A"}}"#,
        );
        assert_eq!(
            asked,
            Summary::Report {
                result: ("質問がある", "ses-waiting"),
                rows: vec![
                    ("質問", "どちら？".into()),
                    ("選択肢", "案A\n案B".into()),
                    ("おすすめ", "案A".into()),
                ],
            }
        );
        let long = "あ".repeat(FIELD_CHARS + 1);
        let Summary::Report { rows, .. } =
            with_report("", &json!({ "result": "failed", "did": long }).to_string())
        else {
            panic!("読める")
        };
        assert_eq!(rows[0].1, format!("{}…", "あ".repeat(FIELD_CHARS)));
    }

    /// 読めない報告は、一部だけを要約に見せない。
    #[test]
    fn a_report_that_cannot_be_read_falls_back_to_the_reply() {
        for report in [
            r#"{"result":"done","did":"直した",}"#,
            r#"{"result":"finished","did":"直した"}"#,
            r#"{"result":"done","did":"直した","note":"本番で落ちます"}"#,
            r#"{"result":"done","did":{"x":1}}"#,
            r#"{"result":"question","did":"直した"}"#,
            r#"{"result":"done","did":"直した","question":{"options":["A"]}}"#,
            r#"["done"]"#,
        ] {
            assert_eq!(
                with_report("説明の文", report),
                broken("説明の文"),
                "{report}"
            );
        }
        // 閉じる行がない。報告しかない返答は、その文字のまま出す。
        let open = "```deck-report\n{\"result\":\"done\"}";
        assert_eq!(summary(&format!("説明\n{open}")), broken("説明"));
        let Summary::Text { text, broken: true } = summary(open) else {
            panic!("読めない")
        };
        assert!(text.starts_with("```deck-report"));
        // 形どおりでも、結果のほかに何も書いていなければ、返答の先頭を出す。
        assert_eq!(
            with_report("説明の文", r#"{"result":"done","did":"","left":"なし"}"#),
            Summary::Text {
                text: "説明の文".into(),
                broken: false
            }
        );
    }

    #[test]
    fn a_reply_without_a_report_shows_its_head() {
        let plain = |text: &str| Summary::Text {
            text: text.into(),
            broken: false,
        };
        assert_eq!(summary(" 直しました\n"), plain("直しました"));
        let line = "い".repeat(FIELD_CHARS - 50);
        let long = format!("{line}\n{}", "う".repeat(200));
        assert_eq!(summary(&long), plain(&format!("{line}\n\n…")));
        // コードブロックの途中で切れても、あとの「…」がコードにならない。
        let code = format!("```\n{line}\n{}\n```", "う".repeat(200));
        assert_eq!(summary(&code), plain(&format!("```\n{line}\n```\n\n…")));
    }

    #[test]
    fn the_pr_comes_from_the_card_of_the_track() {
        let card = |pr: Value| {
            json!({
                "track": {
                    "id": "t", "project": "p", "title": "t", "column": "in_progress", "links": [],
                    "created_at": "2001-09-09T01:46:40Z", "updated_at": "2001-09-09T01:46:40Z",
                },
                "freshness": "fresh", "open_attention": 0, "sort_key": "a",
                "display": {
                    "tags": [], "pr": pr,
                    "agent": { "label": "", "tone": "idle" },
                    "stale_agent": { "label": "", "tone": "idle" },
                },
            })
        };
        let state = |pr: Value| -> StateSnapshot {
            serde_json::from_value(json!({
                "rev": 1, "generated_at": "2001-09-09T01:46:40Z",
                "projects": [], "works": [], "sessions": [], "attention": [], "sources": [],
                "bindings": [{ "session": "s", "target": { "kind": "track", "data": "t" } }],
                "tracks": [card(pr)],
            }))
            .unwrap()
        };
        let of = |pr: Value, current| pr_result(&state(pr), &SessionId("s".into()), current);
        let pr = |ci: Value| json!({ "label": "Draft #12", "url": "https://github.com/o/r/pull/12", "ci": ci });
        let shown = |ci| PrResult::Pr {
            label: "Draft #12".into(),
            url: "https://github.com/o/r/pull/12".into(),
            ci,
        };
        let failed = pr(json!({ "label": "CI 失敗", "tone": "failed" }));
        assert_eq!(
            of(failed.clone(), true),
            shown(Ci::Known("CI 失敗".into(), "ses-failed"))
        );
        // つながらずに古くなった結果は、今の事実として出さない。
        assert_eq!(of(failed, false), shown(Ci::Stale));
        assert_eq!(of(pr(Value::Null), true), shown(Ci::Nothing));
        assert_eq!(of(Value::Null, true), PrResult::NoPr);
        let other = SessionId("other".into());
        assert_eq!(
            pr_result(&state(Value::Null), &other, true),
            PrResult::NoTrack
        );
    }
}
