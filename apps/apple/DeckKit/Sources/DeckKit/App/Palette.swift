import Foundation

/// 明るい配色と暗い配色の組。値は 0xRRGGBB。
public struct ColorPair: Sendable, Equatable {
    public let light: UInt32
    public let dark: UInt32

    public init(light: UInt32, dark: UInt32) {
        self.light = light
        self.dark = dark
    }
}

/// 画面の色。値は `design/tokens.json` から生成した `DesignColors` を使い、ここは画面での呼び名を決める。
public enum DeckColors {
    public static let background = DesignColors.surfacePage
    /// ナビゲーションバー、タブバー、Mac の左の列。
    public static let bar = DesignColors.surfaceBar
    public static let surface = DesignColors.surfacePanel
    public static let fill = DesignColors.surfaceControl
    /// 状態のバッジと入口のアイコンの下地。
    public static let sunken = DesignColors.surfaceSunken
    public static let line = DesignColors.line
    public static let strongLine = DesignColors.lineStrong
    public static let ink = DesignColors.ink
    public static let ink2 = DesignColors.inkMuted
    public static let ink3 = DesignColors.inkSubtle
    /// リンクと、押せる文字。
    public static let link = DesignColors.link
    /// 主ボタンと、入れたスイッチ。
    public static let select = DesignColors.accent
    public static let onSelect = DesignColors.onAccent
    public static let amber = DesignColors.warn
    public static let amberFill = DesignColors.warnFill
    public static let amberLine = DesignColors.warnLine
    public static let red = DesignColors.danger
    public static let redFill = DesignColors.dangerFill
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
        case .idea: return DesignColors.violet
        case .todo: return DesignColors.info
        case .inProgress: return DesignColors.warn
        case .preview: return DesignColors.violet
        case .done: return DesignColors.ok
        case .working: return DesignColors.ok
        case .waiting: return DesignColors.warn
        case .finished: return DesignColors.info
        case .failed: return DesignColors.danger
        case .resting: return DesignColors.idle
        case .unknown: return DesignColors.inkSubtle
        }
    }

    /// プレートの下地。
    public var fill: ColorPair {
        switch self {
        case .idea: return DesignColors.violetFill
        case .todo: return DesignColors.infoFill
        case .inProgress: return DesignColors.warnFill
        case .preview: return DesignColors.violetFill
        case .done: return DesignColors.okFill
        case .working: return DesignColors.okFill
        case .waiting: return DesignColors.warnFill
        case .finished: return DesignColors.infoFill
        case .failed: return DesignColors.dangerFill
        case .resting: return DesignColors.idleFill
        case .unknown: return DesignColors.neutralFill
        }
    }
}

/// 外観の設定。既定は暗い配色。
public enum Appearance: String, CaseIterable, Sendable {
    case dark
    case light
    case system

    public static let settingsKey = "appearance"

    public var label: String {
        switch self {
        case .dark: return "ダーク"
        case .light: return "ライト"
        case .system: return "端末に合わせる"
        }
    }
}
