import XCTest

@testable import DeckKit

final class CardTagsTests: XCTestCase {
    func testColumnAndPriorityTagsAreHidden() {
        let tags = ["kanban:todo", "priority:1", "idea", "type:spike", "needs:decision", "review:x"]
        XCTAssertEqual(CardTags.visible(tags, limit: 6), ["idea", "type:spike", "needs:decision", "review:x"])
        XCTAssertEqual(CardTags.visible(tags, limit: 3), ["idea", "type:spike", "needs:decision"])
        XCTAssertEqual(CardTags.visible(nil, limit: 3), [])
    }

    func testColorsAreTheSameAsTheWeb() {
        XCTAssertEqual(CardTags.color(of: "needs:decision"), DeckColors.amber)
        // 名前のバイトの和を4で割った余りで選ぶ。"idea" は 403 なので4番目。
        // 高いコントラストの色も Web の tokens.css（--orange: #f6c299）と同じ。
        XCTAssertEqual(
            CardTags.color(of: "idea"),
            ColorPair(light: 0x8F5320, dark: 0xD29461, contrast: 0xF6C299)
        )
    }
}
