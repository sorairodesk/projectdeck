import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// 受け取り中の応答の部品。最初に `response`、そのあと本文の `data` が続く。
public enum StreamPart: Sendable {
    case response(HTTPURLResponse)
    case data(Data)
}

/// 開いたままの応答。使い終わったら `cancel` を呼ぶ（読むのをやめるだけでは接続が閉じない）。
public struct StreamConnection: Sendable {
    public let parts: AsyncThrowingStream<StreamPart, Error>
    public let cancel: @Sendable () -> Void

    public init(parts: AsyncThrowingStream<StreamPart, Error>, cancel: @escaping @Sendable () -> Void) {
        self.parts = parts
        self.cancel = cancel
    }
}

/// HTTP の送受信。本番は `URLSessionTransport`、テストでは偽物に差し替える。
public protocol DeckTransport: Sendable {
    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse)
    /// 本文を届いた順に受け取る（SSE に使う）。
    func stream(_ request: URLRequest) -> StreamConnection
}

/// `URLSession` による実装。
///
/// gzip は `URLSession` が `Accept-Encoding` を付けて自分で展開するので、ここでは指定しない。
public final class URLSessionTransport: DeckTransport, @unchecked Sendable {
    private let session: URLSession

    public init() {
        session = URLSession(configuration: Self.configuration())
    }

    deinit {
        session.finishTasksAndInvalidate()
    }

    /// `URLSession` のキャッシュは使わない。使うと 304 が 200 に置き換わり、`ETag` を自分で扱えない。
    private static func configuration() -> URLSessionConfiguration {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.urlCache = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        return configuration
    }

    public func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse else {
            throw URLError(.badServerResponse)
        }
        return (data, http)
    }

    public func stream(_ request: URLRequest) -> StreamConnection {
        // `URLSession.bytes` は Linux の Foundation にないので、delegate で受ける。
        let (parts, continuation) = AsyncThrowingStream<StreamPart, Error>.makeStream()
        let streaming = URLSession(
            configuration: Self.configuration(), delegate: StreamDelegate(continuation: continuation),
            delegateQueue: nil)
        let task = streaming.dataTask(with: request)
        task.resume()
        // 動いているタスクが終われば、session は delegate を手放す。
        streaming.finishTasksAndInvalidate()
        return StreamConnection(parts: parts, cancel: { task.cancel() })
    }
}

private final class StreamDelegate: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private let continuation: AsyncThrowingStream<StreamPart, Error>.Continuation

    init(continuation: AsyncThrowingStream<StreamPart, Error>.Continuation) {
        self.continuation = continuation
    }

    func urlSession(
        _ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
        completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
    ) {
        guard let http = response as? HTTPURLResponse else {
            continuation.finish(throwing: URLError(.badServerResponse))
            completionHandler(.cancel)
            return
        }
        continuation.yield(.response(http))
        completionHandler(.allow)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        continuation.yield(.data(data))
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        continuation.finish(throwing: error)
    }
}

/// 要求ごとに `Authorization: Bearer <トークン>` を付ける包み。サービスにトークンを設定したとき（docs/security.md の
/// 「API のトークン」）に使う。SSE・画像・添付も、この通信の手段を通るので同じく付く。
public struct BearerTransport: DeckTransport {
    let base: any DeckTransport
    let token: String

    public init(base: any DeckTransport, token: String) {
        self.base = base
        self.token = token
    }

    public func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        try await base.send(authorized(request))
    }

    public func stream(_ request: URLRequest) -> StreamConnection {
        base.stream(authorized(request))
    }

    private func authorized(_ request: URLRequest) -> URLRequest {
        var request = request
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return request
    }

    /// 空白だけのトークンは「なし」として扱う。
    public static func normalized(_ token: String?) -> String? {
        guard let token = token?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty else {
            return nil
        }
        return token
    }

    /// トークンがあれば包み、なければそのまま返す。
    public static func wrapping(_ base: any DeckTransport, token: String?) -> any DeckTransport {
        guard let token = normalized(token) else { return base }
        return BearerTransport(base: base, token: token)
    }
}
