import DeckKit
import SwiftUI

/// コードの字体（#265）を当てる。設定で選んだ字体を、文字の種類の大きさで使い、Dynamic Type に合わせて伸ばす。
private struct CodeFontStyle: ViewModifier {
    let style: Font.TextStyle
    @AppStorage(CodeFont.settingsKey) var raw = CodeFont.standard.rawValue

    func body(content: Content) -> some View {
        content.font(Font.code(CodeFont.stored(raw, isMac: CodeFontStyle.isMac), style: style))
    }

    #if os(macOS)
        static let isMac = true
    #else
        static let isMac = false
    #endif
}

extension Font {
    /// 選んだコードの字体。標準はシステムの等幅。
    static func code(_ font: CodeFont, style: Font.TextStyle) -> Font {
        guard let name = font.fontName else { return .system(style, design: .monospaced) }
        return .custom(name, size: baseSize(style), relativeTo: style)
    }

    /// 文字の種類の標準の大きさ（Dynamic Type の「標準」のとき）。
    private static func baseSize(_ style: Font.TextStyle) -> CGFloat {
        #if os(macOS)
            switch style {
            case .largeTitle: return 26
            case .title: return 22
            case .title2: return 17
            case .title3: return 15
            case .headline, .body: return 13
            case .callout: return 12
            case .subheadline, .footnote, .caption: return 11
            case .caption2: return 10
            @unknown default: return 13
            }
        #else
            switch style {
            case .largeTitle: return 34
            case .title: return 28
            case .title2: return 22
            case .title3: return 20
            case .headline, .body: return 17
            case .callout: return 16
            case .subheadline: return 15
            case .footnote: return 13
            case .caption: return 12
            case .caption2: return 11
            @unknown default: return 17
            }
        #endif
    }
}

extension View {
    /// コードの表示に、設定で選んだ字体を当てる。
    func codeFont(_ style: Font.TextStyle) -> some View {
        modifier(CodeFontStyle(style: style))
    }
}
