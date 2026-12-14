import Foundation
import XCTest

@testable import DeckKit

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

@MainActor
final class CostPresentationTests: XCTestCase {
    private let utc = TimeZone(identifier: "UTC")!
    private let track = "tr6a1f0000-0123456789abcdef"

    private func ledger() throws -> CostLedger {
        try DeckJSON.decoder().decode(CostLedger.self, from: try fixture("cost_ledger"))
    }

    private func tally(_ micro: Int64, tokens: Int64 = 0, turns: UInt32 = 1) -> CostTally {
        CostTally(
            cost_micro_usd: micro, input_tokens: tokens, output_tokens: 0, cache_read_tokens: 0,
            turns: turns, sessions: 1)
    }

    func testTrackCostLineUsesTheTrackRow() throws {
        XCTAssertEqual(
            CostPresentation.trackCostLine(try ledger(), track: track, timeZone: utc),
            "12/7〜12/14：$9.80・ターン 3・セッション 1（Deck の費用の 53.2%）")
    }

    func testTrackCostLineSaysWhenTheTrackDidNotRun() throws {
        XCTAssertEqual(
            CostPresentation.trackCostLine(try ledger(), track: "other", timeZone: utc),
            "12/7〜12/14：この Track で Deck が動かした分はない")
    }

    func testPeriodEndsTheDayBeforeUntilAtMidnight() throws {
        let tokyo = TimeZone(identifier: "Asia/Tokyo")!
        let base = try ledger()
        let midnight = CostLedger(
            generated_at: base.generated_at, since: date("2026-12-06T15:00:00Z"),
            until: date("2026-12-13T15:00:00Z"), total: base.total, by_project: [], by_track: [],
            by_executor: [])
        XCTAssertTrue(
            CostPresentation.trackCostLine(midnight, track: track, timeZone: tokyo).hasPrefix("12/7〜12/13："))
    }

    func testUsdMatchesTheWebFormat() {
        XCTAssertEqual(CostPresentation.usd(0), "$0")
        XCTAssertEqual(CostPresentation.usd(-5), "$0")
        XCTAssertEqual(CostPresentation.usd(4_000), "$0.01 未満")
        XCTAssertEqual(CostPresentation.usd(18_420_000), "$18.42")
        XCTAssertEqual(CostPresentation.usd(1_050_000), "$1.05")
        XCTAssertEqual(CostPresentation.usd(999_990_000), "$999.99")
        XCTAssertEqual(CostPresentation.usd(1_234_560_000), "$1,235")
        XCTAssertEqual(CostPresentation.usd(12_345_600_000), "$12,346")
    }

    func testShareFallsBackToTokensWithoutCost() {
        XCTAssertEqual(CostPresentation.share(tally(1), of: tally(4)), 250)
        XCTAssertEqual(CostPresentation.share(tally(0, tokens: 1), of: tally(0, tokens: 3)), 333)
        XCTAssertEqual(CostPresentation.share(tally(0), of: tally(0)), 0)
        XCTAssertEqual(CostPresentation.share(tally(9), of: tally(4)), 1000)
    }

    func testClientAsksForTheDefaultPeriod() async throws {
        let transport = FakeTransport([.status(200, try fixture("cost_ledger"))])
        let client = DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport)

        let fetched = try await client.costLedger()

        XCTAssertEqual(fetched.by_track.first?.track, track)
        XCTAssertEqual(transport.requests[0].httpMethod, "GET")
        XCTAssertEqual(transport.requests[0].url?.absoluteString, "http://deck.example/v2/cost-ledger")
    }

    func testClientSendsThePeriod() async throws {
        let transport = FakeTransport([.status(200, try fixture("cost_ledger"))])
        let client = DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport)

        _ = try await client.costLedger(since: date("2026-12-07T06:00:00Z"))

        XCTAssertEqual(
            transport.requests[0].url?.absoluteString,
            "http://deck.example/v2/cost-ledger?since=2026-12-07T06:00:00Z")
    }

    func testModelReportsAFailureInTheLine() async throws {
        let model = DeckModel(
            client: DeckAPIClient(
                baseURL: URL(string: "http://deck.example")!,
                transport: FakeTransport([.status(500, Data())])))

        let line = await model.trackCostLine(track)

        XCTAssertEqual(line, "費用の台帳を取得できません：サービスが失敗を返しました（HTTP 500）")
        XCTAssertNil(model.notice)
    }
}
