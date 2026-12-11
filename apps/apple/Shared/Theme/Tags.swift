import DeckKit
import SwiftUI

/// カードのタグの並び。色の付いた小さい文字で、収まらなければ折り返す。出すタグがなければ何も出さない。
struct TagList: View {
    private let tags: [DeckKit.Tag]

    init(_ tags: [DeckKit.Tag]?, limit: Int) {
        self.tags = CardTags.visible(tags, limit: limit)
    }

    var body: some View {
        if !tags.isEmpty {
            Text(line).font(.caption2)
        }
    }

    private var line: AttributedString {
        tags.reduce(into: AttributedString()) { line, tag in
            if !line.characters.isEmpty {
                line += AttributedString("  ")
            }
            var part = AttributedString(tag)
            part.foregroundColor = Color(CardTags.color(of: tag))
            line += part
        }
    }
}
