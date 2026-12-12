import Foundation
import XCTest

@testable import DeckKit

final class SSEParserTests: XCTestCase {
    func testReadsMessagesSplitAnywhere() {
        let text = ": keep-alive\r\n\r\nid: 12\ndata: {\"a\":\ndata: \"日本語\"}\n\nretry: 1500\ndata:x\n\n"
        var parser = SSEParser()
        var items: [SSEItem] = []
        // 1バイトずつ渡しても（CRLF や UTF-8 の途中で切れても）同じになる。
        for byte in Data(text.utf8) {
            items += parser.feed(Data([byte]))
        }
        XCTAssertEqual(
            items,
            [
                .comment,
                .message(id: "12", data: "{\"a\":\n\"日本語\"}"),
                .retry(milliseconds: 1500),
                .message(id: nil, data: "x"),
            ])
    }

    func testUnfinishedMessageIsNotDelivered() {
        var parser = SSEParser()
        XCTAssertEqual(parser.feed(Data("id: 1\ndata: half\n".utf8)), [])
    }
}
