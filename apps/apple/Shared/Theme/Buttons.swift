import DeckKit
import SwiftUI

/// 横幅いっぱいに並べる操作のボタン。
struct DeckButtonStyle: ButtonStyle {
    enum Kind {
        case primary
        case secondary
        case danger
    }

    var kind: Kind = .secondary
    @Environment(\.isEnabled) var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.subheadline.weight(.semibold))
            .lineLimit(1)
            .frame(maxWidth: .infinity, minHeight: 44)
            .padding(.horizontal, DesignSpace.s4)
            .foregroundStyle(kind == .primary ? Theme.onSelect : kind == .danger ? Theme.red : Theme.ink)
            .background(kind == .primary ? Theme.select : Theme.fill, in: RoundedRectangle(cornerRadius: DesignRadius.card))
            .opacity(isEnabled ? (configuration.isPressed ? 0.7 : 1) : 0.4)
    }
}

/// プレートの下に並べる入口のボタン。アイコンと短い言葉を暗い下地に置き、44pt 以上で押せる。
struct EntryButtonStyle: ButtonStyle {
    enum Kind {
        case requirements
        case pr
        case chat
    }

    let kind: Kind
    @Environment(\.isEnabled) var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .labelStyle(EntryLabelStyle(icon: color))
            .font(.caption)
            .foregroundStyle(Theme.ink2)
            .padding(.horizontal, DesignSpace.s4)
            .frame(minWidth: 44, minHeight: 44)
            .background(Theme.sunken, in: RoundedRectangle(cornerRadius: DesignRadius.control))
            .contentShape(RoundedRectangle(cornerRadius: DesignRadius.control))
            .opacity(isEnabled ? (configuration.isPressed ? 0.7 : 1) : 0.4)
    }

    private var color: Color {
        switch kind {
        case .requirements: return Theme.accent(.todo)
        case .pr: return Theme.accent(.preview)
        case .chat: return Theme.link
        }
    }
}

private struct EntryLabelStyle: LabelStyle {
    let icon: Color

    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: DesignSpace.s3) {
            configuration.icon.font(.body).foregroundStyle(icon)
            configuration.title
        }
    }
}

/// 入口の並び。横に収まらなければ（大きい文字の設定など）縦に積む。
struct EntryRow<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: DesignSpace.s4) { content }
            VStack(alignment: .leading, spacing: DesignSpace.s4) { content }
        }
    }
}
