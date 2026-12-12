import Foundation
import XCTest

@testable import DeckKit

final class FreshnessTests: XCTestCase {
    private let generatedAt = date("2026-12-01T09:30:00Z")

    func testFreshBecomesStaleAtTheBoundary() {
        XCTAssertEqual(
            Freshness.fresh.forDisplay(generatedAt: generatedAt, now: generatedAt.addingTimeInterval(299)), .fresh)
        // 秒より細かい部分は切り捨てるので、299.9 秒はまだ新しい。
        XCTAssertEqual(
            Freshness.fresh.forDisplay(generatedAt: generatedAt, now: generatedAt.addingTimeInterval(299.9)), .fresh)
        XCTAssertEqual(
            Freshness.fresh.forDisplay(generatedAt: generatedAt, now: generatedAt.addingTimeInterval(300)), .stale)
    }

    func testStaleAndUnobservedStay() {
        let later = generatedAt.addingTimeInterval(3600)
        XCTAssertEqual(Freshness.stale.forDisplay(generatedAt: generatedAt, now: generatedAt), .stale)
        XCTAssertEqual(Freshness.unobserved.forDisplay(generatedAt: generatedAt, now: later), .unobserved)
    }
}
