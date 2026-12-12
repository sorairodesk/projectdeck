import DeckKit
import SwiftUI

/// 見本のデータで画面を出す。Xcode の Canvas で確かめる。
private struct SampleHost<Content: View>: View {
    @State var model = DeckModel(client: SampleTransport.client(), isSample: true)
    @ViewBuilder let content: Content

    var body: some View {
        NavigationStack {
            content
                .navigationDestination(for: AppRoute.self) { RouteView(route: $0, open: { _ in }) }
        }
        .environment(model)
        .deckTheme()
        .task { await model.run() }
    }
}

#Preview("全体") {
    RootView()
}

#Preview("Agent") {
    SampleHost { AgentView() }
}

#Preview("会話：権限の確認") {
    SampleHost { ConversationView(sessionID: "s-csv", open: { _ in }) }
}

#Preview("会話：判断待ち") {
    SampleHost { ConversationView(sessionID: "s-photo", open: { _ in }) }
}

#Preview("会話：読むだけ") {
    SampleHost { ConversationView(sessionID: "s-terminal", open: { _ in }) }
}

#Preview("判断待ち") {
    SampleHost { AttentionListView() }
}

#Preview("Deck") {
    SampleHost { DeckView(open: { _ in }) }
}

#Preview("企画") {
    SampleHost { ProjectView(projectID: "plant-log", open: { _ in }) }
}

/// 共通の見た目の部品の見本。
private struct ThemeSample: View {
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                ForEach([DeckKit.Column.idea, .todo, .inProgress, .preview, .done], id: \.self) { column in
                    ColumnHeading(column, count: 2)
                    Text("企画のプレート").font(.headline).plateStyle(.column(column), strength: 0.85)
                }
                ForEach([SessionState.working, .waitingPermission, .idle, .done, .failed, .unknown], id: \.self) {
                    state in
                    let badge = Presentation.badge(for: state)
                    StatusBadgeView(badge: badge).plateStyle(badge.plate)
                }
                HStack {
                    TagView(text: "P1")
                    TagView(text: "判断待ち 1", amber: true)
                    WaitingLine(text: "判断待ち")
                }
                TagList(["type:integration", "idea", "needs:decision", "review:codex"], limit: 6)
                    .plateStyle(.column(.todo))
                EntryRow {
                    Button("要件", systemImage: "doc.text") {}.buttonStyle(EntryButtonStyle(kind: .requirements))
                    Button("PR #12", systemImage: "arrow.triangle.pull") {}.buttonStyle(EntryButtonStyle(kind: .pr))
                    Button("Claude", systemImage: "bubble.left") {}.buttonStyle(EntryButtonStyle(kind: .chat))
                }
                Button("許可") {}.buttonStyle(DeckButtonStyle(kind: .primary))
                Button("拒否…") {}.buttonStyle(DeckButtonStyle(kind: .danger))
            }
            .padding(14)
        }
        .deckScreen()
        .tint(Theme.link)
    }
}

#Preview("部品：ダーク") {
    ThemeSample().preferredColorScheme(.dark)
}

#Preview("部品：ライト") {
    ThemeSample().preferredColorScheme(.light)
}

// MARK: - Markdown の見本

#Preview("Markdown：ダーク") {
    NavigationStack { MarkdownSampleView() }
        .deckTheme()
        .preferredColorScheme(.dark)
}

#Preview("Markdown：ライト") {
    NavigationStack { MarkdownSampleView() }
        .deckTheme()
        .preferredColorScheme(.light)
}
