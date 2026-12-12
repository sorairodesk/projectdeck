import Foundation
#if canImport(OSLog)
    import OSLog
    private let orcaLog = Logger(subsystem: "projectdeck", category: "orca-perf")
#endif
import Observation

/// Orca の窓が持つ状態。Deck 本体の `DeckModel` とは分ける。
@MainActor
@Observable
public final class OrcaModel {
    public private(set) var overview: OrcaOverview?
    public private(set) var questions: [OrcaQuestion] = []
    public private(set) var conversations: [OrcaSessionId: OrcaConversation] = [:]
    /// 一覧を最後に確かめた時刻（サーバーの `fetched_at` を使う）。
    public private(set) var lastFetched: Date?
    /// 直前の一覧の取得の失敗。成功したら `nil`。
    public private(set) var failure: String?
    public private(set) var questionsFailure: String?
    public private(set) var conversationFailures: [OrcaSessionId: String] = [:]
    public private(set) var isLoading = false
    /// 通信量を抑える。自動の更新をやめ、手動で取り直す。
    public var saver = false

    @ObservationIgnored private let client: OrcaClient
    @ObservationIgnored private let interval: TimeInterval
    @ObservationIgnored private let cache: OrcaOverviewCache?
    @ObservationIgnored private var overviewTag: String?
    @ObservationIgnored private var questionsTag: String?
    @ObservationIgnored private var conversationTags: [OrcaSessionId: String] = [:]
    /// 全文で読むことにした会話。
    @ObservationIgnored private var fullConversations: Set<OrcaSessionId> = []

    public init(client: OrcaClient, interval: TimeInterval = 20, cache: OrcaOverviewCache? = nil) {
        self.client = client
        self.interval = interval
        self.cache = cache
        // 保存済みの概要を即座に表示する。
        if let saved = cache?.load() {
            overview = saved
            lastFetched = saved.fetched_at
            #if canImport(OSLog)
                orcaLog.info("orca-overview-ready source=cache")
            #endif
        }
        #if canImport(OSLog)
            orcaLog.info("orca-init cache=\(cache != nil ? "yes" : "no", privacy: .public)")
        #endif
    }

    /// 画面が出ている間、取り消されるまで取り直す。省データでは1回だけ取る。
    public func run() async {
        while !Task.isCancelled {
            await refresh()
            if saver { return }
            do {
                try await Task.sleep(nanoseconds: UInt64(interval * 1_000_000_000))
            } catch {
                return
            }
        }
    }

    /// 概要を取ってから質問を取る（概要が取れないときは質問を取らない）。
    public func refresh() async {
        guard !isLoading else { return }
        isLoading = true
        defer { isLoading = false }
        await refreshOverview()
        guard failure == nil, !Task.isCancelled else { return }
        await refreshQuestions()
    }

    public func refreshOverview() async {
        do {
            let tag = overview == nil ? nil : overviewTag
            if case .changed(let value, let etag) = try await client.overview(ifNoneMatch: tag) {
                let wasNil = overview == nil
                overview = value
                overviewTag = etag
                #if canImport(OSLog)
                    if wasNil { orcaLog.info("orca-overview-ready source=network") }
                #endif
                // バックグラウンドで保存する（キャッシュがあれば）。
                let captured = value
                Task.detached(priority: .background) { [cache] in
                    try? cache?.save(captured)
                }
            }
            lastFetched = overview?.fetched_at
            failure = nil
        } catch is CancellationError {
        } catch {
            failure = DeckModel.describe(error)
        }
    }

    private func refreshQuestions() async {
        do {
            let detail: Detail = saver ? .summary : .full
            if case .changed(let value, let etag) = try await client.questions(
                detail: detail, ifNoneMatch: questionsTag)
            {
                questions = value.questions
                questionsTag = etag
            }
            questionsFailure = nil
        } catch is CancellationError {
        } catch {
            questionsFailure = DeckModel.describe(error)
        }
    }

    /// 会話を取る。`full` にした会話は、以後も全文で取る。
    public func loadConversation(_ id: OrcaSessionId, full: Bool = false) async {
        if full, fullConversations.insert(id).inserted {
            conversationTags[id] = nil
        }
        do {
            let tag = conversations[id] == nil ? nil : conversationTags[id]
            if case .changed(let value, let etag) = try await client.conversation(
                id, detail: fullConversations.contains(id) ? .full : .summary, ifNoneMatch: tag)
            {
                conversations[id] = value
                conversationTags[id] = etag
            }
            conversationFailures[id] = nil
        } catch is CancellationError {
        } catch {
            conversationFailures[id] = DeckModel.describe(error)
        }
    }

    public func agent(_ id: OrcaSessionId) -> OrcaAgent? {
        overview?.agents.first { $0.id == id } ?? conversations[id]?.agent
    }

    /// 一覧が古いか、直前の取得に失敗した。状態を事実として出さない。
    public func isStale(now: Date) -> Bool {
        guard failure == nil, let lastFetched else { return true }
        return now.timeIntervalSince(lastFetched) >= TimeInterval(DeckConstants.staleAfterSecs)
    }

    /// `cwd` を作業フォルダにする、開いている Orca のエージェント。Deck の一覧から案内する。
    public func openAgent(inWorkspace cwd: String?) -> OrcaAgent? {
        guard let cwd else { return nil }
        return overview?.agents.first { $0.open && $0.workspace.path == cwd }
    }
}
