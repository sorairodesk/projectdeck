// 生成したファイル。直接直さない。
// design/tokens.json を直し、`just tokens` で生成し直す。

import Foundation

/// 明るい配色と暗い配色の組。値は 0xRRGGBB。
public enum DesignColors {
    public static let surfacePage = ColorPair(light: 0xF3F5F9, dark: 0x0E1521)
    public static let surfaceBar = ColorPair(light: 0xFFFFFF, dark: 0x111A28)
    public static let surfacePanel = ColorPair(light: 0xFFFFFF, dark: 0x172131)
    public static let surfaceControl = ColorPair(light: 0xE4E9F1, dark: 0x222F41)
    public static let surfaceSunken = ColorPair(light: 0xFFFFFF, dark: 0x0B121D)
    public static let surfaceHover = ColorPair(light: 0xD5DCE6, dark: 0x2E4156)
    public static let ink = ColorPair(light: 0x141B27, dark: 0xE2EAF6)
    public static let inkMuted = ColorPair(light: 0x445066, dark: 0xBAC6DA)
    public static let inkSubtle = ColorPair(light: 0x5B697F, dark: 0x91A5BD)
    public static let link = ColorPair(light: 0x1C5FA8, dark: 0x85C1FF)
    public static let line = ColorPair(light: 0xD5DCE6, dark: 0x2C394D)
    public static let lineStrong = ColorPair(light: 0xBCC6D4, dark: 0x43546E)
    public static let accent = ColorPair(light: 0x1E6766, dark: 0x1E6766)
    public static let onAccent = ColorPair(light: 0xFFFFFF, dark: 0xF2FBFA)
    public static let info = ColorPair(light: 0x1C5FA8, dark: 0x6FB2FF)
    public static let infoFill = ColorPair(light: 0xEFF4F9, dark: 0x192A3F)
    public static let violet = ColorPair(light: 0x5B3FB0, dark: 0xBB9FFF)
    public static let violetFill = ColorPair(light: 0xF4F2F9, dark: 0x29223E)
    public static let warn = ColorPair(light: 0x8A5A00, dark: 0xF8C468)
    public static let warnFill = ColorPair(light: 0xFBEFCC, dark: 0x312717)
    public static let warnLine = ColorPair(light: 0xD9B455, dark: 0x8D7243)
    public static let ok = ColorPair(light: 0x1F7A42, dark: 0x68EBA0)
    public static let okFill = ColorPair(light: 0xE6F2E9, dark: 0x142B23)
    public static let danger = ColorPair(light: 0xA3261C, dark: 0xF87D73)
    public static let dangerFill = ColorPair(light: 0xFBE9E7, dark: 0x311A21)
    public static let idle = ColorPair(light: 0x5F5480, dark: 0xA79DC4)
    public static let idleFill = ColorPair(light: 0xF4F3F6, dark: 0x20202F)
    public static let neutralFill = ColorPair(light: 0xF4F5F6, dark: 0x1A212C)
    public static let teal = ColorPair(light: 0x12705C, dark: 0x3FBF9F)
    public static let orange = ColorPair(light: 0x8F5320, dark: 0xD29461)
}

public enum DesignSpace {
    public static let s1: CGFloat = 2
    public static let s2: CGFloat = 4
    public static let s3: CGFloat = 6
    public static let s4: CGFloat = 8
    public static let s5: CGFloat = 12
    public static let s6: CGFloat = 16
}

public enum DesignText {
    public static let xs: CGFloat = 11
    public static let sm: CGFloat = 13
    public static let md: CGFloat = 15
    public static let lg: CGFloat = 17
    public static let xl: CGFloat = 19
}

public enum DesignLeading {
    public static let tight: Double = 1.2
    public static let normal: Double = 1.45
}

public enum DesignWeight {
    public static let normal: Double = 400
    public static let strong: Double = 600
}

public enum DesignRadius {
    public static let chip: CGFloat = 4
    public static let control: CGFloat = 6
    public static let card: CGFloat = 8
}

public enum DesignBorder {
    public static let hair: CGFloat = 1
    public static let plate: CGFloat = 1.5
    public static let strong: CGFloat = 2
    public static let accent: CGFloat = 3
}

public enum DesignSize {
    public static let control: CGFloat = 30
    public static let buttonMin: CGFloat = 120
    public static let badge: CGFloat = 20
    public static let entry: CGFloat = 34
    public static let dotSm: CGFloat = 8
    public static let dotMd: CGFloat = 10
    public static let dotLg: CGFloat = 14
    public static let glyph: CGFloat = 18
    public static let iconSm: CGFloat = 24
    public static let iconLg: CGFloat = 40
    public static let thumbW: CGFloat = 72
    public static let thumbH: CGFloat = 48
    public static let draftMin: CGFloat = 112
}

public enum DesignWidth {
    public static let label: CGFloat = 200
    public static let column: CGFloat = 250
    public static let list: CGFloat = 380
    public static let detail: CGFloat = 580
    public static let read: CGFloat = 860
}

public enum DesignMix {
    public static let border: Double = 0.85
    public static let borderSoft: Double = 0.65
    public static let borderFaint: Double = 0.45
    public static let tint: Double = 0.12
    public static let kindWeak: Double = 0.5
    public static let kindLight: Double = 0.07
}
