import Foundation
import XCTest

@testable import DeckKit

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// リポジトリの `tests/fixtures/api/`（deck-api の準拠テストが書き出す JSON の見本）。
let fixtureDirectory: URL = {
    var url = URL(fileURLWithPath: #filePath)
    // このファイルから、リポジトリのルートまで上がる。
    for _ in 0..<6 {
        url.deleteLastPathComponent()
    }
    return url.appendingPathComponent("tests/fixtures/api")
}()

func fixture(_ name: String) throws -> Data {
    try Data(contentsOf: fixtureDirectory.appendingPathComponent("\(name).json"))
}

/// 順序や空白によらず JSON を比べるための値。
enum JSONValue: Decodable, Equatable {
    case null
    case bool(Bool)
    case number(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let value = try? container.decode(Bool.self) {
            self = .bool(value)
        } else if let value = try? container.decode(Double.self) {
            self = .number(value)
        } else if let value = try? container.decode(String.self) {
            self = .string(value)
        } else if let value = try? container.decode([JSONValue].self) {
            self = .array(value)
        } else {
            self = .object(try container.decode([String: JSONValue].self))
        }
    }

    static func parse(_ data: Data) throws -> JSONValue {
        try JSONDecoder().decode(JSONValue.self, from: data)
    }
}

func date(_ text: String) -> Date {
    ISO8601DateFormatter().date(from: text)!
}

/// 決めた順に応答を返し、受けた要求を残す偽物。
final class FakeTransport: DeckTransport, @unchecked Sendable {
    enum Reply {
        case status(Int, Data)
        /// `ETag` を付けた応答。
        case tagged(Int, Data, etag: String)
        case failure(URLError.Code)
    }

    /// ストリーム1回分。`parts` を流して閉じる。
    struct StreamReply {
        var status = 200
        var chunks: [String] = []
    }

    private let lock = NSLock()
    private var replies: [Reply]
    private var streamReplies: [StreamReply]
    private var recorded: [URLRequest] = []

    init(_ replies: [Reply] = [], streams: [StreamReply] = []) {
        self.replies = replies
        streamReplies = streams
    }

    var requests: [URLRequest] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    private func record(_ request: URLRequest) {
        lock.lock()
        defer { lock.unlock() }
        recorded.append(request)
    }

    private func nextReply() -> Reply {
        lock.lock()
        defer { lock.unlock() }
        return replies.isEmpty ? .failure(.cannotConnectToHost) : replies.removeFirst()
    }

    private func nextStream() -> StreamReply? {
        lock.lock()
        defer { lock.unlock() }
        return streamReplies.isEmpty ? nil : streamReplies.removeFirst()
    }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        record(request)
        switch nextReply() {
        case .status(let status, let data):
            return (data, Self.response(request, status))
        case .tagged(let status, let data, let etag):
            return (data, Self.response(request, status, headers: ["ETag": etag]))
        case .failure(let code):
            throw URLError(code)
        }
    }

    func stream(_ request: URLRequest) -> StreamConnection {
        record(request)
        let reply = nextStream()
        let parts = AsyncThrowingStream<StreamPart, Error> { continuation in
            guard let reply else {
                continuation.finish(throwing: URLError(.cannotConnectToHost))
                return
            }
            continuation.yield(.response(Self.response(request, reply.status)))
            for chunk in reply.chunks {
                continuation.yield(.data(Data(chunk.utf8)))
            }
            continuation.finish()
        }
        return StreamConnection(parts: parts, cancel: {})
    }

    private static func response(
        _ request: URLRequest, _ status: Int, headers: [String: String] = [:]
    ) -> HTTPURLResponse {
        HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: headers)!
    }
}
