import Foundation
import XCTest

@testable import DeckKit

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

@MainActor
final class OrcaTests: XCTestCase {
    private let base = URL(string: "http://deck.example")!

    private func model(_ transport: any DeckTransport) -> OrcaModel {
        OrcaModel(client: OrcaClient(baseURL: base, transport: transport))
    }

    func testRoutesMatch() throws {
        struct Entry: Decodable, Equatable {
            let name: String
            let method: String
            let path: String
        }
        let expected = try JSONDecoder().decode([Entry].self, from: fixture("orca_routes"))
        let actual = OrcaRoute.allCases.map { Entry(name: $0.name, method: $0.method, path: $0.template) }
        XCTAssertEqual(actual, expected)
    }

    func testRequestsAreReadsWithDetailAndETag() async throws {
        let transport = FakeTransport([.status(304, Data())])
        let client = OrcaClient(baseURL: base, transport: transport)
        let result = try await client.conversation(
            "00000000-0000-4000-8000-000000000001", detail: .full, ifNoneMatch: "\"orca-1\"")
        guard case .notModified = result else { return XCTFail("304") }
        let request = try XCTUnwrap(transport.requests.first)
        XCTAssertEqual(request.httpMethod, "GET")
        XCTAssertEqual(
            request.url?.absoluteString,
            "http://deck.example/v2/orca/agents/00000000-0000-4000-8000-000000000001/conversation?detail=full")
        XCTAssertEqual(request.value(forHTTPHeaderField: "If-None-Match"), "\"orca-1\"")
    }

    func testFailureKeepsTheListAndMarksItStale() async throws {
        let transport = FakeTransport([
            .status(200, try fixture("orca_overview")),
            .status(200, try fixture("orca_question_list")),
            .failure(.notConnectedToInternet),
        ])
        let model = model(transport)
        await model.refresh()
        XCTAssertNil(model.failure)
        XCTAssertEqual(model.questions.count, 1)
        let fetchedAt = date("2026-12-01T09:30:00Z")
        XCTAssertFalse(model.isStale(now: fetchedAt.addingTimeInterval(1)))
        XCTAssertTrue(model.isStale(now: fetchedAt.addingTimeInterval(301)))

        await model.refresh()
        XCTAssertNotNil(model.failure)
        XCTAssertEqual(model.overview?.agents.count, 2)
        XCTAssertTrue(model.isStale(now: Date()))
        // 一覧が取れないときは、判断待ちを取りに行かない。
        XCTAssertEqual(transport.requests.count, 3)
    }

    func testGroupsByBot() throws {
        let overview = OrcaSample.overview(now: Date())
        let groups = OrcaPresentation.groups(overview)
        XCTAssertEqual(groups.map(\.title), ["garden-dot"])
        XCTAssertEqual(groups[0].chats.count, 1)
        XCTAssertEqual(groups[0].workers.count, 1)
        XCTAssertEqual(groups[0].closed.count, 1)
        let waiting = OrcaPresentation.status(of: groups[0].workers[0], stale: false)
        XCTAssertEqual(waiting.plate, .waiting)
        XCTAssertEqual(OrcaPresentation.status(of: groups[0].workers[0], stale: true).label, "未確認")
        XCTAssertEqual(OrcaPresentation.status(of: groups[0].closed[0], stale: false).label, "閉じた")
    }

    func testSampleTransportServesTheWindow() async throws {
        let model = OrcaModel(
            client: OrcaClient(baseURL: URL(string: "http://sample.invalid")!, transport: SampleTransport()))
        await model.refresh()
        XCTAssertNil(model.failure)
        let agent = try XCTUnwrap(model.overview?.agents.first)
        await model.loadConversation(agent.id)
        XCTAssertEqual(model.conversations[agent.id]?.entries.count, 5)
        XCTAssertEqual(model.openAgent(inWorkspace: agent.workspace.path)?.id, agent.id)
        XCTAssertNil(model.openAgent(inWorkspace: "/sample/elsewhere"))
    }

    func testOverviewCacheRoundtrip() throws {
        let cache = OrcaOverviewCache(directory: tempDir(), server: base)
        let overview = try DeckJSON.decoder().decode(OrcaOverview.self, from: fixture("orca_overview"))
        try cache.save(overview)
        let loaded = try XCTUnwrap(cache.load())
        XCTAssertEqual(loaded.fetched_at, date("2026-12-01T09:30:00Z"))
        XCTAssertEqual(loaded.agents.count, overview.agents.count)
    }

    func testModelLoadsOverviewFromCache() throws {
        let cache = OrcaOverviewCache(directory: tempDir(), server: base)
        let overview = try DeckJSON.decoder().decode(OrcaOverview.self, from: fixture("orca_overview"))
        try cache.save(overview)
        // No network: FakeTransport() has no replies
        let m = OrcaModel(
            client: OrcaClient(baseURL: base, transport: FakeTransport()), cache: cache)
        XCTAssertNotNil(m.overview)
        XCTAssertEqual(m.lastFetched, date("2026-12-01T09:30:00Z"))
        XCTAssertFalse(m.isStale(now: date("2026-12-01T09:30:01Z")))
    }

    private func tempDir() -> URL {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        return dir
    }
}
