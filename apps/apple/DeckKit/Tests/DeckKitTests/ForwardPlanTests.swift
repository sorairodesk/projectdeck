import Foundation
import XCTest

@testable import DeckKit

/// 似た判断待ちへまとめて送ったことを、組の記録に残す（#994）。
@MainActor
final class ForwardPlanTests: XCTestCase {
    private let base = date("2026-12-06T00:00:00Z")

    private func item(
        _ id: String, _ created: TimeInterval, _ options: [String] = ["YAML", "TOML"],
        ask: String = "設定ファイルは YAML と TOML のどちらにしますか"
    ) -> AttentionItem {
        AttentionItem(
            id: id, kind: .decision, status: .open, ask: ask, options: options, multi_select: false, recommended: nil,
            work: nil, session: nil, permission: nil, answer: nil, created_at: base.addingTimeInterval(created),
            resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil,
            risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: nil, display: nil)
    }

    private func snapshot(_ items: [AttentionItem]) throws -> FakeTransport.Reply {
        var object = try XCTUnwrap(JSONSerialization.jsonObject(with: fixture("state_snapshot")) as? [String: Any])
        object["attention"] = try items.map { try JSONSerialization.jsonObject(with: DeckJSON.encoder().encode($0)) }
        return .status(200, try JSONSerialization.data(withJSONObject: object))
    }

    private func reply(_ item: AttentionItem) throws -> FakeTransport.Reply {
        .status(200, try DeckJSON.encoder().encode(item))
    }

    private func refused() throws -> FakeTransport.Reply {
        .status(409, try DeckJSON.encoder().encode(ApiError(kind: .conflict, message: "閉じた", hint: nil, approval_kind: nil)))
    }

    /// 開いている判断待ちを読み、`first` に「似た判断待ちにも送る」を入れて1つ目の案で答える。
    private func answer(
        _ first: AttentionItem, others: [AttentionItem], excluding: [AttentionId] = [], replies: [FakeTransport.Reply]
    ) async throws -> (FakeTransport, DeckModel) {
        let transport = FakeTransport([try snapshot([first] + others)] + replies)
        let model = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport),
            retry: RetryPolicy(initial: 0.01, maximum: 0.02))
        await model.refresh(full: true)
        excluding.forEach(model.excludeFromMerge)
        model.setMergeForward(first.id, on: true)
        let sent = await model.answer(first, with: .choice(ChoiceAnswer(indexes: [0], edits: nil, reason: nil)))
        XCTAssertTrue(sent)
        await model.groupRecording?.value
        return (transport, model)
    }

    private func records(_ transport: FakeTransport) throws -> [RecordGroupAnswerRequest] {
        try transport.requests.filter { $0.url?.path == "/v2/attention/groups" }.map {
            XCTAssertEqual($0.httpMethod, "POST")
            return try DeckJSON.decoder().decode(RecordGroupAnswerRequest.self, from: $0.httpBody!)
        }
    }

    func testTheGroupIsRecordedOnceWithWhatWasSentAndWhatWasNot() async throws {
        let (a, b, c) = (item("a", 1), item("b", 2), item("c", 3))
        // 選択肢が違うので送らない・組から外した・似ていないものを外した（記録に入れない）。
        let different = item("d", 4, ["YAML", "JSON"])
        let (left, other) = (item("e", 5), item("f", 6, ["7日", "30日"], ask: "ログの保存期間は何日にしますか"))
        let (transport, model) = try await answer(
            a, others: [b, c, different, left, other], excluding: ["e", "f"],
            replies: [try reply(a), try reply(b), try refused(), .status(200, try fixture("group_answer"))])

        XCTAssertEqual(model.forwardReport?.sent, 1)
        let found = try records(transport)
        XCTAssertEqual(found.map(\.first), ["a"])
        XCTAssertEqual(found.map(\.sent), [["b"]])
        XCTAssertEqual(found.map(\.failed), [["c"]])
        XCTAssertEqual(found.map(\.skipped), [["d"]])
        XCTAssertEqual(found.map(\.excluded), [["e"]])
    }

    /// 送り直しは同じ鍵で1度だけ。残せなくても、答えの結果の表示は変えない。
    func testAFailedRecordIsSentAgainWithTheSameKeyAndNeverShown() async throws {
        let (a, b) = (item("a", 1), item("b", 2))
        let (transport, model) = try await answer(a, others: [b], replies: [try reply(a), try reply(b)])
        let found = try records(transport)
        XCTAssertEqual(found.count, 2)
        XCTAssertEqual(Set(found).count, 1)
        XCTAssertNil(model.notice)
        XCTAssertEqual(model.forwardReport?.sent, 1)
        XCTAssertEqual(model.forwardReport?.failed, [])
    }

    func testNothingIsRecordedWhenNoAnswerArrived() async throws {
        let (a, b) = (item("a", 1), item("b", 2))
        let (transport, model) = try await answer(a, others: [b], replies: [try reply(a), try refused()])
        XCTAssertEqual(model.forwardReport?.failed.count, 1)
        XCTAssertTrue(try records(transport).isEmpty)
        XCTAssertNil(model.groupRecording)
    }

    /// つながらずに待っていた答えも、届いてからまとめて送れば記録する。
    func testAQueuedAnswerIsRecordedOnceItArrives() async throws {
        let (a, b, different) = (item("a", 1), item("b", 2), item("d", 4, ["YAML", "JSON"]))
        let (transport, model) = try await answer(
            a, others: [b, different],
            replies: [
                .failure(.notConnectedToInternet), try reply(a), try reply(b), .status(200, try fixture("group_answer")),
            ])
        XCTAssertTrue(try records(transport).isEmpty)
        await model.sendQueuedAnswers()
        await model.groupRecording?.value
        let found = try records(transport)
        XCTAssertEqual(found.map(\.sent), [["b"]])
        XCTAssertEqual(found.map(\.skipped), [["d"]])
    }

    /// 答えが届くのを待つ間に組から外したものへは、送らない。記録には外したものとして残す。
    func testATargetLeftOutWhileWaitingIsNotSentTo() async throws {
        let (a, b, c) = (item("a", 1), item("b", 2), item("c", 3))
        let (transport, model) = try await answer(
            a, others: [b, c],
            replies: [
                .failure(.notConnectedToInternet), try reply(a), try reply(b), .status(200, try fixture("group_answer")),
            ])
        model.excludeFromMerge("c")
        await model.sendQueuedAnswers()
        await model.groupRecording?.value
        XCTAssertFalse(transport.requests.contains { $0.url?.path == "/v2/attention/c/answer" })
        XCTAssertEqual(model.forwardReport?.sent, 1)
        let found = try records(transport)
        XCTAssertEqual(found.map(\.sent), [["b"]])
        XCTAssertEqual(found.map(\.excluded), [["c"]])
    }

    /// 待つ間に、答えた1件のほうを組から外したら、残りのどれにも送らない。
    func testNothingIsSentWhenTheAnsweredOneIsLeftOutWhileWaiting() async throws {
        let (a, b) = (item("a", 1), item("b", 2))
        let (transport, model) = try await answer(
            a, others: [b], replies: [.failure(.notConnectedToInternet), try reply(a), try reply(b)])
        model.excludeFromMerge("a")
        await model.sendQueuedAnswers()
        XCTAssertFalse(transport.requests.contains { $0.url?.path == "/v2/attention/b/answer" })
        XCTAssertNil(model.forwardReport)
        XCTAssertNil(model.groupRecording)
    }

    /// 送る前にほかで閉じたものは、送らなかったものとして残す。
    func testATargetClosedElsewhereIsRecordedAsSkipped() async throws {
        let (a, b, c) = (item("a", 1), item("b", 2), item("c", 3))
        let (transport, model) = try await answer(
            a, others: [b, c],
            replies: [
                .failure(.notConnectedToInternet), try snapshot([a, b]), try reply(a), try reply(b),
                .status(200, try fixture("group_answer")),
            ])
        await model.refresh(full: true)
        await model.sendQueuedAnswers()
        await model.groupRecording?.value
        XCTAssertEqual(try records(transport).map(\.skipped), [["c"]])
        XCTAssertEqual(model.forwardReport?.skipped.map(\.reason), ["もう閉じている"])
    }
}
