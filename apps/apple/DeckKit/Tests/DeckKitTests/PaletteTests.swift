import Foundation
import XCTest

@testable import DeckKit

final class PaletteTests: XCTestCase {
    /// WCAG のコントラスト比。
    private func contrast(_ a: UInt32, _ b: UInt32) -> Double {
        func luminance(_ rgb: UInt32) -> Double {
            let linear = [16, 8, 0].map { shift -> Double in
                let value = Double((rgb >> UInt32(shift)) & 0xFF) / 255
                return value <= 0.04045 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4)
            }
            return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]
        }
        let (x, y) = (luminance(a), luminance(b))
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }

    private func assertReadable(
        _ text: ColorPair, on back: ColorPair, _ message: String, file: StaticString = #filePath, line: UInt = #line
    ) {
        XCTAssertGreaterThanOrEqual(contrast(text.light, back.light), 4.5, "light \(message)", file: file, line: line)
        XCTAssertGreaterThanOrEqual(contrast(text.dark, back.dark), 4.5, "dark \(message)", file: file, line: line)
    }

    func testTextIsReadableInBothAppearances() {
        let backs = [
            ("background", DeckColors.background), ("bar", DeckColors.bar), ("surface", DeckColors.surface),
            ("fill", DeckColors.fill), ("sunken", DeckColors.sunken),
        ]
        let texts = [
            ("ink", DeckColors.ink), ("ink2", DeckColors.ink2), ("ink3", DeckColors.ink3), ("link", DeckColors.link),
            ("amber", DeckColors.amber), ("red", DeckColors.red),
        ]
        for (backName, back) in backs {
            for (textName, text) in texts {
                assertReadable(text, on: back, "\(textName) on \(backName)")
            }
        }
        assertReadable(DeckColors.onSelect, on: DeckColors.select, "主ボタン")
        assertReadable(DeckColors.amber, on: DeckColors.amberFill, "判断待ちの帯")
        assertReadable(DeckColors.red, on: DeckColors.redFill, "失敗の行")
    }

    func testTonesAreReadableOnPlatesAndBadges() {
        for tone in PlateTone.allCases {
            assertReadable(tone.accent, on: tone.fill, "\(tone) の文字とプレート")
            assertReadable(tone.accent, on: DeckColors.background, "\(tone) の見出し")
            assertReadable(tone.accent, on: DeckColors.sunken, "\(tone) のバッジ")
            for text in [DeckColors.ink, DeckColors.ink2, DeckColors.ink3, DeckColors.link] {
                assertReadable(text, on: tone.fill, "\(tone) のプレートの中の文字")
            }
        }
    }

    func testTagColorsAreReadableOnEveryPlate() {
        // "a" から "d" は4色を1つずつ選ぶ。
        for tag in ["a", "b", "c", "d", "needs:x"] {
            for tone in PlateTone.allCases {
                assertReadable(CardTags.color(of: tag), on: tone.fill, "\(tag) の色と \(tone) のプレート")
            }
        }
    }

    func testLightFillIsATintOfTheAccent() {
        // 0xFFFFFF に 0x5B3FB0 を 7% 混ぜた値。
        XCTAssertEqual(PlateTone.idea.fill.light, 0xF4F2F9)
    }

    func testTonesFollowColumnsAndStates() {
        XCTAssertEqual(PlateTone.column(.inProgress), .inProgress)
        XCTAssertEqual(Presentation.badge(for: .working).plate, .working)
        XCTAssertEqual(Presentation.badge(for: .waitingInput).plate, .waiting)
        // 古い観測は、状態の色も出さない。
        XCTAssertEqual(Presentation.badge(for: .working, freshness: .stale).plate, .unknown)
    }

    func testAppearanceKeepsItsStoredNames() {
        XCTAssertEqual(Appearance.allCases.map(\.rawValue), ["dark", "light", "contrast", "system"])
        XCTAssertEqual(Appearance.stored("contrast"), .contrast)
        XCTAssertEqual(Appearance.stored(nil), .dark)
        XCTAssertEqual(Appearance.stored("unknown"), .dark)
    }

    /// 高いコントラストは、文字と面の組がすべて 7:1 以上（WCAG 1.4.6、Web の tests/a11y.rs と同じ基準）。
    func testHighContrastTextReaches7To1() {
        func check(_ text: ColorPair, on back: ColorPair, _ message: String, line: UInt = #line) {
            XCTAssertGreaterThanOrEqual(contrast(text.contrast, back.contrast), 7, message, line: line)
        }
        let backs = [
            ("background", DeckColors.background), ("bar", DeckColors.bar), ("surface", DeckColors.surface),
            ("fill", DeckColors.fill), ("sunken", DeckColors.sunken),
        ]
        let texts = [
            ("ink", DeckColors.ink), ("ink2", DeckColors.ink2), ("ink3", DeckColors.ink3), ("link", DeckColors.link),
            ("amber", DeckColors.amber), ("red", DeckColors.red),
        ]
        for (backName, back) in backs {
            for (textName, text) in texts {
                check(text, on: back, "\(textName) on \(backName)")
            }
        }
        check(DeckColors.onSelect, on: DeckColors.select, "主ボタン")
        check(DeckColors.amber, on: DeckColors.amberFill, "判断待ちの帯")
        check(DeckColors.red, on: DeckColors.redFill, "失敗の行")
        for tone in PlateTone.allCases {
            check(tone.accent, on: tone.fill, "\(tone) の文字とプレート")
            check(tone.accent, on: DeckColors.background, "\(tone) の見出し")
            check(tone.accent, on: DeckColors.sunken, "\(tone) のバッジ")
            for text in [DeckColors.ink, DeckColors.ink2, DeckColors.ink3, DeckColors.link] {
                check(text, on: tone.fill, "\(tone) のプレートの中の文字")
            }
            for tag in ["a", "b", "c", "d", "needs:x"] {
                check(CardTags.color(of: tag), on: tone.fill, "\(tag) の色と \(tone) のプレート")
            }
        }
    }

    func testHighContrastOnlyAppliesToTheDarkScheme() {
        let pair = ColorPair(light: 0x111111, dark: 0x222222, contrast: 0x333333)
        XCTAssertEqual(pair.value(isDark: false, highContrast: true), 0x111111)
        XCTAssertEqual(pair.value(isDark: true, highContrast: false), 0x222222)
        XCTAssertEqual(pair.value(isDark: true, highContrast: true), 0x333333)
        XCTAssertEqual(ColorPair(light: 1, dark: 2).contrast, 2)
        XCTAssertTrue(Appearance.contrast.usesContrast(systemHighContrast: false))
        XCTAssertTrue(Appearance.system.usesContrast(systemHighContrast: true))
        XCTAssertFalse(Appearance.system.usesContrast(systemHighContrast: false))
        XCTAssertFalse(Appearance.dark.usesContrast(systemHighContrast: true))
    }

    func testCodeFontChoices() {
        XCTAssertEqual(CodeFont.allCases.map(\.rawValue), ["standard", "menlo", "courier", "osaka"])
        XCTAssertEqual(CodeFont.choices(isMac: false), [.standard, .menlo, .courier])
        XCTAssertEqual(CodeFont.choices(isMac: true), [.standard, .menlo, .courier, .osaka])
        XCTAssertNil(CodeFont.standard.fontName)
        XCTAssertEqual(CodeFont.stored("menlo", isMac: false), .menlo)
        XCTAssertEqual(CodeFont.stored("osaka", isMac: false), .standard)
        XCTAssertEqual(CodeFont.stored("osaka", isMac: true), .osaka)
        XCTAssertEqual(CodeFont.stored(nil, isMac: true), .standard)
    }
}
