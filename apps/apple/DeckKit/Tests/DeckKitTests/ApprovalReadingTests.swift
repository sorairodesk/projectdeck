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
    /// 応答の中身を決めたあと、返す前に1回だけ待たせる処理。
    @MainActor var gate: (@MainActor () async -> Void)?
    @MainActor private(set) var requests: [URLRequest] = []

    @MainActor func count(_ path: String) -> Int { requests.filter { $0.url?.path == path }.count }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let reply = await take(request)
        await runGate()
        return try await FakeTransport([reply]).send(request)
    }

    @MainActor private func runGate() async {
        guard let run = gate else { return }
        gate = nil
        await run()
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

    /// 開いたままにするストリーム（`run` の前に入れ、1回だけ使う）。ないときは、つながらない。
    var events: AsyncThrowingStream<StreamPart, Error>?

    func stream(_ request: URLRequest) -> StreamConnection {
        guard let events else { return FakeTransport().stream(request) }
        self.events = nil
        return StreamConnection(parts: events, cancel: {})
    }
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
        model.approvalReadInterval = 0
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

    /// 遅れて着いた前の応答で、取り直した選べる答えを戻さない。
    func testARefreshThatIsLateDoesNotBringBackOldChoices() async throws {
        let (transport, model) = try await started([try open(["allow_once", "deny"])])
        let old = try snapshot([try open(["allow_once", "deny"])], rev: 2_001)
        let stopped = try snapshot([try open(["cancel"])], rev: 2_002)
        // `refresh` が2001の中身を受け取る間に、「止める」（2002）が届いて取り直しまで済んだ。
        try sessionUpdated(model, rev: 2_001, session: "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d")
        transport.gate = {
            transport.replies[self.statePath] = stopped
            try? self.sessionUpdated(model, rev: 2_002)
            await model.approvalReading?.value
            XCTAssertEqual(self.choices(model), ["cancel"])
        }
        transport.replies[statePath] = old
        await model.refresh()
        XCTAssertEqual(choices(model), ["cancel"])
    }

    /// 変化を取り直す前にアプリが終わっても、開き直した最初の取り直しで読む。
    func testChoicesThatWereNotReadBeforeQuittingAreReadAtTheNextStart() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let cache = SnapshotCache(file: directory.appendingPathComponent("snapshot.json"))
        func reopened(_ choices: [String]?) async throws -> (RoutedTransport, DeckModel) {
            try cache.save(try snapshotValue(choices, rev: 2_001))
            let transport = RoutedTransport()
            transport.replies[statePath] = try snapshot([try open(["cancel"])], rev: 2_001)
            let model = DeckModel(
                client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport), cache: cache)
            await model.refresh()
            return (transport, model)
        }
        let (transport, model) = try await reopened(["allow_once", "deny"])
        XCTAssertNil(transport.requests.first?.value(forHTTPHeaderField: "If-None-Match"))
        XCTAssertEqual(choices(model), ["cancel"])
        // 版のない確認だけなら、今までどおり版を添える。
        let (plain, _) = try await reopened(nil)
        XCTAssertNotNil(plain.requests.first?.value(forHTTPHeaderField: "If-None-Match"))
    }

    /// 続けて届いた変化は、間を空けて1回にまとめる。
    func testChangesInARowAreReadTogether() async throws {
        let (transport, model) = try await started([try open(["deny"])])
        model.approvalReadInterval = 0.3
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value
        XCTAssertEqual(transport.count(statePath), 2)

        let start = Date()
        for rev in 2_002...2_005 { try sessionUpdated(model, rev: Rev(rev)) }
        await model.approvalReading?.value
        XCTAssertEqual(transport.count(statePath), 3)
        XCTAssertGreaterThan(Date().timeIntervalSince(start), 0.2)
    }

    /// 失敗した読み直しは、つながったままでも、次のコメント行でやり直す。
    func testAFailedReadingIsMadeUpByTheNextKeepAlive() async throws {
        let (transport, model) = try await started([try open(["deny"])])
        let (events, feed) = AsyncThrowingStream<StreamPart, Error>.makeStream()
        transport.events = events
        let running = Task { await model.run() }
        defer { running.cancel() }
        let url = URL(string: "http://deck.example")!
        feed.yield(.response(HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil)!))
        try await wait { transport.count("/v2/state") >= 2 && transport.events == nil }

        transport.replies[statePath] = .failure(.networkConnectionLost)
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value
        XCTAssertEqual(choices(model), ["deny"])
        transport.replies[statePath] = try snapshot([try open(["allow_once"])], rev: 2_001)
        feed.yield(.data(Data(": \n\n".utf8)))
        try await wait { self.choices(model) == ["allow_once"] }
    }

    private func wait(_ condition: () -> Bool) async throws {
        for _ in 0..<500 where !condition() { try await Task.sleep(nanoseconds: 5_000_000) }
        XCTAssertTrue(condition())
    }

    // MARK: 後から出た「許可」

    func testAllowThatCameLaterCannotBePressedAtOnce() async throws {
        let (transport, model) = try await started([try open(["deny"]), try open(["allow_once"], id: "att-2")])
        XCTAssertEqual(model.lateAllows, [])
        model.lateAllowDelay = 0.2
        let allowed = try snapshot([try open(["allow_once", "deny"]), try open(["allow_once"], id: "att-2")], rev: 2_001)
        transport.replies[statePath] = allowed
        try sessionUpdated(model, rev: 2_001)
        await model.approvalReading?.value
        // 初めから許可できた確認は、待たせない。
        XCTAssertEqual(model.lateAllows, ["att-1"])
        try await wait { model.lateAllows.isEmpty }

        // 全体の取り直しでも同じ。また許可できなくなってから増えたら、もう一度待つ。
        transport.replies[statePath] = try snapshot([try open(["deny"])], rev: 2_002)
        await model.refresh(full: true)
        XCTAssertEqual(model.lateAllows, [])
        transport.replies[statePath] = allowed
        await model.refresh(full: true)
        XCTAssertEqual(model.lateAllows, ["att-1"])
    }

    func testAnOlderSnapshotIsNotUsed() throws {
        var state = DeckState(try snapshotValue(["cancel"], rev: 2_005))
        state.takeApprovals(from: try snapshotValue(["allow_once"], rev: 2_004))
        XCTAssertEqual(state.attention.first?.permission?.approval?.choices, ["cancel"])
        state.takeApprovals(from: try snapshotValue(["deny"], rev: 2_005))
        XCTAssertEqual(state.attention.first?.permission?.approval?.choices, ["deny"])
    }

    private func snapshotValue(_ choices: [String]?, rev: Rev) throws -> StateSnapshot {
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

    /// 渡ったかの読み直しに失敗したら、状態だけ取り直しても、読んだことにしない。選べる答えは、別に読める。
    func testAFailedHandoverReadingIsTriedAgain() async throws {
        let (transport, model) = try await started([try open(["allow_once"]), try open(["deny"], id: "att-2")])
        attentionResolved(model, rev: 2_001)
        transport.replies[statePath] = try snapshot([try open(["allow_once"], id: "att-2")], rev: 2_002)
        try sessionUpdated(model, rev: 2_002)
        await model.approvalReading?.value
        XCTAssertEqual(model.state?.attention.first?.permission?.approval?.choices, ["allow_once"])
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), ["許可（届いたかは確かめています）"])

        await model.refresh()
        await model.approvalReading?.value
        transport.replies[resolvedPath] = try list([try closed("not_sent", notSent)])
        await model.refresh()
        await model.approvalReading?.value
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), [notSent])
        let count = transport.count(resolvedPath)
        await model.refresh()
        XCTAssertNil(model.approvalReading)
        XCTAssertEqual(transport.count(resolvedPath), count)
    }

    func testAGapReadsWhetherTheAnswerWasHandedOver() async throws {
        let (transport, model) = try await started([try open(["allow_once"])])
        attentionResolved(model, rev: 2_001)
        transport.replies[statePath] = try snapshot([], rev: 2_010)
        transport.replies[resolvedPath] = try list([try closed("written", "許可（Codex に渡した。実行したかは別）")])
        await model.refresh(full: true)
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), ["許可（Codex に渡した。実行したかは別）"])
    }

    /// 切れていた間の分を読めなければ、次の取り直しが「変わっていない」でも読む。
    func testAGapThatCouldNotBeReadIsReadByTheNextRefresh() async throws {
        let (transport, model) = try await started([try open(["allow_once"])])
        attentionResolved(model, rev: 2_001)
        transport.replies[statePath] = try snapshot([], rev: 2_010)
        await model.refresh(full: true)
        await model.approvalReading?.value

        transport.replies[statePath] = .status(304, Data())
        transport.replies[resolvedPath] = try list([try closed("not_sent", notSent)])
        await model.refresh()
        await model.approvalReading?.value
        XCTAssertEqual(model.resolved.map(Presentation.answerSummary), [notSent])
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
