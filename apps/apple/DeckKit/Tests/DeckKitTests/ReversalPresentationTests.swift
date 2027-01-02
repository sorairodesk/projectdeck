import Foundation
import XCTest

@testable import DeckKit

final class ReversalPresentationTests: XCTestCase {
    private let utc = TimeZone(identifier: "UTC")!
    private let now = date("2026-12-08T09:00:00Z")

    private func plan(_ reversibility: Reversibility, how: String? = nil, until: String? = nil) -> ReversalPlan {
        ReversalPlan(reversibility: reversibility, how: how, until: until.map(date))
    }

    private func item(_ reversal: ReversalPlan?, kind: AttentionKind = .decision) -> AttentionItem {
        AttentionItem(
            id: "a", kind: kind, status: .open, ask: "本番を切り替えますか", options: ["切り替える", "待つ"],
            multi_select: nil, recommended: 0, work: nil, session: nil, permission: nil, answer: nil,
            created_at: now, resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil,
            resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: reversal, suggestion: nil, display: nil)
    }

    private let choose = AttentionAnswer.choice(ChoiceAnswer(indexes: [0], edits: nil, reason: nil))

    func testFixtureDecodes() throws {
        let decoded = try DeckJSON.decoder().decode(ReversalPlan.self, from: try fixture("reversal_plan_windowed"))
        XCTAssertEqual(decoded.reversibility, .windowed)
        XCTAssertEqual(
            ReversalPresentation.deadlineLine(decoded, now: now, timeZone: utc), "12月8日 9:30 まで戻せる")
        XCTAssertEqual(
            ReversalPresentation.howLine(decoded), "戻し方：deckctl で前の版に入口を戻す（古い版は残してある）")
    }

    func testBadges() {
        XCTAssertNil(ReversalPresentation.badge(nil, now: now))
        XCTAssertEqual(ReversalPresentation.badge(plan(.instant), now: now)?.text, "すぐ戻せる")
        XCTAssertEqual(ReversalPresentation.badge(plan(.instant), now: now)?.tone, .plain)
        XCTAssertEqual(
            ReversalPresentation.badge(plan(.windowed, until: "2026-12-09T00:00:00Z"), now: now),
            .init(text: "期限つきで戻せる", tone: .caution))
        XCTAssertEqual(
            ReversalPresentation.badge(plan(.windowed, until: "2026-12-08T08:00:00Z"), now: now),
            .init(text: "戻せない（期限切れ）", tone: .danger))
        XCTAssertEqual(
            ReversalPresentation.badge(plan(.irreversible), now: now), .init(text: "戻せない", tone: .danger))
    }

    func testDeadlineAndHowLines() {
        XCTAssertNil(ReversalPresentation.deadlineLine(plan(.instant), now: now, timeZone: utc))
        XCTAssertEqual(
            ReversalPresentation.deadlineLine(plan(.windowed), now: now, timeZone: utc), "戻せる期限が書かれていません")
        XCTAssertEqual(
            ReversalPresentation.deadlineLine(plan(.windowed, until: "2026-12-08T08:05:00Z"), now: now, timeZone: utc),
            "12月8日 8:05 に戻せる期限を過ぎた")
        XCTAssertNil(ReversalPresentation.howLine(plan(.instant)))
        XCTAssertEqual(ReversalPresentation.howLine(plan(.instant, how: "revert する")), "戻し方：revert する")
        XCTAssertEqual(ReversalPresentation.howLine(plan(.windowed, how: "  ")), "戻し方が書かれていません")
        XCTAssertEqual(
            ReversalPresentation.howLine(plan(.irreversible, how: "相手に知らせる")), "通したあとの手当て：相手に知らせる")
        XCTAssertEqual(ReversalPresentation.howLine(plan(.irreversible)), "通したあとの手当てが書かれていません")
    }

    func testOnlyIrreversibleAnswersNeedASecondPress() {
        XCTAssertFalse(ReversalPresentation.needsSecondConfirm(item(nil), answer: choose, now: now))
        XCTAssertFalse(ReversalPresentation.needsSecondConfirm(item(plan(.instant)), answer: choose, now: now))
        XCTAssertFalse(
            ReversalPresentation.needsSecondConfirm(
                item(plan(.windowed, until: "2026-12-09T00:00:00Z")), answer: choose, now: now))
        XCTAssertTrue(
            ReversalPresentation.needsSecondConfirm(
                item(plan(.windowed, until: "2026-12-08T08:00:00Z")), answer: choose, now: now))
        let irreversible = item(plan(.irreversible, how: "相手に知らせる"))
        XCTAssertTrue(ReversalPresentation.needsSecondConfirm(irreversible, answer: choose, now: now))
        XCTAssertTrue(
            ReversalPresentation.needsSecondConfirm(
                irreversible, answer: .text(TextAnswer(text: "進めて")), now: now))
        XCTAssertTrue(
            ReversalPresentation.needsSecondConfirm(
                irreversible, answer: .allow(AllowAnswer(remember: false, edited_input: nil, edited_risk: nil)),
                now: now))
        XCTAssertFalse(
            ReversalPresentation.needsSecondConfirm(irreversible, answer: .deny(DenyAnswer(message: "")), now: now))
        XCTAssertFalse(
            ReversalPresentation.needsSecondConfirm(
                irreversible, answer: .dismiss(DismissAnswer(reason: nil)), now: now))
    }

    func testConfirmMessageShowsTheAnswerAndTheAftercare() {
        XCTAssertEqual(
            ReversalPresentation.confirmMessage(item(plan(.irreversible, how: "相手に知らせる")), answer: choose, now: now),
            "選んだ答え：切り替える\n通したあとは戻せません。\n通したあとの手当て：相手に知らせる")
        XCTAssertEqual(
            ReversalPresentation.confirmMessage(
                item(plan(.windowed, how: "前の版に戻す", until: "2026-12-08T08:00:00Z")), answer: choose, now: now),
            "選んだ答え：切り替える\n戻せる期限を過ぎているので、通したあとは戻せません。\n戻し方：前の版に戻す")
    }

    func testSampleShowsEachKind() {
        let items = Sample.attention(now: now)
        XCTAssertTrue(items.contains { ReversalPresentation.isIrreversible($0.reversal, now: now) })
        XCTAssertTrue(items.contains { $0.reversal?.reversibility == .windowed })
    }
}
