import Foundation

/// SSE（`text/event-stream`）の1区切り。
enum SSEItem: Equatable {
    /// `id` はこの区切りに `id:` があったときだけ入る。
    case message(id: String?, data: String)
    /// `: keep-alive` などのコメント行。
    case comment
    /// サーバーが指定した再接続までの時間。
    case retry(milliseconds: Int)
}

/// 届いたバイトを少しずつ渡して読む。区切りが分割されて届いてもよい。
struct SSEParser {
    private var line = Data()
    private var afterCR = false
    private var id: String?
    private var data: [String] = []

    mutating func feed(_ chunk: Data) -> [SSEItem] {
        var items: [SSEItem] = []
        for byte in chunk {
            // 行の終わりは CRLF・LF・CR のどれでもよい。
            if byte == 0x0A && afterCR {
                afterCR = false
                continue
            }
            afterCR = byte == 0x0D
            if byte == 0x0A || byte == 0x0D {
                endLine(into: &items)
            } else {
                line.append(byte)
            }
        }
        return items
    }

    private mutating func endLine(into items: inout [SSEItem]) {
        let text = String(decoding: line, as: UTF8.self)
        line.removeAll(keepingCapacity: true)

        if text.isEmpty {
            if !data.isEmpty {
                items.append(.message(id: id, data: data.joined(separator: "\n")))
            }
            id = nil
            data = []
            return
        }
        if text.hasPrefix(":") {
            items.append(.comment)
            return
        }

        let parts = text.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
        let field = parts[0]
        var value = parts.count > 1 ? parts[1] : ""
        if value.hasPrefix(" ") {
            value = value.dropFirst()
        }
        switch field {
        case "data": data.append(String(value))
        case "id": id = String(value)
        case "retry":
            if let milliseconds = Int(value) {
                items.append(.retry(milliseconds: milliseconds))
            }
        default: break
        }
    }
}
