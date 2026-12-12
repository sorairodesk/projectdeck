import Foundation

/// bot 1つ分の一覧。`bot` が `nil` なら、どの bot の下でもないもの。
public struct OrcaGroup: Sendable, Equatable, Identifiable {
    public let bot: OrcaBot?
    public let chats: [OrcaAgent]
    public let workers: [OrcaAgent]
    /// bot の閉じたチャット。
    public let closed: [OrcaAgent]

    public var id: String { bot?.name ?? "" }
    public var title: String { bot?.name ?? "ほかのエージェント" }
}

public enum OrcaPresentation {
    public static func status(of agent: OrcaAgent, stale: Bool) -> StatusBadge {
        if !agent.open {
            return StatusBadge(label: "閉じた", symbol: "archivebox", tone: .dim, plate: .unknown)
        }
        if stale {
            return Presentation.unconfirmed
        }
        switch agent.state {
        case .working: return StatusBadge(label: "作業中", symbol: "rays", tone: .normal, plate: .working)
        case .blocked, .waiting:
            return StatusBadge(label: "対応待ち", symbol: "hand.raised", tone: .attention, plate: .waiting)
        // Orca の `done` はターンの終了で、作業の完了ではない。
        case .done: return StatusBadge(label: "待機中", symbol: "pause.circle", tone: .normal, plate: .resting)
        case .unknown: return Presentation.unconfirmed
        }
    }

    /// bot ごとのまとまり。bot の順は一覧の順、中の順はサービスが返した順。
    public static func groups(_ overview: OrcaOverview) -> [OrcaGroup] {
        let names = Set(overview.bots.map(\.name))
        func group(_ bot: OrcaBot?, _ agents: [OrcaAgent]) -> OrcaGroup {
            OrcaGroup(
                bot: bot,
                chats: agents.filter { $0.open && $0.role == .botChat },
                workers: agents.filter { $0.open && $0.role != .botChat },
                closed: agents.filter { !$0.open })
        }
        var groups = overview.bots.map { bot in
            group(bot, overview.agents.filter { $0.bot == bot.name })
        }
        let rest = overview.agents.filter { agent in
            guard let bot = agent.bot else { return true }
            return !names.contains(bot)
        }
        if !rest.isEmpty {
            groups.append(group(nil, rest))
        }
        return groups
    }

    public static func title(of agent: OrcaAgent) -> String {
        if !agent.title.isEmpty { return agent.title }
        return agent.workspace.name
    }

    /// 一覧の2行目に出す、場所と時刻。
    public static func detail(of agent: OrcaAgent, now: Date) -> String {
        var parts: [String] = []
        if agent.home {
            parts.append("Home Chat")
        }
        if let repo = agent.workspace.repo, agent.role != .botChat {
            parts.append(repo)
        }
        if agent.role != .botChat {
            parts.append(agent.workspace.name)
        }
        if let updated = agent.updated_at {
            parts.append(Presentation.relative(updated, now: now))
        }
        return parts.joined(separator: "・")
    }

    public static func toolState(_ state: OrcaToolState) -> String {
        switch state {
        case .running: return "実行中"
        case .completed: return "完了"
        case .failed: return "失敗"
        case .unknown: return "未確認"
        }
    }

    public static func mailType(_ type: String) -> String {
        switch type {
        case "status": return "状況"
        case "question": return "質問"
        case "handoff": return "依頼"
        case "worker_done": return "完了の報告"
        case "escalation": return "相談"
        default: return type
        }
    }
}
