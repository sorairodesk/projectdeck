import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// 見本のデータ。すべて架空で、実在しない。サービスがなくても画面を確かめるために使う。
public enum Sample {
    public static func snapshot(now: Date) -> StateSnapshot {
        StateSnapshot(
            rev: 1, generated_at: now,
            projects: [
                project("plant-log", "植物観察ログ", .p1, "plant-log", now.ago(360)),
                project("inventory", "棚の在庫帳", .p1, "shelf-inventory", now.ago(120)),
                project("bike", "自転車の整備記録", .p2, "bike-notes", now.ago(3600)),
            ],
            works: [
                work("plant-log", 14, "記録に写真を複数枚付ける", .inProgress, .p1, nil),
                work("plant-log", 17, "撮影日で並べ替える", .inProgress, .p2, pr(19, .draft)),
                work("plant-log", 12, "水やりの記録を足す", .todo, .p2, nil),
                work("inventory", 31, "CSV の取り込み", .inProgress, .p1, nil),
                work("inventory", 28, "品目の検索", .done, .p2, pr(29, .merged)),
                work("bike", 8, "走行距離の集計", .inProgress, .p2, nil),
                work("bike", 6, "整備の予定を表示する", .preview, .p2, pr(22, .open)),
                reviewedIdea(now: now),
                work("plant-log", 23, "鉢の置き場所を地図にする", .idea, .p3, nil),
            ],
            sessions: [
                session("s-csv", "CSV 取り込み", .work, .waitingPermission, now.ago(120), "Bash の実行を許可しますか"),
                session("s-photo", "写真の保存先", .work, .waitingInput, now.ago(240), "保存先を2案から選んでください"),
                session("s-sort", "撮影日で並べ替え", .work, .working, now.ago(40), "一覧の並び順を直しています"),
                session("s-distance", "走行距離の集計", .work, .working, now.ago(20), "tests/summary.rs を直して再実行しています"),
                session("s-chat", "観察ログの相談", .chat, .idle, now.ago(240), "並び順は撮影日を基準にする案がよさそうです"),
                external("s-terminal", nil, .working, now.ago(1080), .agentsCli, "最後の観測では作業中"),
                external("s-ci", "CI の調査", .failed, now.ago(120), .hook, "cargo test が2件失敗して終了しました"),
            ],
            bindings: [
                bind("s-csv", "inventory", 31), bind("s-photo", "plant-log", 14), bind("s-sort", "plant-log", 17),
                bind("s-distance", "bike", 8), bind("s-ci", "bike", 8),
                WorkBinding(target: .project("plant-log"), session: "s-chat"),
            ],
            attention: attention(now: now),
            sources: [
                SourceStatus(source: .gitHub, state: .ok, last_success_at: now.ago(180), message: nil, held_writes: nil),
                SourceStatus(source: .claudeCode, state: .ok, last_success_at: now, message: nil, held_writes: nil),
            ],
            agent_settings: nil, dot_approvals: nil, tracks: tracks(now: now), idea_issue_settings: nil,
            merge_queue: mergeQueue(now: now), pr_reviews: nil, said: nil)
    }

    /// 看板のカード。キューに入れられる PR を持つものと、Muse が提案したもの（#464）を置く。
    /// 見本の費用の台帳（直近7日）。最初の Track に $3.42、Deck 全体で $12.80。
    public static func costLedger(tracks: [TrackCard], now: Date) -> CostLedger {
        func tally(_ micro: Int64, turns: UInt32, sessions: UInt32) -> CostTally {
            CostTally(
                cost_micro_usd: micro, input_tokens: micro / 4, output_tokens: micro / 40,
                cache_read_tokens: micro * 2, turns: turns, sessions: sessions)
        }
        let rows = tracks.prefix(1).map { card in
            CostLedgerRow(
                kind: .track, label: card.track.title, project: card.track.project, track: card.track.id,
                role: nil, model: nil, tally: tally(3_420_000, turns: 6, sessions: 2))
        }
        return CostLedger(
            generated_at: now, since: now.addingTimeInterval(-7 * 86_400), until: now,
            total: tally(12_800_000, turns: 21, sessions: 5), by_project: [], by_track: rows, by_executor: [])
    }

    public static func tracks(now: Date) -> [TrackCard] {
        let repo = RepoRef(owner: "sample", name: "bike-notes")
        let track = Track(
            id: "t-bike-6", project: "bike", title: "整備の予定を表示する", column: .preview, priority: .p2, tags: nil,
            links: [
                TrackLink(item: .issue(GitHubItem(repo: repo, number: 6)), origin: .auto),
                TrackLink(item: .pr(GitHubItem(repo: repo, number: 22)), origin: .auto),
            ],
            created_at: now.ago(86400), updated_at: now.ago(3600), archived_at: nil, after: nil, auto_start: nil, lanes: nil, model: nil)
        let badge = CardBadge(label: "止まっている", tone: .idle)
        let display = CardDisplay(
            tags: [], issue: nil, issues: nil, pr: nil, agent: badge, stale_agent: badge, queue: nil,
            enqueue: GitHubItem(repo: repo, number: 22), order: nil, planned_lanes: nil, lane_overlaps: nil, proposed_by: nil, idea: nil, run: nil)
        return [
            TrackCard(
                track: track, activity: nil, freshness: .unobserved, observed_at: nil, moved_at: nil, done_at: nil, running_since: nil, slow_at: nil, open_attention: 0,
                pr: pr(22, .open), sort_key: "0", display: display, lane_lock: nil, sessions: nil),
            museProposal(now: now),
            ideaCard("t-plant-21", 21, "鉢ごとの日当たりを記録する", CardIdea(recommend: .adopt, held_until: nil, confidence: nil, vetted: nil), now: now),
            ideaCard(
                "t-plant-23", 23, "鉢の置き場所を地図にする", CardIdea(recommend: .hold, held_until: now.addingTimeInterval(5 * 86400), confidence: nil, vetted: nil),
                now: now),
        ]
    }

    /// AI の精査が付いた Idea の作業（#480）。作業の画面に精査の本文が出る。
    private static func reviewedIdea(now: Date) -> WorkSummary {
        let review = IdeaReview(
            recommend: .adopt,
            text_markdown: "- 良い点：水やりの記録と合わせると、枯れた理由が追いやすい\n- 手間：小さい（入力欄を1つ足す）",
            by: "muse", at: now.ago(86400), url: "https://example.com/issues/21#issuecomment-1", confidence: nil)
        return WorkSummary(
            work: ref("plant-log", 21), title: "鉢ごとの日当たりを記録する", column: .idea, priority: .p3, tags: nil,
            pr: nil, updated_at: nil, outside_author: nil, triage: IdeaTriage(review: review, hold: nil))
    }

    /// Idea の列の Track（#480）。精査の勧めと、続いている保留の期限をカードに出す。
    private static func ideaCard(
        _ id: String, _ issue: UInt32, _ title: String, _ idea: CardIdea, now: Date
    ) -> TrackCard {
        let repo = RepoRef(owner: "sample", name: "plant-log")
        let track = Track(
            id: id, project: "plant-log", title: title, column: .idea, priority: .p3, tags: nil,
            links: [TrackLink(item: .issue(GitHubItem(repo: repo, number: issue)), origin: .auto)],
            created_at: now.ago(259200), updated_at: now.ago(86400), archived_at: nil, after: nil, auto_start: nil,
            lanes: nil, model: nil)
        let badge = CardBadge(label: "まだ始めていない", tone: .idle)
        let display = CardDisplay(
            tags: [], issue: nil, issues: nil, pr: nil, agent: badge, stale_agent: badge, queue: nil,
            enqueue: nil, order: nil, planned_lanes: nil, lane_overlaps: nil, proposed_by: nil, idea: idea, run: nil)
        return TrackCard(
            track: track, activity: nil, freshness: .unobserved, observed_at: nil, moved_at: nil, done_at: nil, running_since: nil, slow_at: nil, open_attention: 0,
            pr: nil, sort_key: "2\(issue)", display: display, lane_lock: nil, sessions: nil)
    }

    /// Muse が提案した Track（#464）。看板の作業のカードに「Muse」の札が出る。
    private static func museProposal(now: Date) -> TrackCard {
        let repo = RepoRef(owner: "sample", name: "plant-log")
        let track = Track(
            id: "t-plant-12", project: "plant-log", title: "水やりの記録を足す", column: .todo, priority: .p2, tags: nil,
            links: [TrackLink(item: .issue(GitHubItem(repo: repo, number: 12)), origin: .auto)],
            created_at: now.ago(172800), updated_at: now.ago(7200), archived_at: nil, after: nil, auto_start: nil, lanes: nil,
            model: nil)
        let badge = CardBadge(label: "まだ始めていない", tone: .idle)
        let display = CardDisplay(
            tags: [], issue: nil, issues: nil, pr: nil, agent: badge, stale_agent: badge, queue: nil,
            enqueue: nil, order: nil, planned_lanes: nil, lane_overlaps: nil, proposed_by: "Muse", idea: nil, run: nil)
        return TrackCard(
            track: track, activity: nil, freshness: .unobserved, observed_at: nil, moved_at: nil, done_at: nil, running_since: nil, slow_at: nil, open_attention: 0,
            pr: nil, sort_key: "1", display: display, lane_lock: nil, sessions: nil)
    }

    /// マージキュー。待っている件、merge したあとの件、止まった件を1つの企画に置く。
    public static func mergeQueue(now: Date) -> [MergeQueueEntry] {
        [
            queued("q-33", 33, "品目を棚ごとに並べる", .waiting, 0, now.ago(900), nil, nil),
            queued("q-35", 35, "CSV の列名を直す", .waiting, 1, now.ago(300), "c35-old", "develop を取り込んでいます"),
            queued("q-29", 29, "品目の検索", .merged, 0, now.ago(600), nil, "develop の CI を待っています"),
            queued("q-30", 30, "在庫の単位を選べるようにする", .failed, 2, now.ago(1800), nil, "CI が失敗しました（cargo test）"),
        ]
    }

    private static func queued(
        _ id: String, _ number: UInt32, _ title: String, _ state: MergeQueueState, _ position: UInt32,
        _ updated: Date, _ updatingFrom: String?, _ message: String?
    ) -> MergeQueueEntry {
        MergeQueueEntry(
            id: id, project: "inventory",
            pr: GitHubItem(repo: RepoRef(owner: "sample", name: "shelf-inventory"), number: number),
            title: title, url: "https://example.com/pull/\(number)", base: "develop", head_sha: "sample-\(number)",
            state: state, position: position, enqueued_at: updated.addingTimeInterval(-600), updated_at: updated,
            requested_by: nil, updating_from: updatingFrom, merge_sha: state == .merged ? "sample-merge" : nil,
            message: message)
    }

    public static func attention(now: Date) -> [AttentionItem] {
        [
            AttentionItem(
                id: "a-permission", kind: .permission, status: .open, ask: "次のコマンドを実行してよいですか。",
                options: nil, multi_select: nil, recommended: nil, work: ref("inventory", 31), session: "s-csv",
                permission: PermissionRequest(
                    request_id: "req-1", tool_name: "Bash", tool_use_id: "toolu-3", block_id: "toolu-3",
                    input_preview: "{\"command\":\"cargo run -p inventory -- import ~/samples/stock.csv --apply\"}",
                    truncation: nil, blocked_path: "~/samples/stock.csv", cwd: nil, approval: nil),
                answer: nil, created_at: now.ago(120), resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil,
                reversal: ReversalPlan(
                    reversibility: .irreversible, how: "取り込んだ行は自動では消えない。おかしければ在庫の表を手で直す", until: nil),
                suggestion: nil, display: nil),
            AttentionItem(
                id: "a-photo", kind: .decision, status: .open, ask: "写真の保存先はどちらにしますか。",
                options: ["データのフォルダに置く", "SQLite に埋め込む"], multi_select: nil, recommended: 0,
                work: ref("plant-log", 14), session: "s-photo", permission: nil, answer: nil,
                created_at: now.ago(360), resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil,
                reversal: ReversalPlan(
                    reversibility: .windowed, how: "設定で保存先を戻し、移した写真を元のフォルダに戻す",
                    until: now.addingTimeInterval(3 * 86_400)),
                suggestion: nil, display: nil),
            AttentionItem(
                id: "a-review", kind: .reviewRequest, status: .open, ask: "PR #22 の画面を確認してください",
                options: nil, multi_select: nil, recommended: nil, work: ref("bike", 6), session: nil,
                permission: nil, answer: nil, created_at: now.ago(3600), resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: nil, display: nil),
            // 別のセッションが同じことを聞いている（#711）。選択肢の並びが違っても、同じ答えを送れる。
            AttentionItem(
                id: "a-photo-again", kind: .decision, status: .open, ask: "写真の保存先は、どちらにしますか？",
                options: ["SQLite に埋め込む", "データのフォルダに置く"], multi_select: nil, recommended: nil,
                work: ref("plant-log", 14), session: nil, permission: nil, answer: nil,
                created_at: now.ago(300), resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil,
                reversal: nil, suggestion: nil, display: nil),
            // 戻し方のない戻せない判断（#668）。選択肢は押せず、取り下げて聞き直す。
            AttentionItem(
                id: "a-announce", kind: .decision, status: .open, ask: "利用者に料金の改定のお知らせを送りますか。",
                options: ["今日送る", "来週送る"], multi_select: nil, recommended: 0, work: ref("bike", 6),
                session: nil, permission: nil, answer: nil, created_at: now.ago(7200), resolved_at: nil,
                deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil,
                reversal: ReversalPlan(reversibility: .irreversible, how: nil, until: nil),
                suggestion: nil, display: nil),
        ]
    }

    /// 閉じた判断待ち。開いている写真の保存先の問いに似た、前の答えを1つ持つ（#711 の食い違いの注意）。
    public static func resolvedAttention(now: Date) -> [AttentionItem] {
        [
            AttentionItem(
                id: "a-photo-earlier", kind: .decision, status: .answered, ask: "写真の保存先はどこにしますか。",
                options: ["データのフォルダに置く", "SQLite に埋め込む"], multi_select: nil, recommended: nil,
                work: ref("plant-log", 12), session: nil, permission: nil,
                answer: .choice(ChoiceAnswer(indexes: [1], edits: nil, reason: nil)), created_at: now.ago(10_800),
                resolved_at: now.ago(7200), deadline: nil, on_timeout: nil, premise: nil, replaces: nil,
                resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: nil, display: nil)
        ]
    }

    public static func messages(_ session: SessionId, now: Date) -> [ConversationMessage] {
        let blocks: [(MessageRole, [ContentBlock])]
        switch session {
        case "s-csv":
            blocks = [
                (.user, [.text(TextBlock(text: "取り込みで文字化けする行を直して、手元の CSV で確かめて。"))]),
                (
                    .assistant,
                    [
                        .omitted(OmittedBlock(reason: .thinking, block_id: nil)),
                        .text(TextBlock(text: "文字コードの判定が先頭の行だけを見ていました。ファイル全体で判定するように直します。")),
                        tool("toolu-1", "Edit", "src/import/encoding.rs"),
                        tool("toolu-2", "Bash", "cargo test -p inventory"),
                    ]
                ),
                (.user, [result("toolu-1", "成功", false), result("toolu-2", "18 件成功", false)]),
                (
                    .assistant,
                    [
                        .text(TextBlock(text: "テストは通りました。実データに近いファイルで取り込みを確かめます。")),
                        tool("toolu-3", "Bash", "cargo run -p inventory -- import ~/samples/stock.csv --apply"),
                    ]
                ),
            ]
        case "s-photo":
            blocks = [
                (.user, [.text(TextBlock(text: "写真を1件の記録に複数枚付けられるようにしたい。"))]),
                (.assistant, [.text(TextBlock(text: "記録と写真を別の表に分けます。先に、写真の本体をどこに置くかを決めさせてください。"))]),
            ]
        case "s-terminal":
            blocks = [
                (.user, [.text(TextBlock(text: "依存の更新で壊れた箇所を洗い出して。"))]),
                (
                    .assistant,
                    [
                        .text(TextBlock(text: "影響があるのは2つの crate です。順に直します。")),
                        tool("toolu-9", "Bash", "cargo build --workspace"),
                    ]
                ),
                (.user, [result("toolu-9", "失敗（終了コード 101）", true)]),
            ]
        default:
            blocks = [(.assistant, [.text(TextBlock(text: "見本の会話です。"))])]
        }
        return blocks.enumerated().map { index, entry in
            ConversationMessage(
                session: session, seq: UInt32(index + 1), role: entry.0, blocks: entry.1,
                at: now.ago(Double(600 - index * 60)), turn_id: nil, uuid: nil, parent_uuid: nil,
                parent_tool_use_id: nil, attachments: nil)
        }
    }

    public static func timeline(now: Date) -> [TimelineEntry] {
        let lines: [(TimeInterval, TimelineKind, String)] = [
            (120, .attentionOpened, "在庫帳 #31 で権限の確認が出ました"),
            (360, .attentionOpened, "観察ログ #14 で判断待ちが出ました"),
            (1140, .sessionStarted, "整備記録 #8 のセッションを始めました"),
            (1860, .prOpened, "観察ログ #17 の Draft PR #19 ができました"),
            (3600, .columnChanged, "整備記録 #6 が Preview に移りました"),
            (5880, .prMerged, "在庫帳 #28 の PR #29 がマージされました"),
        ]
        return lines.enumerated().map { index, line in
            TimelineEntry(
                rev: Rev(100 - index), at: now.ago(line.0), kind: line.1, summary: line.2, work: nil, session: nil)
        }
    }

    public static func workDetail(_ summary: WorkSummary, now: Date) -> WorkDetail {
        WorkDetail(
            summary: summary, body_markdown: "## 目的\n\n\(summary.title)。\n\nこの本文は見本です。",
            pr: summary.pr.map { PrDetail(pr: $0, title: summary.title, body_markdown: "見本の PR です。", files: []) },
            fetched_at: now)
    }

    private static func ref(_ project: String, _ issue: IssueNumber) -> WorkRef {
        let name = ["plant-log": "plant-log", "inventory": "shelf-inventory", "bike": "bike-notes"][project] ?? project
        return WorkRef(project: project, repo: RepoRef(owner: "sample", name: name), issue: issue)
    }

    private static func project(
        _ id: String, _ name: String, _ priority: Priority, _ repo: String, _ updated: Date
    ) -> ProjectSummary {
        ProjectSummary(
            id: id, name: name, column: .inProgress, active: true, icon_version: nil, priority: priority, tags: nil,
            kinds: nil, tone: nil, hue: nil, repos: [RepoRef(owner: "sample", name: repo)], updated_at: updated)
    }

    private static func work(
        _ project: String, _ issue: IssueNumber, _ title: String, _ column: Column, _ priority: Priority, _ pr: PrRef?
    ) -> WorkSummary {
        WorkSummary(
            work: ref(project, issue), title: title, column: column, priority: priority, tags: nil, pr: pr,
            updated_at: nil, outside_author: nil, triage: nil)
    }

    private static func pr(_ number: UInt32, _ state: PrState) -> PrRef {
        PrRef(number: number, url: "https://example.com/pull/\(number)", state: state, head_sha: nil, ci: nil, ci_note: nil, origin: nil)
    }

    private static func session(
        _ id: String, _ name: String, _ role: SessionRole, _ state: SessionState, _ observed: Date, _ preview: String
    ) -> AgentSession {
        AgentSession(
            id: id, provider: .claudeCode, role: role, ownership: .owned(OwnedProcess(pid: 1)), state: state,
            observed: SessionObservation(at: observed, source: .streamJson), freshness: .fresh,
            host: "thinkpad-server", cwd: "~/worktrees/sample", name: name, model: "opus", effort: nil, permission_mode: nil,
            cli_version: nil, parent: nil, usage: nil, context_tokens: 62000, last_message_preview: preview,
            started_at: nil, restart_handling: nil, paused_for_update: nil)
    }

    private static func external(
        _ id: String, _ name: String?, _ state: SessionState, _ observed: Date, _ source: ObservationSource,
        _ preview: String
    ) -> AgentSession {
        AgentSession(
            id: id, provider: .claudeCode, role: nil, ownership: .external(ExternalSession(source: .agentsCli)),
            state: state, observed: SessionObservation(at: observed, source: source),
            freshness: id == "s-terminal" ? .stale : .fresh, host: "thinkpad-server", cwd: nil, name: name,
            model: nil, effort: nil, permission_mode: nil, cli_version: nil, parent: nil, usage: nil, context_tokens: nil,
            last_message_preview: preview, started_at: nil, restart_handling: nil, paused_for_update: nil)
    }

    private static func bind(_ session: SessionId, _ project: String, _ issue: IssueNumber) -> WorkBinding {
        WorkBinding(target: .work(ref(project, issue)), session: session)
    }

    private static func tool(_ id: String, _ name: String, _ input: String) -> ContentBlock {
        .toolUse(
            ToolUseBlock(block_id: "blk-\(id)", tool_use_id: id, name: name, input_preview: input, truncation: nil))
    }

    private static func result(_ id: String, _ preview: String, _ isError: Bool) -> ContentBlock {
        .toolResult(
            ToolResultBlock(
                block_id: "blk-\(id)-result", tool_use_id: id, is_error: isError, preview: preview, truncation: nil))
    }
}

extension Date {
    fileprivate func ago(_ seconds: TimeInterval) -> Date {
        addingTimeInterval(-seconds)
    }
}

/// 見本のデータを返す、通信しない `DeckTransport`。判断待ちへの回答だけが反映される。
public final class SampleTransport: DeckTransport, @unchecked Sendable {
    private let lock = NSLock()
    private var snapshot: StateSnapshot

    public init(now: Date = Date()) {
        snapshot = Sample.snapshot(now: now)
    }

    public static func client() -> DeckAPIClient {
        DeckAPIClient(baseURL: URL(string: "http://sample.invalid")!, transport: SampleTransport())
    }

    public func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let (status, body) = try respond(to: request)
        let response = HTTPURLResponse(
            url: request.url!, statusCode: status, httpVersion: "HTTP/1.1",
            headerFields: ["Content-Type": "application/json"])!
        return (body, response)
    }

    public func stream(_ request: URLRequest) -> StreamConnection {
        let response = HTTPURLResponse(
            url: request.url!, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: [:])!
        let (parts, continuation) = AsyncThrowingStream<StreamPart, Error>.makeStream()
        continuation.yield(.response(response))
        // 出来事は起きない。取り消されるまで開いたままにする。
        continuation.yield(.data(Data(": keep-alive\n\n".utf8)))
        return StreamConnection(parts: parts, cancel: { continuation.finish() })
    }

    private func respond(to request: URLRequest) throws -> (Int, Data) {
        lock.lock()
        defer { lock.unlock() }
        let now = Date()
        let parts = (request.url?.path ?? "").split(separator: "/").map(String.init)
        let encoder = DeckJSON.encoder()
        let isGet = request.httpMethod == "GET"

        if isGet, parts == ["v2", "state"] {
            if request.value(forHTTPHeaderField: "If-None-Match") == "\"\(snapshot.rev)\"" {
                return (304, Data())
            }
            return (200, try encoder.encode(snapshot))
        }
        if isGet, parts == ["v2", "devices"] {
            let devices = [
                Device(id: "macbook", name: "MacBook", kind: .mac, runs_sessions: true, available: false, changed_at: nil, off_at: nil, mounts: []),
                Device(id: "iphone", name: "iPhone", kind: .phone, runs_sessions: false, available: true, changed_at: now, off_at: now.addingTimeInterval(3 * 24 * 60 * 60), mounts: []),
            ]
            return (200, try encoder.encode(DeviceList(
                generated_at: now, devices: devices, work_host: nil, go_ahead: true,
                project_hosts: [], service_host: "kawasetsu", service_mounts: [])))
        }
        // 「モデルと推論」の画面の役割の既定と選択肢。見本では選んでも保存できない（403 の断りが出て、元の値に戻る）。
        if isGet, parts == ["v2", "agent-defaults"] {
            let efforts: [Effort] = [.low, .medium, .high, .xhigh, .max]
            return (200, try encoder.encode(AgentDefaults(
                chat: RoleDefault(model: "sonnet", effort: nil), work: RoleDefault(model: "sonnet", effort: nil),
                coordinator: RoleDefault(model: "opus", effort: .high),
                models: ["fable", "opus", "sonnet", "haiku"].map { ModelChoice(model: $0, efforts: efforts) },
                efforts: efforts)))
        }
        // 企画の画面を開くと読む。見本には進み具合もスレッドもないので空で返す（403 だと開くたびに「失敗しました」が出る）。
        if isGet, parts.count == 4, parts[1] == "projects", parts[3] == "progress" {
            return (200, try encoder.encode(ProgressPage(generated_at: now, project: parts[2], items: [])))
        }
        if isGet, parts.count == 4, parts[1] == "projects", parts[3] == "threads" {
            return (200, try encoder.encode(ThreadListPage(project: parts[2], threads: [])))
        }
        // 作業の詳細の「費用（直近7日）」。見本では最初の Track だけが動いたことにする。
        if isGet, parts == ["v2", "cost-ledger"] {
            return (200, try encoder.encode(Sample.costLedger(tracks: snapshot.tracks ?? [], now: now)))
        }
        if isGet, parts == ["v2", "attention", "resolved"] {
            return (200, try encoder.encode(ResolvedAttentionList(items: Sample.resolvedAttention(now: now))))
        }
        if isGet, parts == ["v2", "timeline"] {
            return (200, try encoder.encode(TimelinePage(entries: Sample.timeline(now: now), has_more: false)))
        }
        if isGet, parts.count == 4, parts[1] == "sessions", parts[3] == "messages" {
            let page = MessagePage(
                session: parts[2], messages: Sample.messages(parts[2], now: now), has_more: false)
            return (200, try encoder.encode(page))
        }
        if isGet, parts.count == 7, parts[1] == "projects",
            let summary = snapshot.works.first(where: {
                $0.work.project == parts[2] && String($0.work.issue) == parts[6]
            })
        {
            return (200, try encoder.encode(Sample.workDetail(summary, now: now)))
        }
        if !isGet, parts.count == 4, parts[1] == "attention", parts[3] == "answer",
            let item = snapshot.attention.first(where: { $0.id == parts[2] }), let body = request.httpBody
        {
            let answer = try DeckJSON.decoder().decode(AnswerRequest.self, from: body).answer
            // サービスと同じく、戻し方のない戻せない判断を選んで進めることは断る（#668）。
            if case .choice = answer, RollbackGate.refusesChoice(item) {
                let error = ApiError(
                    kind: .invalid, message: "戻し方のない戻せない判断なので、選んで進めることはできない",
                    hint: .rollbackNeeded, approval_kind: nil)
                return (400, try encoder.encode(error))
            }
            return (200, try encoder.encode(resolve(item, with: answer, now: now)))
        }
        if !isGet, let entry = try mergeQueueWrite(parts: parts, body: request.httpBody, now: now) {
            return (200, try encoder.encode(entry))
        }
        let error = ApiError(kind: .forbidden, message: "見本のデータではできない操作です", hint: nil, approval_kind: nil)
        return (403, try encoder.encode(error))
    }

    /// マージキューへの書き込み（入れる・外す・並びを変える）を見本の状態に当てる。当てはまらなければ `nil`。
    private func mergeQueueWrite(parts: [String], body: Data?, now: Date) throws -> MergeQueueEntry? {
        var queue = snapshot.merge_queue ?? []
        let changed: MergeQueueEntry
        if parts == ["v2", "merge-queue"], let body {
            let request = try DeckJSON.decoder().decode(EnqueuePrRequest.self, from: body)
            let last = queue.filter { $0.state == .waiting && $0.pr.repo == request.pr.repo }.map(\.position).max()
            changed = MergeQueueEntry(
                id: "q-\(request.idempotency_key)", project: request.project, pr: request.pr,
                title: snapshot.works.first { $0.pr?.number == request.pr.number }?.title ?? "見本の PR",
                url: "https://example.com/pull/\(request.pr.number)", base: "develop", head_sha: "sample",
                state: .waiting, position: last.map { $0 + 1 } ?? 0, enqueued_at: now, updated_at: now,
                requested_by: nil, updating_from: nil, merge_sha: nil, message: nil)
            queue.append(changed)
        } else if parts.count == 4, parts[1] == "merge-queue",
            let i = queue.firstIndex(where: { $0.id == parts[2] && $0.state == .waiting })
        {
            let entry = queue[i]
            switch parts[3] {
            case "remove":
                changed = Self.entry(entry, state: .removed, position: entry.position, now: now)
                queue[i] = changed
            case "move":
                guard let body else { return nil }
                let index = try DeckJSON.decoder().decode(MoveMergeQueueEntryRequest.self, from: body).index
                var order = queue.filter { $0.state == .waiting && $0.pr.repo == entry.pr.repo }
                    .sorted { $0.position < $1.position }
                order.removeAll { $0.id == entry.id }
                order.insert(entry, at: min(Int(index), order.count))
                for (position, moved) in order.enumerated() {
                    if let j = queue.firstIndex(where: { $0.id == moved.id }) {
                        queue[j] = Self.entry(moved, state: .waiting, position: UInt32(position), now: now)
                    }
                }
                changed = queue[i]
            default:
                return nil
            }
        } else {
            return nil
        }
        snapshot = StateSnapshot(
            rev: snapshot.rev + 1, generated_at: now, projects: snapshot.projects, works: snapshot.works,
            sessions: snapshot.sessions, bindings: snapshot.bindings, attention: snapshot.attention,
            sources: snapshot.sources, agent_settings: snapshot.agent_settings, dot_approvals: snapshot.dot_approvals,
            tracks: snapshot.tracks, idea_issue_settings: snapshot.idea_issue_settings, merge_queue: queue,
            pr_reviews: snapshot.pr_reviews, said: nil)
        return changed
    }

    private static func entry(
        _ entry: MergeQueueEntry, state: MergeQueueState, position: UInt32, now: Date
    ) -> MergeQueueEntry {
        MergeQueueEntry(
            id: entry.id, project: entry.project, pr: entry.pr, title: entry.title, url: entry.url,
            base: entry.base, head_sha: entry.head_sha, state: state, position: position,
            enqueued_at: entry.enqueued_at, updated_at: now, requested_by: entry.requested_by,
            updating_from: entry.updating_from, merge_sha: entry.merge_sha,
            message: state == .removed ? "キューから外しました" : entry.message)
    }

    private func resolve(_ item: AttentionItem, with answer: AttentionAnswer, now: Date) -> AttentionItem {
        let status: AttentionStatus
        if case .dismiss = answer {
            status = .dismissed
        } else {
            status = .answered
        }
        snapshot = StateSnapshot(
            rev: snapshot.rev + 1, generated_at: now, projects: snapshot.projects, works: snapshot.works,
            sessions: snapshot.sessions, bindings: snapshot.bindings,
            attention: snapshot.attention.filter { $0.id != item.id }, sources: snapshot.sources,
            agent_settings: snapshot.agent_settings, dot_approvals: snapshot.dot_approvals,
            tracks: snapshot.tracks, idea_issue_settings: snapshot.idea_issue_settings,
            merge_queue: snapshot.merge_queue, pr_reviews: snapshot.pr_reviews, said: nil)
        return AttentionItem(
            id: item.id, kind: item.kind, status: status, ask: item.ask, options: item.options,
            multi_select: item.multi_select, recommended: item.recommended, work: item.work, session: item.session,
            permission: item.permission, answer: answer, created_at: item.created_at, resolved_at: now, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil,
            suggestion: item.suggestion, display: item.display)
    }
}
