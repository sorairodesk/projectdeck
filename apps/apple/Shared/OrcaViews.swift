import DeckKit
import SwiftUI

// Orca の窓。読み取りだけで、送信と回答の操作は持たない。Deck 本体の画面とは分ける。

/// Orca の窓の中の行き先。
enum OrcaDestination: Hashable {
    case conversation(OrcaSessionId)
    case questions
}

/// 取得できた時刻と、つながらないことを知らせる行。
struct OrcaStatusLine: View {
    @Environment(OrcaModel.self) var orca
    @Environment(\.deckNow) var now

    var body: some View {
        HStack(spacing: 8) {
            if let failure = orca.failure {
                Image(systemName: "wifi.slash")
                Text("Orca を読めません：\(failure)").lineLimit(3)
            } else if let last = orca.lastFetched {
                Text("最終取得 \(Presentation.clock(last))（\(Presentation.relative(last, now: now))）")
            } else {
                Text("取得しています。最初は少し時間がかかります。")
            }
            Spacer(minLength: 0)
            if orca.isLoading {
                ProgressView().controlSize(.small)
            } else if orca.saver {
                Button("更新") { Task { await orca.refresh() } }
            }
        }
        .font(.caption)
        .foregroundStyle(Theme.ink2)
    }
}

/// エージェント1件のプレート。色は状態の色にする。
struct OrcaAgentPlate: View {
    let agent: OrcaAgent
    @Environment(OrcaModel.self) var orca
    @Environment(\.deckNow) var now

    var body: some View {
        let badge = OrcaPresentation.status(of: agent, stale: orca.isStale(now: now))
        VStack(alignment: .leading, spacing: 4) {
            Text(OrcaPresentation.title(of: agent)).fontWeight(.semibold).lineLimit(2)
            if let preview = agent.last_message_preview {
                Text(preview).font(.subheadline).foregroundStyle(Theme.ink2).lineLimit(2)
            }
            HStack(spacing: 8) {
                StatusBadgeView(badge: badge)
                Text(OrcaPresentation.detail(of: agent, now: now))
                    .font(.caption)
                    .foregroundStyle(Theme.ink2)
                    .lineLimit(1)
            }
        }
        .plateStyle(badge.plate, strength: badge.tone == .attention ? 0.85 : 0.45)
        .contentShape(Rectangle())
    }
}

/// bot ごとのチャットと worker の一覧。iPhone のタブと Mac のウィンドウの左の列で使う。
struct OrcaListView: View {
    let open: (OrcaDestination) -> Void
    @Environment(OrcaModel.self) var orca
    @State var showsClosed: Set<String> = []

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 8) {
                OrcaStatusLine()
                if !orca.questions.isEmpty {
                    Button {
                        open(.questions)
                    } label: {
                        HStack {
                            WaitingLine(text: "Needs you \(orca.questions.count) 件")
                            Spacer()
                            Image(systemName: "chevron.right").foregroundStyle(Theme.ink3)
                        }
                        .plateStyle(.waiting, strength: 0.85)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                if let failure = orca.questionsFailure {
                    Text("Needs you を読めません：\(failure)").font(.caption).foregroundStyle(Theme.red)
                }
                if let overview = orca.overview {
                    ForEach(OrcaPresentation.groups(overview)) { group in
                        section(group)
                    }
                    if overview.agents.isEmpty {
                        Text("表示できるエージェントはありません").foregroundStyle(Theme.ink2)
                    }
                }
            }
            .padding(12)
        }
        .deckScreen()
        .refreshable { await orca.refresh() }
    }

    @ViewBuilder private func section(_ group: OrcaGroup) -> some View {
        ColumnHeading(group.title, count: group.chats.count + group.workers.count, tone: .finished)
            .padding(.top, 12)
        if group.bot?.paused == true {
            TagView(text: "一時停止")
        }
        ForEach(group.chats, id: \.id) { row($0) }
        if !group.workers.isEmpty {
            Text(group.bot == nil ? "開いているもの" : "worker \(group.workers.count)")
                .font(.subheadline)
                .foregroundStyle(Theme.ink2)
            ForEach(group.workers, id: \.id) { agent in
                row(agent).padding(.leading, group.bot == nil ? 0 : 16)
            }
        }
        if !group.closed.isEmpty {
            Button(showsClosed.contains(group.id) ? "閉じたチャットを隠す" : "閉じたチャット \(group.closed.count)") {
                if showsClosed.remove(group.id) == nil {
                    showsClosed.insert(group.id)
                }
            }
            .font(.subheadline)
            if showsClosed.contains(group.id) {
                ForEach(group.closed, id: \.id) { row($0) }
            }
        }
    }

    private func row(_ agent: OrcaAgent) -> some View {
        Button {
            open(.conversation(agent.id))
        } label: {
            OrcaAgentPlate(agent: agent)
        }
        .buttonStyle(.plain)
    }
}

/// 会話（読み取り専用）。
struct OrcaConversationView: View {
    let id: OrcaSessionId
    @Environment(OrcaModel.self) var orca
    @Environment(\.deckNow) var now

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            entries
            Divider()
            Text("読み取り専用です。送信は Orca の画面で行います。")
                .font(.caption)
                .foregroundStyle(Theme.ink2)
                .frame(maxWidth: .infinity)
                .padding(8)
                .background(Theme.bar)
        }
        .background(Theme.background)
        .inlineTitle(orca.agent(id).map { OrcaPresentation.title(of: $0) } ?? "会話")
        .toolbar {
            Button("全文を読み込む", systemImage: "text.justify") {
                Task { await orca.loadConversation(id, full: true) }
            }
        }
        // 画面が出ている間は取り直す。省データでは開いたときだけ取る。
        .task(id: orca.saver) {
            repeat {
                await orca.loadConversation(id)
                if orca.saver { return }
                try? await Task.sleep(nanoseconds: 15_000_000_000)
            } while !Task.isCancelled
        }
    }

    @ViewBuilder private var header: some View {
        if let agent = orca.agent(id) {
            HStack(spacing: 8) {
                StatusBadgeView(badge: OrcaPresentation.status(of: agent, stale: orca.isStale(now: now)))
                if let bot = agent.bot {
                    TagView(text: bot)
                }
                Text(OrcaPresentation.detail(of: agent, now: now))
                    .font(.caption)
                    .foregroundStyle(Theme.ink2)
                    .lineLimit(1)
                Spacer()
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
        }
    }

    private var entries: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 10) {
                if let failure = orca.conversationFailures[id] {
                    Text("会話を読めません：\(failure)").font(.caption).foregroundStyle(Theme.red)
                }
                if let conversation = orca.conversations[id] {
                    if conversation.limited {
                        note("これより前の発言は、ここでは読めません")
                    }
                    ForEach(Array(conversation.entries.enumerated()), id: \.offset) { _, entry in
                        OrcaEntryRow(entry: entry)
                    }
                } else if orca.conversationFailures[id] == nil {
                    ProgressView().frame(maxWidth: .infinity)
                }
            }
            .padding(14)
        }
        .defaultScrollAnchor(.bottom)
    }

    private func note(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(Theme.ink3).frame(maxWidth: .infinity)
    }
}

struct OrcaEntryRow: View {
    let entry: OrcaEntry

    var body: some View {
        switch entry {
        case .message(let message):
            switch message.role {
            case .user:
                HStack {
                    Spacer(minLength: 40)
                    text(message.text, shortened: message.shortened)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(Theme.fill, in: RoundedRectangle(cornerRadius: 8))
                }
            case .assistant:
                text(message.text, shortened: message.shortened)
                    .frame(maxWidth: .infinity, alignment: .leading)
            case .system, .unknown:
                text(message.text, shortened: message.shortened)
                    .font(.caption)
                    .foregroundStyle(Theme.ink3)
                    .frame(maxWidth: .infinity)
            }
        case .mail(let mail):
            // ほかのエージェントからのメールは、利用者の発言と分ける。
            VStack(alignment: .leading, spacing: 4) {
                Label(
                    "メール（\(OrcaPresentation.mailType(mail.mail_type))）：\(mail.from)", systemImage: "envelope"
                )
                .font(.caption)
                .foregroundStyle(Theme.ink2)
                if let subject = mail.subject {
                    Text(subject).fontWeight(.semibold)
                }
                text(mail.text, shortened: mail.shortened).font(.subheadline)
            }
            .cardStyle()
        case .tool(let tool):
            HStack(spacing: 8) {
                Image(systemName: "wrench.and.screwdriver")
                Text(tool.name).fontWeight(.semibold)
                Text(OrcaPresentation.toolState(tool.state))
            }
            .font(.caption)
            .foregroundStyle(tool.state == .failed ? Theme.red : Theme.ink2)
        case .failure(let failure):
            Text(failure.text).font(.caption).foregroundStyle(Theme.red).textSelection(.enabled)
        }
    }

    private func text(_ body: String, shortened: Bool) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(body).textSelection(.enabled)
            if shortened {
                Text("（省略されています）").font(.caption).foregroundStyle(Theme.ink3)
            }
        }
    }
}

/// bot の Needs you。回答は Orca の画面で行うので、ここのボタンは押せない。
struct OrcaQuestionsView: View {
    let open: (OrcaDestination) -> Void
    @Environment(OrcaModel.self) var orca

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 10) {
                OrcaStatusLine()
                ForEach(orca.questions, id: \.item_number) { question in
                    card(question)
                }
                if orca.questions.isEmpty {
                    Text("Needs you はありません").foregroundStyle(Theme.ink2)
                }
            }
            .padding(12)
        }
        .deckScreen()
        .inlineTitle("Needs you")
        .refreshable { await orca.refresh() }
    }

    private func card(_ question: OrcaQuestion) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("\(question.bot)・Item \(question.item_number)").font(.caption).foregroundStyle(Theme.ink2)
            Text(question.title).fontWeight(.semibold)
            if let context = question.context {
                Text(context).font(.subheadline).foregroundStyle(Theme.ink2).textSelection(.enabled)
            }
            ForEach(Array(question.decisions.enumerated()), id: \.offset) { _, decision in
                VStack(alignment: .leading, spacing: 4) {
                    Text(decision.question).font(.subheadline.weight(.semibold))
                    ForEach(Array(decision.replies.enumerated()), id: \.offset) { _, reply in
                        HStack(spacing: 6) {
                            Text("・\(reply.label)").font(.subheadline)
                            if reply.recommended {
                                TagView(text: "推奨", amber: true)
                            }
                        }
                    }
                }
            }
            HStack {
                Button("Orca で答える") {}
                    .buttonStyle(DeckButtonStyle())
                    .disabled(true)
                if let chat = question.chat {
                    Button("チャットを読む") { open(.conversation(chat)) }
                        .buttonStyle(DeckButtonStyle())
                }
            }
        }
        .plateStyle(.waiting, strength: 0.45)
    }
}

/// Deck の Agent の一覧で、Orca の作業フォルダのセッションを Orca の窓へ案内する。
struct OrcaHint: View {
    let cwd: String?
    @Environment(OrcaModel.self) var orca: OrcaModel?

    var body: some View {
        if orca?.openAgent(inWorkspace: cwd) != nil {
            Label("この作業フォルダは Orca の窓で読めます", systemImage: "square.stack.3d.up")
                .font(.caption)
                .foregroundStyle(Theme.ink2)
        }
    }
}

#if !os(macOS)
    /// iPhone の「Orca」タブ。
    struct OrcaTabView: View {
        @Environment(DeckModel.self) var model
        @Environment(OrcaModel.self) var orca
        @Environment(\.scenePhase) var scenePhase
        @State var path: [OrcaDestination] = []
        @State var visible = false

        private struct RunKey: Equatable {
            let running: Bool
            let saver: Bool
        }

        var body: some View {
            NavigationStack(path: $path) {
                OrcaListView(open: { path.append($0) })
                    .navigationTitle("Orca")
                    .navigationDestination(for: OrcaDestination.self) { destination in
                        switch destination {
                        case .conversation(let id):
                            OrcaConversationView(id: id).id(id)
                        case .questions:
                            OrcaQuestionsView(open: { path.append($0) })
                        }
                    }
            }
            .onAppear { visible = true }
            .onDisappear { visible = false }
            // ほかのタブを見ている間と裏に回った間は、取りに行かない。
            .task(id: RunKey(running: visible && scenePhase != .background, saver: model.saver)) {
                orca.saver = model.saver
                if visible && scenePhase != .background {
                    await orca.run()
                }
            }
        }
    }
#endif

#if os(macOS)
    /// Mac の「Orca」ウィンドウ。
    struct OrcaWindowView: View {
        @Environment(OrcaModel.self) var orca
        @State var selection: OrcaDestination?
        @State var network = NetworkWatcher()

        var body: some View {
            NavigationSplitView {
                OrcaListView(open: { selection = $0 })
                    .navigationSplitViewColumnWidth(min: 260, ideal: 320)
            } detail: {
                switch selection {
                case .conversation(let id):
                    OrcaConversationView(id: id).id(id)
                case .questions:
                    OrcaQuestionsView(open: { selection = $0 })
                case nil:
                    ContentUnavailableView("エージェントを選んでください", systemImage: "square.stack.3d.up")
                }
            }
            .toolbar {
                Button("更新", systemImage: "arrow.clockwise") { Task { await orca.refresh() } }
            }
            .frame(minWidth: 760, minHeight: 500)
            .onChange(of: network.isConstrained, initial: true) { _, constrained in
                orca.saver = constrained
            }
            .task(id: orca.saver) { await orca.run() }
        }
    }

    /// 接続先の設定から Orca の窓のモデルを作る。
    struct OrcaWindowRoot: View {
        static let windowID = "orca"

        @AppStorage(SettingsKey.address) var address = ServerSettings.defaultAddress
        @AppStorage(SettingsKey.usesSample) var usesSample = ServerSettings.defaultUsesSample
        @AppStorage(SettingsKey.tokenRevision) var tokenRevision = 0

        var body: some View {
            Host(settings: ServerSettings(address: address, usesSample: usesSample, token: TokenStore.load()))
                .id("\(usesSample)|\(address)|\(tokenRevision)")
        }

        private struct Host: View {
            @State var orca: OrcaModel

            init(settings: ServerSettings) {
                _orca = State(initialValue: OrcaModel(client: settings.orcaClient()))
            }

            var body: some View {
                TimelineView(.periodic(from: .now, by: 30)) { context in
                    OrcaWindowView().environment(\.deckNow, context.date)
                }
                .environment(orca)
                .deckTheme()
            }
        }
    }
#endif

/// 見本のデータで Orca の窓を出す。Xcode の Canvas で確かめる。
private struct OrcaSampleHost<Content: View>: View {
    @State var orca = OrcaModel(client: SampleTransport.client().orca)
    @ViewBuilder let content: Content

    var body: some View {
        NavigationStack { content }
            .environment(orca)
            .deckTheme()
            .task { await orca.refresh() }
    }
}

#Preview("Orca：一覧") {
    OrcaSampleHost { OrcaListView(open: { _ in }) }
}

#Preview("Orca：会話") {
    OrcaSampleHost { OrcaConversationView(id: "00000000-0000-4000-8000-000000000102") }
}

#Preview("Orca：Needs you") {
    OrcaSampleHost { OrcaQuestionsView(open: { _ in }) }
}
