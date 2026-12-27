import Foundation
import XCTest

@testable import DeckKit

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// 道ごとに今の中身を返し、応答の前にテストの処理を1回挟める通信。
private final class RoutedTransport: DeckTransport, @unchecked Sendable {
    @MainActor var replies: [String: FakeTransport.Reply] = [:]
    /// その道の要求を受けたときに動かす処理。前から1つずつ外して動かす。中身は、処理の前のものを返す。
    @MainActor var hooks: [(path: String, run: @MainActor () -> Void)] = []
    @MainActor private(set) var requests: [URLRequest] = []

    @MainActor func count(_ path: String) -> Int { requests.filter { $0.url?.path == path }.count }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        try await FakeTransport([await take(request)]).send(request)
    }

    @MainActor private func take(_ request: URLRequest) -> FakeTransport.Reply {
        requests.append(request)
        let path = request.url?.path ?? ""
        let reply = replies[path] ?? .failure(.cannotConnectToHost)
        if let next = hooks.first, next.path == path {
            hooks.removeFirst()
            next.run()
        }
        return reply
    }

    func stream(_ request: URLRequest) -> StreamConnection { FakeTransport().stream(request) }
}

/// 版を確かめる確認（#90）の、選べる答えと、答えが渡ったかを、会話の出来事で取り直す（#2176）。
@MainActor
final class ApprovalReadingTests: XCTestCase {
    private let statePath = "/v2/state"
    private let resolvedPath = "/v2/attention/resolved"
    private let session = "0f3c9a51-2d7e-4b8a-9c11-5e6f7a8b9c01"
    private let allow = AttentionAnswer.allow(AllowAnswer(remember: false, edited_input: nil, edited_risk: nil))

    private func object(_ data: Data) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func open(_ choices: [String]?, id: String = "att-1") throws -> AttentionItem {
        var item = try object(fixture("attention_item_approval_open"))
        var permission = try XCTUnwrap(item["permission"] as? [String: Any])
        permission["approval"] = choices.map { ["generation": "g", "fingerprint": "f", "choices": $0] as [String: Any] }
        item["permission"] = permission
        item["id"] = id
        return try decoded(item)
    }

    /// 閉じた確認。`state` は渡ったかの段階、`summary` はサービスの要約。
    private func closed(_ state: String, _ summary: String) throws -> AttentionItem {
        var item = try object(fixture("attention_item_approval_not_sent"))
        var permission = try XCTUnwrap(item["permission"] as? [String: Any])
        permission["approval"] =
            ["generation": "g", "fingerprint": "f", "choices": ["allow_once"], "delivery": ["state": state]] as [String: Any]
        item["permission"] = permission
        var display = try XCTUnwrap(item["display"] as? [String: Any])
        display["answer_summary"] = summary
        item["display"] = display
        return try decoded(item)
    }

    private func decoded(_ item: [String: Any]) throws -> AttentionItem {
        try DeckJSON.decoder().decode(AttentionItem.self, from: JSONSerialization.data(withJSONObject: item))
    }

    private func snapshot(_ items: [AttentionItem], rev: Rev) throws -> FakeTransport.Reply {
        var state = try object(fixture("state_snapshot"))
        state["rev"] = rev
        state["attention"] = try items.map { try object(DeckJSON.encoder().encode($0)) }
        return .status(200, try JSONSerialization.data(withJSONObject: state))
    }

    private func list(_ items: [AttentionItem]) throws -> FakeTransport.Reply {
        .status(200, try DeckJSON.encoder().encode(ResolvedAttentionList(items: items)))
    }

    /// 会話が変わった出来事。
    private func sessionUpdated(_ model: DeckModel, rev: Rev, session id: SessionId? = nil) throws {
        let found = try XCTUnwrap(model.state?.sessions.first { $0.id == id ?? session })
        model.apply(IncomingEnvelope(rev: rev, at: Date(), event: .known(.sessionUpdated(found))))
    }

    private func attentionResolved(_ model: DeckModel, rev: Rev) {
        model.apply(
            IncomingEnvelope(
                rev: rev, at: Date(),
                event: .known(
                    .attentionResolved(
                        AttentionResolved(
                            id: "att-1", status: .answered, answer: allow, resolved_at: Date(), resolution: nil)))))
    }

    private func started(_ items: [AttentionItem]) async throws -> (RoutedTransport, DeckModel) {
        let transport = RoutedTransport()
        transport.replies[statePath] = try snapshot(items, rev: 2_000)
        let model = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport),
            retry: RetryPolicy(initial: 0.01, maximum: 0.02))
        let loaded = await model.refresh()
        XCTAssertTrue(loaded)
        return (transport, model)
    }

    private func choices(_ model: DeckModel) -> [String]? {
        model.state?.attention.first { $0.id == "att-1" }?.permission?.approval?.choices
    }

    // MARK: 選べる答え

    func testTheChoicesAreReadAgainWhenTheConversationChanges() async throws {
        let (transport, model) = try await started([try open(["deny"])])
        transport.replies[statePath] = try snapshot([try open(["allow_once", "deny"])], rev: 2_001)
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value

        XCTAssertEqual(choices(model), ["allow_once", "deny"])
        XCTAssertEqual(transport.count(statePath), 2)
        // 版は出来事で先に進んでいる。添えると「変わっていない」と返る。
        XCTAssertNil(transport.requests.last?.value(forHTTPHeaderField: "If-None-Match"))
        XCTAssertNil(model.approvalReading)
    }

    func testNothingIsReadWithoutACardThatChecksTheVersion() async throws {
        let (transport, model) = try await started([try open(nil)])
        try sessionUpdated(model, rev: 2_001)
        XCTAssertNil(model.approvalReading)

        transport.replies[statePath] = try snapshot([try open(["deny"])], rev: 2_002)
        await model.refresh(full: true)
        try sessionUpdated(model, rev: 2_003, session: "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d")
        XCTAssertNil(model.approvalReading)
        XCTAssertEqual(transport.count(statePath), 2)
    }

    func testAChangeDuringTheReadingIsReadOnceMore() async throws {
        let (transport, model) = try await started([try open(["deny"])])
        transport.replies[statePath] = try snapshot([try open(["allow_once", "deny"])], rev: 2_001)
        let stopped = try snapshot([try open(["cancel"])], rev: 2_003)
        transport.hooks = [
            (
                statePath,
                {
                    transport.replies[self.statePath] = stopped
                    // 読んでいる間に「止める」が押され、2回続けて変わった。
                    try? self.sessionUpdated(model, rev: 2_002)
                    try? self.sessionUpdated(model, rev: 2_003)
                }
            )
        ]
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value
        XCTAssertEqual(choices(model), ["cancel"])
        XCTAssertEqual(transport.count(statePath), 3)
    }

    func testAReadingDoesNotOpenAClosedCardAgain() async throws {
        let (transport, model) = try await started([try open(["deny"])])
        transport.hooks = [(statePath, { self.attentionResolved(model, rev: 2_002) })]
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value
        XCTAssertEqual(model.state?.attention.map(\.id), [])
        XCTAssertEqual(model.state?.rev, 2_002)
    }

    func testAFailedReadingIsMadeUpByTheNextRefresh() async throws {
        let (transport, model) = try await started([try open(["deny"])])
        transport.replies[statePath] = .failure(.networkConnectionLost)
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value
        XCTAssertEqual(choices(model), ["deny"])

        transport.replies[statePath] = try snapshot([try open(["allow_once", "deny"])], rev: 2_001)
        await model.refresh()
        XCTAssertNil(transport.requests.last?.value(forHTTPHeaderField: "If-None-Match"))
        XCTAssertEqual(choices(model), ["allow_once", "deny"])
        // 読めたあとは、また版を添える。
        await model.refresh()
        XCTAssertNotNil(transport.requests.last?.value(forHTTPHeaderField: "If-None-Match"))
    }

    func testARefreshThatIsBehindStillBringsTheChoices() async throws {
        let (transport, model) = try await started([try open(["deny"])])
        transport.replies[statePath] = .failure(.networkConnectionLost)
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value

        // 応答を待つ間に、別の会話の出来事で先へ進んだ。
        transport.replies[statePath] = try snapshot([try open(["allow_once", "deny"])], rev: 2_001)
        transport.hooks = [
            (statePath, { try? self.sessionUpdated(model, rev: 2_002, session: "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d") })
        ]
        await model.refresh()
        XCTAssertEqual(choices(model), ["allow_once", "deny"])
        XCTAssertEqual(model.state?.rev, 2_002)
    }

    func testAnOlderSnapshotIsNotUsed() throws {
        var state = DeckState(try snapshotValue(["cancel"], rev: 2_005))
        state.takeApprovals(from: try snapshotValue(["allow_once"], rev: 2_004))
        XCTAssertEqual(state.attention.first?.permission?.approval?.choices, ["cancel"])
        state.takeApprovals(from: try snapshotValue(["deny"], rev: 2_005))
        XCTAssertEqual(state.attention.first?.permission?.approval?.choices, ["deny"])
    }

    private func snapshotValue(_ choices: [String], rev: Rev) throws -> StateSnapshot {
        guard case .status(_, let data) = try snapshot([try open(choices)], rev: rev) else { throw URLError(.unknown) }
        return try DeckJSON.decoder().decode(StateSnapshot.self, from: data)
    }

    // MARK: 答えが渡ったか

    private let going = "許可（Codex に渡している途中）"
    private let notSent = "許可（渡す前に確認が終わったか作業が止まったので、渡していない）"

    func testTheAnswerSaysWhetherItWasHandedOver() async throws {
        let shown = try open(["allow_once"])
        let (transport, model) = try await started([shown])
        transport.replies["/v2/attention/att-1/answer"] = .status(200, try DeckJSON.encoder().encode(try closed("pending", going)))
        let answered = await model.answer(shown, with: allow)
        XCTAssertTrue(answered)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), [going])

        transport.replies[resolvedPath] = try list([try closed("not_sent", notSent)])
        try sessionUpdated(model, rev: 2_002)
        await model.approvalReading?.value
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), [notSent])

        // 決まったあとは読まない。遅れて届いた前の応答で、戻さない。
        try sessionUpdated(model, rev: 2_003)
        XCTAssertNil(model.approvalReading)
        transport.replies[resolvedPath] = try list([try closed("pending", going)])
        await model.loadResolved(now: Date().addingTimeInterval(120))
        XCTAssertEqual(transport.count(resolvedPath), 2)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), [notSent])
    }

    func testAnAnswerFromAnotherScreenIsNotShownAsHandedOver() async throws {
        let (transport, model) = try await started([try open(["allow_once"])])
        attentionResolved(model, rev: 2_001)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), ["許可（届いたかは確かめています）"])

        // 1分以内でも、渡ったか分からないものがあれば読む。
        transport.replies[resolvedPath] = try list([try closed("pending", going)])
        await model.loadResolved()
        await model.loadResolved()
        XCTAssertEqual(transport.count(resolvedPath), 2)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), [going])
        transport.replies[resolvedPath] = try list([try closed("unknown", "分からない")])
        await model.loadResolved()
        await model.loadResolved()
        XCTAssertEqual(transport.count(resolvedPath), 3)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), ["分からない"])
    }

    func testTheAnswerThatComesAfterTheEndKeepsTheEnd() async throws {
        let shown = try open(["allow_once"])
        let (transport, model) = try await started([shown])
        let path = "/v2/attention/att-1/answer"
        transport.replies[path] = .status(200, try DeckJSON.encoder().encode(try closed("pending", going)))
        // 答えの応答より先に、閉じた出来事と、渡り終わったことが届いていた。
        attentionResolved(model, rev: 2_001)
        transport.replies[resolvedPath] = try list([try closed("not_sent", notSent)])
        await model.loadResolved()
        _ = await model.answer(shown, with: allow)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), [notSent])
    }

    func testAGapReadsWhetherTheAnswerWasHandedOver() async throws {
        let (transport, model) = try await started([try open(["allow_once"])])
        attentionResolved(model, rev: 2_001)
        transport.replies[statePath] = try snapshot([], rev: 2_010)
        transport.replies[resolvedPath] = try list([try closed("written", "許可（Codex に渡した。実行したかは別）")])
        await model.refresh(full: true)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), ["許可（Codex に渡した。実行したかは別）"])
    }

    /// 渡さずに閉じて段階のない確認は、サービスの要約が付けば決まり。読み続けない。
    func testAClosedCardWithoutADeliveryIsSettledByItsSummary() throws {
        var item = try object(DeckJSON.encoder().encode(try open(["deny"])))
        XCTAssertEqual(try decoded(item).handover, .unheard)
        var display = try XCTUnwrap(item["display"] as? [String: Any])
        display["answer_summary"] = "失効（前提が変わった）"
        item["display"] = display
        XCTAssertEqual(try decoded(item).handover, .settled)
        XCTAssertEqual(try open(nil).handover, .settled)
    }
}
