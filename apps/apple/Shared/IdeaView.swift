import DeckKit
import SwiftUI

/// Idea の一覧とクイック入力。
struct IdeaListView: View {
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @State private var draft = ""
    @State private var saving = false
    @State private var ideaToPromote: Idea?

    var body: some View {
        VStack(spacing: 0) {
            inputBar
            Divider().overlay(Theme.line)
            list
        }
        .deckScreen()
        .navigationTitle("Idea")
        .confirmationDialog(
            "Issue にする",
            isPresented: Binding(
                get: { ideaToPromote != nil },
                set: { if !$0 { ideaToPromote = nil } }),
            titleVisibility: .visible
        ) {
            if let idea = ideaToPromote {
                promoteTargetButtons(idea)
            }
            Button("キャンセル", role: .cancel) { ideaToPromote = nil }
        } message: {
            if let idea = ideaToPromote {
                Text("「\(idea.text)」を Issue として GitHub に登録します。")
            }
        }
        .task(id: model.isOnline) {
            if model.isOnline { await model.loadIdeas() }
        }
    }

    private var inputBar: some View {
        HStack(spacing: 8) {
            TextField("ひとことで入力", text: $draft, axis: .vertical)
                .textFieldStyle(.plain)
                .lineLimit(1...4)
                .disabled(saving)
                .onSubmit { saveIdea() }
            Button {
                saveIdea()
            } label: {
                Image(systemName: saving ? "ellipsis" : "plus.circle.fill")
                    .imageScale(.large)
                    .foregroundStyle(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        ? Theme.ink2 : Theme.accent(.todo))
            }
            .disabled(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || saving || !model.isOnline)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    private var list: some View {
        List {
            if model.ideas.isEmpty {
                Text("まだ Idea はありません").foregroundStyle(Theme.ink2).deckRow()
            } else {
                ForEach(model.ideas, id: \.id) { idea in
                    IdeaRow(idea: idea, onPromote: { ideaToPromote = idea })
                        .deckRow()
                }
            }
        }
        .listStyle(.plain)
        .refreshable { await model.loadIdeas() }
    }

    private func saveIdea() {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        Task {
            saving = true
            defer { saving = false }
            if await model.createIdea(text: text) != nil {
                draft = ""
            }
        }
    }

    @ViewBuilder
    private func promoteTargetButtons(_ idea: Idea) -> some View {
        if let state = model.state {
            let projects = state.projects.filter { !($0.repos?.isEmpty ?? true) }
            ForEach(projects, id: \.id) { project in
                let repo = project.repos?.first
                Button(project.name) {
                    promoteIdea(idea, project: project.id, repo: repo)
                }
            }
        }
    }

    private func promoteIdea(_ idea: Idea, project: ProjectId, repo: RepoRef?) {
        ideaToPromote = nil
        Task {
            _ = await model.promoteIdea(idea.id, project: project, repo: repo)
        }
    }
}

private struct IdeaRow: View {
    let idea: Idea
    let onPromote: () -> Void
    @Environment(DeckModel.self) var model

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .top) {
                Text(idea.text).font(.body).frame(maxWidth: .infinity, alignment: .leading)
                stateView
            }
            HStack {
                Text(Presentation.clock(idea.created_at)).font(.caption2).foregroundStyle(Theme.ink2)
                Spacer()
                if idea.state == .saved || idea.state == .creating || idea.state == .columnPending {
                    Button("Issue にする", systemImage: "arrow.up.circle") { onPromote() }
                        .font(.caption)
                        .disabled(!model.isOnline)
                } else if let issue = idea.issue {
                    Link(
                        "Issue #\(issue.number)",
                        destination: URL(string: issue.url) ?? URL(string: "about:blank")!
                    )
                    .font(.caption)
                }
            }
            if let error = idea.error {
                Text(error).font(.caption).foregroundStyle(Theme.red)
            }
        }
        .padding(.vertical, 2)
    }

    @ViewBuilder private var stateView: some View {
        switch idea.state {
        case .saved:
            EmptyView()
        case .creating:
            Text("作成中").font(.caption2).foregroundStyle(Theme.amber)
        case .columnPending:
            Text("列待ち").font(.caption2).foregroundStyle(Theme.amber)
        case .promoted:
            Image(systemName: "checkmark.circle.fill").foregroundStyle(Theme.accent(.done))
        }
    }
}
