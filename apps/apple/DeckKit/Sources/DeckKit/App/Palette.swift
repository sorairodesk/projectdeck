import Foundation

/// 明るい配色と暗い配色の組。値は 0xRRGGBB。
public struct ColorPair: Sendable, Equatable {
    public let light: UInt32
    public let dark: UInt32
    /// 高いコントラストの配色（#265）。暗い配色をもとに、面を黒に、文字を白に寄せる。
    /// 決めていない色は暗い配色のまま。
    public let contrast: UInt32

    public init(light: UInt32, dark: UInt32, contrast: UInt32? = nil) {
        self.light = light
        self.dark = dark
        self.contrast = contrast ?? dark
    }

    /// 高いコントラストの値を足した組。
    public func withContrast(_ value: UInt32) -> ColorPair {
        ColorPair(light: light, dark: dark, contrast: value)
    }

    /// 画面で使う値。高いコントラストは暗い配色のときだけ使う（明るい配色のままコントラストを上げる
    /// 端末の設定では、明るい配色を使う。明るい配色も 4.5:1 以上ある）。
    public func value(isDark: Bool, highContrast: Bool) -> UInt32 {
        guard isDark else { return light }
        return highContrast ? contrast : dark
    }
}

/// 高いコントラストの配色の値（#265）。Web の tokens.css の `[data-theme="contrast"]` と同じ値で、
/// 文字は面に対して 7:1 以上（WCAG 1.4.6）。`PaletteTests` で確かめる。
enum ContrastColors {
    static let surfacePage = DesignColors.surfacePage.withContrast(0x050505)
    static let surfaceBar = DesignColors.surfaceBar.withContrast(0x000000)
    static let surfacePanel = DesignColors.surfacePanel.withContrast(0x0F0F10)
    static let surfaceControl = DesignColors.surfaceControl.withContrast(0x1A1A1C)
    static let surfaceSunken = DesignColors.surfaceSunken.withContrast(0x000000)
    static let ink = DesignColors.ink.withContrast(0xFFFFFF)
    static let inkMuted = DesignColors.inkMuted.withContrast(0xECECEE)
    static let inkSubtle = DesignColors.inkSubtle.withContrast(0xD2D2D6)
    static let link = DesignColors.link.withContrast(0xA9D2FF)
    /// 線は太くせずに濃くする（白の 32%・55% を黒に重ねた色）。
    static let line = DesignColors.line.withContrast(0x525252)
    static let lineStrong = DesignColors.lineStrong.withContrast(0x8C8C8C)
    /// 主ボタンの下地。白い文字が 7:1 を超えるように、暗い配色より少し暗くする。
    static let accent = DesignColors.accent.withContrast(0x175554)
    static let onAccent = DesignColors.onAccent.withContrast(0xFFFFFF)
    static let info = DesignColors.info.withContrast(0x9FD0FF)
    static let infoFill = DesignColors.infoFill.withContrast(0x0B1A2B)
    static let violet = DesignColors.violet.withContrast(0xD8C8FF)
    static let violetFill = DesignColors.violetFill.withContrast(0x1A1330)
    static let warn = DesignColors.warn.withContrast(0xFFD885)
    static let warnFill = DesignColors.warnFill.withContrast(0x241A05)
    static let warnLine = DesignColors.warnLine.withContrast(0xE0B453)
    static let ok = DesignColors.ok.withContrast(0x8BFFBF)
    static let okFill = DesignColors.okFill.withContrast(0x062217)
    static let danger = DesignColors.danger.withContrast(0xFFAAA2)
    static let dangerFill = DesignColors.dangerFill.withContrast(0x2A0C10)
    static let idle = DesignColors.idle.withContrast(0xD6CFF0)
    static let idleFill = DesignColors.idleFill.withContrast(0x151526)
    static let neutralFill = DesignColors.neutralFill.withContrast(0x141416)
    static let teal = DesignColors.teal.withContrast(0x78ECD0)
    static let orange = DesignColors.orange.withContrast(0xF6C299)
}

/// 画面の色。値は `design/tokens.json` から生成した `DesignColors` を使い、ここは画面での呼び名を決める。
public enum DeckColors {
    public static let background = ContrastColors.surfacePage
    /// ナビゲーションバー、タブバー、Mac の左の列。
    public static let bar = ContrastColors.surfaceBar
    public static let surface = ContrastColors.surfacePanel
    public static let fill = ContrastColors.surfaceControl
    /// 状態のバッジと入口のアイコンの下地。
    public static let sunken = ContrastColors.surfaceSunken
    public static let line = ContrastColors.line
    public static let strongLine = ContrastColors.lineStrong
    public static let ink = ContrastColors.ink
    public static let ink2 = ContrastColors.inkMuted
    public static let ink3 = ContrastColors.inkSubtle
    /// リンクと、押せる文字。
    public static let link = ContrastColors.link
    /// 主ボタンと、入れたスイッチ。
    public static let select = ContrastColors.accent
    public static let onSelect = ContrastColors.onAccent
    public static let amber = ContrastColors.warn
    public static let amberFill = ContrastColors.warnFill
    public static let amberLine = ContrastColors.warnLine
    public static let red = ContrastColors.danger
    public static let redFill = ContrastColors.dangerFill
}

/// プレート、列の見出し、状態のバッジに付ける色の種類。
public enum PlateTone: CaseIterable, Sendable, Equatable {
    // 列の色
    case idea
    case todo
    case inProgress
    case preview
    case done
    // Claude の状態の色
    case working
    case waiting
    case finished
    case failed
    case resting
    /// 観測がないか古い。
    case unknown

    public static func column(_ column: Column) -> PlateTone {
        switch column {
        case .idea: return .idea
        case .todo: return .todo
        case .inProgress: return .inProgress
        case .preview: return .preview
        case .done: return .done
        }
    }

    /// 枠、文字、丸、線の色。
    public var accent: ColorPair {
        switch self {
        case .idea: return ContrastColors.violet
        case .todo: return ContrastColors.info
        case .inProgress: return ContrastColors.warn
        case .preview: return ContrastColors.violet
        case .done: return ContrastColors.ok
        case .working: return ContrastColors.ok
        case .waiting: return ContrastColors.warn
        case .finished: return ContrastColors.info
        case .failed: return ContrastColors.danger
        case .resting: return ContrastColors.idle
        case .unknown: return ContrastColors.inkSubtle
        }
    }

    /// プレートの下地。
    public var fill: ColorPair {
        switch self {
        case .idea: return ContrastColors.violetFill
        case .todo: return ContrastColors.infoFill
        case .inProgress: return ContrastColors.warnFill
        case .preview: return ContrastColors.violetFill
        case .done: return ContrastColors.okFill
        case .working: return ContrastColors.okFill
        case .waiting: return ContrastColors.warnFill
        case .finished: return ContrastColors.infoFill
        case .failed: return ContrastColors.dangerFill
        case .resting: return ContrastColors.idleFill
        case .unknown: return ContrastColors.neutralFill
        }
    }
}

/// 外観の設定。既定は暗い配色。
public enum Appearance: String, CaseIterable, Sendable {
    case dark
    case light
    /// 高いコントラスト（#265）。暗い配色をもとにした黒地。
    case contrast
    /// 端末に合わせる。端末で「コントラストを上げる」を入れていて暗い配色なら、高いコントラストにする。
    case system

    public static let settingsKey = "appearance"

    public var label: String {
        switch self {
        case .dark: return "ダーク"
        case .light: return "ライト"
        case .contrast: return "高いコントラスト"
        case .system: return "端末に合わせる"
        }
    }

    /// 保存した値から読む。読めなければ既定のダーク。
    public static func stored(_ raw: String?) -> Appearance {
        raw.flatMap(Appearance.init(rawValue:)) ?? .dark
    }

    /// 高いコントラストの配色を使うか。`systemHighContrast` は端末の「コントラストを上げる」。
    /// 暗い配色でなければ使わない（`ColorPair.value`）。
    public func usesContrast(systemHighContrast: Bool) -> Bool {
        switch self {
        case .contrast: return true
        case .system: return systemHighContrast
        case .dark, .light: return false
        }
    }
}

/// コードの字体（#265）。端末に入っている字体だけを名前で選び、Web フォントは読まない。
/// 見つからない字体は標準の等幅に戻る（SwiftUI の `Font.custom` の振る舞い）。
public enum CodeFont: String, CaseIterable, Sendable {
    /// 端末の標準の等幅（SF Mono）。
    case standard
    case menlo
    case courier
    /// 日本語の等幅（Osaka−等幅）。Mac だけにある。
    case osaka

    public static let settingsKey = "codeFont"

    public var label: String {
        switch self {
        case .standard: return "端末の標準"
        case .menlo: return "Menlo"
        case .courier: return "Courier New"
        case .osaka: return "日本語の等幅（Osaka）"
        }
    }

    /// 字体の名前。標準は `nil`（システムの等幅を使う）。
    public var fontName: String? {
        switch self {
        case .standard: return nil
        case .menlo: return "Menlo"
        case .courier: return "CourierNewPSMT"
        case .osaka: return "Osaka-Mono"
        }
    }

    /// 選べる字体。Osaka は Mac だけ。
    public static func choices(isMac: Bool) -> [CodeFont] {
        allCases.filter { $0 != .osaka || isMac }
    }

    /// 保存した値から読む。読めないか、この端末にない字体なら標準。
    public static func stored(_ raw: String?, isMac: Bool) -> CodeFont {
        let font = raw.flatMap(CodeFont.init(rawValue:)) ?? .standard
        return choices(isMac: isMac).contains(font) ? font : .standard
    }
}
