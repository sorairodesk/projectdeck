import Foundation

/// 企画と作業のカードに出すタグの決まり。Web の deck-ui（`crates/deck-ui/src/ui/widgets.rs`）と同じにする。
public enum CardTags {
    /// 出すタグ。列と同じ意味の `kanban:` と、P1 などの札で出す `priority:` は省く。
    public static func visible(_ tags: [Tag]?, limit: Int) -> [Tag] {
        let shown = (tags ?? []).filter { !$0.hasPrefix("kanban:") && !$0.hasPrefix("priority:") }
        return Array(shown.prefix(limit))
    }

    /// タグの文字の色。API はラベルの色を持たないので、名前から選ぶ。`needs:` は判断待ちの黄色。
    public static func color(of tag: Tag) -> ColorPair {
        if tag.hasPrefix("needs:") {
            return DeckColors.amber
        }
        let colors = [ContrastColors.info, ContrastColors.teal, ContrastColors.violet, ContrastColors.orange]
        return colors[tag.utf8.reduce(0) { $0 + Int($1) } % colors.count]
    }
}
