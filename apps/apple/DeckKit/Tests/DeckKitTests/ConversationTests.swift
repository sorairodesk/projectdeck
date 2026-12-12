import Foundation
import XCTest

@testable import DeckKit

final class ConversationTests: XCTestCase {
    private func message(_ seq: UInt32, _ role: MessageRole, _ blocks: [ContentBlock], turn: TurnId? = nil)
        -> ConversationMessage
    {
        ConversationMessage(
            session: "s", seq: seq, role: role, blocks: blocks, at: date("2026-12-01T09:00:00Z"), turn_id: turn,
            uuid: nil, parent_uuid: nil, parent_tool_use_id: nil, attachments: nil)
    }

    func testMergesBySeqAndJoinsToolResults() {
        let use = ToolUseBlock(block_id: "b1", tool_use_id: "t1", name: "Bash", input_preview: "ls", truncation: nil)
        let result = ToolResultBlock(
            block_id: "b2", tool_use_id: "t1", is_error: false, preview: "ok", truncation: nil)
        var conversation = Conversation()
        conversation.merge(
            MessagePage(session: "s", messages: [message(3, .user, [.toolResult(result)])], has_more: true),
            earlier: false)
        conversation.merge(
            MessagePage(
                session: "s",
                messages: [message(1, .user, [.text(TextBlock(text: "hi"))]), message(2, .assistant, [.toolUse(use)])],
                has_more: false),
            earlier: true)
        conversation.insert(message(2, .assistant, [.toolUse(use)]))

        XCTAssertEqual(conversation.messages.map(\.seq), [1, 2, 3])
        XCTAssertFalse(conversation.hasEarlier)
        XCTAssertEqual(
            conversation.rows.map(\.content), [.user("hi"), .tool(ToolEntry(use: use, result: result))])
    }

    func testReloadingTheLatestPageDropsPartialText() {
        var conversation = Conversation()
        conversation.append(MessageDelta(session: "s", turn_id: "turn-1", text: "途中"))
        conversation.merge(MessagePage(session: "s", messages: [], has_more: false), earlier: false)
        XCTAssertEqual(conversation.rows, [])
    }

    func testPartialTextIsReplacedByTheMessage() {
        var conversation = Conversation()
        conversation.append(MessageDelta(session: "s", turn_id: "turn-1", text: "途中"))
        conversation.append(MessageDelta(session: "s", turn_id: "turn-1", text: "まで"))
        XCTAssertEqual(conversation.rows.map(\.content), [.streaming("途中まで")])

        conversation.insert(message(1, .assistant, [.text(TextBlock(text: "全部"))], turn: "turn-1"))
        XCTAssertEqual(conversation.rows.map(\.content), [.assistant("全部")])
    }
}
