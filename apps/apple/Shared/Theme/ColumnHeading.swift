import DeckKit
import SwiftUI

/// 色の丸。
struct ToneDot: View {
    let tone: PlateTone
    /// 本文の大きさのときの直径。文字の大きさの設定に合わせて伸びる。
    @ScaledMetric var size: CGFloat

    init(_ tone: PlateTone, size: CGFloat = 10) {
        self.tone = tone
        _size = ScaledMetric(wrappedValue: size, relativeTo: .body)
    }

    var body: some View {
        Circle()
            .fill(Theme.accent(tone))
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}

/// 列や区切りの見出し。色の丸と大きい名前と件数、その下に色の線。
struct ColumnHeading: View {
    let title: String
    let count: Int?
    let tone: PlateTone

    init(_ title: String, count: Int? = nil, tone: PlateTone) {
        self.title = title
        self.count = count
        self.tone = tone
    }

    init(_ column: DeckKit.Column, count: Int) {
        self.init(Presentation.columnTitle(column), count: count, tone: .column(column))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: DesignSpace.s3) {
            HStack(spacing: DesignSpace.s4) {
                ToneDot(tone, size: 12)
                Text(title).font(.title3.weight(.semibold)).foregroundStyle(Theme.accent(tone))
                if let count {
                    Text("\(count)").font(.subheadline).foregroundStyle(Theme.ink3)
                }
                Spacer(minLength: 0)
            }
            Capsule().fill(Theme.accent(tone).opacity(DesignMix.borderSoft)).frame(height: DesignBorder.accent)
        }
        .textCase(nil)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
    }
}
