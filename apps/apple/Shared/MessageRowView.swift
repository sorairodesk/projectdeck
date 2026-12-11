import DeckKit
import SwiftUI

struct MessageRowView: View {
    let row: ConversationRow
    let sessionID: SessionId

    var body: some View {
        switch row.content {
        case .user(let text):
            HStack {
                Spacer(minLength: 40)
                Text(text)
                    .textSelection(.enabled)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(Theme.fill, in: RoundedRectangle(cornerRadius: 16))
            }
        case .assistant(let text), .streaming(let text):
            MarkdownBody(content: text).frame(maxWidth: .infinity, alignment: .leading)
        case .system(let text):
            note(text)
        case .omitted(let omitted):
            if omitted.reason == .thinking {
                note("考えた内容は省略しています")
            } else if let block = omitted.block_id {
                ExpandableBlock(sessionID: sessionID, blockID: block, title: "省略した内容")
            } else {
                note("内容を省略しています")
            }
        case .tool(let entry):
            ToolRowView(entry: entry, sessionID: sessionID)
        case .attachment(let attachment):
            note("添付 \(attachment.media_type)・\(Presentation.byteSize(attachment.total_bytes))")
        }
    }

    private func note(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(Theme.ink3).frame(maxWidth: .infinity)
    }
}

/// ツールの呼び出し。出力は先頭だけを出し、開くと全文を取得する。
struct ToolRowView: View {
    let entry: ToolEntry
    let sessionID: SessionId
    @Environment(DeckModel.self) var model
    @State var expanded = false
    @State var input: String?
    @State var output: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button(action: toggle) {
                HStack(spacing: 8) {
                    Text(entry.use.name).fontWeight(.semibold)
                    Text(PermissionPreview.readable(entry.use.input_preview))
                        .font(.caption.monospaced())
                        .foregroundStyle(Theme.ink2)
                        .lineLimit(1)
                    Spacer()
                    Image(systemName: expanded ? "chevron.down" : "chevron.right").foregroundStyle(Theme.ink3)
                }
                .contentShape(Rectangle())
                .padding(10)
            }
            .buttonStyle(.plain)
            if let result = entry.result {
                Divider()
                HStack {
                    Text(result.is_error ? "失敗：\(firstLine(result.preview))" : firstLine(result.preview))
                        .lineLimit(1)
                    Spacer()
                    if let truncation = result.truncation {
                        Text("全 \(Presentation.byteSize(truncation.total_bytes))・開くと取得").foregroundStyle(Theme.ink3)
                    }
                }
                .font(.caption)
                .foregroundStyle(result.is_error ? Theme.red : Theme.ink2)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(result.is_error ? Theme.redFill : Color.clear)
            }
            if expanded {
                Divider()
                VStack(alignment: .leading, spacing: 8) {
                    Text(input ?? entry.use.input_preview)
                    if let result = entry.result {
                        Divider()
                        Text(output ?? result.preview)
                    }
                }
                .font(.caption.monospaced())
                .textSelection(.enabled)
                .padding(10)
            }
        }
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(Theme.line))
    }

    private func firstLine(_ text: String) -> String {
        String(text.prefix { !$0.isNewline })
    }

    private func toggle() {
        expanded.toggle()
        guard expanded else { return }
        Task {
            if entry.use.truncation != nil && input == nil {
                input = await model.blockText(sessionID, entry.use.block_id)
            }
            if let result = entry.result, result.truncation != nil, output == nil {
                output = await model.blockText(sessionID, result.block_id)
            }
        }
    }
}

struct ExpandableBlock: View {
    let sessionID: SessionId
    let blockID: BlockId
    let title: String
    @Environment(DeckModel.self) var model
    @State var text: String?

    var body: some View {
        if let text {
            Text(text).font(.caption.monospaced()).textSelection(.enabled)
        } else {
            Button("\(title)を取得する") {
                Task { text = await model.blockText(sessionID, blockID) }
            }
            .font(.caption)
            .frame(maxWidth: .infinity)
        }
    }
}
