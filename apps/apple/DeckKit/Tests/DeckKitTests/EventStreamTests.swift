import Foundation
import XCTest

@testable import DeckKit

final class EventStreamTests: XCTestCase {
    private let retry = RetryPolicy(initial: 0.01, maximum: 0.02)

    private func message(rev: Int, kind: String, data: String, id: Bool = true) -> String {
        let idLine = id ? "id: \(rev)\n" : ""
        let json = #"{"rev":\#(rev),"at":"2026-12-01T09:30:00Z","event":{"kind":"\#(kind)","data":\#(data)}}"#
        return "\(idLine)data: \(json)\n\n"
    }

    private func collect(_ transport: FakeTransport, since: Rev?) async -> [EventStreamItem] {
        let client = DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport)
        var items: [EventStreamItem] = []
        for await item in client.events(since: since, retry: retry) {
            items.append(item)
        }
        return items
    }

    func testReconnectsFromTheLastID() async {
        let delta = #"{"session":"s","text":"途中"}"#
        let transport = FakeTransport(streams: [
            .init(chunks: [
                ": keep-alive\n\n",
                message(rev: 11, kind: "something_new", data: "{}"),
                // id のない出来事では、続きの位置を進めない。
                message(rev: 15, kind: "message_delta", data: delta, id: false),
            ]),
            .init(chunks: [message(rev: 20, kind: "gap", data: #"{"since":11,"reason":"古い"}"#, id: false)]),
        ])

        let items = await collect(transport, since: 10)

        XCTAssertEqual(
            transport.requests.map { $0.url?.query }, ["since=10&detail=summary", "since=11&detail=summary"])
        XCTAssertEqual(items.count, 7, "\(items)")
        XCTAssertEqual(items[0], .connected)
        guard case .keepAlive = items[1] else { return XCTFail("\(items[1])") }
        guard case .event(let unknown) = items[2] else { return XCTFail("\(items[2])") }
        XCTAssertEqual(unknown.event, .unknown(kind: "something_new"))
        guard case .event = items[3] else { return XCTFail("\(items[3])") }
        guard case .disconnected = items[4] else { return XCTFail("\(items[4])") }
        XCTAssertEqual(items[5], .connected)
        XCTAssertEqual(items[6], .resync(reason: "古い"))
    }

    /// 黙って切れた接続に60秒以内に気づく。サービスのコメント行（30秒ごと）が1回遅れただけでは切らない（#61）。
    func testASilentConnectionIsGivenUpWithinAMinute() async throws {
        let transport = FakeTransport(streams: [.init(status: 400)])
        _ = await collect(transport, since: 10)
        let silence = try XCTUnwrap(transport.requests.first).timeoutInterval
        XCTAssertGreaterThan(silence, 30 + 10)
        XCTAssertLessThan(silence + RetryPolicy().initial, 60)
    }

    func testClientErrorStatusEndsTheStream() async {
        let items = await collect(FakeTransport(streams: [.init(status: 400)]), since: nil)
        XCTAssertEqual(items, [.failed(.http(status: 400))])
    }

    func testUnreadableEventAsksForResync() async {
        let transport = FakeTransport(streams: [.init(chunks: ["data: not json\n\n"])])
        let items = await collect(transport, since: nil)
        XCTAssertEqual(items.count, 2, "\(items)")
        guard case .resync = items[1] else { return XCTFail("\(items)") }
    }
}
