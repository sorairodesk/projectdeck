//! 記録の1行を発言にする。
//!
//! 記録の形は Claude Code の内部形式で、版ごとに変わる。使う欄だけを読み、知らない行の種類と
//! 知らない中身は読み飛ばす。JSON でない行（書きかけを含む）も読み飛ばす。

use deck_api::{
    AttachmentBlock, BlockId, ContentBlock, ConversationMessage, MessageRole, SessionId, TextBlock,
    Timestamp, ToolResultBlock, ToolUseBlock,
};
use serde_json::Value;

const COMPACTED: &str = "（ここで会話の文脈を要約した）";

/// 1行を読む。JSON のオブジェクトでなければ `None`。
pub(super) fn value(line: &[u8]) -> Option<Value> {
    serde_json::from_slice(line).ok().filter(Value::is_object)
}

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// 会話に出す行なら発言にする。`seq` は行の先頭の位置。
pub(super) fn message(session: &SessionId, seq: u32, line: &Value) -> Option<ConversationMessage> {
    // サブエージェントの中のやり取りは出さない。
    if flag(line, "isSidechain") {
        return None;
    }
    let (role, blocks) = match str_of(line, "type")? {
        "user" => user(seq, line)?,
        "assistant" => {
            // API の失敗の知らせは、アシスタントの発言にしない。
            let role = if flag(line, "isApiErrorMessage") {
                MessageRole::System
            } else {
                MessageRole::Assistant
            };
            (role, content(seq, line.get("message")?.get("content")?))
        }
        "attachment" => queued(seq, line.get("attachment")?)?,
        "system" if str_of(line, "subtype") == Some("compact_boundary") => {
            (MessageRole::System, vec![text(COMPACTED)])
        }
        _ => return None,
    };
    if blocks.is_empty() {
        return None;
    }
    Some(ConversationMessage {
        attachments: Vec::new(),
        session: session.clone(),
        seq,
        role,
        blocks,
        at: Timestamp::parse_rfc3339(str_of(line, "timestamp")?).ok()?,
        turn_id: None,
        uuid: str_of(line, "uuid").map(String::from),
        parent_uuid: str_of(line, "parentUuid").map(String::from),
        parent_tool_use_id: None,
    })
}

/// 利用者の側の行。ほかのセッションやタスクからの知らせは `System` にする。
fn user(seq: u32, line: &Value) -> Option<(MessageRole, Vec<ContentBlock>)> {
    // 要約の本文は長いので出さず、区切りの行（`compact_boundary`）だけを出す。
    if flag(line, "isCompactSummary") || flag(line, "isVisibleInTranscriptOnly") {
        return None;
    }
    let origin = line.get("origin").and_then(|origin| str_of(origin, "kind"));
    let from_other = matches!(origin, Some("peer" | "task-notification"));
    // CLI が足した指示（isMeta）は出さない。ほかのセッションからの発言は isMeta でも出す。
    if flag(line, "isMeta") && !from_other {
        return None;
    }
    let blocks = content(seq, line.get("message")?.get("content")?);
    let only_results = blocks
        .iter()
        .all(|b| matches!(b, ContentBlock::ToolResult(_) | ContentBlock::Attachment(_)));
    let role = if from_other && !only_results {
        MessageRole::System
    } else {
        MessageRole::User
    };
    Some((role, blocks))
}

/// 作業中に届いて、あとで処理された発言（`queued_command`）。
fn queued(seq: u32, attachment: &Value) -> Option<(MessageRole, Vec<ContentBlock>)> {
    if str_of(attachment, "type") != Some("queued_command") {
        return None;
    }
    let origin = attachment
        .get("origin")
        .and_then(|origin| str_of(origin, "kind"));
    let from_other = matches!(origin, Some("peer" | "task-notification"))
        || str_of(attachment, "commandMode") == Some("task-notification");
    let role = if from_other {
        MessageRole::System
    } else {
        MessageRole::User
    };
    Some((role, content(seq, attachment.get("prompt")?)))
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text(TextBlock { text: text.into() })
}

fn block_id(seq: u32, index: usize) -> BlockId {
    BlockId(format!("{seq}-{index}"))
}

/// base64 の文字数から、元の大きさ（バイト）を出す。
fn attachment(seq: u32, index: usize, part: &Value) -> ContentBlock {
    let source = part.get("source");
    let encoded = source.and_then(|s| str_of(s, "data")).map_or(0, str::len);
    ContentBlock::Attachment(AttachmentBlock {
        block_id: block_id(seq, index),
        media_type: source
            .and_then(|s| str_of(s, "media_type"))
            .unwrap_or("application/octet-stream")
            .to_string(),
        total_bytes: u32::try_from(encoded / 4 * 3).unwrap_or(u32::MAX),
    })
}

/// 発言の中身（文字列か、区切りの配列）。考えた内容（thinking）は出さない。
fn content(seq: u32, content: &Value) -> Vec<ContentBlock> {
    let parts = match content {
        Value::String(body) if !body.is_empty() => return vec![text(body)],
        Value::Array(parts) => parts,
        _ => return Vec::new(),
    };
    let mut blocks = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        match str_of(part, "type") {
            Some("text") => {
                if let Some(body) = str_of(part, "text").filter(|t| !t.is_empty()) {
                    blocks.push(text(body));
                }
            }
            Some("tool_use") => {
                if let Some(id) = str_of(part, "id") {
                    blocks.push(ContentBlock::ToolUse(ToolUseBlock {
                        block_id: block_id(seq, index),
                        tool_use_id: id.to_string(),
                        name: str_of(part, "name").unwrap_or_default().to_string(),
                        input_preview: part.get("input").map(Value::to_string).unwrap_or_default(),
                        truncation: None,
                    }));
                }
            }
            Some("tool_result") => {
                if let Some(id) = str_of(part, "tool_use_id") {
                    blocks.push(ContentBlock::ToolResult(ToolResultBlock {
                        block_id: block_id(seq, index),
                        tool_use_id: id.to_string(),
                        is_error: flag(part, "is_error"),
                        preview: result_text(part.get("content")),
                        truncation: None,
                    }));
                }
            }
            Some("image" | "document") => blocks.push(attachment(seq, index, part)),
            _ => {}
        }
    }
    blocks
}

/// ツールの結果の本文。画像などの文字でない部分は、種類だけを書く。
fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(body)) => body.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match str_of(part, "type") {
                Some("text") => str_of(part, "text").map(String::from),
                Some("image") => Some("（画像）".into()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
