import Foundation
import XCTest

@testable import DeckKit

/// 戻し方のない戻せない判断待ちを選んで進めさせない（#668）。Web の answer.rs の試験と同じ場合を見る。
@MainActor
final class RollbackGateTests: XCTestCase {
    private let now = date("2026-12-08T09:00:00Z")

    private func item(
        id: String = "a1", kind: AttentionKind = .decision, risk: RiskTier? = nil, reversal: ReversalPlan? = nil
    ) -> AttentionItem {
        AttentionItem(
            id: id, kind: kind, status: .open, ask: "どれ", options: ["A", "B"], multi_select: nil, recommended: 0,
            work: nil, session: nil, permission: nil, answer: nil, created_at: now, resolved_at: nil, deadline: nil,
            on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: risk, high_impact: nil, touches_main: nil, by_policy: nil,
            reversal: reversal, suggestion: nil, display: nil)
    }

    private func plan(_ reversibility: Reversibility, how: String? = nil, until: Date? = nil) -> ReversalPlan {
        ReversalPlan(reversibility: reversibility, how: how, until: until)
    }

    private let choose = AttentionAnswer.choice(ChoiceAnswer(indexes: [0], edits: nil, reason: nil))

    private func rollbackReply() throws -> FakeTransport.Reply {
        let error = ApiError(kind: .invalid, message: "戻し方のない戻せない判断", hint: .rollbackNeeded, approval_kind: nil)
        return .status(400, try DeckJSON.encoder().encode(error))
    }

    private func model(_ transport: FakeTransport) -> DeckModel {
        DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport),
            retry: RetryPolicy(initial: 0.01, maximum: 0.02))
    }

    func testItemsWithoutAWayBackRefuseChoicesLikeTheService() {
        // 戻し方を添えるべきなのに戻し方の欄が空・戻し方がなくリスクが戻せない、は選ばせない
        XCTAssertTrue(RollbackGate.refusesChoice(item(reversal: plan(.irreversible))))
        XCTAssertTrue(RollbackGate.refusesChoice(item(reversal: plan(.windowed, how: "  ", until: now))))
        XCTAssertTrue(RollbackGate.refusesChoice(item(risk: .irreversible)))
        // 戻し方があれば、ふだんどおり選べる
        XCTAssertFalse(RollbackGate.refusesChoice(item(reversal: plan(.irreversible, how: "相手に訂正を送る"))))
        XCTAssertFalse(RollbackGate.refusesChoice(item()))
        XCTAssertFalse(RollbackGate.refusesChoice(item(reversal: plan(.instant))))
        // 戻しやすさがあれば、リスクより戻しやすさで決める（サービスと同じ）
        XCTAssertFalse(
            RollbackGate.refusesChoice(item(risk: .irreversible, reversal: plan(.windowed, how: "前の版に戻す"))))
        // Deck 自身が中身を決めて出す承認は、サービスと同じく除く
        for id in ["dot-write:c:1", "merge-queue-promote:p:1"] {
            XCTAssertFalse(RollbackGate.refusesChoice(item(id: id, risk: .irreversible)), id)
            XCTAssertTrue(RollbackGate.lacksRollback(item(id: id, risk: .irreversible)), id)
        }
        // 権限の確認は判断の戻しやすさではない
        XCTAssertFalse(RollbackGate.refusesChoice(item(kind: .permission, risk: .irreversible)))
    }

    func testOnlyARollbackNeededReplyCountsAsTheRefusal() {
        XCTAssertTrue(
            RollbackGate.needsRollback(
                DeckClientError.api(ApiError(kind: .invalid, message: "x", hint: .rollbackNeeded, approval_kind: nil))))
        XCTAssertFalse(
            RollbackGate.needsRollback(DeckClientError.api(ApiError(kind: .invalid, message: "x", hint: nil, approval_kind: nil))))
        XCTAssertFalse(RollbackGate.needsRollback(DeckClientError.offline("x")))
        XCTAssertEqual(RollbackGate.dismissAnswer, .dismiss(DismissAnswer(reason: nil)))
        XCTAssertEqual(RollbackGate.blockedText, "戻し方がないので、このままでは進められません。")
        XCTAssertEqual(RollbackGate.dismissLabel, "取り下げて聞き直す")
    }

    func testARefusedChoiceTurnsIntoTheSameBlockedState() async throws {
        // 画面が知らずに選ばせても（前の版のサービスの印など）、断りが返れば同じ表示にする
        let ordinary = item()
        let transport = FakeTransport([try rollbackReply()])
        let model = model(transport)
        XCTAssertFalse(model.choicesBlocked(ordinary))

        let answered = await model.answer(ordinary, with: choose)
        XCTAssertFalse(answered)
        // 断りの文ではなく、答えの欄で選べない理由を出す
        XCTAssertNil(model.notice)
        XCTAssertTrue(model.choicesBlocked(ordinary))
        XCTAssertTrue(model.answerQueue.isEmpty)
        // ほかの判断待ちは変わらない
        XCTAssertFalse(model.choicesBlocked(item(id: "a2")))
    }

    func testAQueuedChoiceRefusedTheSameWayIsShownInTheItemNotAsUndelivered() async throws {
        let ordinary = item()
        let transport = FakeTransport([.failure(.notConnectedToInternet), try rollbackReply()])
        let model = model(transport)

        let queued = await model.answer(ordinary, with: choose)
        XCTAssertTrue(queued)
        XCTAssertEqual(model.answerQueue.count, 1)

        let emptied = await model.sendQueuedAnswers()
        XCTAssertTrue(emptied)
        XCTAssertTrue(model.answerQueue.isEmpty)
        // 判断待ちは開いたままなので、届かなかったとは知らせない
        XCTAssertTrue(model.undeliveredAnswers.isEmpty)
        XCTAssertNil(model.notice)
        XCTAssertTrue(model.choicesBlocked(ordinary))
        XCTAssertEqual(
            QueuedAnswerOutcome.of(
                DeckClientError.api(ApiError(kind: .invalid, message: "x", hint: .rollbackNeeded, approval_kind: nil))),
            .rollbackNeeded)
    }

    func testSampleRefusesChoosingButTakesTheDismissal() async throws {
        let model = DeckModel(client: SampleTransport.client(), isSample: true, retry: RetryPolicy(initial: 0.01, maximum: 0.02))
        await model.refresh()
        let announce = try XCTUnwrap(model.state?.attention.first { $0.id == "a-announce" })
        XCTAssertTrue(model.choicesBlocked(announce))
        XCTAssertFalse(model.choicesBlocked(try XCTUnwrap(model.state?.attention.first { $0.id == "a-photo" })))

        let chose = await model.answer(announce, with: choose)
        XCTAssertFalse(chose)
        XCTAssertNil(model.notice)

        let dismissed = await model.answer(announce, with: RollbackGate.dismissAnswer)
        XCTAssertTrue(dismissed)
        XCTAssertNil(model.state?.attention.first { $0.id == "a-announce" })
        XCTAssertFalse(model.rollbackRefused.contains("a-announce"))
    }
}
