import Foundation

/// つながらないときに送れなかった判断待ちへの答え（#219②）。Web の #570 と同じ決め方にする。
///
/// - 答えるときにサービスに届かなければ、失敗にせず「未送信」としてこの端末に残す（ほかの端末とは同期しない）。
/// - つながったとき・アプリを前に戻したとき・15秒おきに、待った順に1件ずつ送る。前の答えが送れなければ、
///   後ろの答えは追い越さない。
/// - 送り直しは同じ冪等キーで送るので、前に届いていても二重には届かない。
/// - 待っている間に判断待ちが閉じていたら、その答えは「使われなかった」として知らせる。
public struct QueuedAnswer: Codable, Sendable, Equatable, Identifiable {
    /// 答える判断待ち。
    public let attention: AttentionId
    public var answer: AttentionAnswer
    /// 答えたときに見ていた版と選んだ答え。版を確かめる確認のときだけ持つ（#90）。前の版のアプリが残した列にはない。
    public var approval: ApprovalRef?
    /// 送るときの冪等キー。答えを変えたら新しくする。
    public var key: IdempotencyKey
    /// 待ち始めた時刻。
    public let queuedAt: Date
    /// 画面に出す問いの見出し。判断待ちが閉じたあとでも出せるように写しておく。
    public let title: String
    /// 画面に出す答え（「データのフォルダに置く」「許可」など）。
    public var label: String

    public var id: AttentionId { attention }

    public init(
        attention: AttentionId, answer: AttentionAnswer, approval: ApprovalRef?, key: IdempotencyKey, queuedAt: Date,
        title: String, label: String
    ) {
        self.attention = attention
        self.answer = answer
        self.approval = approval
        self.key = key
        self.queuedAt = queuedAt
        self.title = title
        self.label = label
    }
}

/// 待ち行列から送ったが、使われなかった答え。画面で知らせ、利用者が消すまで残す。
public struct UndeliveredAnswer: Sendable, Equatable, Identifiable {
    public let attention: AttentionId
    public let title: String
    public let label: String
    /// 使われなかった理由。
    public let reason: String

    public var id: AttentionId { attention }

    public init(attention: AttentionId, title: String, label: String, reason: String) {
        self.attention = attention
        self.title = title
        self.label = label
        self.reason = reason
    }
}

/// 未送信の答えの並び。待った順。
public struct AnswerQueue: Codable, Sendable, Equatable {
    public private(set) var items: [QueuedAnswer]

    public init(items: [QueuedAnswer] = []) {
        self.items = items
    }

    public var isEmpty: Bool { items.isEmpty }
    public var count: Int { items.count }
    /// 次に送る答え。
    public var first: QueuedAnswer? { items.first }

    /// その判断待ちの未送信の答え。
    public func queued(_ attention: AttentionId) -> QueuedAnswer? {
        items.first { $0.attention == attention }
    }

    /// 待ち行列に入れる。同じ判断待ちの答えがもう待っていれば、並びはそのままで答えを差し替える。
    /// 答えか見ていた版が変わったときは、渡した新しい鍵にする（前の答えと同じ鍵で別の答えを送らない）。
    public mutating func enqueue(
        _ item: AttentionItem, answer: AttentionAnswer, approval: ApprovalRef?, key: IdempotencyKey, now: Date
    ) {
        let label = approval?.choice == .cancel
            ? PermissionButtons.denyAndStop : Presentation.answerLabel(answer, options: item.options)
        if let index = items.firstIndex(where: { $0.attention == item.id }) {
            if items[index].answer != answer || items[index].approval != approval {
                items[index].answer = answer
                items[index].approval = approval
                items[index].key = key
                items[index].label = label
            }
            return
        }
        items.append(
            QueuedAnswer(
                attention: item.id, answer: answer, approval: approval, key: key, queuedAt: now,
                title: Presentation.attentionTitle(item), label: label))
    }

    /// 送り終えた答えを外す。送っている間に答えを変えていたら（鍵が違えば）、変えた答えを残す。
    public mutating func remove(_ attention: AttentionId, key: IdempotencyKey) {
        items.removeAll { $0.attention == attention && $0.key == key }
    }
}

/// 待ち行列の答えを送った結果。
public enum QueuedAnswerOutcome: Sendable, Equatable {
    /// 届いた。
    case delivered
    /// まだ届かない（つながらない、サービスが一時的に失敗した）。残して、後ろも待たせる。
    case retryLater
    /// 受け付けられなかった（判断待ちが閉じていた、ないなど）。外して、理由を知らせる。
    case rejected(reason: String)
    /// 戻し方がないので選んで進められないと断られた（`rollback_needed`、#668）。外して、判断待ちの欄で
    /// 選べない理由と取り下げて聞き直す道を出す。判断待ちは開いたままなので、使われなかったとは知らせない。
    case rollbackNeeded

    /// 送ったときの失敗を、待ち行列の扱いに分ける。
    public static func of(_ error: Error) -> QueuedAnswerOutcome {
        if RollbackGate.needsRollback(error) {
            return .rollbackNeeded
        }
        if ApprovalRefusal.asksFreshAnswer(error) {
            // 残すと自動で送り直してしまう。外して、答え直してもらう（判断待ちは開いたまま）。
            return .rejected(reason: ApprovalRefusal.freshAnswerText)
        }
        guard let error = error as? DeckClientError, case .api(let api) = error else {
            // 届かない・HTTP の失敗・読めない応答・トークンの誤りは、直れば送れるので残す。
            return .retryLater
        }
        switch api.kind {
        case .conflict: return .rejected(reason: "送る前に判断待ちが閉じていました")
        case .notFound: return .rejected(reason: "判断待ちが見つかりませんでした")
        case .invalid, .forbidden: return .rejected(reason: "受け付けられませんでした：\(api.message)")
        default: return .retryLater
        }
    }
}

/// 未送信の答えを端末に残す。接続先ごとに別のファイルにする。
public struct AnswerQueueStore: Sendable {
    public let file: URL

    public init(file: URL) {
        self.file = file
    }

    public init(directory: URL, server: URL) {
        let name = server.absoluteString.map { $0.isLetter || $0.isNumber ? String($0) : "-" }.joined()
        file = directory.appendingPathComponent("answer-queue-\(name).json")
    }

    /// 読めないファイルは空として扱う。
    public func load() -> AnswerQueue {
        guard let data = try? Data(contentsOf: file),
            let queue = try? DeckJSON.decoder().decode(AnswerQueue.self, from: data)
        else { return AnswerQueue() }
        return queue
    }

    /// 空になったらファイルを消す。
    public func save(_ queue: AnswerQueue) {
        if queue.isEmpty {
            try? FileManager.default.removeItem(at: file)
            return
        }
        guard let data = try? DeckJSON.encoder().encode(queue) else { return }
        try? data.write(to: file, options: .atomic)
    }
}

extension Presentation {
    /// 「未送信の答えが 2 件あります。つながったら順に送ります。」
    public static func queuedAnswersLine(_ count: Int) -> String {
        "未送信の答えが \(count) 件あります。つながったら順に送ります。"
    }

    /// 答えの欄に出す、まだ送っていない答えの一行。
    public static func queuedAnswerLine(_ queued: QueuedAnswer) -> String {
        "つながっていないため、「\(queued.label)」はまだ送っていません。つながったら自動で送ります。"
    }
}
