import Foundation

/// iPhone の下のタブ。深いリンクと起動の引数から読み取る先（画面の型は Shared の側で対応させる）。
public enum DeepLinkTab: Sendable, Equatable {
    case deck
    case ideas
    case dot
    case agent
    case attention
}

/// `deck://` のリンクから読み取った行き先。
public enum DeepLink: Sendable, Equatable {
    /// `deck://idea`・`deck://dot`・`deck://deck`・`deck://agent`
    case tab(DeepLinkTab)
    /// `deck://report/{projectId}/{reportId}`
    case report(project: ProjectId, report: ReportId)

    /// 知らない host と、欠けた報告のパスは `nil`（何もしない）。
    public static func parse(_ url: URL) -> DeepLink? {
        switch url.host {
        case "idea": return .tab(.ideas)
        case "dot": return .tab(.dot)
        case "deck": return .tab(.deck)
        case "agent": return .tab(.agent)
        case "report":
            let parts = url.pathComponents.filter { $0 != "/" }
            guard parts.count >= 2 else { return nil }
            return .report(project: parts[0], report: parts[1])
        default:
            return nil
        }
    }
}

/// 起動の引数（UI の試験やスクリーンショットで使う）から読み取った、初めに開く画面。
public struct LaunchRoute: Sendable, Equatable {
    /// 見本の報告。`-report-video` か `-report-image` のときだけ。
    public struct DemoReport: Sendable, Equatable {
        public let id: ReportId
        public let kind: ReportMediaKind
    }

    /// 初めのタブ。`-project-id` があれば Deck、`-tab` の知っている値、なければ Agent。
    public let tab: DeepLinkTab
    /// `-project-id` の企画。値が欠けていれば `nil`。
    public let project: ProjectId?
    /// 企画を開いたうえで開く見本の報告。
    public let demoReport: DemoReport?
    /// `-dot-id` の bot。
    public let coordinator: CoordinatorId?
    /// `-agent-settings` があれば、Agent のタブでエージェントの設定を開く。
    public let agentSettings: Bool

    public init(arguments args: [String]) {
        func value(after flag: String) -> String? {
            guard let i = args.firstIndex(of: flag), i + 1 < args.count else { return nil }
            return args[i + 1]
        }
        let project = value(after: "-project-id")
        self.project = project
        if project != nil {
            let id = value(after: "-report-id")
            if args.contains("-report-video") {
                demoReport = DemoReport(id: id ?? "r-video-001", kind: .video)
            } else if args.contains("-report-image") {
                demoReport = DemoReport(id: id ?? "r-image-001", kind: .image)
            } else {
                demoReport = nil
            }
        } else {
            demoReport = nil
        }
        coordinator = value(after: "-dot-id")
        agentSettings = args.contains("-agent-settings")
        if args.contains("-project-id") {
            tab = .deck
        } else {
            switch value(after: "-tab") {
            case "idea": tab = .ideas
            case "dot": tab = .dot
            case "deck": tab = .deck
            case "agent": tab = .agent
            default: tab = .agent
            }
        }
    }
}
