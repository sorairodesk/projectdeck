import Foundation
import XCTest

@testable import DeckKit

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// 要求を受けたところで、テストの処理を挟む通信。答えの返事や取り直しを待つ間に起きることを試す。
private final class HookTransport: DeckTransport, @unchecked Sendable {
    let base: FakeTransport
    @MainActor var hooks: [(method: String, run: @MainActor () async -> Void)] = []

    init(_ base: FakeTransport) {
        self.base = base
    }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        await runHook(request.httpMethod ?? "GET")
        return try await base.send(request)
    }

    /// 最初の処理の `method` に合う要求なら、外して動かす。
    @MainActor private func runHook(_ method: String) async {
        guard let next = hooks.first, next.method == method else { return }
        hooks.removeFirst()
        await next.run()
    }

    func stream(_ request: URLRequest) -> StreamConnection { base.stream(request) }
}

/// 挟んだ処理が見た、列に残っている答えの指紋。まだ見ていなければ `nil`。
@MainActor
private final class Seen {
    var value: [String?]?
}

/// 版を確かめて答える権限の確認（#90）。答えに見ていた版を添え、選べる答えだけを出す。
@MainActor
final class ApprovalAnswerTests: XCTestCase {
    private let allow = AttentionAnswer.allow(AllowAnswer(remember: false, edited_input: nil, edited_risk: nil))
    private let deny = AttentionAnswer.deny(DenyAnswer(message: ""))

    /// 権限の確認。`choices` を渡すと、版を確かめる確認にする。
    private func item(
        _ id: String = "att-1", choices: [String]? = ["allow_once", "deny"], fingerprint: String = "f1"
    ) throws -> AttentionItem {
        var object = try XCTUnwrap(
            JSONSerialization.jsonObject(with: fixture("attention_item_approval_open")) as? [String: Any])
        object["id"] = id
        var permission = try XCTUnwrap(object["permission"] as? [String: Any])
        if let choices {
            permission["approval"] = ["generation": "g1", "fingerprint": fingerprint, "choices": choices] as [String: Any]
        } else {
            permission.removeValue(forKey: "approval")
            // 省いた所のある確認は、まとめて答えられない（#1894）。
            permission.removeValue(forKey: "truncation")
        }
        object["permission"] = permission
        let data = try JSONSerialization.data(withJSONObject: object)
        return try DeckJSON.decoder().decode(AttentionItem.self, from: data)
    }

    private func reply(_ item: AttentionItem) throws -> FakeTransport.Reply {
        .status(200, try DeckJSON.encoder().encode(item))
    }

    /// 答えた版が今の確認と違う、という断り（400）。
    private func mismatch() throws -> FakeTransport.Reply {
        .status(400, try DeckJSON.encoder().encode(mismatchError))
    }

    private var mismatchError: ApiError {
        ApiError(kind: .invalid, message: "今の確認と違う", hint: nil, approval_kind: "fingerprint_mismatch")
    }

    private func snapshot(_ items: [AttentionItem]) throws -> FakeTransport.Reply {
        var object = try XCTUnwrap(
            JSONSerialization.jsonObject(with: fixture("state_snapshot")) as? [String: Any])
        object["attention"] = try items.map {
            try JSONSerialization.jsonObject(with: DeckJSON.encoder().encode($0))
        }
        return .status(200, try JSONSerialization.data(withJSONObject: object))
    }

    private func model(_ transport: DeckTransport, store: AnswerQueueStore? = nil) -> DeckModel {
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

    /// 答えの要求。まとめて送ったあとの組の記録（#994）は、別に送るので数えない。
    private func answerPosts(_ transport: FakeTransport) -> [URLRequest] {
        transport.requests.filter { $0.httpMethod == "POST" && $0.url?.lastPathComponent == "answer" }
    }

    /// 答えを送った判断待ち。
    private func answered(_ transport: FakeTransport) -> [String?] {
        answerPosts(transport).map { $0.url?.pathComponents.dropLast().last }
    }

    /// 送った答え。
    private func answers(_ transport: FakeTransport) throws -> [AnswerRequest] {
        try answerPosts(transport).map {
            try DeckJSON.decoder().decode(AnswerRequest.self, from: $0.httpBody!)
        }
    }

    private func close(_ model: DeckModel, _ id: String, rev: Rev) {
        model.apply(
            IncomingEnvelope(
                rev: rev, at: Date(),
                event: .known(
                    .attentionResolved(
                        AttentionResolved(id: id, status: .dismissed, answer: nil, resolved_at: Date(), resolution: nil)))))
    }

    // MARK: 選べる答え

    func testButtonsFollowTheOfferedChoices() throws {
        func buttons(_ choices: [String]?) throws -> PermissionButtons {
            PermissionButtons(try XCTUnwrap(try item(choices: choices).permission))
        }
        // 版のない確認は、今までどおり
        let plain = try buttons(nil)
        XCTAssertEqual([plain.allow, plain.extras], [true, true])
        XCTAssertNil(plain.note)
        XCTAssertEqual(plain.deny, "拒否")

        let both = try buttons(["allow_once", "deny", "cancel"])
        XCTAssertEqual([both.allow, both.extras], [true, false])
        XCTAssertEqual(both.deny, "拒否")
        XCTAssertEqual(try buttons(["allow_once", "cancel"]).deny, "拒否して作業を止める")
        XCTAssertFalse(try buttons(["deny"]).allow)
        XCTAssertNil(try buttons(["allow_once"]).deny)
        XCTAssertNil(try buttons(["allow_once"]).note)
        // 許可できないときは、わけを言う（Web と同じ文、#2176）
        for choices in [["deny"], ["cancel"]] {
            XCTAssertEqual(try buttons(choices).note, "この確認は、Deck からは許可できません。断ることだけできます。")
        }
        // 知らない名前は出さない
        XCTAssertNil(try buttons(["allow_always"]).deny)
        XCTAssertEqual(try buttons(["allow_always"]).note, "この確認には、このアプリでは答えられません。アプリを新しくしてください。")
    }

    func testAnAnswerCarriesTheVersionThatWasShown() throws {
        let shown = try item()
        XCTAssertEqual(
            try shown.approvalRef(for: allow), ApprovalRef(generation: "g1", fingerprint: "f1", choice: .allowOnce))
        XCTAssertEqual(try shown.approvalRef(for: deny)?.choice, .deny)
        XCTAssertEqual(try item(choices: ["allow_once", "deny", "cancel"]).approvalRef(for: deny)?.choice, .deny)
        XCTAssertEqual(try item(choices: ["cancel"]).approvalRef(for: deny)?.choice, .cancel)
        XCTAssertNil(try item(choices: nil).approvalRef(for: allow))
        XCTAssertNil(try item(choices: nil).approvalRef(for: .dismiss(DismissAnswer(reason: nil))))

        // 選べない答えは作らない
        let refused: [(AttentionItem, AttentionAnswer)] = [
            (try item(choices: ["deny"]), allow),
            (try item(choices: ["allow_once"]), deny),
            (shown, .allow(AllowAnswer(remember: true, edited_input: nil, edited_risk: nil))),
            (shown, .allow(AllowAnswer(remember: false, edited_input: "{}", edited_risk: nil))),
            (shown, .dismiss(DismissAnswer(reason: nil))),
            (shown, .text(TextAnswer(text: "あとで"))),
        ]
        for (item, answer) in refused {
            XCTAssertThrowsError(try item.approvalRef(for: answer), "\(answer)")
        }
        XCTAssertFalse(shown.canDismiss)
        XCTAssertTrue(try item(choices: nil).canDismiss)
    }

    func testTheRequestCarriesTheVersion() async throws {
        let shown = try item()
        let transport = FakeTransport([try reply(shown)])
        let model = model(transport)
        let answered = await model.answer(shown, with: allow)
        XCTAssertTrue(answered)
        XCTAssertEqual(
            try answers(transport).map(\.approval),
            [ApprovalRef(generation: "g1", fingerprint: "f1", choice: .allowOnce)])
    }

    func testAnAnswerThatIsNotOfferedIsNotSent() async throws {
        let transport = FakeTransport([])
        let model = model(transport)
        let answered = await model.answer(try item(choices: ["deny"]), with: allow)
        XCTAssertFalse(answered)
        XCTAssertTrue(transport.requests.isEmpty)
        XCTAssertTrue(model.answerQueue.isEmpty)
        XCTAssertEqual(model.notice, "この確認では選べない答えです。")
    }

    func testTheViewIsRebuiltWhenOnlyTheChoicesChange() throws {
        // 「拒否」の確かめを開いている間に、断ると作業も止まる確認に変わった。
        let before = try XCTUnwrap(try item(choices: ["allow_once", "deny"]).permission)
        let after = try XCTUnwrap(try item(choices: ["allow_once", "cancel"]).permission)
        XCTAssertNotEqual(ApprovalRefusal.viewVersion(before), ApprovalRefusal.viewVersion(after))
    }

    // MARK: 未送信の列

    func testAQueuedAnswerKeepsTheVersionThatWasShown() async throws {
        let store = try temporaryStore()
        let shown = try item(choices: ["allow_once", "cancel"])
        let offline = model(FakeTransport([.failure(.notConnectedToInternet)]), store: store)
        _ = await offline.answer(shown, with: deny)
        XCTAssertEqual(offline.answerQueue.queued("att-1")?.label, "拒否して作業を止める")

        // 開き直して、つながったら、見ていた版を添えて送る
        let transport = FakeTransport([try reply(shown)])
        let reopened = model(transport, store: store)
        await reopened.sendQueuedAnswers()
        XCTAssertEqual(
            try answers(transport).map(\.approval),
            [ApprovalRef(generation: "g1", fingerprint: "f1", choice: .cancel)])
        XCTAssertTrue(reopened.answerQueue.isEmpty)
    }

    func testAQueueLeftByAnOlderAppIsStillRead() throws {
        let queue = AnswerQueue(items: [
            QueuedAnswer(
                attention: "att-1", answer: allow, approval: nil, key: "k1", queuedAt: date("2026-12-01T09:41:00Z"),
                title: "問い", label: "許可")
        ])
        let data = try DeckJSON.encoder().encode(queue)
        XCTAssertFalse(String(decoding: data, as: UTF8.self).contains("approval"))
        XCTAssertEqual(try DeckJSON.decoder().decode(AnswerQueue.self, from: data), queue)
    }

    func testTheSameAnswerToANewVersionReplacesTheQueuedOne() throws {
        let now = date("2026-12-01T09:41:00Z")
        var queue = AnswerQueue()
        let old = try item(fingerprint: "f1")
        let new = try item(fingerprint: "f2")
        queue.enqueue(old, answer: allow, approval: try old.approvalRef(for: allow), key: "k1", now: now)
        queue.enqueue(old, answer: allow, approval: try old.approvalRef(for: allow), key: "k2", now: now)
        XCTAssertEqual(queue.first?.key, "k1")
        queue.enqueue(new, answer: allow, approval: try new.approvalRef(for: allow), key: "k3", now: now)
        XCTAssertEqual(queue.count, 1)
        XCTAssertEqual(queue.first?.key, "k3")
        XCTAssertEqual(queue.first?.approval?.fingerprint, "f2")
    }

    // MARK: 断られたとき

    func testAnAnswerToAnOldVersionAsksForAFreshOne() {
        XCTAssertTrue(ApprovalRefusal.asksFreshAnswer(DeckClientError.api(mismatchError)))
        XCTAssertEqual(
            QueuedAnswerOutcome.of(DeckClientError.api(mismatchError)),
            .rejected(reason: ApprovalRefusal.freshAnswerText))
        // 409 は閉じている
        let closed = ApiError(kind: .conflict, message: "閉じた", hint: nil, approval_kind: "fingerprint_mismatch")
        XCTAssertFalse(ApprovalRefusal.asksFreshAnswer(DeckClientError.api(closed)))
    }

    func testAnAnswerPressedWhileTheCardIsFetchedAgainSurvives() async throws {
        let store = try temporaryStore()
        let old = try item(fingerprint: "f1")
        let new = try item(fingerprint: "f2")
        // 届かない → 断られる → 取り直す間に答え直す（届かず、列に入る） → 取り直せた → 答え直しが届く
        let base = FakeTransport([
            .failure(.notConnectedToInternet), try mismatch(), .failure(.notConnectedToInternet),
            try snapshot([new]), try reply(new),
        ])
        let transport = HookTransport(base)
        let model = model(transport, store: store)
        _ = await model.answer(old, with: allow)
        let left = Seen()
        transport.hooks = [
            (
                "GET",
                {
                    // 断られた答えは、取り直す前に列からも端末からも外れている
                    left.value = store.load().items.map { $0.approval?.fingerprint }
                    _ = await model.answer(new, with: self.allow)
                }
            )
        ]
        let emptied = await model.sendQueuedAnswers()
        XCTAssertTrue(emptied)
        XCTAssertEqual(left.value, [])
        XCTAssertEqual(try answers(base).map { $0.approval?.fingerprint }, ["f1", "f1", "f2", "f2"])
        XCTAssertEqual(try answers(base).last?.idempotency_key, try answers(base).dropLast().last?.idempotency_key)
        // 前の答えの「答え直してください」は出さない
        XCTAssertTrue(model.undeliveredAnswers.isEmpty)
        XCTAssertNil(model.notice)
    }

    func testARefusalThatArrivesAfterANewerAnswerIsIgnored() async throws {
        let old = try item(fingerprint: "f1")
        let new = try item(fingerprint: "f2")
        // 1つ目の答えの返事を待つ間に、新しい版に答えて通る。返事は、後から送ったほうが先に着く。
        let base = FakeTransport([try reply(new), try mismatch(), try snapshot([])])
        let transport = HookTransport(base)
        let model = model(transport)
        transport.hooks = [("POST", { _ = await model.answer(new, with: self.allow) })]
        let first = await model.answer(old, with: allow)
        XCTAssertFalse(first)
        XCTAssertEqual(try answers(base).map { $0.approval?.fingerprint }, ["f2", "f1"])
        XCTAssertNil(model.notice)
        XCTAssertTrue(model.undeliveredAnswers.isEmpty)
    }

    func testPressingTheSameQueuedAnswerAgainStillReportsTheRefusal() async throws {
        let shown = try item()
        let base = FakeTransport([
            .failure(.notConnectedToInternet), try mismatch(), try snapshot([shown]),
        ])
        let transport = HookTransport(base)
        let model = model(transport)
        _ = await model.answer(shown, with: allow)
        // 送っている途中に同じ答えを押しても、送り直しは増えない。断りは、その答えの断りとして知らせる。
        transport.hooks = [("POST", { _ = await model.answer(shown, with: self.allow) })]
        await model.sendQueuedAnswers()
        XCTAssertEqual(try answers(base).count, 2)
        XCTAssertEqual(model.undeliveredAnswers.map(\.reason), [ApprovalRefusal.freshAnswerText])
    }

    func testTheSamePressAfterReopeningTheAppStillReportsTheRefusal() async throws {
        let store = try temporaryStore()
        let shown = try item()
        let offline = model(FakeTransport([.failure(.notConnectedToInternet)]), store: store)
        _ = await offline.answer(shown, with: allow)

        let transport = HookTransport(FakeTransport([try mismatch(), try snapshot([shown])]))
        let reopened = model(transport, store: store)
        transport.hooks = [("POST", { _ = await reopened.answer(shown, with: self.allow) })]
        await reopened.sendQueuedAnswers()
        XCTAssertTrue(reopened.answerQueue.isEmpty)
        XCTAssertEqual(reopened.undeliveredAnswers.map(\.reason), [ApprovalRefusal.freshAnswerText])
    }

    func testALateFailureDoesNotReplaceANewerQueuedAnswer() async throws {
        let shown = try item()
        // 「許可」の返事を待つ間に「拒否」と答え直す。どちらも届かず、「拒否」のほうが先に分かる。
        let transport = HookTransport(
            FakeTransport([.failure(.notConnectedToInternet), .failure(.timedOut)]))
        let model = model(transport)
        transport.hooks = [("POST", { _ = await model.answer(shown, with: self.deny) })]
        _ = await model.answer(shown, with: allow)
        XCTAssertEqual(model.answerQueue.items.map(\.answer), [deny])
        XCTAssertEqual(model.answerQueue.first?.approval?.choice, .deny)
    }

    func testTheRequestToAnswerAgainGoesAwayWhenTheCardCloses() async throws {
        let (a, b, c) = (try item("att-a"), try item("att-b"), try item("att-c"))
        let transport = FakeTransport([
            .failure(.notConnectedToInternet), .failure(.notConnectedToInternet), .failure(.notConnectedToInternet),
            try mismatch(), try snapshot([a, b, c]), try mismatch(), try snapshot([a, b, c]),
            try mismatch(), try snapshot([a, b, c]),
        ])
        let model = model(transport)
        for item in [a, b, c] { _ = await model.answer(item, with: allow) }
        await model.sendQueuedAnswers()
        XCTAssertEqual(model.undeliveredAnswers.map(\.attention), ["att-c", "att-b", "att-a"])

        // ほかで答えた・期限が切れた
        close(model, "att-b", rev: 9_000)
        XCTAssertEqual(model.undeliveredAnswers.map(\.attention), ["att-c", "att-a"])
    }

    func testTheRequestToAnswerAgainGoesAwayWhenARefreshShowsItClosed() async throws {
        let (a, b) = (try item("att-a"), try item("att-b"))
        let transport = FakeTransport([
            .failure(.notConnectedToInternet), .failure(.notConnectedToInternet),
            try mismatch(), try snapshot([a, b]), try mismatch(), try snapshot([a, b]), try snapshot([a]),
        ])
        let model = model(transport)
        for item in [a, b] { _ = await model.answer(item, with: allow) }
        await model.sendQueuedAnswers()
        XCTAssertEqual(model.undeliveredAnswers.count, 2)
        await model.refresh(full: true)
        XCTAssertEqual(model.undeliveredAnswers.map(\.attention), ["att-a"])
    }

    func testTheNoticeGoesAwayWhenTheCardClosesOrIsAnsweredAgain() async throws {
        let shown = try item()
        let transport = FakeTransport([
            try mismatch(), try snapshot([shown]), try mismatch(), try snapshot([shown]), try reply(shown),
        ])
        let model = model(transport)
        _ = await model.answer(shown, with: allow)
        XCTAssertEqual(model.notice, ApprovalRefusal.freshAnswerText)
        close(model, "att-1", rev: 9_000)
        XCTAssertNil(model.notice)

        _ = await model.answer(shown, with: allow)
        XCTAssertEqual(model.notice, ApprovalRefusal.freshAnswerText)
        let answered = await model.answer(shown, with: allow)
        XCTAssertTrue(answered)
        XCTAssertNil(model.notice)
    }

    func testAnotherNoticeStaysWhenTheCardCloses() async throws {
        let shown = try item()
        let model = model(FakeTransport([try mismatch(), try snapshot([shown])]))
        _ = await model.answer(shown, with: allow)
        XCTAssertEqual(model.notice, ApprovalRefusal.freshAnswerText)
        model.notice = "別の知らせ"
        close(model, "att-1", rev: 9_000)
        XCTAssertEqual(model.notice, "別の知らせ")
    }

    // MARK: まとめて送る

    /// 版を確かめる確認は、1件への許可を、もう1件へは送らない。
    func testCardsThatCheckTheVersionAreAnsweredOneByOne() async throws {
        let (plain, other) = (try item("plain", choices: nil), try item("other", choices: nil))
        let (first, second) = (try item("att-a", fingerprint: "fa"), try item("att-b", fingerprint: "fb"))
        XCTAssertNil(AttentionMerge.canSendTogether(plain, other))
        for (from, to) in [(first, second), (plain, first), (first, plain)] {
            XCTAssertEqual(AttentionMerge.canSendTogether(from, to), "1件ずつ答える確認")
        }

        let transport = FakeTransport([try snapshot([first, second]), try reply(first)])
        let model = model(transport)
        await model.refresh(full: true)
        XCTAssertEqual(model.mergeNote(for: first)?.refused.map(\.reason), ["1件ずつ答える確認"])
        model.setMergeForward("att-a", on: true)
        let sent = await model.answer(first, with: allow)
        XCTAssertTrue(sent)
        XCTAssertEqual(answered(transport), ["att-a"])
        XCTAssertNil(model.forwardReport)
    }

    func testAnAnswerThatWasChangedWhileWaitingIsNotForwarded() async throws {
        let (first, second) = (try item("att-a", choices: nil), try item("att-b", choices: nil))
        let closed = ApiError(kind: .conflict, message: "閉じた", hint: nil, approval_kind: nil)
        // 「許可」の返事を待つ間に「拒否」と答え直したが、「許可」が先に通っていた。
        let base = FakeTransport([
            try snapshot([first, second]), .status(409, try DeckJSON.encoder().encode(closed)), try reply(first),
        ])
        let transport = HookTransport(base)
        let model = model(transport)
        await model.refresh(full: true)
        model.setMergeForward("att-a", on: true)
        transport.hooks = [("POST", { _ = await model.answer(first, with: self.deny) })]
        let sent = await model.answer(first, with: allow)
        XCTAssertTrue(sent)
        XCTAssertEqual(answered(base), ["att-a", "att-a"])
        XCTAssertNil(model.forwardReport)
    }

    /// `first` に「似た確認にも送る」を入れて答え、つながらずに列に入れたところまで。
    private func queuedForward(
        _ replies: [FakeTransport.Reply], first: AttentionItem, others: [AttentionItem]
    ) async throws -> (HookTransport, DeckModel) {
        let transport = HookTransport(
            FakeTransport([try snapshot([first] + others), .failure(.notConnectedToInternet)] + replies))
        let model = model(transport)
        await model.refresh(full: true)
        model.setMergeForward(first.id, on: true)
        _ = await model.answer(first, with: allow)
        XCTAssertEqual(model.answerQueue.count, 1)
        return (transport, model)
    }

    func testAQueuedAnswerIsForwardedOnceItArrives() async throws {
        let (first, second) = (try item("att-a", choices: nil), try item("att-b", choices: nil))
        let (transport, model) = try await queuedForward(
            [try reply(first), try reply(second)], first: first, others: [second])
        await model.sendQueuedAnswers()
        XCTAssertEqual(answered(transport.base), ["att-a", "att-a", "att-b"])
        XCTAssertEqual(model.forwardReport?.sent, 1)
    }

    func testAnswersAreNotForwardedAfterAnsweringAgainWithoutTheSwitch() async throws {
        let (first, second) = (try item("att-a", choices: nil), try item("att-b", choices: nil))
        // 前の答えを送っている間に、切り替えを入れずに「拒否」と答え直す。前の答えは断られ、次は通る。
        let (transport, model) = try await queuedForward(
            [try mismatch(), try snapshot([first, second]), try reply(first)], first: first, others: [second])
        transport.hooks = [("POST", { _ = await model.answer(first, with: self.deny) })]
        await model.sendQueuedAnswers()
        XCTAssertEqual(answered(transport.base), ["att-a", "att-a", "att-a"])
        XCTAssertEqual(try answers(transport.base).last?.answer, deny)
        XCTAssertEqual(model.state?.attention.map(\.id), ["att-b"])
        XCTAssertNil(model.forwardReport)
    }

    func testTheForwardsOfANewAnswerSurviveTheRefusalOfTheOldOne() async throws {
        let (first, second) = (try item("att-a", choices: nil), try item("att-b", choices: nil))
        let (transport, model) = try await queuedForward(
            [try mismatch(), try snapshot([first, second]), try reply(first), try reply(second)],
            first: first, others: [second])
        transport.hooks = [
            (
                "POST",
                {
                    model.setMergeForward("att-a", on: true)
                    _ = await model.answer(first, with: self.deny)
                }
            )
        ]
        await model.sendQueuedAnswers()
        XCTAssertEqual(answered(transport.base), ["att-a", "att-a", "att-a", "att-b"])
        XCTAssertEqual(try answers(transport.base).last?.answer, deny)
    }

    func testAnOldAnswerThatArrivesIsNotForwardedToTheTargetsOfTheNewOne() async throws {
        let (first, second) = (try item("att-a", choices: nil), try item("att-b", choices: nil))
        let closed = ApiError(kind: .conflict, message: "閉じた", hint: nil, approval_kind: nil)
        // 前の「許可」を送っている間に「拒否」と答え直したが、「許可」が先に通った。
        let (transport, model) = try await queuedForward(
            [try reply(first), .status(409, try DeckJSON.encoder().encode(closed))], first: first, others: [second])
        transport.hooks = [
            (
                "POST",
                {
                    model.setMergeForward("att-a", on: true)
                    _ = await model.answer(first, with: self.deny)
                }
            )
        ]
        await model.sendQueuedAnswers()
        XCTAssertEqual(answered(transport.base), ["att-a", "att-a", "att-a"])
        XCTAssertNil(model.forwardReport)
        XCTAssertEqual(model.undeliveredAnswers.map(\.reason), ["送る前に判断待ちが閉じていました"])
    }

    func testARefusedForwardLeavesTheOthersAlone() async throws {
        let first = try item("att-a", choices: nil)
        let (second, third) = (try item("att-b", choices: nil), try item("att-c", choices: nil))
        let transport = FakeTransport([
            try snapshot([first, second, third]), try reply(first), try mismatch(), try reply(third),
        ])
        let model = model(transport)
        await model.refresh(full: true)
        model.setMergeForward("att-a", on: true)
        let sent = await model.answer(first, with: allow)
        XCTAssertTrue(sent)
        XCTAssertEqual(answered(transport), ["att-a", "att-b", "att-c"])
        XCTAssertEqual(model.forwardReport?.sent, 1)
        XCTAssertEqual(model.forwardReport?.failed.map(\.reason), [ApprovalRefusal.freshAnswerText])
    }
}
