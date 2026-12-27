import Foundation

/// 送る欄で押した文の送り先（#219③）。セッション・bot（coordinator）・スレッドの返信。
public enum OutboxTarget: Codable, Sendable, Hashable {
    case session(SessionId)
    case coordinator(CoordinatorId)
    case thread(ThreadId)
}

/// まだサービスが受け取っていない文1つ。
public struct PendingMessage: Codable, Sendable, Equatable, Identifiable {
    public let target: OutboxTarget
    public let text: String
    /// 押したときに決めた冪等キー。送り直しでも同じ鍵で送るので、前に届いていても二重には届かない。
    public let key: IdempotencyKey
    /// 押した時刻。
    public let queuedAt: Date

    public var id: IdempotencyKey { key }

    public init(target: OutboxTarget, text: String, key: IdempotencyKey, queuedAt: Date) {
        self.target = target
        self.text = text
        self.key = key
        self.queuedAt = queuedAt
    }
}

/// つながらないときに送れなかった文（#219③）。Web の #720・#723（`outbox.rs`）と同じ決め方にする。
///
/// - 押した文はこの並びに入れ、押した順に1件ずつ送る。サービスに届かなければ（つながらない・サービスが
///   一時的に失敗した）「つながるのを待っている」として残し、つながったとき・アプリを前に戻したとき・
///   15秒おきに、押した順に同じ鍵で送り直す。待っている間に押した文も後ろに並び、先に送らない。
/// - 初めて送って応答を待っている文は、「送信中」と出し、取りやめられない（取りやめると、届いた文をもう一度送る
///   ことになる、#2352）。つながらない間と、待っている文の送り直しの間は、応答を長く待つことがあるので取りやめられる。
/// - つながったうえで断られた文（セッションが終わったなど）は消さず、理由を付けて残す。その送り先の後ろの
///   文も止める（押した順を守る）。ほかの送り先は止めない。「今すぐ送る」で同じ鍵で送り直し、
///   「取りやめて書き戻す」で送り先の文を全部、押した順に空行でつないで送る欄へ返す。
/// - サービスが相手へ書いたが、届いたか分からない文（#1639）は、ひとりでには送り直さない。作業の会話では、
///   同じ鍵で送り直しても渡らないので、「今すぐ送る」の代わりに、「届いていたので外す」（残りは送る）と「欄に書き戻す」を出す。
/// - Web はページを閉じると消えるが、アプリは答えの待ち行列（`AnswerQueue`）と同じく端末に残す。
public struct MessageOutbox: Codable, Sendable, Equatable {
    public private(set) var items: [PendingMessage]
    /// 断られた送り先と、その理由。あるあいだは、その送り先の文は送らない。
    public private(set) var failures: [String: String]
    /// 断られた送り先のうち、文が相手に届いたか分からないもの（#1639）。その文の鍵。
    private var unconfirmedKeys: [String: IdempotencyKey]

    public init(items: [PendingMessage] = [], failures: [String: String] = [:]) {
        self.items = items
        self.failures = failures
        unconfirmedKeys = [:]
    }

    /// 保存した形を読む。前の版が保存したファイルにない欄は、空として読む（読めないと、未送信の文が消える）。
    public init(from decoder: Decoder) throws {
        let saved = try decoder.container(keyedBy: CodingKeys.self)
        items = try saved.decodeIfPresent([PendingMessage].self, forKey: .items) ?? []
        failures = try saved.decodeIfPresent([String: String].self, forKey: .failures) ?? [:]
        unconfirmedKeys = try saved.decodeIfPresent([String: IdempotencyKey].self, forKey: .unconfirmedKeys) ?? [:]
    }

    public var isEmpty: Bool { items.isEmpty }
    public var count: Int { items.count }

    /// 押した文を後ろに並べる。
    public mutating func enqueue(_ target: OutboxTarget, text: String, key: IdempotencyKey, now: Date) {
        items.append(PendingMessage(target: target, text: text, key: key, queuedAt: now))
    }

    /// 次に送る文。断られて止めた送り先の文は飛ばす。
    public var next: PendingMessage? {
        items.first { failures[Self.name($0.target)] == nil }
    }

    /// 止まっていない送り先ごとの、先頭の文。
    var headKeys: Set<IdempotencyKey> {
        var seen: Set<OutboxTarget> = []
        return Set(items.filter { seen.insert($0.target).inserted && failure($0.target) == nil }.map(\.key))
    }

    /// 送り先の、まだ届いていない文。押した順。
    public func pending(_ target: OutboxTarget) -> [PendingMessage] {
        items.filter { $0.target == target }
    }

    /// その文がまだ並んでいるか。
    public func contains(_ key: IdempotencyKey) -> Bool {
        items.contains { $0.key == key }
    }

    /// 送り先が断られて止まっているなら、その理由。
    public func failure(_ target: OutboxTarget) -> String? {
        failures[Self.name(target)]
    }

    /// 送り先が、届いたか分からない文で止まっているなら、その文の鍵。
    public func unconfirmed(_ target: OutboxTarget) -> IdempotencyKey? {
        unconfirmedKeys[Self.name(target)]
    }

    /// 送り先の止まりを解く。
    private mutating func clear(_ target: OutboxTarget) {
        failures[Self.name(target)] = nil
        unconfirmedKeys[Self.name(target)] = nil
    }

    /// 届いた文を外す。届いたか分からない文を、届いていたと見て外すときも同じ。
    public mutating func sent(_ key: IdempotencyKey) {
        if let item = items.first(where: { $0.key == key }) {
            clear(item.target)
        }
        items.removeAll { $0.key == key }
    }

    /// 文が断られた。消さずに残し、その送り先の文を止める。`unconfirmed` は、断られたのではなく、相手に
    /// 届いたか分からないとき。
    public mutating func fail(_ key: IdempotencyKey, reason: String, unconfirmed: Bool = false) {
        guard let item = items.first(where: { $0.key == key }) else { return }
        failures[Self.name(item.target)] = reason
        unconfirmedKeys[Self.name(item.target)] = unconfirmed ? key : nil
    }

    /// 止めた送り先を、同じ鍵で送り直せるようにする。
    public mutating func retry(_ target: OutboxTarget) {
        clear(target)
    }

    /// 送り先の文を送るのをやめる。残っていた文を押した順に空行でつないで返す（送る欄に書き戻す）。`sending` は
    /// 送っている途中の文で、やめずに残し、返さない。
    public mutating func discard(_ target: OutboxTarget, except sending: IdempotencyKey? = nil) -> String {
        let dropped = pending(target).filter { $0.key != sending }
        items.removeAll { $0.target == target && $0.key != sending }
        clear(target)
        return dropped.map(\.text).joined(separator: "\n\n")
    }

    /// 「未送信 N 件」。先頭の文が届いたか分からないか送っている途中なら、それは未送信に数えない。
    public static func countLine(_ count: Int, unconfirmed: Bool = false, sending: Bool = false) -> String {
        guard unconfirmed || sending else { return "未送信 \(count) 件" }
        let first = unconfirmed ? "届いたか不明 1 件" : "送信中 1 件"
        return count > 1 ? "\(first)・未送信 \(count - 1) 件" : first
    }

    /// 届いたか分からない文の下に出す注意（Web と同じ文）。
    public static let unconfirmedNote = "もう一度送ると、2回届くことがあります。会話に返事が出ていないか見てから決めてください。"

    /// つながるのを待っている文の下に出す注意（Web と同じ文）。「今すぐ送る」は同じ鍵で送るので、重ねては届かない。
    public static let waitingNote = "先頭の文は、届いたか分かりません。取りやめてもう一度送ると、2回届くことがあります。"

    /// 書き戻した文を、送る欄の書きかけの前に置く。
    public static func writtenBack(_ discarded: String, before draft: String) -> String {
        if discarded.isEmpty { return draft }
        if draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return discarded }
        return discarded + "\n\n" + draft
    }

    /// 送り先を、保存のときの鍵にする（`OutboxTarget` を辞書の鍵にすると JSON が配列になるため）。
    static func name(_ target: OutboxTarget) -> String {
        switch target {
        case .session(let id): return "session:\(id)"
        case .coordinator(let id): return "coordinator:\(id)"
        case .thread(let id): return "thread:\(id)"
        }
    }
}

/// 待ち行列の文を送った結果。
public enum MessageSendOutcome: Sendable, Equatable {
    /// 届いた。
    case delivered
    /// まだ届かない（つながらない、サービスが一時的に失敗した）。残して、後ろも待たせる。
    case waiting
    /// つながったうえで断られた。理由を付けて残し、その送り先の後ろも止める。
    case refused(reason: String)
    /// サービスが相手へ書いたが、届いたか分からない（`delivery_unknown`）。送り直さずに残して止め、
    /// 外すか書き戻すかを利用者が決める（#1639）。
    case unconfirmed(reason: String)

    /// 送ったときの失敗を、待ち行列の扱いに分ける。
    public static func of(_ error: Error) -> MessageSendOutcome {
        guard let error = error as? DeckClientError else {
            return .refused(reason: "送れませんでした：\(error.localizedDescription)")
        }
        switch error {
        case .offline:
            return .waiting
        case .api(let api) where api.approval_kind == "delivery_unknown":
            return .unconfirmed(reason: DeckModel.describe(error))
        case .http(let status) where status >= 500:
            // サービスの入れ替えの途中などで、すぐ戻ることが多い。
            return .waiting
        default:
            return .refused(reason: "送れませんでした：\(DeckModel.describe(error))")
        }
    }
}

/// 送り待ちの文を端末に残す。接続先ごとに別のファイルにする。
public struct MessageOutboxStore: Sendable {
    public let file: URL

    public init(file: URL) {
        self.file = file
    }

    public init(directory: URL, server: URL) {
        let name = server.absoluteString.map { $0.isLetter || $0.isNumber ? String($0) : "-" }.joined()
        file = directory.appendingPathComponent("message-outbox-\(name).json")
    }

    /// 読めないファイルは空として扱う。
    public func load() -> MessageOutbox {
        guard let data = try? Data(contentsOf: file),
            let outbox = try? DeckJSON.decoder().decode(MessageOutbox.self, from: data)
        else { return MessageOutbox() }
        return outbox
    }

    /// 空になったらファイルを消す。
    public func save(_ outbox: MessageOutbox) {
        if outbox.isEmpty {
            try? FileManager.default.removeItem(at: file)
            return
        }
        guard let data = try? DeckJSON.encoder().encode(outbox) else { return }
        try? data.write(to: file, options: .atomic)
    }
}
