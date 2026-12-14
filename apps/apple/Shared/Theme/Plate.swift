import DeckKit
import SwiftUI

extension View {
    /// 色の付かない板。中身を読むためのまとまりに使う。
    func cardStyle(border: Color = Theme.line) -> some View {
        modifier(DensityPadding())
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.surface, in: RoundedRectangle(cornerRadius: DesignRadius.card))
            .overlay(RoundedRectangle(cornerRadius: DesignRadius.card).strokeBorder(border))
    }

    /// 色の付いたプレート。企画は列の色、作業とセッションは Claude の状態の色にする。
    /// `strength` は枠の色の濃さ。
    func plateStyle(_ tone: PlateTone, strength: Double = DesignMix.borderSoft) -> some View {
        modifier(DensityPadding())
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.fill(tone), in: RoundedRectangle(cornerRadius: DesignRadius.card))
            .overlay(
                RoundedRectangle(cornerRadius: DesignRadius.card).strokeBorder(Theme.accent(tone).opacity(strength), lineWidth: DesignBorder.plate))
    }

    /// 画面の地の色。`ScrollView`、`List`、`Form` の画面に付ける。iPhone はバーの色も揃える。
    func deckScreen() -> some View {
        let screen = scrollContentBackground(.hidden).background(Theme.background)
        #if os(iOS)
            return screen.toolbarBackground(Theme.bar, for: .navigationBar, .tabBar)
        #else
            return screen
        #endif
    }

    /// `List` と `Form` の行の下地。`Section` か行に付ける。
    func deckRow(_ background: Color = Theme.surface) -> some View {
        listRowBackground(background).listRowSeparatorTint(Theme.line)
    }
}

/// 板とプレートの内側の余白。設定の「表示の密度」（#238）で詰めたり広げたりする。
private struct DensityPadding: ViewModifier {
    @AppStorage(Density.settingsKey) private var density = Density.standard.rawValue

    func body(content: Content) -> some View {
        content.padding(Density.stored(density).cardPadding)
    }
}
