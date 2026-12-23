import DeckKit
import SwiftUI

#if !os(macOS)
    /// iPhone：下のタブは Deck・Idea・bot・Agent・判断待ち。
    struct PhoneRootView: View {
        private enum DeckTab: Hashable {
            case deck
            case ideas
            case dot
            case agent
            case attention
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
            }
            .onOpenURL { url in
                switch DeepLink.parse(url) {
                case .tab(let linked): tab = Self.tab(linked)
                case .report(let projectId, let reportId):
                    // deck://report/{projectId}/{reportId}
                    for page in model.progressPages.values where page.project == projectId {
                        for item in page.items {
                            if case .report(let r) = item.content, r.id == reportId {
                                tab = .deck
                                deckPath = [.project(projectId), .report(r)]
                                return
                            }
                        }
                    }
                case nil: break
                }
            }
        }

        /// 起動の引数から読み取った初めの画面。
        private static let launch = LaunchRoute(arguments: ProcessInfo.processInfo.arguments)

        private static func tab(_ tab: DeepLinkTab) -> DeckTab {
            switch tab {
            case .deck: return .deck
            case .ideas: return .ideas
            case .dot: return .dot
            case .agent: return .agent
            case .attention: return .attention
            }
        }

        private static func initialDeckPath() -> [AppRoute] {
            guard let pid = launch.project else { return [] }
            if let demo = launch.demoReport {
                return [.project(pid), .report(demoReport(id: demo.id, project: pid, kind: demo.kind))]
            }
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
            launch.agentSettings ? [.agentSettings] : []
        }

        private static func initialDotPath() -> [AppRoute] {
            launch.coordinator.map { [.coordinator($0)] } ?? []
        }

        private static func initialTab() -> DeckTab {
            tab(launch.tab)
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
