//! 応答を詳細度（`detail`）に合わせる。保存は省かない本文を持ち、返すときに省く。

use deck_api::{
    AgentSession, BlockBody, BlockId, ContentBlock, ConversationMessage, DeckEvent, Detail,
    OmitReason, OmittedBlock, SessionResponse, StateSnapshot, Truncation, WorkDetail,
};

use crate::attention;

/// `detail=summary` で、ツールの入出力を先頭から残す文字数。
pub(crate) const PREVIEW_CHARS: usize = 500;

fn shorten(text: &mut String, truncation: &mut Option<Truncation>) {
    let Some((end, _)) = text.char_indices().nth(PREVIEW_CHARS) else {
        return;
    };
    // 取り込みの時点で短くしてあれば、元の大きさはそちらが正しい。
    let total_bytes = truncation
        .as_ref()
        .map_or_else(|| clamp_u32(text.len()), |t| t.total_bytes);
    text.truncate(end);
    *truncation = Some(Truncation {
        shown_chars: clamp_u32(PREVIEW_CHARS),
        total_bytes,
    });
}

fn clamp_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

pub(crate) fn message(message: &mut ConversationMessage, detail: Detail) {
    // 鍵らしい文字列は、詳細度によらず伏せる（会話の記録から読んだ発言もここを通る。#228）。
    crate::redact::redact_message(message);
    if detail == Detail::Full {
        return;
    }
    for block in &mut message.blocks {
        match block {
            ContentBlock::ToolUse(tool) => shorten(&mut tool.input_preview, &mut tool.truncation),
            ContentBlock::ToolResult(result) => {
                shorten(&mut result.preview, &mut result.truncation)
            }
            // 添付は省いたことだけを送る。種類と大きさも送らない。
            ContentBlock::Attachment(attachment) => {
                let block_id = attachment.block_id.clone();
                *block = ContentBlock::Omitted(OmittedBlock {
                    reason: OmitReason::Detail,
                    block_id: Some(block_id),
                });
            }
            ContentBlock::Text(_) | ContentBlock::Omitted(_) => {}
        }
    }
}

/// 出来事を詳細度に合わせる。送らない出来事は `None`。
pub(crate) fn event(mut event: DeckEvent, detail: Detail) -> Option<DeckEvent> {
    match &mut event {
        DeckEvent::MessageDelta(_) if detail == Detail::Summary => return None,
        DeckEvent::MessageDelta(delta) => {
            crate::redact::redact_in_place(&mut delta.text, &mut Default::default());
        }
        DeckEvent::MessageAppended(appended) => message(appended, detail),
        DeckEvent::AttentionOpened(item) => attention::decorate(item),
        DeckEvent::SessionUpdated(updated) => session(updated),
        _ => {}
    }
    Some(event)
}

/// HTTP で返すセッションから、サービスの PC の中のことを外す（#19）。
///
/// 作業フォルダ（`cwd`）はサービスの PC（か端末）の絶対パスで、利用者の名前やフォルダの構成が
/// 分かる。画面（deck-web、deck-ui）もアプリも使わないので返さない。保存と内部の処理（再開、fork、
/// worktree の片付け）と、dot・Duet の MCP（loopback）にはそのまま残す。
pub(crate) fn session(session: &mut AgentSession) {
    session.cwd = None;
}

/// [`session`] を、状態の全体に当てる。
pub(crate) fn snapshot(snapshot: &mut StateSnapshot) {
    snapshot.sessions.iter_mut().for_each(session);
}

/// [`session`] を、セッション1つの応答に当てる。
pub(crate) fn session_response(mut response: SessionResponse) -> SessionResponse {
    session(&mut response.session);
    response
}

pub(crate) fn work_detail(work: &mut WorkDetail, detail: Detail) {
    if detail == Detail::Full {
        return;
    }
    if let Some(pr) = &mut work.pr {
        for file in &mut pr.files {
            file.patch = None;
            file.truncation = None;
        }
    }
}

/// 発言の中から、省いた本文を探す。添付と思考の本文は保存していないので返せない（添付の本体は
/// `Service::block_reply` が会話の記録から読む）。
pub(crate) fn block_body(message: &ConversationMessage, id: &BlockId) -> Option<BlockBody> {
    message.blocks.iter().find_map(|block| {
        let (block_id, media_type, text) = match block {
            ContentBlock::ToolUse(tool) => {
                (&tool.block_id, "application/json", &tool.input_preview)
            }
            ContentBlock::ToolResult(result) => (&result.block_id, "text/plain", &result.preview),
            ContentBlock::Text(_) | ContentBlock::Attachment(_) | ContentBlock::Omitted(_) => {
                return None;
            }
        };
        (block_id == id).then(|| BlockBody {
            block_id: id.clone(),
            media_type: media_type.into(),
            text: crate::redact::redact(text).map_or_else(|| text.clone(), |(hidden, _)| hidden),
        })
    })
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttachmentBlock, MessageDelta, MessageRole, SessionId, TextBlock, Timestamp,
        ToolResultBlock, ToolUseBlock,
    };

    use super::*;

    fn text(chars: usize) -> String {
        "進捗を確かめて直した。"
            .chars()
            .cycle()
            .take(chars)
            .collect()
    }

    fn ascii(bytes: usize) -> String {
        "test result: ok. 12 passed; 0 failed\n"
            .chars()
            .cycle()
            .take(bytes)
            .collect()
    }

    fn appended(seq: u32, role: MessageRole, blocks: Vec<ContentBlock>) -> DeckEvent {
        DeckEvent::MessageAppended(ConversationMessage {
            attachments: Vec::new(),
            session: SessionId("s".into()),
            seq,
            role,
            blocks,
            at: Timestamp::from_unix_secs(1_800_000_000).unwrap(),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
        })
    }

    fn tool_use(id: &str, input_bytes: usize) -> ContentBlock {
        ContentBlock::ToolUse(ToolUseBlock {
            block_id: BlockId(format!("{id}-use")),
            tool_use_id: id.into(),
            name: "Bash".into(),
            input_preview: ascii(input_bytes),
            truncation: None,
        })
    }

    fn tool_result(id: &str, output_bytes: usize) -> ContentBlock {
        ContentBlock::ToolResult(ToolResultBlock {
            block_id: BlockId(format!("{id}-result")),
            tool_use_id: id.into(),
            is_error: false,
            preview: ascii(output_bytes),
            truncation: None,
        })
    }

    /// 作業セッションのよくある1ターン（実際の作業セッションの記録を見て大きさを決めた）。
    /// 途中経過の文字が40回、ファイルを読む・試験を流すツールが3回、終わりの返事、画像の添付が1つ。
    fn turn() -> Vec<DeckEvent> {
        let mut events: Vec<DeckEvent> = (0..40)
            .map(|_| {
                DeckEvent::MessageDelta(MessageDelta {
                    session: SessionId("s".into()),
                    turn_id: None,
                    text: text(120),
                })
            })
            .collect();
        events.push(appended(
            1,
            MessageRole::Assistant,
            vec![
                ContentBlock::Text(TextBlock { text: text(300) }),
                tool_use("a", 400),
                tool_use("b", 2_000),
            ],
        ));
        events.push(appended(
            2,
            MessageRole::User,
            vec![tool_result("a", 24_000), tool_result("b", 6_000)],
        ));
        events.push(appended(
            3,
            MessageRole::Assistant,
            vec![tool_use("c", 300)],
        ));
        events.push(appended(
            4,
            MessageRole::User,
            vec![tool_result("c", 9_000)],
        ));
        events.push(appended(
            5,
            MessageRole::Assistant,
            vec![
                ContentBlock::Text(TextBlock { text: text(800) }),
                ContentBlock::Attachment(AttachmentBlock {
                    block_id: BlockId("img".into()),
                    media_type: "image/png".into(),
                    total_bytes: 400_000,
                }),
            ],
        ));
        events
    }

    fn bytes(detail: Detail) -> usize {
        turn()
            .into_iter()
            .filter_map(|e| event(e, detail))
            .map(|event| serde_json::to_vec(&event).unwrap().len())
            .sum()
    }

    #[test]
    fn summary_sends_a_small_fraction_of_a_turn_and_keeps_the_final_answer() {
        let full = bytes(Detail::Full);
        let summary = bytes(Detail::Summary);
        // 測った値を PR に書くために出す（`cargo test -p deck-service view::tests -- --nocapture`）。
        eprintln!("1ターンの出来事の大きさ（圧縮前）: full {full} B, summary {summary} B");
        assert!(summary * 8 < full, "full {full} B, summary {summary} B");
        // 128kbps（16KB/秒）なら、1ターンの summary は2秒以内に届く。
        assert!(summary < 32_000, "summary {summary} B");
        // 終わりの返事の本文は省かない。
        let last = turn()
            .pop()
            .and_then(|e| event(e, Detail::Summary))
            .unwrap();
        let DeckEvent::MessageAppended(message) = last else {
            panic!("発言のはず");
        };
        assert_eq!(message.text(), text(800));
        assert!(matches!(
            message.blocks[1],
            ContentBlock::Omitted(OmittedBlock {
                reason: OmitReason::Detail,
                ..
            })
        ));
    }

    #[test]
    fn summary_keeps_the_head_of_a_long_tool_output_and_its_size() {
        let mut message = match appended(1, MessageRole::User, vec![tool_result("a", 24_000)]) {
            DeckEvent::MessageAppended(message) => message,
            _ => unreachable!(),
        };
        super::message(&mut message, Detail::Summary);
        let ContentBlock::ToolResult(result) = &message.blocks[0] else {
            panic!("ツールの結果のはず");
        };
        assert_eq!(result.preview.chars().count(), PREVIEW_CHARS);
        assert_eq!(
            result.truncation,
            Some(Truncation {
                shown_chars: 500,
                total_bytes: 24_000
            })
        );
    }
}
