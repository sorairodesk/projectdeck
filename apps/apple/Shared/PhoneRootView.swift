import DeckKit
import SwiftUI

#if !os(macOS)
    /// iPhone：下のタブは Deck・Idea・bot・Agent・判断待ち・Orca。
    struct PhoneRootView: View {
        private enum DeckTab: Hashable {
            case deck
            case ideas
            case dot
            case agent
            case attention
            case orca
        }

        @Environment(DeckModel.self) var model
        @State private var tab: DeckTab = Self.initialTab()
        @State var deckPath: [AppRoute] = Self.initialDeckPath()
        @State var ideaPath: [AppRoute] = []
        @State var dotPath: [AppRoute] = Self.initialDotPath()
        @State var agentPath: [AppRoute] = Self.initialAgentPath()
        @State var attentionPath: [AppRoute] = []

        var body: some View {
            TabView(selection: $tab) {
                stack($deckPath) { DeckView(open: { deckPath.append($0) }) }
                    .tabItem { Label("Deck", systemImage: "rectangle.split.3x1") }
                    .tag(DeckTab.deck)
                stack($ideaPath) { IdeaListView(open: { ideaPath.append($0) }) }
                    .tabItem { Label("Idea", systemImage: "lightbulb") }
                    .tag(DeckTab.ideas)
                stack($dotPath) { CoordinatorListView(open: { dotPath.append($0) }) }
                    .tabItem { Label("bot", systemImage: "dot.radiowaves.right") }
                    .tag(DeckTab.dot)
                stack($agentPath) { AgentView() }
                    .tabItem { Label("Agent", systemImage: "server.rack") }
                    .tag(DeckTab.agent)
                stack($attentionPath) { AttentionListView() }
                    .tabItem { Label("判断待ち", systemImage: "tray") }
                    .badge(model.state?.attention.count ?? 0)
                    .tag(DeckTab.attention)
                OrcaTabView()
                    .tabItem { Label("Orca", systemImage: "square.stack.3d.up") }
                    .tag(DeckTab.orca)
            }
            .onOpenURL { url in
                switch url.host {
                case "idea": tab = .ideas
                case "dot": tab = .dot
                case "deck": tab = .deck
                case "agent": tab = .agent
                case "report":
                    // deck://report/{projectId}/{reportId}
                    let parts = url.pathComponents.filter { $0 != "/" }
                    guard parts.count >= 2 else { break }
                    let projectId = parts[0], reportId = parts[1]
                    for page in model.progressPages.values where page.project == projectId {
                        for item in page.items {
                            if case .report(let r) = item.content, r.id == reportId {
                                tab = .deck
                                deckPath = [.project(projectId), .report(r)]
                                return
                            }
                        }
                    }
                default: break
                }
            }
        }

        private static func initialDeckPath() -> [AppRoute] {
            let args = ProcessInfo.processInfo.arguments
            guard let i = args.firstIndex(of: "-project-id"), i + 1 < args.count else { return [] }
            let pid = args[i + 1]
            let rid = args.firstIndex(of: "-report-id").flatMap { ri in
                ri + 1 < args.count ? args[ri + 1] : nil
            }
            if args.contains("-report-video") { return [.project(pid), .report(demoReport(id: rid ?? "r-video-001", project: pid, kind: .video))] }
            if args.contains("-report-image") { return [.project(pid), .report(demoReport(id: rid ?? "r-image-001", project: pid, kind: .image))] }
            return [.project(pid)]
        }

        private static func demoReport(id: String, project: String, kind: ReportMediaKind) -> ProgressReport {
            ProgressReport(
                id: id, project: project,
                title: kind == .video ? "動画デモ: CI パイプライン改善" : "スクリーンショット: 新ダッシュボード",
                summary: kind == .video ? "新しいキャッシュ戦略で 40% 高速化" : "新しいレイアウト確認",
                author: "example-worker",
                posted_at: ISO8601DateFormatter().date(from: "2026-12-01T10:00:00Z")!,
                media: ReportMedia(
                    kind: kind,
                    content_type: kind == .video ? "video/mp4" : "image/png",
                    size_bytes: kind == .video ? 1_048_576 : 51_200,
                    width: kind == .video ? 1280 : 640,
                    height: kind == .video ? 720 : 360),
                links: kind == .video ? [ReportLink(kind: .pullRequest, repo: RepoRef(owner: "example", name: "project-deck"), number: 2)] : [])
        }

        private static func initialAgentPath() -> [AppRoute] {
            ProcessInfo.processInfo.arguments.contains("-agent-settings") ? [.agentSettings] : []
        }

        private static func initialDotPath() -> [AppRoute] {
            let args = ProcessInfo.processInfo.arguments
            if let i = args.firstIndex(of: "-dot-id"), i + 1 < args.count {
                return [.coordinator(args[i + 1])]
            }
            return []
        }

        private static func initialTab() -> DeckTab {
            let args = ProcessInfo.processInfo.arguments
            if args.contains("-project-id") { return .deck }
            if let i = args.firstIndex(of: "-tab"), i + 1 < args.count {
                switch args[i + 1] {
                case "idea": return .ideas
                case "dot": return .dot
                case "deck": return .deck
                case "agent": return .agent
                default: break
                }
            }
            return .agent
        }

        private func stack<Content: View>(
            _ path: Binding<[AppRoute]>, @ViewBuilder content: () -> Content
        ) -> some View {
            NavigationStack(path: path) {
                content()
                    .deckToolbar()
                    .navigationDestination(for: AppRoute.self) { route in
                        RouteView(route: route, open: { path.wrappedValue.append($0) })
                    }
            }
        }
    }
#endif
