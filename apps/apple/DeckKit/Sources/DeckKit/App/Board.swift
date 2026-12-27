import Foundation

/// 状態から、画面の一覧を組み立てる。
extension DeckState {
    public func project(_ id: ProjectId) -> ProjectSummary? {
        projects.first { $0.id == id }
    }

    public func session(_ id: SessionId) -> AgentSession? {
        sessions.first { $0.id == id }
    }

    public func work(_ ref: WorkRef) -> WorkSummary? {
        works.first { $0.work == ref }
    }

    /// セッションが紐づく作業（なければ企画）。作業の紐づけを先に見る。
    public func target(of session: SessionId) -> BindingTarget? {
        let targets = bindings.filter { $0.session == session }.map(\.target)
        return targets.first {
            if case .work = $0 { return true }
            return false
        } ?? targets.first
    }

    public func projectID(of session: SessionId) -> ProjectId? {
        switch target(of: session) {
        case .project(let id): return id
        case .work(let ref): return ref.project
        case .track(let id): return track(id)?.project
        case nil: return nil
        }
    }

    public func track(_ id: TrackId) -> Track? {
        tracks.first { $0.track.id == id }?.track
    }

    /// 「在庫帳 #31」の形の作業の呼び名。
    public func label(_ ref: WorkRef) -> String {
        "\(project(ref.project)?.name ?? ref.project) #\(ref.issue)"
    }

    /// セッションの紐づけ先の呼び名。
    public func contextLabel(of session: SessionId) -> String? {
        switch target(of: session) {
        case .project(let id): return project(id)?.name ?? id
        case .work(let ref): return label(ref)
        case .track(let id): return track(id)?.title ?? id
        case nil: return nil
        }
    }

    public func title(of session: AgentSession) -> String {
        if let name = session.name, !name.isEmpty {
            return name
        }
        if case .external = session.ownership {
            return "\(session.host) の端末"
        }
        return "名前のないセッション"
    }

    public func openAttention(session: SessionId) -> [AttentionItem] {
        // 会話を止めている確認が、保留の確認（#841）の陰に隠れないようにする。
        attention.filter { $0.session == session }.sorted { a, b in
            let held = (Presentation.isHeldPermission(a.id), Presentation.isHeldPermission(b.id))
            return held.0 == held.1 ? a.created_at < b.created_at : !held.0
        }
    }

    public func openAttention(project: ProjectId) -> [AttentionItem] {
        attention.filter { item in
            item.work?.project == project || item.session.flatMap { projectID(of: $0) } == project
        }
    }

    public func openAttention(work: WorkRef) -> [AttentionItem] {
        attention.filter { item in
            item.work == work || (item.session.map { sessions(work: work).map(\.id).contains($0) } ?? false)
        }
    }

    public func sessions(work: WorkRef) -> [AgentSession] {
        let ids = Set(bindings.filter { $0.target == .work(work) }.map(\.session))
        return sessions.filter { ids.contains($0.id) }
    }

    /// 企画そのものに紐づくセッション（企画の会話）。
    public func sessions(projectOnly id: ProjectId) -> [AgentSession] {
        let ids = Set(bindings.filter { $0.target == .project(id) }.map(\.session))
        return sessions.filter { ids.contains($0.id) }
    }

    public var activeProjects: [ProjectSummary] {
        projects.filter { $0.active }.sorted(by: Self.byPriority)
    }

    public var inactiveProjects: [ProjectSummary] {
        projects.filter { !$0.active }.sorted(by: Self.byPriority)
    }

    /// 作業のカードに出す、提案したエージェントの名前（Muse など、#464）。つないだ看板のカードの
    /// `display.proposed_by` をそのまま使う（Web の看板と同じ札）。なければ `nil`。
    public func proposedBy(_ work: WorkSummary) -> String? {
        guard let name = trackCard(for: work.work)?.display?.proposed_by, !name.isEmpty else { return nil }
        return name
    }

    public func projects(in column: Column) -> [ProjectSummary] {
        projects.filter { $0.column == column }.sorted(by: Self.byPriority)
    }

    public func works(of project: ProjectId, in column: Column) -> [WorkSummary] {
        works.filter { $0.work.project == project && $0.column == column }.sorted {
            (Self.rank($0.priority), $0.work.issue) < (Self.rank($1.priority), $1.work.issue)
        }
    }

    private static func rank(_ priority: Priority?) -> Int {
        switch priority {
        case .p0: return 0
        case .p1: return 1
        case .p2: return 2
        case .p3: return 3
        case .p4: return 4
        case nil: return 5
        }
    }

    private static func byPriority(_ a: ProjectSummary, _ b: ProjectSummary) -> Bool {
        (rank(a.priority), a.name) < (rank(b.priority), b.name)
    }
}

/// Agent の画面の1つの区切り。
public struct SessionSection: Identifiable, Sendable, Equatable {
    public enum Kind: Sendable, Equatable {
        case needsAction
        case active
        case outside
        case finished
        /// オフラインや古い表示で、動いているか分からないもの。
        case others
    }

    public let kind: Kind
    public let sessions: [AgentSession]
    public var id: String { title }

    public var title: String {
        switch kind {
        case .needsAction: return "対応が必要"
        case .active: return "動いている"
        case .outside: return "Deck の外で開いたもの（読むだけ）"
        case .finished: return "終了"
        case .others: return "そのほか"
        }
    }
}

extension DeckState {
    /// Agent の画面の区切り。dot のセッションは右上の入口に分けるので入れない。
    /// Deck の外のセッションは、最後の観測が7日より前のものを出さない（サービスは一覧から消さないため）。
    public func agentSections(offline: Bool) -> [SessionSection] {
        var grouped: [SessionSection.Kind: [AgentSession]] = [:]
        // 保留の確認（#841）では、会話は止まらない。
        let waiting = Set(attention.filter { !Presentation.isHeldPermission($0.id) }.compactMap(\.session))
        let oldest = confirmedAt.addingTimeInterval(-7 * 24 * 60 * 60)
        for session in sessions where session.role != .coordinator {
            if case .external = session.ownership, !waiting.contains(session.id),
                let observed = session.observed, observed.at < oldest
            {
                continue
            }
            let kind: SessionSection.Kind
            if waiting.contains(session.id) {
                kind = .needsAction
            } else if offline {
                kind = .others
            } else if case .external = session.ownership {
                kind = .outside
            } else if session.state == .done {
                kind = .finished
            } else if session.state == .failed || session.state == .waitingInput
                || session.state == .waitingPermission
            {
                kind = .needsAction
            } else {
                kind = .active
            }
            grouped[kind, default: []].append(session)
        }
        let order: [SessionSection.Kind] = [.needsAction, .active, .others, .outside, .finished]
        return order.compactMap { kind in
            guard let list = grouped[kind] else { return nil }
            let sorted = list.sorted {
                ($0.observed?.at ?? .distantPast) > ($1.observed?.at ?? .distantPast)
            }
            return SessionSection(kind: kind, sessions: sorted)
        }
    }
}

/// Mac の左の列の1企画分。
public struct SidebarGroup: Identifiable, Sendable, Equatable {
    public let projectID: ProjectId?
    public let title: String
    public let sessions: [AgentSession]
    public var id: String { projectID ?? "" }
}

extension DeckState {
    public func sidebarGroups() -> [SidebarGroup] {
        let listed = sessions.filter { $0.role != .coordinator }
        var groups: [SidebarGroup] = projects.sorted(by: Self.byPriority).compactMap { project in
            let own = listed.filter { projectID(of: $0.id) == project.id }
            return own.isEmpty ? nil : SidebarGroup(projectID: project.id, title: project.name, sessions: own)
        }
        let known = Set(projects.map(\.id))
        let rest = listed.filter { session in
            projectID(of: session.id).map { !known.contains($0) } ?? true
        }
        if !rest.isEmpty {
            groups.append(SidebarGroup(projectID: nil, title: "紐づけなし", sessions: rest))
        }
        return groups
    }
}
