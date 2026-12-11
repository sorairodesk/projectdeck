import Foundation

/// Orca の窓の見本のデータ。すべて架空で、実在しない。
public enum OrcaSample {
    private static let chat = "00000000-0000-4000-8000-000000000101"
    private static let worker = "00000000-0000-4000-8000-000000000102"
    private static let closed = "00000000-0000-4000-8000-000000000103"

    public static func overview(now: Date) -> OrcaOverview {
        OrcaOverview(
            generated_at: now, fetched_at: now,
            bots: [OrcaBot(name: "garden-dot", specialty: "架空の bot", paused: false)],
            agents: [
                OrcaAgent(
                    id: chat, kind: .chat, role: .botChat, state: .working, open: true, home: true,
                    bot: "garden-dot", workspace: OrcaWorkspace(name: "garden-dot", path: "/sample/bots/garden-dot", repo: nil),
                    parent: nil, title: "観察ログの段取り", last_message_preview: "worker に並び順の修正を頼みました",
                    updated_at: now.addingTimeInterval(-60)),
                OrcaAgent(
                    id: worker, kind: .chat, role: .worker, state: .waiting, open: true, home: false,
                    bot: "garden-dot",
                    workspace: OrcaWorkspace(name: "sort-order", path: "/sample/worktrees/plant-log/sort-order", repo: "plant-log"),
                    parent: chat, title: "撮影日で並べ替え", last_message_preview: "どちらの順にしますか",
                    updated_at: now.addingTimeInterval(-240)),
                OrcaAgent(
                    id: closed, kind: .chat, role: .botChat, state: .unknown, open: false, home: false,
                    bot: "garden-dot", workspace: OrcaWorkspace(name: "garden-dot", path: "/sample/bots/garden-dot", repo: nil),
                    parent: nil, title: "先週の相談", last_message_preview: nil,
                    updated_at: now.addingTimeInterval(-6 * 86400)),
            ])
    }

    public static func conversation(_ id: OrcaSessionId, now: Date) -> OrcaConversation? {
        guard let agent = overview(now: now).agents.first(where: { $0.id == id }) else { return nil }
        return OrcaConversation(
            generated_at: now, fetched_at: now, agent: agent,
            entries: [
                .message(OrcaMessage(role: .user, text: "写真の一覧を撮影日で並べたい。", shortened: false)),
                .message(OrcaMessage(role: .assistant, text: "並び順の処理を確認します。", shortened: false)),
                .tool(OrcaTool(name: "Read", state: .completed)),
                .mail(
                    OrcaMail(
                        from: "撮影日で並べ替え", mail_type: "question", subject: "並び順",
                        text: "新しい順と古い順のどちらにしますか。", shortened: false)),
                .failure(OrcaFailure(text: "架空の失敗の表示です。")),
            ],
            limited: true)
    }

    public static func questions(now: Date) -> OrcaQuestionList {
        OrcaQuestionList(
            generated_at: now, fetched_at: now,
            questions: [
                OrcaQuestion(
                    item_number: 3, bot: "garden-dot", title: "写真の並び順", context: "一覧の既定の順を決めたいです。",
                    chat: chat,
                    decisions: [
                        OrcaDecision(
                            question: "既定はどちらにしますか。",
                            replies: [
                                OrcaReply(label: "新しい順", recommended: true),
                                OrcaReply(label: "古い順", recommended: false),
                            ])
                    ],
                    updated_at: now.addingTimeInterval(-600))
            ])
    }

    /// `SampleTransport` が `/v2/orca/…` に返す本文。知らないパスは `nil`。
    static func response(parts: [String], now: Date) throws -> Data? {
        let encoder = DeckJSON.encoder()
        switch parts.dropFirst(2).first {
        case "overview": return try encoder.encode(overview(now: now))
        case "questions": return try encoder.encode(questions(now: now))
        case "agents" where parts.count == 5:
            return try conversation(parts[3], now: now).map { try encoder.encode($0) }
        default: return nil
        }
    }
}
