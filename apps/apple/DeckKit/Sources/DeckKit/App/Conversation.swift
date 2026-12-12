import Foundation

/// ツールの呼び出しと、その結果。
public struct ToolEntry: Sendable, Equatable {
    public let use: ToolUseBlock
    public let result: ToolResultBlock?
}

/// 会話の画面の1行。
public struct ConversationRow: Identifiable, Sendable, Equatable {
    public enum Content: Sendable, Equatable {
        case user(String)
        case assistant(String)
        case system(String)
        case omitted(OmittedBlock)
        case tool(ToolEntry)
        case attachment(AttachmentBlock)
        /// 途中経過の文字。
        case streaming(String)
    }

    public let id: String
    public let content: Content
}

/// 1つのセッションの会話。ページと出来事を `seq` で1つにまとめる。
public struct Conversation: Sendable, Equatable {
    public private(set) var messages: [ConversationMessage] = []
    /// これより前の発言があるか。
    public private(set) var hasEarlier = false
    /// ターンごとの途中経過。
    private var partial: [TurnId: String] = [:]
    private var partialOrder: [TurnId] = []

    public init() {}

    public var firstSeq: UInt32? { messages.first?.seq }

    /// 最新のページか、さかのぼったページを足す。
    public mutating func merge(_ page: MessagePage, earlier: Bool) {
        let wasEmpty = messages.isEmpty
        // 最新のページを取り直したら、受け損ねたターンの途中経過は残さない。
        if !earlier {
            partial = [:]
            partialOrder = []
        }
        for message in page.messages {
            insert(message)
        }
        if earlier || wasEmpty {
            hasEarlier = page.has_more
        }
    }

    public mutating func insert(_ message: ConversationMessage) {
        if let index = messages.firstIndex(where: { $0.seq >= message.seq }) {
            if messages[index].seq == message.seq {
                messages[index] = message
            } else {
                messages.insert(message, at: index)
            }
        } else {
            messages.append(message)
        }
        // 発言が届いたターンの途中経過は、発言に置き換わる。
        if message.role == .assistant, let turn = message.turn_id {
            clearPartial(turn)
        }
    }

    public mutating func append(_ delta: MessageDelta) {
        let turn = delta.turn_id ?? ""
        if partial[turn] == nil {
            partialOrder.append(turn)
        }
        partial[turn, default: ""] += delta.text
    }

    public mutating func finish(_ turn: TurnId?) {
        clearPartial(turn ?? "")
    }

    private mutating func clearPartial(_ turn: TurnId) {
        partial[turn] = nil
        partialOrder.removeAll { $0 == turn }
    }

    /// 発言の中身を画面の行にする。ツールの結果は、呼び出しの行にまとめる。
    public var rows: [ConversationRow] {
        var results: [String: ToolResultBlock] = [:]
        var uses = Set<String>()
        for block in messages.flatMap(\.blocks) {
            if case .toolResult(let result) = block { results[result.tool_use_id] = result }
            if case .toolUse(let use) = block { uses.insert(use.tool_use_id) }
        }

        var rows: [ConversationRow] = []
        for message in messages {
            for (index, block) in message.blocks.enumerated() {
                let content: ConversationRow.Content
                switch block {
                case .text(let text):
                    switch message.role {
                    case .user: content = .user(text.text)
                    case .assistant: content = .assistant(text.text)
                    case .system: content = .system(text.text)
                    }
                case .toolUse(let use):
                    content = .tool(ToolEntry(use: use, result: results[use.tool_use_id]))
                case .toolResult(let result):
                    // 呼び出しが手元の範囲にないときだけ、結果を単独で出す。
                    if uses.contains(result.tool_use_id) { continue }
                    content = .tool(
                        ToolEntry(
                            use: ToolUseBlock(
                                block_id: result.block_id, tool_use_id: result.tool_use_id, name: "ツールの結果",
                                input_preview: "", truncation: nil),
                            result: result))
                case .attachment(let attachment):
                    content = .attachment(attachment)
                case .omitted(let omitted):
                    content = .omitted(omitted)
                }
                rows.append(ConversationRow(id: "\(message.seq)-\(index)", content: content))
            }
        }
        for turn in partialOrder {
            if let text = partial[turn] {
                rows.append(ConversationRow(id: "partial-\(turn)", content: .streaming(text)))
            }
        }
        return rows
    }
}
