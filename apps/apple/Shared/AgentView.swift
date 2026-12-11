import DeckKit
import SwiftUI

/// Agent ダッシュボード。
struct AgentView: View {
    @Environment(DeckModel.self) var model
    @Environment(OrcaModel.self) var orca: OrcaModel?

    var body: some View {
        List {
            if let state = model.state {
                ForEach(state.agentSections(offline: !model.isOnline)) { section in
                    Section {
                        ForEach(section.sessions, id: \.id) { session in
                            NavigationLink(value: AppRoute.session(session.id)) {
                                SessionRow(session: session, state: state)
                            }
                        }
                        .deckRow()
                    } header: {
                        ColumnHeading(section.title, count: section.sessions.count, tone: section.kind.plateTone)
                    }
                }
                Section {
                } footer: {
                    Text("5分以上観測がなければ「未確認」です。")
                }
            } else {
                Text(model.isOnline ? "セッションはありません" : "まだ取得していません")
                    .foregroundStyle(Theme.ink2)
                    .deckRow()
            }
        }
        .deckScreen()
        .navigationTitle("Agent")
        .refreshable { await model.refresh() }
        // Orca の窓への案内に使う。省データでは取りに行かない。
        .task {
            if !model.saver {
                await orca?.refreshOverview()
            }
        }
    }
}

extension SessionSection.Kind {
    /// 区切りの見出しの色。
    var plateTone: PlateTone {
        switch self {
        case .needsAction: return .waiting
        case .active: return .working
        case .outside: return .resting
        case .finished: return .finished
        case .others: return .unknown
        }
    }
}

struct SessionRow: View {
    let session: AgentSession
    let state: DeckState
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now

    var body: some View {
        let status = model.status(of: session, now: now)
        VStack(alignment: .leading, spacing: 3) {
            Text(title).fontWeight(.semibold)
            if let preview {
                Text(preview).font(.subheadline).foregroundStyle(Theme.ink2).lineLimit(1)
            }
            HStack(spacing: 8) {
                StatusBadgeView(badge: status.badge)
                if let last = status.last {
                    Text(last)
                }
                Text(detail).lineLimit(1)
            }
            .font(.caption)
            .foregroundStyle(Theme.ink2)
            if case .external = session.ownership {
                OrcaHint(cwd: session.cwd)
            }
        }
    }

    private var title: String {
        let name = state.title(of: session)
        guard let id = state.projectID(of: session.id), let project = state.project(id) else { return name }
        return "\(project.name)：\(name)"
    }

    private var preview: String? {
        state.openAttention(session: session.id).first.map(Presentation.attentionTitle)
            ?? session.last_message_preview
    }

    private var detail: String {
        var parts: [String] = []
        if case .work(let ref) = state.target(of: session.id) {
            parts.append(state.label(ref))
        }
        if session.role == .chat {
            parts.append("会話用")
        }
        if let m = session.model { parts.append(m) }
        if let e = session.effort { parts.append(e.rawValue) }
        if let observed = session.observed {
            if case .external = session.ownership {
                parts.append(Presentation.sourceLabel(observed.source))
            }
            parts.append(Presentation.relative(observed.at, now: now))
        }
        return parts.joined(separator: "・")
    }
}
