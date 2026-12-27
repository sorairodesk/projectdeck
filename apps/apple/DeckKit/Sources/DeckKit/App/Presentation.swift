import Foundation

/// 状態の表示の意味。画面は `attention` と `failure` を目立たせる。色は `StatusBadge.plate` で決める。
public enum Tone: Sendable, Equatable {
    case normal
    case attention
    case failure
    case dim
}

/// 状態の表示（アイコンと文字）。
public struct StatusBadge: Sendable, Equatable {
    public let label: String
    /// SF Symbols の名前。
    public let symbol: String
    public let tone: Tone
    /// 丸と枠の色。
    public let plate: PlateTone

    public init(label: String, symbol: String, tone: Tone, plate: PlateTone) {
        self.label = label
        self.symbol = symbol
        self.tone = tone
        self.plate = plate
    }
}

/// 画面に出す文字と記号の決まり。
public enum Presentation {
    public static func badge(for state: SessionState) -> StatusBadge {
        switch state {
        case .queued: return StatusBadge(
                label: "順番待ち", symbol: "hourglass", tone: .normal, plate: .resting)
        case .working: return StatusBadge(label: "作業中", symbol: "rays", tone: .normal, plate: .working)
        case .waitingPermission: return StatusBadge(label: "権限の確認待ち", symbol: "lock", tone: .attention, plate: .waiting)
        case .waitingInput: return StatusBadge(
                label: "回答待ち", symbol: "questionmark.circle", tone: .attention, plate: .waiting)
        case .idle: return StatusBadge(
                label: "次の送信待ち", symbol: "pause.circle", tone: .normal, plate: .resting)
        case .interrupted: return StatusBadge(label: "中断", symbol: "stop.circle", tone: .normal, plate: .resting)
        case .done: return StatusBadge(
                label: "終了", symbol: "checkmark.circle", tone: .normal, plate: .finished)
        case .failed: return StatusBadge(
                label: "失敗", symbol: "exclamationmark.triangle", tone: .failure, plate: .failed)
        case .unknown: return unconfirmed
        }
    }

    /// Codex の `interrupted` は終わる途中だけで、続きは送れない（Web と同じ言葉）。
    public static func badge(of session: AgentSession) -> StatusBadge {
        guard session.provider == .codex, session.state == .interrupted else { return badge(for: session.state) }
        return StatusBadge(label: "終わらせている途中", symbol: "stop.circle", tone: .normal, plate: .resting)
    }

    public static let unconfirmed = StatusBadge(
        label: "未確認", symbol: "circle.dashed", tone: .dim, plate: .unknown)

    /// 観測が古いか無いときは、最後の状態を事実として出さない。
    public static func badge(for state: SessionState, freshness: Freshness) -> StatusBadge {
        freshness.isFresh ? badge(for: state) : unconfirmed
    }

    public static func roleLabel(_ session: AgentSession) -> String {
        if case .external = session.ownership {
            return "読むだけ"
        }
        switch session.role {
        case .chat: return "会話用"
        case .coordinator: return "bot"
        case .work, nil: return "作業用"
        }
    }

    public static func sourceLabel(_ source: ObservationSource) -> String {
        switch source {
        case .streamJson: return "Deck の実行"
        case .agentsCli: return "agents の一覧"
        case .hook: return "hooks"
        case .transcript: return "会話の記録"
        case .gitHub: return "GitHub"
        }
    }

    /// 「2分前」の形の経過時間。
    public static func relative(_ date: Date, now: Date) -> String {
        let seconds = now.timeIntervalSince(date)
        if seconds < 60 { return "たった今" }
        if seconds < 3600 { return "\(Int(seconds / 60))分前" }
        if seconds < 86400 { return "\(Int(seconds / 3600))時間前" }
        return "\(Int(seconds / 86400))日前"
    }

    /// 「9:38」の形の時刻。
    public static func clock(_ date: Date, timeZone: TimeZone = .current) -> String {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = timeZone
        let parts = calendar.dateComponents([.hour, .minute], from: date)
        let minute = parts.minute ?? 0
        return "\(parts.hour ?? 0):\(minute < 10 ? "0" : "")\(minute)"
    }

    /// 「4.2 KB」の形の大きさ。
    public static func byteSize(_ bytes: UInt32) -> String {
        if bytes < 1024 { return "\(bytes) B" }
        let kilobytes = Double(bytes) / 1024
        if kilobytes < 1024 { return oneDecimal(kilobytes) + " KB" }
        return oneDecimal(kilobytes / 1024) + " MB"
    }

    private static func oneDecimal(_ value: Double) -> String {
        let tenths = Int((value * 10).rounded())
        return tenths % 10 == 0 ? "\(tenths / 10)" : "\(tenths / 10).\(tenths % 10)"
    }

    public static func contextSize(_ tokens: UInt32) -> String {
        tokens < 1000 ? "文脈 \(tokens)" : "文脈 \(tokens / 1000)k"
    }

    public static func priorityLabel(_ priority: Priority) -> String {
        switch priority {
        case .p0: return "最優先"
        case .p1: return "急ぎ"
        case .p2: return "普通"
        case .p3: return "後でいい"
        case .p4: return "いつか"
        }
    }

    public static func columnTitle(_ column: Column) -> String {
        switch column {
        case .idea: return "Idea"
        case .todo: return "Todo"
        case .inProgress: return "WIP"
        case .preview: return "Preview"
        case .done: return "Done"
        }
    }

    public static func memoryKindLabel(_ kind: MemoryKind) -> String {
        switch kind {
        case .rule: return "規則"
        case .decision: return "決定"
        case .lesson: return "学び"
        case .fact: return "事実"
        }
    }

    /// 取得元の状態の1行（例: 「GitHub 9:38 取得」）。
    public static func sourceLine(_ status: SourceStatus, timeZone: TimeZone = .current) -> String {
        let name: String
        let verb: String
        switch status.source {
        case .gitHub:
            name = "GitHub"
            verb = "取得"
        case .claudeCode:
            name = "Claude Code"
            verb = "観測"
        case .gitHubProjects:
            name = "GitHub Projects"
            verb = "同期"
        }
        let last = status.last_success_at.map { "\(clock($0, timeZone: timeZone)) \(verb)" }
        switch status.state {
        case .notFetched: return "\(name) 未取得"
        case .fetching: return "\(name) \(verb)中"
        case .ok: return "\(name) \(last ?? "未取得")"
        case .failed: return "\(name) \(verb)に失敗" + (last.map { "（前回 \($0)）" } ?? "")
        }
    }
}
