import Foundation
import XCTest

@testable import DeckKit

/// つながらないときの答えの待ち行列（#219②）。
@MainActor
final class AnswerQueueTests: XCTestCase {
    private let now = date("2026-12-01T09:41:00Z")

    /// 見本の判断待ち（選択肢は「提供元の ID のまま」「Deck が別に振る」）を、ID を変えて未回答にしたもの。
    private func item(_ id: String) throws -> AttentionItem {
        var object = try XCTUnwrap(
            JSONSerialization.jsonObject(with: fixture("attention_item_decision")) as? [String: Any])
        object["id"] = id
        object["status"] = "open"
        object.removeValue(forKey: "answer")
        object.removeValue(forKey: "resolved_at")
        let data = try JSONSerialization.data(withJSONObject: object)
        return try DeckJSON.decoder().decode(AttentionItem.self, from: data)
    }

    private func reply(_ id: String) throws -> Data {
        try DeckJSON.encoder().encode(item(id))
    }

    private func apiError(_ kind: ApiErrorKind, _ status: Int) throws -> FakeTransport.Reply {
        .status(status, try DeckJSON.encoder().encode(ApiError(kind: kind, message: "閉じています", hint: nil, approval_kind: nil)))
    }

    private func model(_ transport: FakeTransport, store: AnswerQueueStore? = nil) -> DeckModel {
        DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport),
            answerQueueStore: store, retry: RetryPolicy(initial: 0.01, maximum: 0.02))
    }

    private func temporaryStore() throws -> AnswerQueueStore {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: directory) }
        return AnswerQueueStore(directory: directory, server: URL(string: "http://deck.example:1")!)
    }

    private func sent(_ transport: FakeTransport) throws -> [(path: String, key: IdempotencyKey)] {
        try transport.requests.map {
            ($0.url?.path ?? "", try DeckJSON.decoder().decode(AnswerRequest.self, from: $0.httpBody!).idempotency_key)
        }
    }

    func testLaterAnswersWaitBehindTheFirst() async throws {
        let first = try item("att-a")
        let second = try item("att-b")
        let transport = FakeTransport([
            .failure(.notConnectedToInternet),  // 1件目：届かない → 待つ
            .failure(.notConnectedToInternet),  // 2件目を答えたとき、先に1件目を送ってみる → 届かない
            .status(200, try reply("att-a")),  // つながった：1件目
            .status(200, try reply("att-b")),  // 2件目
        ])
        let model = model(transport)
        let choice = AttentionAnswer.choice(ChoiceAnswer(indexes: [1], edits: nil, reason: nil))

        let a = await model.answer(first, with: choice)
        let b = await model.answer(second, with: .text(TextAnswer(text: "あとで")))
        XCTAssertTrue(a)
        XCTAssertTrue(b)
        XCTAssertNil(model.notice)
        XCTAssertEqual(model.answerQueue.items.map(\.attention), ["att-a", "att-b"])
        XCTAssertEqual(model.answerQueue.queued("att-a")?.label, "Deck が別に振る")
        XCTAssertEqual(transport.requests.count, 2)
        // 2件目は1件目を追い越さない（送ったのは2回とも1件目）。
        XCTAssertEqual(try sent(transport).map(\.path), ["/v2/attention/att-a/answer", "/v2/attention/att-a/answer"])

        let emptied = await model.sendQueuedAnswers()
        XCTAssertTrue(emptied)
        let all = try sent(transport)
        XCTAssertEqual(
            all.map(\.path),
            [
                "/v2/attention/att-a/answer", "/v2/attention/att-a/answer", "/v2/attention/att-a/answer",
                "/v2/attention/att-b/answer",
            ])
        // 1件目は3回とも同じ鍵で送る。
        XCTAssertEqual(Set(all.prefix(3).map(\.key)).count, 1)
        XCTAssertTrue(model.answerQueue.isEmpty)
        XCTAssertEqual(model.resolved.map(\.id), ["att-b", "att-a"])
    }

    func testClosedAttentionIsReportedAndTheRestContinue() async throws {
        let transport = FakeTransport([
            .failure(.timedOut),
            .failure(.timedOut),
            try apiError(.conflict, 409),
            .status(200, try reply("att-b")),
        ])
        let model = model(transport)
        _ = await model.answer(try item("att-a"), with: .dismiss(DismissAnswer(reason: nil)))
        _ = await model.answer(try item("att-b"), with: .choice(ChoiceAnswer(indexes: [0], edits: nil, reason: nil)))

        await model.sendQueuedAnswers()

        XCTAssertTrue(model.answerQueue.isEmpty)
        XCTAssertEqual(model.undeliveredAnswers.map(\.attention), ["att-a"])
        XCTAssertEqual(model.undeliveredAnswers.first?.label, "取り下げ")
        XCTAssertEqual(model.undeliveredAnswers.first?.reason, "送る前に判断待ちが閉じていました")
        XCTAssertEqual(model.resolved.map(\.id), ["att-b"])
        XCTAssertNil(model.notice)

        model.dismissUndelivered("att-a")
        XCTAssertTrue(model.undeliveredAnswers.isEmpty)
    }

    func testServerFailureKeepsTheQueue() async throws {
        let transport = FakeTransport([.failure(.timedOut), .status(502, Data("bad gateway".utf8))])
        let model = model(transport)
        _ = await model.answer(try item("att-a"), with: .dismiss(DismissAnswer(reason: nil)))

        let emptied = await model.sendQueuedAnswers()
        XCTAssertFalse(emptied)
        XCTAssertEqual(model.answerQueue.count, 1)
        XCTAssertTrue(model.undeliveredAnswers.isEmpty)
    }

    func testOtherFailuresAreNotQueued() async throws {
        let transport = FakeTransport([try apiError(.invalid, 400)])
        let model = model(transport)

        let answered = await model.answer(try item("att-a"), with: .text(TextAnswer(text: "")))
        XCTAssertFalse(answered)
        XCTAssertEqual(model.notice, "閉じています")
        XCTAssertTrue(model.answerQueue.isEmpty)
    }

    func testChangingAQueuedAnswerKeepsItsPlaceWithANewKey() throws {
        let a = try item("att-a")
        let b = try item("att-b")
        var queue = AnswerQueue()
        queue.enqueue(a, answer: .choice(ChoiceAnswer(indexes: [0], edits: nil, reason: nil)), approval: nil, key: "k1", now: now)
        queue.enqueue(b, answer: .dismiss(DismissAnswer(reason: nil)), approval: nil, key: "k2", now: now)
        queue.enqueue(a, answer: .choice(ChoiceAnswer(indexes: [1], edits: nil, reason: nil)), approval: nil, key: "k3", now: now)
        XCTAssertEqual(queue.items.map(\.attention), ["att-a", "att-b"])
        XCTAssertEqual(queue.queued("att-a")?.key, "k3")
        XCTAssertEqual(queue.queued("att-a")?.label, "Deck が別に振る")
        // 同じ答えをもう一度押しても、鍵は変えない。
        queue.enqueue(a, answer: .choice(ChoiceAnswer(indexes: [1], edits: nil, reason: nil)), approval: nil, key: "k4", now: now)
        XCTAssertEqual(queue.queued("att-a")?.key, "k3")

        // 送っている間に答えを変えた（鍵が違う）ら、送り終えても変えた答えを残す。
        queue.remove("att-a", key: "k1")
        XCTAssertEqual(queue.count, 2)
        queue.remove("att-a", key: "k3")
        XCTAssertEqual(queue.items.map(\.attention), ["att-b"])
    }

    func testOutcomes() {
        let api = { (kind: ApiErrorKind) in DeckClientError.api(ApiError(kind: kind, message: "だめ", hint: nil, approval_kind: nil)) }
        XCTAssertEqual(QueuedAnswerOutcome.of(DeckClientError.offline("x")), .retryLater)
        XCTAssertEqual(QueuedAnswerOutcome.of(DeckClientError.http(status: 503)), .retryLater)
        XCTAssertEqual(QueuedAnswerOutcome.of(DeckClientError.unauthorized), .retryLater)
        XCTAssertEqual(QueuedAnswerOutcome.of(api(.`internal`)), .retryLater)
        XCTAssertEqual(QueuedAnswerOutcome.of(api(.conflict)), .rejected(reason: "送る前に判断待ちが閉じていました"))
        XCTAssertEqual(QueuedAnswerOutcome.of(api(.notFound)), .rejected(reason: "判断待ちが見つかりませんでした"))
        XCTAssertEqual(QueuedAnswerOutcome.of(api(.forbidden)), .rejected(reason: "受け付けられませんでした：だめ"))
    }

    private func approvalChanged(_ kind: ApiErrorKind = .notFetched) -> ApiError {
        ApiError(
            kind: kind, message: "確かめている間に変わった", hint: .retryLater,
            approval_kind: "approval_validation_conflict")
    }

    /// 開いている判断待ちを `ids` だけにした、全体の見本。
    private func snapshot(open ids: [String]) throws -> FakeTransport.Reply {
        var object = try XCTUnwrap(
            JSONSerialization.jsonObject(with: fixture("state_snapshot")) as? [String: Any])
        object["attention"] = try ids.map { try JSONSerialization.jsonObject(with: reply($0)) }
        return .status(200, try JSONSerialization.data(withJSONObject: object))
    }

    func testAChangedApprovalIsNotSentAgainOnItsOwn() async throws {
        let fresh = QueuedAnswerOutcome.rejected(reason: ApprovalRefusal.freshAnswerText)
        XCTAssertEqual(QueuedAnswerOutcome.of(DeckClientError.api(approvalChanged())), fresh)
        // 閉じていれば（409）今までどおり
        XCTAssertEqual(
            QueuedAnswerOutcome.of(DeckClientError.api(approvalChanged(.conflict))),
            .rejected(reason: "送る前に判断待ちが閉じていました"))
        // 知らない理由の名前は、今までどおり種類で決める
        XCTAssertEqual(
            QueuedAnswerOutcome.of(
                DeckClientError.api(
                    ApiError(kind: .notFetched, message: "x", hint: .retryLater, approval_kind: "something_new"))),
            .retryLater)

        // 待っていた答えは外して知らせ、後ろの答えは止めない
        let changed = FakeTransport.Reply.status(503, try DeckJSON.encoder().encode(approvalChanged()))
        let transport = FakeTransport([
            .failure(.notConnectedToInternet), .failure(.notConnectedToInternet), changed,
            try snapshot(open: ["att-a", "att-b"]), .status(200, try reply("att-b")), .status(200, try reply("att-a")),
        ])
        let model = model(transport)
        let choice = AttentionAnswer.choice(ChoiceAnswer(indexes: [1], edits: nil, reason: nil))
        _ = await model.answer(try item("att-a"), with: choice)
        _ = await model.answer(try item("att-b"), with: choice)
        let emptied = await model.sendQueuedAnswers()
        XCTAssertTrue(emptied)
        XCTAssertEqual(model.undeliveredAnswers.map(\.attention), ["att-a"])
        XCTAssertEqual(model.undeliveredAnswers.map(\.reason), [ApprovalRefusal.freshAnswerText])
        // カードを取り直している
        XCTAssertEqual(model.state?.attention.map(\.id), ["att-a"])

        // 答え直して通ったら、知らせも消える
        let answered = await model.answer(try item("att-a"), with: choice)
        XCTAssertTrue(answered)
        XCTAssertTrue(model.undeliveredAnswers.isEmpty)
    }

    func testAChangedApprovalThatHasClosedDoesNotAskAgain() async throws {
        let changed = FakeTransport.Reply.status(503, try DeckJSON.encoder().encode(approvalChanged()))
        let model = model(FakeTransport([changed, try snapshot(open: [])]))
        let refused = await model.answer(try item("att-a"), with: .choice(ChoiceAnswer(indexes: [1], edits: nil, reason: nil)))
        XCTAssertFalse(refused)
        XCTAssertEqual(model.notice, ApprovalRefusal.changedThenClosedText)
    }

    func testThePermissionViewIsRebuiltOnlyWhenAVersionedApprovalChanges() throws {
        let plain = PermissionRequest(
            request_id: "r", tool_name: "Bash", tool_use_id: nil, block_id: nil, input_preview: "ls",
            truncation: nil, blocked_path: nil, cwd: nil, approval: nil)
        XCTAssertEqual(ApprovalRefusal.viewVersion(plain), "")

        let open = try DeckJSON.decoder().decode(AttentionItem.self, from: fixture("attention_item_approval_open"))
        let request = try XCTUnwrap(open.permission)
        let offer = try XCTUnwrap(request.approval)
        XCTAssertEqual(offer.choices, ["allow_once", "deny"])
        let changed = PermissionRequest(
            request_id: request.request_id, tool_name: request.tool_name, tool_use_id: nil, block_id: nil,
            input_preview: request.input_preview, truncation: nil, blocked_path: nil, cwd: nil,
            approval: ApprovalOffer(
                generation: offer.generation, fingerprint: "another", choices: offer.choices, delivery: nil))
        XCTAssertNotEqual(ApprovalRefusal.viewVersion(request), ApprovalRefusal.viewVersion(changed))

        let failure = try DeckJSON.decoder().decode(ApiError.self, from: fixture("api_error_approval_changed"))
        XCTAssertTrue(ApprovalRefusal.asksFreshAnswer(DeckClientError.api(failure)))
    }

    func testAnsweringAgainAfterAChangedApprovalUsesANewKey() async throws {
        let changed = FakeTransport.Reply.status(503, try DeckJSON.encoder().encode(approvalChanged()))
        let transport = FakeTransport([
            changed, try snapshot(open: ["att-a"]), .status(200, try reply("att-a")),
        ])
        let model = model(transport)
        let choice = AttentionAnswer.choice(ChoiceAnswer(indexes: [1], edits: nil, reason: nil))
        let refused = await model.answer(try item("att-a"), with: choice)
        XCTAssertFalse(refused)
        XCTAssertEqual(model.notice, ApprovalRefusal.freshAnswerText)
        XCTAssertTrue(model.answerQueue.isEmpty)
        XCTAssertEqual(model.state?.attention.map(\.id), ["att-a"])

        let answered = await model.answer(try item("att-a"), with: choice)
        XCTAssertTrue(answered)
        let keys = try transport.requests.filter { $0.httpMethod == "POST" }.map {
            try DeckJSON.decoder().decode(AnswerRequest.self, from: $0.httpBody!).idempotency_key
        }
        XCTAssertEqual(keys.count, 2)
        XCTAssertNotEqual(keys[0], keys[1])
    }

    func testQueueStaysOnTheDevice() async throws {
        let store = try temporaryStore()
        let transport = FakeTransport([.failure(.timedOut)])
        let first = model(transport, store: store)
        _ = await first.answer(try item("att-a"), with: .allow(AllowAnswer(remember: false, edited_input: nil, edited_risk: nil)))
        XCTAssertTrue(FileManager.default.fileExists(atPath: store.file.path))

        // 開き直しても、待った答えと鍵が残る。
        let reopened = model(FakeTransport([.status(200, try reply("att-a"))]), store: store)
        XCTAssertEqual(reopened.answerQueue.items.map(\.attention), ["att-a"])
        XCTAssertEqual(reopened.answerQueue.items.map(\.key), first.answerQueue.items.map(\.key))
        XCTAssertEqual(reopened.answerQueue.queued("att-a")?.label, "許可")

        await reopened.sendQueuedAnswers()
        XCTAssertTrue(reopened.answerQueue.isEmpty)
        // 空になったらファイルを消す。
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.file.path))
        XCTAssertTrue(store.load().isEmpty)
    }

    func testLines() {
        XCTAssertEqual(Presentation.queuedAnswersLine(2), "未送信の答えが 2 件あります。つながったら順に送ります。")
        let queued = QueuedAnswer(
            attention: "att-a", answer: .dismiss(DismissAnswer(reason: nil)), approval: nil, key: "k", queuedAt: now,
            title: "問い", label: "取り下げ")
        XCTAssertEqual(
            Presentation.queuedAnswerLine(queued), "つながっていないため、「取り下げ」はまだ送っていません。つながったら自動で送ります。")
    }
}
