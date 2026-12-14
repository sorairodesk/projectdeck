import XCTest

@testable import DeckKit

/// 表示の密度（#238）。Web の `theme::Density`（#642）と同じ名前・同じ値か。
final class DensityTests: XCTestCase {
    func testStoredNamesAndDefaultMatchTheWeb() {
        XCTAssertEqual(Density.allCases.map(\.rawValue), ["compact", "standard", "focus"])
        XCTAssertEqual(Density.stored(nil), .standard)
        XCTAssertEqual(Density.stored("dense"), .standard)
        for density in Density.allCases {
            XCTAssertEqual(Density.stored(density.rawValue), density)
        }
        XCTAssertEqual(Density.allCases.map(\.label), ["詰める（補足は畳む）", "標準", "集中（ゆったり・全部開く）"])
    }

    func testOnlySpacingChangesWithTheSameValuesAsTokensCss() {
        // tokens.css：--card-pad は space-4/5/6、--row-pad は space-3/4/5、--list-scale は 0.5/1/1.5
        XCTAssertEqual(Density.allCases.map(\.cardPadding), [8, 12, 16])
        XCTAssertEqual(Density.allCases.map(\.rowPadding), [6, 8, 12])
        XCTAssertEqual(Density.allCases.map(\.listScale), [0.5, 1, 1.5])
        XCTAssertEqual(Density.compact.listSpacing(10), 5)
        XCTAssertEqual(Density.focus.listSpacing(10), 15)
        // 標準は今までの余白のまま
        XCTAssertEqual(Density.standard.cardPadding, DesignSpace.s5)
        XCTAssertEqual(Density.standard.listSpacing(10), 10)
    }

    func testOnlyCompactFoldsTheDetails() {
        XCTAssertEqual(Density.allCases.map(\.showsDetails), [false, true, true])
    }
}
