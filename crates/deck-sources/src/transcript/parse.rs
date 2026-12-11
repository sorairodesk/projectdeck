//! 記録の1行を発言にする。
//!
//! 記録の形は Claude Code の内部形式で、版ごとに変わる。使う欄だけを読み、知らない行の種類と
//! 知らない中身は読み飛ばす。JSON でない行（書きかけを含む）も読み飛ばす。

use deck_api::{
    AttachmentBlock, BlockId, ContentBlock, ConversationMessage, MessageRole, SessionId, TextBlock,
    Timestamp, ToolResultBlock, ToolUseBlock,
};
use serde_json::Value;

use super::EncodedAttachment;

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

/// ツールの結果の中の添付の ID。`{seq}-{index}-{inner}`（`inner` は結果の中の区切りの番号）。
fn inner_block_id(seq: u32, index: usize, inner: usize) -> BlockId {
    BlockId(format!("{seq}-{index}-{inner}"))
}

/// 数字だけの部分を数として読む（`+1` などは読まない）。
pub(super) fn number<T: std::str::FromStr>(part: Option<&str>) -> Option<T> {
    part.filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|p| p.parse().ok())
}

/// 記録から読んだ発言の区切りの ID（`{seq}-…`）の、行の位置。
pub(super) fn block_seq(block: &str) -> Option<u32> {
    number(block.split_once('-').map(|(seq, _)| seq))
}

/// 添付の ID から、行の位置と区切りの番号（ツールの結果の中なら、その中の番号も）を読む。
pub(super) fn attachment_place(block: &str) -> Option<(u32, usize, Option<usize>)> {
    let mut parts = block.split('-');
    let seq = number(parts.next())?;
    let index = number(parts.next())?;
    let inner = match parts.next() {
        None => None,
        some => Some(number(some)?),
    };
    parts.next().is_none().then_some((seq, index, inner))
}

/// 添付として出す区切りか（画像か書類）。
fn is_attachment(part: &Value) -> bool {
    matches!(str_of(part, "type"), Some("image" | "document"))
}

/// base64 の文字数から、元の大きさ（バイト）を出す。
fn attachment(seq: u32, index: usize, part: &Value) -> ContentBlock {
    attachment_block(block_id(seq, index), part)
}

fn attachment_block(block_id: BlockId, part: &Value) -> ContentBlock {
    let source = part.get("source");
    let encoded = source.and_then(|s| str_of(s, "data")).map_or(0, str::len);
    ContentBlock::Attachment(AttachmentBlock {
        block_id,
        media_type: source
            .and_then(|s| str_of(s, "media_type"))
            .unwrap_or("application/octet-stream")
            .to_string(),
        total_bytes: u32::try_from(encoded / 4 * 3).unwrap_or(u32::MAX),
    })
}

/// 添付の区切りの、base64 の本体。
fn encoded_data(part: &Value) -> Option<&str> {
    part.get("source").and_then(|source| str_of(source, "data"))
}

/// 本体（base64）のある添付か。本体のない画像（URL で指すものなど）は会話に出さず、返さない
/// （発言の中でも、ツールの結果の中でも同じ）。
fn has_data(part: &Value) -> bool {
    is_attachment(part) && encoded_data(part).is_some_and(|data| !data.is_empty())
}

/// 区切りの添付の本体を、写さずに取り出す（大きな base64 を2つ持たない）。添付でないか、本体が
/// なければ `None`。
fn take_encoded(part: &mut Value) -> Option<EncodedAttachment> {
    if !has_data(part) {
        return None;
    }
    let source = part.get_mut("source")?;
    let media_type = str_of(source, "media_type")
        .unwrap_or("application/octet-stream")
        .to_string();
    let Value::String(data) = source.get_mut("data")? else {
        return None;
    };
    Some(EncodedAttachment {
        media_type,
        data: std::mem::take(data),
    })
}

/// 行の発言の中身がある場所（[`message`] が読むのと同じ）。
fn content_path(line: &Value) -> Option<(&'static str, &'static str)> {
    Some(match str_of(line, "type")? {
        "user" | "assistant" => ("message", "content"),
        "attachment" => ("attachment", "prompt"),
        _ => return None,
    })
}

/// 行の発言の中身の区切りの配列。
fn parts_of_mut(line: &mut Value) -> Option<&mut Vec<Value>> {
    let (outer, inner) = content_path(line)?;
    line.get_mut(outer)?.get_mut(inner)?.as_array_mut()
}

/// [`attachment_place`] の場所にある添付の本体を、行から取り出す。
pub(super) fn take_attachment_at(
    line: &mut Value,
    index: usize,
    inner: Option<usize>,
) -> Option<EncodedAttachment> {
    let part = parts_of_mut(line)?.get_mut(index)?;
    match inner {
        None => take_encoded(part),
        Some(inner) => {
            if str_of(part, "type") != Some("tool_result") {
                return None;
            }
            take_encoded(part.get_mut("content")?.as_array_mut()?.get_mut(inner)?)
        }
    }
}

/// Deck が持つセッションの添付（ID は `{key}:{index}`）を、行の中から探して取り出す。`key` が
/// ツールの呼び出しの ID なら、その結果の中の `index` 番目の区切り。発言の UUID なら、その発言の
/// `index` 番目の添付（deck-agent が発言に付ける番号と同じ数え方）。`key` の行（その UUID の行か、
/// その呼び出しの結果の行）なら、添付がなくても `Some(None)` を返す（それより前は探さなくてよい）。
/// サブエージェントの中の行（`isSidechain`）は会話に出さないので、`key` が合っても見ない。
pub(super) fn take_keyed_attachment(
    line: &mut Value,
    key: &str,
    index: usize,
) -> Option<Option<EncodedAttachment>> {
    if flag(line, "isSidechain") {
        return None;
    }
    let is_turn = str_of(line, "uuid") == Some(key);
    let from_user = str_of(line, "type") == Some("user");
    let parts = parts_of_mut(line)?;
    if is_turn {
        if !from_user {
            return Some(None);
        }
        return Some(
            parts
                .iter_mut()
                .filter(|part| is_attachment(part))
                .nth(index)
                .and_then(take_encoded),
        );
    }
    let result = parts
        .iter_mut()
        .filter(|part| str_of(part, "type") == Some("tool_result"))
        .find(|part| str_of(part, "tool_use_id") == Some(key))?;
    Some(
        result
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .and_then(|content| content.get_mut(index))
            .and_then(take_encoded),
    )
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
                    // 結果の中の画像（スクリーンショットなど）は、結果のあとに添付として出す
                    // （Deck が持つセッションの出来事と同じ並び）。本体のないものは出さない。
                    let inner = part.get("content").and_then(Value::as_array);
                    for (inner, item) in inner.into_iter().flatten().enumerate() {
                        if has_data(item) {
                            blocks.push(attachment_block(inner_block_id(seq, index, inner), item));
                        }
                    }
                }
            }
            // 本体のない添付は、ツールの結果の中と同じく出さない。
            Some("image" | "document") if has_data(part) => {
                blocks.push(attachment(seq, index, part));
            }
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
