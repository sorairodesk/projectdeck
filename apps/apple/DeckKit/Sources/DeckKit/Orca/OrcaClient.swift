import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// Orca の窓のルート。`tests/fixtures/api/orca_routes.json` と照合する。どれも読み取り（`GET`）。
public enum OrcaRoute: CaseIterable, Sendable {
    case overview
    case conversation
    case questions
    case capabilities

    public var name: String {
        switch self {
        case .overview: return "orca_overview"
        case .conversation: return "orca_conversation"
        case .questions: return "orca_questions"
        case .capabilities: return "orca_capabilities"
        }
    }

    public var method: String { "GET" }

    /// パスのひな形。`{agent}` は ID で置き換える。
    public var template: String {
        switch self {
        case .overview: return "/v2/orca/overview"
        case .conversation: return "/v2/orca/agents/{agent}/conversation"
        case .questions: return "/v2/orca/questions"
        case .capabilities: return "/v2/orca/capabilities"
        }
    }
}

/// `ETag` を付けた取得の結果。
public enum OrcaFetch<Value: Sendable>: Sendable {
    case changed(Value, etag: String?)
    /// `ifNoneMatch` から変わっていない（304）。
    case notModified
}

/// `/v2/orca/*` を呼ぶクライアント。送信と回答の操作は持たない。
public struct OrcaClient: Sendable {
    public let baseURL: URL
    let transport: any DeckTransport

    public init(baseURL: URL, token: String? = nil, transport: any DeckTransport = URLSessionTransport()) {
        self.baseURL = baseURL
        self.transport = BearerTransport.wrapping(transport, token: token)
    }

    public func overview(
        detail: Detail = .summary, ifNoneMatch: String? = nil
    ) async throws -> OrcaFetch<OrcaOverview> {
        try await get(.overview, detail: detail, ifNoneMatch: ifNoneMatch)
    }

    public func conversation(
        _ id: OrcaSessionId, detail: Detail = .summary, ifNoneMatch: String? = nil
    ) async throws -> OrcaFetch<OrcaConversation> {
        try await get(.conversation, agent: id, detail: detail, ifNoneMatch: ifNoneMatch)
    }

    public func questions(
        detail: Detail = .summary, ifNoneMatch: String? = nil
    ) async throws -> OrcaFetch<OrcaQuestionList> {
        try await get(.questions, detail: detail, ifNoneMatch: ifNoneMatch)
    }

    func makeRequest(
        _ route: OrcaRoute, agent: OrcaSessionId? = nil, detail: Detail, ifNoneMatch: String? = nil
    ) throws -> URLRequest {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove("/")
        var path = route.template
        if let agent {
            let encoded = agent.addingPercentEncoding(withAllowedCharacters: allowed) ?? agent
            path = path.replacingOccurrences(of: "{agent}", with: encoded)
        }
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else {
            throw URLError(.badURL)
        }
        var basePath = components.percentEncodedPath
        while basePath.hasSuffix("/") {
            basePath.removeLast()
        }
        components.percentEncodedPath = basePath + path
        components.queryItems = [URLQueryItem(name: "detail", value: detail.rawValue)]
        guard let url = components.url else {
            throw URLError(.badURL)
        }
        var request = URLRequest(url: url)
        request.httpMethod = route.method
        request.cachePolicy = .reloadIgnoringLocalCacheData
        // Orca の CLI を何回も呼ぶので、最初の取得は時間がかかる。
        request.timeoutInterval = 90
        if let ifNoneMatch {
            request.setValue(ifNoneMatch, forHTTPHeaderField: "If-None-Match")
        }
        return request
    }

    private func get<Value: Decodable & Sendable>(
        _ route: OrcaRoute, agent: OrcaSessionId? = nil, detail: Detail, ifNoneMatch: String?
    ) async throws -> OrcaFetch<Value> {
        let request = try makeRequest(route, agent: agent, detail: detail, ifNoneMatch: ifNoneMatch)
        let data: Data
        let response: HTTPURLResponse
        do {
            (data, response) = try await transport.send(request)
        } catch {
            throw DeckClientError.from(error)
        }
        if response.statusCode == 304 {
            return .notModified
        }
        guard (200..<300).contains(response.statusCode) else {
            if response.statusCode == 401 { throw DeckClientError.unauthorized }
            if let error = try? DeckJSON.decoder().decode(ApiError.self, from: data) {
                throw DeckClientError.api(error)
            }
            throw DeckClientError.http(status: response.statusCode)
        }
        do {
            let value = try DeckJSON.decoder().decode(Value.self, from: data)
            return .changed(value, etag: response.value(forHTTPHeaderField: "ETag"))
        } catch {
            // 会話の本文が失敗の説明に混ざらないように、中身は出さない。
            throw DeckClientError.decode("Orca の応答の形が違います")
        }
    }
}

extension DeckAPIClient {
    /// 同じ接続先と通信の手段で、Orca の窓のクライアントを作る。
    public var orca: OrcaClient {
        OrcaClient(baseURL: baseURL, transport: transport)
    }
}

extension ServerSettings {
    /// この設定の接続先の Orca の窓のクライアント。
    public func orcaClient() -> OrcaClient {
        if usesSample {
            return SampleTransport.client().orca
        }
        let url = Self.url(from: address) ?? Self.fallbackURL
        return OrcaClient(baseURL: url, token: token)
    }
}
