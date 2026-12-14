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
                    let systemHigh =
                        appearance.bestMatch(from: [
                            .aqua, .darkAqua, .accessibilityHighContrastAqua, .accessibilityHighContrastDarkAqua,
                        ]).map { $0 == .accessibilityHighContrastAqua || $0 == .accessibilityHighContrastDarkAqua }
                        ?? false
                    let value = pair.value(isDark: isDark, highContrast: DisplayPreference.usesContrast(systemHigh))
                    return NSColor(
                        srgbRed: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
                        blue: CGFloat(value & 0xFF) / 255, alpha: 1)
                })
        #else
            self.init(
                uiColor: UIColor { traits in
                    let value = pair.value(
                        isDark: traits.userInterfaceStyle == .dark,
                        highContrast: DisplayPreference.usesContrast(traits.accessibilityContrast == .high))
                    return UIColor(
                        red: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
                        blue: CGFloat(value & 0xFF) / 255, alpha: 1)
                })
        #endif
    }
}

/// 端末に保存した表示の好み（#265）。色を決めるたびに読む（色は画面の外の定数なので、環境から渡せない）。
enum DisplayPreference {
    static func usesContrast(_ systemHighContrast: Bool) -> Bool {
        Appearance.stored(UserDefaults.standard.string(forKey: Appearance.settingsKey))
            .usesContrast(systemHighContrast: systemHighContrast)
    }
}

extension Appearance {
    /// `preferredColorScheme` に渡す値。端末に合わせるときは `nil`。高いコントラストは暗い配色をもとにする。
    var colorScheme: ColorScheme? {
        switch self {
        case .dark, .contrast: return .dark
        case .light: return .light
        case .system: return nil
        }
    }
}

/// 色の土台（外観、リンクの色）を当てる。アプリの根と、Preview の見本に付ける。
private struct DeckTheme: ViewModifier {
    @AppStorage(Appearance.settingsKey) var appearance = Appearance.dark

    func body(content: Content) -> some View {
        #if os(macOS)
            // Mac では、高いコントラストを入れ切りしたときに ModelHost が画面を作り直す（モデルは作り直さない）。
            content
                .tint(Theme.link)
                .preferredColorScheme(appearance.colorScheme)
        #else
            // iPhone では、端末の「コントラストを上げる」と同じ印を画面に付け、色を決め直させる。
            content
                .tint(Theme.link)
                .preferredColorScheme(appearance.colorScheme)
                .background(ContrastTraitOverride(on: appearance == .contrast))
        #endif
    }
}

#if os(iOS)
    /// 高いコントラストを選んだとき、ウインドウのシーンに「コントラストを上げる」の印を重ねる（iOS 17）。
    /// 外せば端末の設定に戻る。
    private struct ContrastTraitOverride: UIViewRepresentable {
        let on: Bool

        func makeUIView(context: Context) -> TraitView { TraitView() }

        func updateUIView(_ view: TraitView, context: Context) {
            view.on = on
            view.apply()
        }

        final class TraitView: UIView {
            var on = false

            override func didMoveToWindow() {
                super.didMoveToWindow()
                apply()
            }

            func apply() {
                guard let scene = window?.windowScene else { return }
                if on {
                    scene.traitOverrides.accessibilityContrast = .high
                } else if scene.traitOverrides.contains(UITraitAccessibilityContrast.self) {
                    scene.traitOverrides.remove(UITraitAccessibilityContrast.self)
                }
            }
        }
    }
#endif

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
