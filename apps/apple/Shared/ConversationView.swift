import DeckKit
import SwiftUI

/// 会話。権限の確認と判断待ちは入力欄の上に固定する。
struct ConversationView: View {
    let sessionID: SessionId
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now
    @State var draft = ""
    @State var sending = false
    @State var forking = false
    @State var showsPreview = false
    @State var shownWork: WorkRef?

    private var session: AgentSession? { model.state?.session(sessionID) }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            messages
            bottom
        }
        .deckScreen()
        .inlineTitle(title)
        .toolbar { menu }
        .task(id: reloadKey) {
            if model.isOnline {
                await model.loadConversation(sessionID)
            }
        }
        .sheet(item: $shownWork) { work in
            NavigationStack {
                WorkDetailView(work: work)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("閉じる") { shownWork = nil }
                        }
                    }
            }
            .frame(minWidth: 320, minHeight: 400)
        }
    }

    /// Deck の外のセッションは発言の出来事が届かないので、一覧の最後の発言が変わったら読み直す。
    /// 省データでは自動で読み直さない（操作の「読み込み直す」で読む）。
    private var reloadKey: String {
        var key = model.isOnline ? "online" : "offline"
        if !model.saver, let session, case .external = session.ownership {
            key += session.last_message_preview ?? ""
        }
        return key
    }

    private var title: String {
        guard let state = model.state, let session else { return "会話" }
        return state.title(of: session)
    }

    private var boundWork: WorkRef? {
        if case .work(let ref) = model.state?.target(of: sessionID) {
            return ref
        }
        return nil
    }

    @ViewBuilder private var header: some View {
        if let session {
            let status = model.status(of: session, now: now)
            HStack(spacing: 8) {
                StatusBadgeView(badge: status.badge)
                TagView(text: Presentation.roleLabel(session))
                Text(headerDetail(session)).font(.caption).foregroundStyle(Theme.ink2).lineLimit(1)
                Spacer()
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
        }
    }

    private func headerDetail(_ session: AgentSession) -> String {
        var parts: [String] = []
        if let label = model.state?.contextLabel(of: sessionID) {
            parts.append(label)
        }
        if let name = session.model {
            parts.append(name)
        }
        if let tokens = session.context_tokens {
            parts.append(Presentation.contextSize(tokens))
        }
        if case .external = session.ownership, let observed = session.observed {
            parts.append(
                "\(Presentation.sourceLabel(observed.source))・\(Presentation.relative(observed.at, now: now))に観測")
        }
        #if os(macOS)
            if let cwd = session.cwd {
                parts.append(cwd)
            }
        #endif
        return parts.joined(separator: "・")
    }

    private var messages: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 10) {
                if let conversation = model.conversations[sessionID] {
                    if conversation.hasEarlier {
                        Button("これより前の発言を読み込む") {
                            Task { await model.loadEarlier(sessionID) }
                        }
                        .font(.caption)
                        .frame(maxWidth: .infinity)
                    }
                    ForEach(conversation.rows) { row in
                        MessageRowView(row: row, sessionID: sessionID)
                    }
                } else {
                    Text(model.isOnline ? "読み込んでいます" : "接続が戻ると読み込みます")
                        .foregroundStyle(Theme.ink2)
                        .frame(maxWidth: .infinity)
                }
            }
            .padding(14)
        }
        .defaultScrollAnchor(.bottom)
    }

    @ViewBuilder private var bottom: some View {
        if let session {
            if case .external = session.ownership {
                forkBar
            } else {
                if let item = model.state?.openAttention(session: sessionID).first {
                    AskCard(item: item)
                        .id(item.id)
                        .padding(.horizontal, 10)
                        .padding(.bottom, 6)
                }
                composer(session)
            }
        }
    }

    private var forkBar: some View {
        VStack(alignment: .leading, spacing: 8) {
            Divider()
            Text("このセッションは Deck の外で開かれています。直接送ると会話が枝分かれするため、続きは複製した新しいセッションで送ります。")
                .font(.caption)
                .foregroundStyle(Theme.ink2)
            Button {
                forking = true
                Task {
                    if let forked = await model.fork(sessionID) {
                        open(.session(forked))
                    }
                    forking = false
                }
            } label: {
                Label("分岐して続ける", systemImage: "arrow.triangle.branch")
            }
            .buttonStyle(DeckButtonStyle(kind: .primary))
            .disabled(!model.isOnline || forking)
        }
        .padding(.horizontal, 12)
        .padding(.bottom, 8)
    }

    private func composer(_ session: AgentSession) -> some View {
        let working = session.state == .working || session.state == .waitingPermission
        let placeholder = session.state == .waitingPermission ? "確認のあとに送る内容を入力" : "指示を入力"
        return VStack(alignment: .leading, spacing: 4) {
            Divider()
            OutboxNotice(target: outboxTarget, draft: $draft)
            if session.state == .working {
                Text("作業中に送ると、今のターンのあとに処理します").font(.caption).foregroundStyle(Theme.ink2)
            }
            // プレビュー切り替えヘッダー
            HStack(spacing: 6) {
                Text("Markdown").font(.caption).foregroundStyle(Theme.ink3)
                Spacer()
                Button(showsPreview ? "編集" : "プレビュー") { showsPreview.toggle() }
                    .font(.caption)
                    .foregroundStyle(Theme.link)
                    .buttonStyle(.borderless)
            }
            .padding(.horizontal, 12)
            if showsPreview {
                // プレビュー表示
                Group {
                    if draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        Text("（空）")
                            .font(.caption)
                            .foregroundStyle(Theme.ink3)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(8)
                    } else {
                        MarkdownBody(content: draft)
                            .padding(8)
                    }
                }
                .background(Theme.sunken, in: RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(Theme.line))
                .padding(.horizontal, 12)
                // プレビュー中でも送信・中断ボタンは使える
                HStack(spacing: 8) {
                    if working {
                        Button("中断", systemImage: "stop.fill") {
                            Task { await model.interrupt(sessionID) }
                        }
                        .labelStyle(.iconOnly)
                        .disabled(!model.isOnline)
                    }
                    Spacer()
                    Button("送信", systemImage: "arrow.up.circle.fill", action: send)
                        .labelStyle(.iconOnly)
                        .font(.title)
                        .keyboardShortcut(.return, modifiers: .command)
                        .disabled(sending || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                .buttonStyle(.borderless)
                .padding(.horizontal, 12)
            } else {
                // 編集モード
                HStack(spacing: 8) {
                    if working {
                        Button("中断", systemImage: "stop.fill") {
                            Task { await model.interrupt(sessionID) }
                        }
                        .labelStyle(.iconOnly)
                        .disabled(!model.isOnline)
                    }
                    // 日本語の変換の確定で送らないように、Return では送らずボタン（Mac は ⌘Return）で送る。
                    TextField(placeholder, text: $draft, axis: .vertical)
                        .lineLimit(1...5)
                        .textFieldStyle(.roundedBorder)
                        .font(.body.monospaced())
                    Button("送信", systemImage: "arrow.up.circle.fill", action: send)
                        .labelStyle(.iconOnly)
                        .font(.title)
                        .keyboardShortcut(.return, modifiers: .command)
                        .disabled(sending || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                .buttonStyle(.borderless)
                .padding(.horizontal, 12)
            }
        }
        .padding(.bottom, 8)
    }

    /// この会話の送り先。bot のセッションへは coordinator 経由で送る（ウェイクアップとセッション切り替えを処理する）。
    private var outboxTarget: OutboxTarget {
        model.coordinatorSessions[sessionID].map(OutboxTarget.coordinator) ?? .session(sessionID)
    }

    private func send() {
        let text = draft
        sending = true
        Task {
            // つながらなくても文は送り待ちに預かり、つながったら押した順に送る（#219③）。
            // 断られた文も理由と一緒に送り待ちに残るので、送る欄はどの場合も空にする。
            switch outboxTarget {
            case .coordinator(let coordinatorId):
                _ = await model.sendToCoordinator(coordinatorId, text: text)
            default:
                _ = await model.send(text, to: sessionID)
            }
            // 送信を待つ間に書き足した下書きは消さない。
            if draft == text { draft = "" }
            sending = false
        }
    }

    @ToolbarContentBuilder private var menu: some ToolbarContent {
        ToolbarItem(placement: .primaryAction) {
            Menu {
                if let work = boundWork {
                    Button("Issue を開く", systemImage: "doc.text") { shownWork = work }
                }
                if let session, case .external = session.ownership {
                    Button("読み込み直す", systemImage: "arrow.clockwise") {
                        Task { await model.loadConversation(sessionID) }
                    }
                    .disabled(!model.isOnline)
                }
                if let session, case .owned = session.ownership {
                    Button("中断", systemImage: "stop") {
                        Task { await model.interrupt(sessionID) }
                    }
                    .disabled(!model.isOnline)
                }
            } label: {
                Label("操作", systemImage: "ellipsis.circle")
            }
        }
    }
}

extension WorkRef: Identifiable {
    public var id: String { "\(project)/\(repo.owner)/\(repo.name)#\(issue)" }
}
