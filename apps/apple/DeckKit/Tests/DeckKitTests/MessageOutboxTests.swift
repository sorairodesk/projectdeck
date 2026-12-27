import Foundation
import XCTest

@testable import DeckKit

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// 応答の前に、テストの処理を1回挟む通信。
private final class PausedTransport: DeckTransport, @unchecked Sendable {
    let base: FakeTransport
    @MainActor var hook: (@MainActor () async -> Void)?

    init(_ base: FakeTransport) {
        self.base = base
    }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        await runHook()
        try Task.checkCancellation()
        return try await base.send(request)
    }

    @MainActor private func runHook() async {
        guard let run = hook else { return }
        hook = nil
        await run()
    }

    func stream(_ request: URLRequest) -> StreamConnection { base.stream(request) }
}

/// つながらないときに押した文を溜め、押した順に同じ鍵で送る（#219③）。Web の outbox.rs と同じ場合を見る。
final class MessageOutboxTests: XCTestCase {
    private let now = date("2026-12-14T10:00:00Z")

    func testMessagesWaitInPressedOrderAndRefusalsStopOnlyTheirTarget() {
        var outbox = MessageOutbox()
        outbox.enqueue(.session("s1"), text: "一つ目", key: "k1", now: now)
        outbox.enqueue(.thread("t1"), text: "返信", key: "k2", now: now)
        outbox.enqueue(.session("s1"), text: "二つ目", key: "k3", now: now)
        XCTAssertEqual(outbox.next?.key, "k1")
        XCTAssertEqual(outbox.pending(.session("s1")).map(\.text), ["一つ目", "二つ目"])

        // 断られた文は消さずに残し、同じ送り先の後ろも止める。ほかの送り先は送る。
        outbox.fail("k1", reason: "送れませんでした：セッションが終わっています")
        XCTAssertEqual(outbox.failure(.session("s1")), "送れませんでした：セッションが終わっています")
        XCTAssertNil(outbox.failure(.thread("t1")))
        XCTAssertEqual(outbox.next?.key, "k2")
        outbox.sent("k2")
        XCTAssertNil(outbox.next)
        XCTAssertTrue(outbox.contains("k1"))

        // 今すぐ送るで、同じ鍵のまま先頭から送り直す。
        outbox.retry(.session("s1"))
        XCTAssertEqual(outbox.next?.key, "k1")
    }

    func testDiscardWritesBackEveryTextInPressedOrder() {
        var outbox = MessageOutbox()
        outbox.enqueue(.coordinator("c1"), text: "一つ目", key: "k1", now: now)
        outbox.enqueue(.session("s1"), text: "別", key: "k2", now: now)
        outbox.enqueue(.coordinator("c1"), text: "二つ目", key: "k3", now: now)
        outbox.fail("k1", reason: "断られた")
        XCTAssertEqual(outbox.discard(.coordinator("c1")), "一つ目\n\n二つ目")
        XCTAssertNil(outbox.failure(.coordinator("c1")))
        XCTAssertEqual(outbox.items.map(\.key), ["k2"])
        // 送っている途中の文は残す（#2352）。
        outbox.enqueue(.session("s1"), text: "後ろ", key: "k4", now: now)
        XCTAssertEqual(outbox.discard(.session("s1"), except: "k2"), "後ろ")
        XCTAssertEqual(outbox.items.map(\.key), ["k2"])
        XCTAssertEqual(MessageOutbox.countLine(1, sending: true), "送信中 1 件")
        XCTAssertEqual(MessageOutbox.countLine(3, sending: true), "送信中 1 件・未送信 2 件")
        XCTAssertEqual(MessageOutbox.writtenBack("一つ目\n\n二つ目", before: "書きかけ"), "一つ目\n\n二つ目\n\n書きかけ")
        XCTAssertEqual(MessageOutbox.writtenBack("一つ目", before: "  "), "一つ目")
        XCTAssertEqual(MessageOutbox.countLine(2), "未送信 2 件")
    }

    func testOnlyUnreachableServicesWait() {
        XCTAssertEqual(MessageSendOutcome.of(DeckClientError.offline("timeout")), .waiting)
        XCTAssertEqual(MessageSendOutcome.of(DeckClientError.http(status: 502)), .waiting)
        let ended = ApiError(kind: .conflict, message: "セッションが終わっています", hint: nil, approval_kind: nil)
        XCTAssertEqual(MessageSendOutcome.of(DeckClientError.api(ended)), .refused(reason: "送れませんでした：セッションが終わっています"))
        XCTAssertEqual(MessageSendOutcome.of(DeckClientError.http(status: 404)), .refused(reason: "送れませんでした：サービスが失敗を返しました（HTTP 404）"))
    }

    /// 相手へ書いたが届いたか分からない文は、断られた文と分けて覚える（#1639）。
    func testAnUnconfirmedMessageIsToldApartUntilItIsTakenOut() {
        let unknown = ApiError(kind: .internal, message: "届いたかは分からない", hint: nil, approval_kind: "delivery_unknown")
        XCTAssertEqual(MessageSendOutcome.of(DeckClientError.api(unknown)), .unconfirmed(reason: "届いたかは分からない"))

        var outbox = MessageOutbox()
        outbox.enqueue(.session("s1"), text: "一つ目", key: "k1", now: now)
        outbox.enqueue(.session("s1"), text: "二つ目", key: "k2", now: now)
        outbox.fail("k1", reason: "届いたかは分からない", unconfirmed: true)
        XCTAssertEqual(outbox.unconfirmed(.session("s1")), "k1")
        XCTAssertNil(outbox.unconfirmed(.session("s2")))
        XCTAssertNil(outbox.next)

        // 届いていたと見て外せば、残りを送る。次に断られた文は、届いたか分からない文ではない。
        outbox.sent("k1")
        XCTAssertNil(outbox.unconfirmed(.session("s1")))
        XCTAssertEqual(outbox.next?.key, "k2")
        outbox.fail("k2", reason: "断られた")
        XCTAssertNil(outbox.unconfirmed(.session("s1")))

        outbox.fail("k2", reason: "届いたかは分からない", unconfirmed: true)
        XCTAssertEqual(outbox.discard(.session("s1")), "二つ目")
        XCTAssertNil(outbox.unconfirmed(.session("s1")))

        XCTAssertEqual(MessageOutbox.countLine(1, unconfirmed: true), "届いたか不明 1 件")
        XCTAssertEqual(MessageOutbox.countLine(3, unconfirmed: true), "届いたか不明 1 件・未送信 2 件")
    }

    /// 前の版が保存したファイルには、後から足した欄がない。それでも未送信の文を失わない（#1639）。
    func testMessagesSavedByAnOlderVersionAreStillRead() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = MessageOutboxStore(file: directory.appendingPathComponent("outbox.json"))
        let old = #"{"items":[{"target":{"session":{"_0":"s1"}},"text":"一つ目","key":"k1","queuedAt":"2026-12-14T10:00:00Z"}],"failures":{"session:s1":"断られた"}}"#
        try Data(old.utf8).write(to: store.file)

        var outbox = store.load()
        XCTAssertEqual(outbox.pending(.session("s1")).map(\.text), ["一つ目"])
        XCTAssertEqual(outbox.failure(.session("s1")), "断られた")
        XCTAssertNil(outbox.unconfirmed(.session("s1")))

        outbox.fail("k1", reason: "届いたかは分からない", unconfirmed: true)
        store.save(outbox)
        XCTAssertEqual(store.load(), outbox)
        XCTAssertEqual(store.load().unconfirmed(.session("s1")), "k1")
    }

    func testTheStoreKeepsMessagesUntilTheyAreSent() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = MessageOutboxStore(directory: directory, server: URL(string: "http://deck.example:18765")!)
        XCTAssertEqual(store.load(), MessageOutbox())

        var outbox = MessageOutbox()
        outbox.enqueue(.thread("t1"), text: "返信", key: "k1", now: now)
        outbox.fail("k1", reason: "断られた")
        store.save(outbox)
        XCTAssertEqual(store.load(), outbox)

        outbox.sent("k1")
        store.save(outbox)
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.file.path))
    }
}

/// 送る道（セッション・bot・スレッドの返信）を送り待ちにつないだ DeckModel（#219③）。
@MainActor
final class MessageOutboxModelTests: XCTestCase {
    private func model(_ transport: DeckTransport) -> DeckModel {
        DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport),
            retry: RetryPolicy(initial: 0.01, maximum: 0.02))
    }

    /// 送った文の、道と冪等キー。
    private func sent(_ transport: FakeTransport) throws -> [(String, String)] {
        try transport.requests.filter { $0.httpMethod == "POST" }.map {
            ($0.url?.path ?? "", try DeckJSON.decoder().decode(SendRequest.self, from: $0.httpBody!).idempotency_key)
        }
    }

    func testOfflineMessagesWaitAndGoOutInPressedOrderWithTheSameKey() async throws {
        let outcome = try fixture("send_outcome")
        let transport = FakeTransport([
            .failure(.notConnectedToInternet), .failure(.notConnectedToInternet),
            .status(200, outcome), .status(200, outcome),
        ])
        let model = model(transport)

        // つながらないと失敗にせず待つ。後から押した文は、先の文を追い越さない。
        let first = await model.submit("一つ目", to: .session("s1"))
        XCTAssertEqual(first, .waiting)
        XCTAssertNil(model.notice)
        let second = await model.submit("二つ目", to: .session("s1"))
        XCTAssertEqual(second, .waiting)
        XCTAssertEqual(model.outbox.pending(.session("s1")).map(\.text), ["一つ目", "二つ目"])
        let keys = model.outbox.items.map(\.key)

        // つながったら、押した順に同じ鍵で送る。
        let drained = await model.sendOutbox()
        XCTAssertTrue(drained)
        XCTAssertTrue(model.outbox.isEmpty)
        let posts = try sent(transport)
        XCTAssertEqual(posts.map(\.1), [keys[0], keys[0], keys[0], keys[1]])
        XCTAssertTrue(posts.allSatisfy { $0.0 == "/v2/sessions/s1/messages" })
    }

    func testARefusedMessageStaysWithItsReasonAndCanBeWrittenBack() async throws {
        let ended = ApiError(kind: .conflict, message: "セッションが終わっています", hint: nil, approval_kind: nil)
        let transport = FakeTransport([.status(409, try DeckJSON.encoder().encode(ended))])
        let model = model(transport)

        let sent = await model.send("続きをお願い", to: "s1")
        XCTAssertFalse(sent)
        XCTAssertEqual(model.outbox.failure(.session("s1")), "送れませんでした：セッションが終わっています")
        XCTAssertEqual(model.outbox.pending(.session("s1")).map(\.text), ["続きをお願い"])

        // 断られた送り先の後ろの文も、送らずに止める。
        let next = await model.submit("もう一つ", to: .session("s1"))
        XCTAssertEqual(next, .refused)
        XCTAssertEqual(transport.requests.count, 1)

        XCTAssertEqual(model.discardOutbox(.session("s1")), "続きをお願い\n\nもう一つ")
        XCTAssertTrue(model.outbox.isEmpty)
    }

    /// 届いたか分からない文は、つながっても勝手に送り直さない。外せば残りを、書き戻せば全部を欄へ返す（#1639）。
    func testAnUnconfirmedMessageIsTakenOutOrWrittenBack() async throws {
        let unknown = try DeckJSON.encoder().encode(
            ApiError(kind: .internal, message: "届いたかは分からない", hint: nil, approval_kind: "delivery_unknown"))
        let transport = FakeTransport([.status(500, unknown), .status(200, try fixture("send_outcome")), .status(500, unknown)])
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = MessageOutboxStore(file: directory.appendingPathComponent("outbox.json"))
        let model = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport), outboxStore: store)

        let first = await model.submit("一つ目", to: .session("s1"))
        XCTAssertEqual(first, .refused)
        XCTAssertEqual(model.outbox.failure(.session("s1")), "届いたかは分からない")
        let second = await model.submit("二つ目", to: .session("s1"))
        XCTAssertEqual(second, .refused)
        XCTAssertEqual(transport.requests.count, 1)
        let keys = model.outbox.items.map(\.key)
        XCTAssertEqual(model.outbox.unconfirmed(.session("s1")), keys[0])

        await model.takeUnconfirmed(.session("s1"))
        XCTAssertTrue(model.outbox.isEmpty)
        XCTAssertEqual(try sent(transport).map(\.1), keys)
        // もう一度押しても、何も起きない。
        await model.takeUnconfirmed(.session("s1"))
        XCTAssertEqual(transport.requests.count, 2)

        // 外したことは端末にも残り、開き直しても戻ってこない。
        XCTAssertEqual(store.load(), MessageOutbox())
        await model.submit("三つ目", to: .session("s1"))
        XCTAssertEqual(store.load().unconfirmed(.session("s1")), model.outbox.items.first?.key)
        XCTAssertEqual(model.discardOutbox(.session("s1")), "三つ目")
        XCTAssertNil(model.outbox.unconfirmed(.session("s1")))
    }

    /// 初めて送って応答を待つ間は「送信中」で、書き戻せない。後ろに押した文だけを返す（#2352）。
    func testAMessageThatIsBeingSentIsNotWrittenBack() async throws {
        let unknown = try DeckJSON.encoder().encode(
            ApiError(kind: .internal, message: "届いたかは分からない", hint: nil, approval_kind: "delivery_unknown"))
        let transport = PausedTransport(FakeTransport([.status(500, unknown)]))
        let model = model(transport)
        let target = OutboxTarget.session("s1")
        var seen: [String] = []
        transport.hook = {
            XCTAssertEqual(model.sendingMessage(target), model.outbox.items.first?.key)
            XCTAssertNil(model.sendingMessage(.session("s2")))
            seen.append(model.discardOutbox(target))
            // 待つ間に押した文は、後ろに並ぶ。
            _ = await model.submit("二つ目", to: target)
            XCTAssertNotNil(model.sendingMessage(target))
            seen.append(model.discardOutbox(target))
        }
        let result = await model.submit("一つ目", to: target)
        XCTAssertEqual(seen, ["", "二つ目"])
        // 消えずに、届いたか分からないと出る。
        XCTAssertEqual(result, .refused)
        XCTAssertNil(model.sendingMessage(target))
        XCTAssertEqual(model.outbox.unconfirmed(target), model.outbox.items.first?.key)
        XCTAssertFalse(model.mayHaveArrived(target))
        XCTAssertEqual(model.discardOutbox(target), "一つ目")
    }

    /// つながるのを待っている文は、送り直して応答を待つ間も取りやめられる（#2352）。
    func testAWaitingMessageCanBeWrittenBackWhileItIsSentAgain() async throws {
        let transport = PausedTransport(FakeTransport([.failure(.timedOut), .failure(.timedOut)]))
        let model = model(transport)
        let target = OutboxTarget.session("s1")
        let first = await model.submit("一つ目", to: target)
        XCTAssertEqual(first, .waiting)
        XCTAssertTrue(model.mayHaveArrived(target))
        XCTAssertFalse(model.mayHaveArrived(.session("s2")))

        var seen: String?
        transport.hook = {
            XCTAssertNil(model.sendingMessage(target))
            XCTAssertTrue(model.mayHaveArrived(target))
            seen = model.discardOutbox(target)
        }
        await model.sendOutbox()
        XCTAssertEqual(seen, "一つ目")
        XCTAssertTrue(model.outbox.isEmpty)
        XCTAssertFalse(model.mayHaveArrived(target))
    }

    /// 待っていた文がつながって断られたら、もう待っている文ではない。送り直す間は「送信中」（#2352）。
    func testAWaitingMessageThatWasRefusedIsShownAsBeingSentAgain() async throws {
        let ended = try DeckJSON.encoder().encode(
            ApiError(kind: .conflict, message: "セッションが終わっています", hint: nil, approval_kind: nil))
        let transport = PausedTransport(FakeTransport([.failure(.timedOut), .status(409, ended), .status(409, ended)]))
        let model = model(transport)
        let target = OutboxTarget.session("s1")
        _ = await model.submit("一つ目", to: target)
        await model.sendOutbox()
        XCTAssertNotNil(model.outbox.failure(target))
        XCTAssertFalse(model.mayHaveArrived(target))
        var sending = false
        transport.hook = { sending = model.sendingMessage(target) != nil }
        await model.retryOutbox(target)
        XCTAssertTrue(sending)
    }

    /// 前に開いたときから残っている文も、つながるのを待っている文として扱う。
    func testAMessageLeftFromTheLastTimeIsWaiting() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = MessageOutboxStore(file: directory.appendingPathComponent("outbox.json"))
        var saved = MessageOutbox()
        saved.enqueue(.session("s1"), text: "一つ目", key: "k1", now: Date())
        store.save(saved)
        let model = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: FakeTransport()),
            outboxStore: store)
        XCTAssertTrue(model.mayHaveArrived(.session("s1")))
        XCTAssertEqual(model.discardOutbox(.session("s1")), "一つ目")

        // 送り先が2つ待っていれば、どちらの先頭も送ってみたかもしれない。後ろの文は送っていない。
        saved.enqueue(.session("s1"), text: "二つ目", key: "k2", now: Date())
        saved.enqueue(.thread("t1"), text: "返信", key: "k3", now: Date())
        XCTAssertEqual(saved.headKeys, ["k1", "k3"])
        store.save(saved)
        let both = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: FakeTransport()),
            outboxStore: store)
        XCTAssertTrue(both.mayHaveArrived(.session("s1")))
        XCTAssertTrue(both.mayHaveArrived(.thread("t1")))

        // 断られて止まった文は届いていない。開き直しても、送り直す間は「送信中」（#2352）。
        saved.fail("k1", reason: "断られた")
        store.save(saved)
        let transport = PausedTransport(FakeTransport())
        let reopened = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport), outboxStore: store)
        XCTAssertFalse(reopened.mayHaveArrived(.session("s1")))
        var sending: IdempotencyKey?
        transport.hook = { sending = reopened.sendingMessage(.session("s1")) }
        await reopened.retryOutbox(.session("s1"))
        XCTAssertEqual(sending, "k1")
    }

    /// 送る途中で取り消された文は、届いたか分からない。次に送る間も取りやめられる。
    func testAMessageThatWasCancelledIsWaiting() async throws {
        let transport = PausedTransport(FakeTransport())
        let model = model(transport)
        transport.hook = { withUnsafeCurrentTask { $0?.cancel() } }
        let target = OutboxTarget.session("s1")
        await Task { _ = await model.submit("一つ目", to: target) }.value
        XCTAssertNil(model.outbox.failure(target))
        XCTAssertTrue(model.mayHaveArrived(target))
        var sending = true
        transport.hook = { sending = model.sendingMessage(target) != nil }
        await model.sendOutbox()
        XCTAssertFalse(sending)
    }

    /// つながらないと分かっている間に押した文は、初めてでも取りやめられる。断られた文の送り直しは「送信中」。
    func testOnlyAConnectedFirstTryIsShownAsBeingSent() async throws {
        let ended = try DeckJSON.encoder().encode(
            ApiError(kind: .conflict, message: "セッションが終わっています", hint: nil, approval_kind: nil))
        let transport = PausedTransport(FakeTransport([.failure(.timedOut), .status(409, ended), .status(409, ended)]))
        let model = model(transport)
        let target = OutboxTarget.session("s1")
        await model.refresh()
        guard case .offline = model.connection else { return XCTFail("つながっている") }
        var sending: [Bool] = []
        transport.hook = { sending.append(model.sendingMessage(target) != nil) }
        _ = await model.submit("一つ目", to: target)
        XCTAssertEqual(sending, [false])

        let online = self.model(transport)
        transport.hook = { sending.append(online.sendingMessage(target) != nil) }
        _ = await online.submit("一つ目", to: target)
        XCTAssertNotNil(online.outbox.failure(target))
        transport.hook = { sending.append(online.sendingMessage(target) != nil) }
        await online.retryOutbox(target)
        XCTAssertEqual(sending, [false, true, true])
    }

    func testABotSessionIsReachedThroughItsCoordinator() async throws {
        let transport = FakeTransport([.status(200, try fixture("coordinator_send_outcome"))])
        let model = model(transport)
        XCTAssertEqual(model.messageTarget(for: "c0ffee00-1111-4222-8333-444455556666"), .session("c0ffee00-1111-4222-8333-444455556666"))

        // bot に一度送ると、その bot のセッションの会話から送る文も bot 経由になる。
        _ = await model.sendToCoordinator("coord-abc", text: "確認です")
        XCTAssertEqual(model.messageTarget(for: "c0ffee00-1111-4222-8333-444455556666"), .coordinator("coord-abc"))
        XCTAssertEqual(model.messageTarget(for: "s1"), .session("s1"))
    }

    func testABotMessageQueuedOfflineOpensItsSessionOnceDelivered() async throws {
        let transport = FakeTransport([
            .failure(.timedOut),
            .status(200, try fixture("coordinator_send_outcome")),
        ])
        let model = model(transport)

        let none = await model.sendToCoordinator("coord-abc", text: "確認です")
        XCTAssertNil(none)
        XCTAssertEqual(model.outbox.pending(.coordinator("coord-abc")).count, 1)

        await model.retryOutbox(.coordinator("coord-abc"))
        XCTAssertTrue(model.outbox.isEmpty)
        XCTAssertEqual(model.coordinatorSessions["c0ffee00-1111-4222-8333-444455556666"], "coord-abc")
    }

    func testAThreadReplyIsKeptUntilTheServiceTakesIt() async throws {
        let transport = FakeTransport([
            .failure(.networkConnectionLost),
            .status(200, try fixture("thread_post")),
            .status(200, try fixture("thread_page")),
        ])
        let model = model(transport)

        let first = await model.addTextPost("t1", body: "あとで見ます")
        XCTAssertFalse(first)
        XCTAssertEqual(model.outbox.pending(.thread("t1")).map(\.text), ["あとで見ます"])

        let drained = await model.sendOutbox()
        XCTAssertTrue(drained)
        XCTAssertTrue(model.outbox.isEmpty)
        let keys = try transport.requests.filter { $0.httpMethod == "POST" }.map {
            XCTAssertEqual($0.url?.path, "/v2/threads/t1/posts")
            return try DeckJSON.decoder().decode(AddTextPostRequest.self, from: $0.httpBody!).idempotency_key
        }
        XCTAssertEqual(keys.count, 2)
        XCTAssertEqual(keys[0], keys[1])
    }

    func testTheModelReadsAndSavesTheOutbox() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = MessageOutboxStore(file: directory.appendingPathComponent("outbox.json"))
        let first = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: FakeTransport()),
            outboxStore: store)
        _ = await first.submit("一つ目", to: .session("s1"))
        let second = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: FakeTransport()),
            outboxStore: store)
        XCTAssertEqual(second.outbox.pending(.session("s1")).map(\.text), ["一つ目"])
    }
}
