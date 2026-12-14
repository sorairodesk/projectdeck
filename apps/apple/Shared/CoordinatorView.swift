import DeckKit
import SwiftUI

/// 統括 dot の一覧。全体の dot と企画ごとの dot。
struct CoordinatorListView: View {
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now
    @State private var coordinators: [Coordinator] = []
    @State private var isLoading = false

    var body: some View {
        List {
            if coordinators.isEmpty && !isLoading {
                Text("bot はまだありません").foregroundStyle(Theme.ink2).deckRow()
            } else {
                ForEach(coordinators, id: \.id) { coordinator in
                    NavigationLink(value: AppRoute.coordinator(coordinator.id)) {
                        CoordinatorRow(coordinator: coordinator, model: model, now: now)
                    }
                    .deckRow()
                }
            }
        }
        .deckScreen()
        .navigationTitle("bot")
        .refreshable { await loadCoordinators() }
        .task(id: model.isOnline) {
            if model.isOnline { await loadCoordinators() }
        }
    }

    private func loadCoordinators() async {
        isLoading = true
        defer { isLoading = false }
        if let list = await model.fetchCoordinatorList() {
            coordinators = list
        }
    }
}

private struct CoordinatorRow: View {
    let coordinator: Coordinator
    let model: DeckModel
    let now: Date

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(coordinator.name).font(.headline)
                Spacer()
                if let session = coordinator.session,
                    let s = model.state?.session(session)
                {
                    StatusBadgeView(badge: model.status(of: s, now: now).badge)
                }
            }
            if !coordinator.scope.isEmpty {
                let names = coordinator.scope.map { model.state?.project($0)?.name ?? $0 }
                Text(names.joined(separator: "・")).font(.caption).foregroundStyle(Theme.ink2)
            } else {
                Text("全体").font(.caption).foregroundStyle(Theme.ink2)
            }
            if coordinator.generation > 0 {
                Text("世代 \(coordinator.generation)").font(.caption2).foregroundStyle(Theme.ink2)
            }
        }
        .padding(.vertical, 2)
    }
}

/// 統括 dot の詳細。メッセージの送信・会話・記憶・引き継ぎ履歴。
struct CoordinatorDetailView: View {
    let coordinatorID: CoordinatorId
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @State private var detail: CoordinatorDetail?
    @State private var draft = ""
    @State private var sending = false

    private var coordinator: Coordinator? { detail?.coordinator }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let coordinator {
                    summarySection(coordinator)
                }
                sendSection
                if let memory = detail?.memory, !memory.isEmpty {
                    memorySection(memory)
                }
                if let handoff = detail?.last_handoff {
                    handoffSection(handoff)
                }
                if detail == nil {
                    Text(model.isOnline ? "読み込んでいます" : "接続が戻ると読み込みます")
                        .foregroundStyle(Theme.ink2)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(14)
        }
        .deckScreen()
        .inlineTitle(coordinator?.name ?? "bot")
        .task(id: model.isOnline) {
            if model.isOnline { detail = await model.coordinatorDetail(coordinatorID) }
        }
    }

    private var sendSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            OutboxNotice(target: .coordinator(coordinatorID), draft: $draft)
            HStack(spacing: 8) {
                TextField("bot に送る", text: $draft, axis: .vertical)
                    .lineLimit(1...4)
                    .textFieldStyle(.roundedBorder)
                    .font(.body)
                Button("送信", systemImage: "arrow.up.circle.fill") { send() }
                    .labelStyle(.iconOnly)
                    .font(.title)
                    .buttonStyle(.borderless)
                    .keyboardShortcut(.return, modifiers: .command)
                    .disabled(sending || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            if let session = coordinator?.session {
                Button("会話を開く", systemImage: "bubble.left") {
                    open(.session(session))
                }
                .buttonStyle(DeckButtonStyle(kind: .primary))
            }
        }
        .cardStyle()
    }

    private func send() {
        let text = draft
        sending = true
        Task {
            // つながらなくても文は送り待ちに預かり、つながったら押した順に送る（#219③）。
            let sessionId = await model.sendToCoordinator(coordinatorID, text: text)
            if draft == text { draft = "" }
            if let sessionId { open(.session(sessionId)) }
            sending = false
        }
    }

    private func summarySection(_ coordinator: Coordinator) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            if coordinator.scope.isEmpty {
                TagView(text: "全体")
            } else {
                let names = coordinator.scope.map { model.state?.project($0)?.name ?? $0 }
                TagList(names, limit: 5)
            }
            HStack(spacing: 12) {
                Label("世代 \(coordinator.generation)", systemImage: "arrow.triangle.2.circlepath")
                if let at = coordinator.last_handoff_at {
                    Label(Presentation.relative(at, now: .now), systemImage: "clock")
                }
            }
            .font(.caption)
            .foregroundStyle(Theme.ink2)
        }
        .cardStyle()
    }

    private func memorySection(_ memory: [MemoryEntry]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ColumnHeading("記憶", count: memory.count, tone: .unknown)
            ForEach(memory, id: \.text) { entry in
                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        TagView(text: Presentation.memoryKindLabel(entry.kind))
                        Spacer()
                        Text(Presentation.clock(entry.at)).font(.caption2).foregroundStyle(Theme.ink2)
                    }
                    Text(entry.text).font(.subheadline)
                    if let source = entry.source {
                        Text(source).font(.caption).foregroundStyle(Theme.ink2)
                    }
                }
                .cardStyle()
            }
        }
    }

    private func handoffSection(_ handoff: Handoff) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ColumnHeading("最後の引き継ぎ", tone: .unknown)
            Text(Presentation.clock(handoff.at)).font(.caption).foregroundStyle(Theme.ink2)
            if !handoff.decided.isEmpty {
                handoffGroup("決定済み", items: handoff.decided)
            }
            if !handoff.done.isEmpty {
                handoffGroup("完了", items: handoff.done)
            }
            if !handoff.open.isEmpty {
                handoffGroup("未解決", items: handoff.open)
            }
            if !handoff.policies.isEmpty {
                handoffGroup("方針", items: handoff.policies)
            }
        }
    }

    private func handoffGroup(_ title: String, items: [String]) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.caption.weight(.semibold)).foregroundStyle(Theme.ink2)
            ForEach(items, id: \.self) { item in
                Text("• \(item)").font(.caption)
            }
        }
        .cardStyle()
    }
}

/// 企画画面から dot を開く小さいボタン。
struct ProjectDotButton: View {
    let projectID: ProjectId
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @State private var isCreating = false

    var body: some View {
        Button {
            openOrCreate()
        } label: {
            Label("bot", systemImage: "dot.radiowaves.right")
                .font(.caption)
        }
        .buttonStyle(EntryButtonStyle(kind: .chat))
        .disabled(isCreating || !model.isOnline)
    }

    private func openOrCreate() {
        Task {
            isCreating = true
            defer { isCreating = false }
            if let coordinator = await model.createCoordinator(project: projectID) {
                open(.coordinator(coordinator.id))
            }
        }
    }
}

/// 上部の小さい dot の入口（全体の dot）。
struct GlobalDotEntry: View {
    let coordinators: [Coordinator]
    let open: (AppRoute) -> Void

    var body: some View {
        if let global = coordinators.first(where: { $0.scope.isEmpty }) {
            Button {
                open(.coordinator(global.id))
            } label: {
                Label("bot", systemImage: "dot.radiowaves.right")
            }
            .font(.caption)
            .foregroundStyle(Theme.ink2)
        }
    }
}
