import DeckKit
import SwiftUI

/// 状態のバッジ。記号と短い言葉を、状態の色で暗い下地に置く。
struct StatusBadgeView: View {
    let badge: StatusBadge

    var body: some View {
        Label(badge.label, systemImage: badge.symbol)
            .labelStyle(CompactLabelStyle())
            .font(.caption.weight(badge.tone == .attention || badge.tone == .failure ? .semibold : .regular))
            .foregroundStyle(Theme.accent(badge.plate))
            .padding(.horizontal, DesignSpace.s4)
            .padding(.vertical, DesignSpace.s1)
            .background(Theme.sunken, in: RoundedRectangle(cornerRadius: DesignRadius.chip))
            .overlay(
                RoundedRectangle(cornerRadius: DesignRadius.chip)
                    .strokeBorder(Theme.accent(badge.plate).opacity(badge.tone == .attention ? DesignMix.borderSoft : 0)))
    }
}

struct CompactLabelStyle: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: DesignSpace.s2) {
            configuration.icon
            configuration.title
        }
    }
}

/// 枠付きの小さい札（優先度、役割、推奨など）。`amber` は判断待ち。
struct TagView: View {
    let text: String
    var amber = false

    var body: some View {
        Text(text)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(amber ? Theme.amber : Theme.ink2)
            .padding(.horizontal, DesignSpace.s3)
            .padding(.vertical, DesignSpace.s1)
            .background(amber ? Theme.amberFill : Theme.sunken, in: RoundedRectangle(cornerRadius: DesignRadius.chip))
            .overlay(RoundedRectangle(cornerRadius: DesignRadius.chip).strokeBorder(amber ? Theme.amberLine : Theme.strongLine))
    }
}

/// 判断待ちを知らせる、黄色の丸と言葉。
struct WaitingLine: View {
    let text: String

    var body: some View {
        HStack(spacing: DesignSpace.s3) {
            ToneDot(.waiting, size: 8)
            Text(text).font(.caption.weight(.semibold)).foregroundStyle(Theme.amber)
        }
    }
}
