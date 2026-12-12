import DeckKit
import SwiftUI

#if os(macOS)
    import AppKit
#else
    import UIKit
#endif

/// 画面で使う色。値と意味は DeckKit の `DeckColors` と `PlateTone` にある。
/// 画面のファイルに色の数値や `.gray` などを直接書かず、ここの名前を使う。
enum Theme {
    static let background = Color(DeckColors.background)
    static let bar = Color(DeckColors.bar)
    static let surface = Color(DeckColors.surface)
    static let fill = Color(DeckColors.fill)
    static let sunken = Color(DeckColors.sunken)
    static let line = Color(DeckColors.line)
    static let strongLine = Color(DeckColors.strongLine)
    static let ink = Color(DeckColors.ink)
    static let ink2 = Color(DeckColors.ink2)
    static let ink3 = Color(DeckColors.ink3)
    static let link = Color(DeckColors.link)
    static let select = Color(DeckColors.select)
    static let onSelect = Color(DeckColors.onSelect)
    static let amber = Color(DeckColors.amber)
    static let amberFill = Color(DeckColors.amberFill)
    static let amberLine = Color(DeckColors.amberLine)
    static let red = Color(DeckColors.red)
    static let redFill = Color(DeckColors.redFill)

    static func accent(_ tone: PlateTone) -> Color { Color(tone.accent) }
    static func fill(_ tone: PlateTone) -> Color { Color(tone.fill) }
}

extension Color {
    init(_ pair: ColorPair) {
        #if os(macOS)
            self.init(
                nsColor: NSColor(name: nil) { appearance in
                    let isDark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
                    let value = isDark ? pair.dark : pair.light
                    return NSColor(
                        srgbRed: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
                        blue: CGFloat(value & 0xFF) / 255, alpha: 1)
                })
        #else
            self.init(
                uiColor: UIColor { traits in
                    let value = traits.userInterfaceStyle == .dark ? pair.dark : pair.light
                    return UIColor(
                        red: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
                        blue: CGFloat(value & 0xFF) / 255, alpha: 1)
                })
        #endif
    }
}

extension Appearance {
    /// `preferredColorScheme` に渡す値。端末に合わせるときは `nil`。
    var colorScheme: ColorScheme? {
        switch self {
        case .dark: return .dark
        case .light: return .light
        case .system: return nil
        }
    }
}

/// 色の土台（外観、リンクの色）を当てる。アプリの根と、Preview の見本に付ける。
private struct DeckTheme: ViewModifier {
    @AppStorage(Appearance.settingsKey) var appearance = Appearance.dark

    func body(content: Content) -> some View {
        content
            .tint(Theme.link)
            .preferredColorScheme(appearance.colorScheme)
    }
}

extension View {
    func deckTheme() -> some View {
        modifier(DeckTheme())
    }
}

private struct DeckNowKey: EnvironmentKey {
    static let defaultValue = Date()
}

extension EnvironmentValues {
    /// 経過時間と新しさの表示に使う今の時刻。30秒ごとに進む。
    var deckNow: Date {
        get { self[DeckNowKey.self] }
        set { self[DeckNowKey.self] = newValue }
    }
}
