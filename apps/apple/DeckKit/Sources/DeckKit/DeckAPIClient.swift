import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// `GET /v2/state` の結果。
public enum StateFetch: Sendable, Equatable {
    case changed(StateSnapshot)
    /// `ifNoneMatch` の版から変わっていない（304）。
    case notModified
}

/// `GET /v2/sessions/{session}/messages` の結果。`etag` は次の `ifNoneMatch` に渡す。
public enum MessageFetch: Sendable, Equatable {
    case changed(MessagePage, etag: String?)
    /// `ifNoneMatch` の応答から変わっていない（304）。
    case notModified
}

/// 添付の本体。
public struct AttachmentData: Sendable, Equatable {
    public let mediaType: String
    public let data: Data
}

/// deck-service の `/v2` を呼ぶクライアント。
///
/// 失敗は `DeckClientError` を投げる（取り消しは `CancellationError`）。
public struct DeckAPIClient: Sendable {
    public let baseURL: URL
    let transport: any DeckTransport
    /// 動画を `AVPlayer` などで直接開くときに付ける見出し。トークンがなければ空。
    public let mediaHeaders: [String: String]

    /// `baseURL` はサービスの場所（例: `http://deck-server:18765`）。`/v2` は含めない。
    /// `token` はサービスの API のトークン。空かないときは付けない。
    public init(baseURL: URL, token: String? = nil, transport: any DeckTransport = URLSessionTransport()) {
        self.baseURL = baseURL
        self.transport = BearerTransport.wrapping(transport, token: token)
        if let token = BearerTransport.normalized(token) {
            mediaHeaders = ["Authorization": "Bearer \(token)"]
        } else {
            mediaHeaders = [:]
        }
    }

    /// 書き込みの要求ごとに作る鍵。再送では同じ鍵を使う。
    public static func newIdempotencyKey() -> IdempotencyKey {
        UUID().uuidString.lowercased()
    }

    // MARK: 読み取り

    public func state(ifNoneMatch: Rev? = nil) async throws -> StateFetch {
        var request = try makeRequest(.getState)
        if let rev = ifNoneMatch {
            request.setValue("\"\(rev)\"", forHTTPHeaderField: "If-None-Match")
        }
        let (data, response) = try await perform(request)
        if response.statusCode == 304 {
            return .notModified
        }
        return .changed(try decode(StateSnapshot.self, data: data, response: response))
    }

    public func timeline(before: Rev? = nil, limit: UInt32) async throws -> TimelinePage {
        try await get(
            .listTimeline,
            query: [("before", before.map { String($0) }), ("limit", String(limit))])
    }

    public func workDetail(_ work: WorkRef, detail: Detail = .summary) async throws -> WorkDetail {
        try await get(
            .getWorkDetail,
            params: [
                "project": work.project, "owner": work.repo.owner, "repo": work.repo.name,
                "issue": String(work.issue),
            ],
            query: [("detail", detail.rawValue)])
    }

    /// 費用の台帳。期間を渡さなければサービスの既定（直近7日）。
    public func costLedger(since: Date? = nil, until: Date? = nil) async throws -> CostLedger {
        try await get(
            .getCostLedger,
            query: [("since", since.map(Self.timestamp)), ("until", until.map(Self.timestamp))])
    }

    private static func timestamp(_ date: Date) -> String {
        ISO8601DateFormatter().string(from: date)
    }

    public func session(_ id: SessionId) async throws -> SessionResponse {
        try await get(.getSession, params: ["session": id])
    }

    /// `before` と `after` は `seq`。どちらもなければ最新の `limit` 件。
    public func messages(
        _ id: SessionId, before: UInt32? = nil, after: UInt32? = nil, limit: UInt32,
        detail: Detail = .summary
    ) async throws -> MessagePage {
        try await get(
            .listMessages, params: ["session": id],
            query: Self.messageQuery(before: before, after: after, limit: limit, detail: detail))
    }

    /// 最新の `limit` 件を、前に受けた `ETag` から変わったときだけ受け取る。
    public func latestMessages(
        _ id: SessionId, limit: UInt32, detail: Detail = .summary, ifNoneMatch: String? = nil
    ) async throws -> MessageFetch {
        var request = try makeRequest(
            .listMessages, params: ["session": id],
            query: Self.messageQuery(before: nil, after: nil, limit: limit, detail: detail))
        if let ifNoneMatch {
            request.setValue(ifNoneMatch, forHTTPHeaderField: "If-None-Match")
        }
        let (data, response) = try await perform(request)
        if response.statusCode == 304 {
            return .notModified
        }
        let page = try decode(MessagePage.self, data: data, response: response)
        return .changed(page, etag: response.value(forHTTPHeaderField: "ETag"))
    }

    private static func messageQuery(
        before: UInt32?, after: UInt32?, limit: UInt32, detail: Detail
    ) -> [(String, String?)] {
        [
            ("before", before.map { String($0) }), ("after", after.map { String($0) }),
            ("limit", String(limit)), ("detail", detail.rawValue),
        ]
    }

    /// 省いた本文を取る。添付には `attachment(_:block:)` を使う。
    public func block(_ session: SessionId, block: BlockId) async throws -> BlockBody {
        try await get(.getBlock, params: ["session": session, "block": block])
    }

    /// 添付の本体を取る（JSON ではなく、`media_type` の応答がそのまま返る）。
    public func attachment(_ session: SessionId, block: BlockId) async throws -> AttachmentData {
        let request = try makeRequest(.getBlock, params: ["session": session, "block": block])
        let (data, response) = try await perform(request)
        try check(data: data, response: response)
        return AttachmentData(
            mediaType: response.value(forHTTPHeaderField: "Content-Type") ?? "application/octet-stream",
            data: data)
    }

    public func coordinators() async throws -> CoordinatorList {
        try await get(.listCoordinators)
    }

    public func coordinator(_ id: CoordinatorId) async throws -> CoordinatorDetail {
        try await get(.getCoordinator, params: ["coordinator": id])
    }

    public func ideas() async throws -> IdeaList {
        try await get(.listIdeas)
    }

    public func listProgress(_ project: ProjectId) async throws -> ProgressPage {
        try await get(.listProgress, params: ["project": project])
    }

    public func listThreads(_ project: ProjectId) async throws -> ThreadListPage {
        try await get(.listThreads, params: ["project": project])
    }

    public func createTextThread(_ project: ProjectId, _ body: CreateTextThreadRequest) async throws -> NewThread {
        try await post(.createThread, params: ["project": project], body: body)
    }

    public func getThread(_ id: ThreadId) async throws -> ThreadPage {
        try await get(.getThread, params: ["thread": id])
    }

    public func addTextPost(_ thread: ThreadId, _ body: AddTextPostRequest) async throws -> ThreadPost {
        try await post(.addThreadPost, params: ["thread": thread], body: body)
    }

    public func updateDraft(_ postId: ThreadPostId, _ body: UpdateDraftRequest) async throws -> ThreadPost {
        try await put(.updateThreadPostDraft, params: ["post": postId], body: body)
    }

    public func confirmDraft(_ postId: ThreadPostId, _ body: ConfirmDraftRequest) async throws -> ThreadPost {
        try await post(.confirmThreadPostDraft, params: ["post": postId], body: body)
    }

    public func threadPostThumbnail(_ postId: ThreadPostId) async throws -> Data {
        let request = try makeRequest(.getThreadPostThumbnail, params: ["post": postId])
        let (data, response) = try await perform(request)
        try check(data: data, response: response)
        return data
    }

    public func threadPostMediaURL(_ postId: ThreadPostId) throws -> URL {
        guard let url = try makeRequest(.getThreadPostMedia, params: ["post": postId]).url else {
            throw URLError(.badURL)
        }
        return url
    }

    public func threadPostMedia(_ postId: ThreadPostId) async throws -> Data {
        let request = try makeRequest(.getThreadPostMedia, params: ["post": postId])
        let (data, response) = try await perform(request)
        try check(data: data, response: response)
        return data
    }

    public func reportThumbnail(_ report: ReportId) async throws -> Data {
        let request = try makeRequest(.getReportThumbnail, params: ["report": report])
        let (data, response) = try await perform(request)
        try check(data: data, response: response)
        return data
    }

    public func reportMediaURL(_ report: ReportId) throws -> URL {
        guard let url = try makeRequest(.getReportMedia, params: ["report": report]).url else {
            throw URLError(.badURL)
        }
        return url
    }

    public func reportMedia(_ report: ReportId) async throws -> Data {
        let request = try makeRequest(.getReportMedia, params: ["report": report])
        let (data, response) = try await perform(request)
        try check(data: data, response: response)
        return data
    }

    public func agentDefaults() async throws -> AgentDefaults {
        try await get(.getAgentDefaults)
    }

    /// アイコンの取得結果。
    public enum IconFetch: Sendable, Equatable {
        case changed(data: Data, contentType: String, etag: String?)
        case notModified
    }

    /// 企画のアイコン画像。`version` は `ProjectSummary.icon_version`、`ifNoneMatch` は前回の ETag。
    public func projectIcon(
        _ id: ProjectId, version: String? = nil, ifNoneMatch: String? = nil
    ) async throws -> IconFetch {
        var request = try makeRequest(.getProjectIcon, params: ["project": id], query: [("v", version)])
        if let tag = ifNoneMatch { request.setValue(tag, forHTTPHeaderField: "If-None-Match") }
        let (data, response) = try await perform(request)
        if response.statusCode == 304 { return .notModified }
        guard (200..<300).contains(response.statusCode) else {
            if response.statusCode == 401 { throw DeckClientError.unauthorized }
            if let error = try? DeckJSON.decoder().decode(ApiError.self, from: data) {
                throw DeckClientError.api(error)
            }
            throw DeckClientError.http(status: response.statusCode)
        }
        let contentType = response.value(forHTTPHeaderField: "Content-Type") ?? "image/png"
        let etag = response.value(forHTTPHeaderField: "ETag")
        return .changed(data: data, contentType: contentType, etag: etag)
    }

    // MARK: 書き込み

    /// サービスに GitHub を取り直させる。直近に取得していれば、その状態だけが返る。
    public func refreshSources() async throws -> SourceStatus {
        try await post(.refreshSources)
    }

    public func startSession(_ body: StartSessionRequest) async throws -> SessionResponse {
        try await post(.startSession, body: body)
    }

    public func sendMessage(_ id: SessionId, _ body: SendRequest) async throws -> SendOutcome {
        try await post(.sendMessage, params: ["session": id], body: body)
    }

    public func interrupt(_ id: SessionId) async throws -> SessionResponse {
        try await post(.interruptSession, params: ["session": id])
    }

    public func fork(_ id: SessionId, _ body: ForkSessionRequest) async throws -> SessionResponse {
        try await post(.forkSession, params: ["session": id], body: body)
    }

    public func close(_ id: SessionId) async throws -> SessionResponse {
        try await post(.closeSession, params: ["session": id])
    }

    public func addBinding(_ body: BindingRequest) async throws -> WorkBinding {
        try await post(.addBinding, body: body)
    }

    public func removeBinding(_ body: BindingRequest) async throws -> WorkBinding {
        try await post(.removeBinding, body: body)
    }

    public func answer(_ id: AttentionId, _ body: AnswerRequest) async throws -> AttentionItem {
        try await post(.answerAttention, params: ["attention": id], body: body)
    }

    /// 閉じた判断待ち（回答済みと取り下げ）。閉じたのが新しいものから。
    public func resolvedAttention() async throws -> ResolvedAttentionList {
        try await get(.listResolvedAttention)
    }

    public func createIdea(_ body: CreateIdeaRequest) async throws -> Idea {
        try await post(.createIdea, body: body)
    }

    public func promoteIdea(_ id: IdeaId, _ body: PromoteIdeaRequest) async throws -> Idea {
        try await post(.promoteIdea, params: ["idea": id], body: body)
    }

    public func idea(_ id: IdeaId) async throws -> Idea {
        try await get(.getIdea, params: ["idea": id])
    }

    /// 下書きを作り直す。
    public func createIdeaDraft(_ id: IdeaId) async throws -> Idea {
        try await post(.createIdeaDraft, params: ["idea": id])
    }

    public func setIdeaIssueSetting(_ body: SetIdeaIssueSettingRequest) async throws -> IdeaIssueSetting {
        try await post(.setIdeaIssueSetting, body: body)
    }

    public func createCoordinator(_ body: CreateCoordinatorRequest) async throws -> Coordinator {
        try await post(.createCoordinator, body: body)
    }

    public func sendCoordinatorMessage(
        _ id: CoordinatorId, _ body: SendRequest
    ) async throws -> CoordinatorSendOutcome {
        try await post(.sendCoordinatorMessage, params: ["coordinator": id], body: body)
    }

    /// 似た判断待ちへ同じ答えをまとめて送ったことの記録を残す（#994）。応答（残した記録）は使わないので読まない。
    public func recordGroupAnswer(_ body: RecordGroupAnswerRequest) async throws {
        let (data, response) = try await perform(try makeRequest(.recordAttentionGroup, body: body))
        try check(data: data, response: response)
    }

    public func setAgentSettings(_ body: SetAgentSettingsRequest) async throws -> AgentSettings {
        try await post(.setAgentSettings, body: body)
    }

    /// 開発に使う端末と、その「開発に使える」の印。
    public func devices() async throws -> DeviceList {
        try await get(.listDevices)
    }

    /// サービスの PC の稼働状況と、Deck が動かしているものごとの使用量。
    public func hostStatus() async throws -> HostStatus {
        try await get(.getHostStatus)
    }

    public func setDeviceAvailable(_ id: HostId, available: Bool) async throws -> Device {
        try await post(.setDeviceAvailable, params: ["device": id], body: SetDeviceAvailableRequest(available: available))
    }

    /// Idea の列の Track を保留か見送りにする（#163）。保留は日付まで寝かせ、見送りは Issue に理由と
    /// 「見送り」ラベルを付けて Track をしまう。Idea の列にない Track は `Conflict` で断られる。
    public func triageTrack(
        _ track: TrackId, decision: TriageDecision, idempotencyKey: IdempotencyKey = newIdempotencyKey()
    ) async throws -> Track {
        try await post(
            .triageTrack, params: ["track": track],
            body: TriageTrackRequest(decision: decision, idempotency_key: idempotencyKey))
    }

    /// PR をマージキューに入れる。入れると、順番が来て CI が通ったら、キューの merge 先に merge される。
    public func enqueuePr(
        project: ProjectId, pr: GitHubItem, idempotencyKey: IdempotencyKey = newIdempotencyKey()
    ) async throws -> MergeQueueEntry {
        try await post(
            .enqueuePr, body: EnqueuePrRequest(project: project, pr: pr, idempotency_key: idempotencyKey))
    }

    /// 待っている件をマージキューから外す。
    public func removeMergeQueueEntry(
        _ id: MergeQueueEntryId, idempotencyKey: IdempotencyKey = newIdempotencyKey()
    ) async throws -> MergeQueueEntry {
        try await post(
            .removeMergeQueueEntry, params: ["entry": id],
            body: MergeQueueEntryRequest(idempotency_key: idempotencyKey))
    }

    /// 待っている件の並びを変える。`index` は同じリポジトリの待っている件の中の位置（0 が先頭）。
    public func moveMergeQueueEntry(
        _ id: MergeQueueEntryId, to index: UInt32, idempotencyKey: IdempotencyKey = newIdempotencyKey()
    ) async throws -> MergeQueueEntry {
        try await post(
            .moveMergeQueueEntry, params: ["entry": id],
            body: MoveMergeQueueEntryRequest(index: index, idempotency_key: idempotencyKey))
    }

    /// 企画の作業の PC とデータの PC を決める。`nil` の項目は変えない。
    public func setProjectHosts(_ id: ProjectId, work: WorkHostChoice?, data: DataHostChoice?) async throws -> ProjectHosts {
        try await post(.setProjectHosts, params: ["project": id], body: SetProjectHostsRequest(work: work, data: data))
    }

    public func setProjectActive(_ id: ProjectId, active: Bool) async throws -> ProjectSummary {
        try await post(.setProjectActive, params: ["project": id], body: SetProjectActiveRequest(active: active))
    }

    public func setProjectIcon(_ id: ProjectId, pngData: Data) async throws -> ProjectSummary {
        var request = try makeRequest(.setProjectIcon, params: ["project": id])
        request.httpBody = pngData
        request.setValue("image/png", forHTTPHeaderField: "Content-Type")
        let (data, response) = try await perform(request)
        return try decode(ProjectSummary.self, data: data, response: response)
    }

    public func removeProjectIcon(_ id: ProjectId) async throws -> ProjectSummary {
        let (data, response) = try await perform(try makeRequest(.removeProjectIcon, params: ["project": id]))
        return try decode(ProjectSummary.self, data: data, response: response)
    }

    // MARK: 組み立て

    func makeRequest(
        _ route: DeckRoute, params: [String: String] = [:], query: [(String, String?)] = []
    ) throws -> URLRequest {
        // ID に `/` などが入ってもパスが崩れないように、置き換える値を符号化する。
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove("/")
        var path = route.template
        for (key, value) in params {
            let encoded = value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
            path = path.replacingOccurrences(of: "{\(key)}", with: encoded)
        }
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else {
            throw URLError(.badURL)
        }
        var basePath = components.percentEncodedPath
        while basePath.hasSuffix("/") {
            basePath.removeLast()
        }
        components.percentEncodedPath = basePath + path
        let items = query.compactMap { name, value in value.map { URLQueryItem(name: name, value: $0) } }
        components.queryItems = items.isEmpty ? nil : items
        guard let url = components.url else {
            throw URLError(.badURL)
        }
        var request = URLRequest(url: url)
        request.httpMethod = route.method
        request.cachePolicy = .reloadIgnoringLocalCacheData
        return request
    }

    private func makeRequest<Body: Encodable>(
        _ route: DeckRoute, params: [String: String] = [:], body: Body
    ) throws -> URLRequest {
        var request = try makeRequest(route, params: params)
        request.httpBody = try DeckJSON.encoder().encode(body)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        return request
    }

    private func perform(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        do {
            return try await transport.send(request)
        } catch {
            throw DeckClientError.from(error)
        }
    }

    private func check(data: Data, response: HTTPURLResponse) throws {
        guard !(200..<300).contains(response.statusCode) else { return }
        if response.statusCode == 401 {
            throw DeckClientError.unauthorized
        }
        if let error = try? DeckJSON.decoder().decode(ApiError.self, from: data) {
            throw DeckClientError.api(error)
        }
        throw DeckClientError.http(status: response.statusCode)
    }

    private func decode<T: Decodable>(_ type: T.Type, data: Data, response: HTTPURLResponse) throws -> T {
        try check(data: data, response: response)
        do {
            return try DeckJSON.decoder().decode(type, from: data)
        } catch {
            throw DeckClientError.decode(String(describing: error))
        }
    }

    private func get<T: Decodable>(
        _ route: DeckRoute, params: [String: String] = [:], query: [(String, String?)] = []
    ) async throws -> T {
        let (data, response) = try await perform(try makeRequest(route, params: params, query: query))
        return try decode(T.self, data: data, response: response)
    }

    private func post<T: Decodable>(_ route: DeckRoute, params: [String: String] = [:]) async throws -> T {
        let (data, response) = try await perform(try makeRequest(route, params: params))
        return try decode(T.self, data: data, response: response)
    }

    private func post<Body: Encodable, T: Decodable>(
        _ route: DeckRoute, params: [String: String] = [:], body: Body
    ) async throws -> T {
        let (data, response) = try await perform(try makeRequest(route, params: params, body: body))
        return try decode(T.self, data: data, response: response)
    }

    private func put<Body: Encodable, T: Decodable>(
        _ route: DeckRoute, params: [String: String] = [:], body: Body
    ) async throws -> T {
        let (data, response) = try await perform(try makeRequest(route, params: params, body: body))
        return try decode(T.self, data: data, response: response)
    }
}
