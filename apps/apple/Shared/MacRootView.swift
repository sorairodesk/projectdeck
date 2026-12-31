import DeckKit
import SwiftUI

#if os(macOS)
    /// Mac：左に企画ごとのセッション、中央に会話、右に判断待ちと全体の流れ。
    struct MacRootView: View {
        private enum Pane: String, CaseIterable {
            case agent = "Agent"
            case deck = "Deck"
        }

        @Environment(DeckModel.self) var model
        @Environment(\.deckNow) var now
        @State private var pane = Pane.agent
        @State var selection: SessionId?
        @State var deckPath: [AppRoute] = []
        @State var showsInspector = true

        var body: some View {
            NavigationSplitView {
                sidebar.navigationSplitViewColumnWidth(min: 220, ideal: 250)
            } detail: {
                detail
                    .inspector(isPresented: $showsInspector) {
                        SidePanel(open: open).inspectorColumnWidth(min: 240, ideal: 300)
                    }
                    .toolbar {
                        Button("Idea", systemImage: "lightbulb") { open(.ideas) }
                            .help("Idea の一覧")
                        Button("bot", systemImage: "dot.radiowaves.right") { open(.coordinatorList) }
                            .help("統括 bot の一覧")
                        Button("判断待ちと全体の流れ", systemImage: "sidebar.right") { showsInspector.toggle() }
                    }
            }
            .deckToolbar()
            .frame(minWidth: 900, minHeight: 600)
        }

        private var sidebar: some View {
            VStack(spacing: 0) {
                Picker("表示", selection: $pane) {
                    ForEach(Pane.allCases, id: \.self) { Text($0.rawValue) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .padding(8)
                List(selection: $selection) {
                    if let state = model.state {
                        ForEach(state.sidebarGroups()) { group in
                            Section(group.title) {
                                ForEach(group.sessions, id: \.id) { session in
                                    row(session, state: state).tag(session.id)
                                }
                            }
                        }
                    }
                }
                .scrollContentBackground(.hidden)
                if let sources = model.state?.sources {
                    Text(sources.map { Presentation.sourceLine($0) }.joined(separator: "・"))
                        .font(.caption)
                        .foregroundStyle(Theme.ink2)
                        .padding(8)
                }
            }
            .background(Theme.bar)
            .onChange(of: selection) {
                if selection != nil { pane = .agent }
            }
        }

        private func row(_ session: AgentSession, state: DeckState) -> some View {
            let status = model.status(of: session, now: now)
            return VStack(alignment: .leading, spacing: 2) {
                Text(state.title(of: session)).fontWeight(.semibold).lineLimit(1)
                HStack {
                    StatusBadgeView(badge: status.badge)
                    Spacer()
                    Text(Presentation.roleLabel(session)).font(.caption).foregroundStyle(Theme.ink2)
                }
            }
            .padding(.vertical, 2)
        }

        @ViewBuilder private var detail: some View {
            if pane == .deck {
                NavigationStack(path: $deckPath) {
                    DeckView(open: open)
                        .navigationDestination(for: AppRoute.self) { route in
                            RouteView(route: route, open: open)
                        }
                }
            } else if let selection {
                ConversationView(sessionID: selection, open: open).id(selection)
            } else {
                ContentUnavailableView("セッションを選んでください", systemImage: "server.rack")
                    .background(Theme.background)
            }
        }

        private func open(_ route: AppRoute) {
            if case .session(let id) = route {
                selection = id
                pane = .agent
            } else {
                pane = .deck
                deckPath.append(route)
            }
        }
    }

    /// 右の列。判断待ちと全体の流れ。
    struct SidePanel: View {
        let open: (AppRoute) -> Void
        @Environment(DeckModel.self) var model
        @Environment(\.deckNow) var now
        /// 表示の密度（#238）。詰めるときは補足の項目を畳み、カードの間隔を詰める。
        @AppStorage(Density.settingsKey) private var densityRaw = Density.standard.rawValue

        var body: some View {
            ScrollView {
                VStack(alignment: .leading, spacing: Density.stored(densityRaw).listSpacing(8)) {
                    ColumnHeading("判断待ち", count: model.state?.attention.count ?? 0, tone: .waiting)
                    AnswerQueueNotice()
                    MergeCandidatesView()
                    ForEach(model.state?.attention ?? [], id: \.id) { item in
                        card(item)
                    }
                    ColumnHeading("全体の流れ", tone: .unknown).padding(.top, 8)
                    ForEach(model.timeline, id: \.self) { entry in
                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            Text(Presentation.clock(entry.at)).foregroundStyle(Theme.ink2).monospacedDigit()
                            Text(entry.summary)
                        }
                        .font(.caption)
                        Divider()
                    }
                }
                .padding(12)
            }
            .background(Theme.bar)
            .task(id: model.isOnline) {
                if model.isOnline {
                    await model.loadTimeline()
                }
            }
        }

        private func card(_ item: AttentionItem) -> some View {
            VStack(alignment: .leading, spacing: 4) {
                Label(
                    Presentation.attentionKindLabel(item.kind), systemImage: Presentation.attentionSymbol(item.kind)
                )
                .font(.caption)
                .foregroundStyle(Theme.ink2)
                Text(Presentation.attentionTitle(item)).fontWeight(.semibold)
                ReversalBadge(plan: item.reversal)
                // 推奨の案は補足。開いた答えの欄ではいつも出す（#238）。
                if Density.stored(densityRaw).showsDetails, let recommendation = Presentation.recommendation(item) {
                    Text(recommendation).font(.caption).foregroundStyle(Theme.ink2)
                }
                HStack {
                    if let session = item.session {
                        Button("開く") { open(.session(session)) }
                    } else {
                        Button("開く") { open(.attention(item.id)) }
                    }
                    // 戻せない判断は、開いて戻し方を見てから答える（#268）。
                    // 戻し方がなく選んで進められないもの（#668）も、開いて取り下げて聞き直す。
                    if let recommended = item.recommended,
                        !ReversalPresentation.isIrreversible(item.reversal, now: now),
                        !model.choicesBlocked(item)
                    {
                        Button("推奨で回答") {
                            Task { await model.answer(item, with: .choice(ChoiceAnswer(indexes: [recommended], edits: nil, reason: nil))) }
                        }
                    }
                }
                .buttonStyle(DeckButtonStyle())
            }
            .plateStyle(.waiting, strength: item.kind == .permission ? 0.85 : 0.45)
        }
    }
#endif
