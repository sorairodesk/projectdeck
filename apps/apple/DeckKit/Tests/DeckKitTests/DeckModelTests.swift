import Foundation
import XCTest

@testable import DeckKit

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

@MainActor
final class DeckModelTests: XCTestCase {
    private let retry = RetryPolicy(initial: 0.01, maximum: 0.02)

    private func model(_ transport: any DeckTransport, cache: SnapshotCache? = nil) -> DeckModel {
        DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport),
            cache: cache, retry: retry)
    }

    private func temporaryCache() throws -> SnapshotCache {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: directory) }
        return SnapshotCache(directory: directory, server: URL(string: "http://deck.example:1")!)
    }

    func testOfflineKeepsTheCachedState() async throws {
        let cache = try temporaryCache()
        let online = model(
            FakeTransport([.status(200, try fixture("state_snapshot"))]), cache: cache)
        let refreshed = await online.refresh()
        XCTAssertTrue(refreshed)
        XCTAssertTrue(online.isOnline)

        let offline = model(FakeTransport([.failure(.notConnectedToInternet)]), cache: cache)
        XCTAssertEqual(offline.state?.rev, 1204)
        await offline.refresh()
        guard case .offline = offline.connection else { return XCTFail("\(offline.connection)") }
        XCTAssertEqual(offline.state?.rev, 1204)
        XCTAssertEqual(offline.lastFetched, date("2026-12-01T09:30:00Z"))
        // 届かないときは、新しい観測でも未確認にして、最後の状態を添える。
        let session = try XCTUnwrap(offline.state?.sessions.first)
        let status = offline.status(of: session, now: date("2026-12-01T09:30:01Z"))
        XCTAssertEqual(status.badge, Presentation.unconfirmed)
        XCTAssertEqual(status.last, "最後は 権限の確認待ち")
    }

    func testAnswerQueuesWhenOfflineAndResendsWithTheSameKey() async throws {
        let answered = try fixture("attention_item_decision")
        let transport = FakeTransport([
            .status(200, try fixture("state_snapshot")), .failure(.timedOut), .status(200, answered),
        ])
        let model = model(transport)
        await model.refresh()
        let item = try XCTUnwrap(model.state?.attention.first)
        let answer = AttentionAnswer.allow(AllowAnswer(remember: false, edited_input: nil, edited_risk: nil))

        // 届かなければ失敗にせず、未送信として待つ（#219②）。
        let first = await model.answer(item, with: answer)
        XCTAssertTrue(first)
        XCTAssertNil(model.notice)
        XCTAssertEqual(model.answerQueue.count, 1)
        XCTAssertEqual(model.state?.attention.count, 1)

        let emptied = await model.sendQueuedAnswers()
        XCTAssertTrue(emptied)

        let keys = try transport.requests.dropFirst().map {
            try DeckJSON.decoder().decode(AnswerRequest.self, from: $0.httpBody!).idempotency_key
        }
        XCTAssertEqual(keys.count, 2)
        XCTAssertEqual(keys[0], keys[1])
        XCTAssertTrue(model.answerQueue.isEmpty)
        XCTAssertEqual(model.state?.attention.count, 0)
        XCTAssertEqual(model.resolved.count, 1)
    }

    func testRunWithSampleData() async throws {
        let model = DeckModel(client: SampleTransport.client(), isSample: true, retry: retry)
        let running = Task { await model.run() }
        defer { running.cancel() }
        try await wait { model.isOnline }
        let items = try XCTUnwrap(model.state?.attention)
        XCTAssertEqual(items.count, 5)

        await model.loadConversation("s-csv")
        XCTAssertFalse(model.conversations["s-csv"]?.rows.isEmpty ?? true)
        await model.loadTimeline()
        XCTAssertFalse(model.timeline.isEmpty)
        let detail = await model.workDetail(try XCTUnwrap(model.state?.works.first).work)
        XCTAssertNotNil(detail)

        let answered = await model.answer(items[1], with: .choice(ChoiceAnswer(indexes: [0], edits: nil, reason: nil)))
        XCTAssertTrue(answered)
        XCTAssertEqual(model.state?.attention.count, 4)
        XCTAssertEqual(Presentation.answerSummary(model.resolved[0]), "データのフォルダに置く")

        // 見本では送れないことを、失敗として伝える。文は送り待ちに理由を付けて残る（#219③）。
        let sent = await model.send("x", to: "s-csv")
        XCTAssertFalse(sent)
        XCTAssertEqual(model.notice, "送れませんでした：見本のデータではできない操作です")
        XCTAssertEqual(model.outbox.failure(.session("s-csv")), "送れませんでした：見本のデータではできない操作です")
    }

    func testEventsUpdateConversationAndResolved() async throws {
        let model = model(FakeTransport([.status(200, try fixture("state_snapshot"))]))
        await model.refresh()
        let item = try XCTUnwrap(model.state?.attention.first)
        model.apply(
            IncomingEnvelope(
                rev: 2000, at: Date(),
                event: .known(
                    .attentionResolved(
                        AttentionResolved(id: item.id, status: .dismissed, answer: nil, resolved_at: Date(), resolution: nil)))))
        XCTAssertEqual(model.state?.attention.count, 0)
        XCTAssertEqual(model.resolved.map(\.status), [.dismissed])
    }

    func testFullInputOfATruncatedPermission() async throws {
        let full = #"{"command":"echo 1234567890 && rm x"}"#
        func item(block: BlockId?) -> AttentionItem {
            AttentionItem(
                id: "a", kind: .permission, status: .open, ask: "?", options: nil, multi_select: nil,
                recommended: nil, work: nil, session: "s",
                permission: PermissionRequest(
                    request_id: "r", tool_name: "Bash", tool_use_id: "t", block_id: block,
                    input_preview: #"{"command":"echo"#,
                    truncation: Truncation(shown_chars: 16, total_bytes: UInt32(full.utf8.count)),
                    blocked_path: nil, cwd: nil, approval: nil),
                answer: nil, created_at: Date(), resolved_at: nil, deadline: nil, on_timeout: nil,
                premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: nil, display: nil)
        }
        let body = try DeckJSON.encoder().encode(
            BlockBody(block_id: "b", media_type: "application/json", text: full))
        let transport = FakeTransport([.status(200, body), .failure(.timedOut)])
        let model = model(transport)

        // `block_id` がなければ取りに行かず、許可できないままにする。
        let withoutBlock = await model.fullInput(of: item(block: nil))
        XCTAssertNil(withoutBlock)
        XCTAssertTrue(transport.requests.isEmpty)
        XCTAssertEqual(model.lateAllows, [])

        let fetched = await model.fullInput(of: item(block: "b"))
        XCTAssertEqual(fetched, "echo 1234567890 && rm x")
        XCTAssertEqual(transport.requests.first?.url?.path, "/v2/sessions/s/blocks/b")
        // 読めて出た「許可」は、少しの間押せない。
        XCTAssertEqual(model.lateAllows, ["a"])

        let failed = await model.fullInput(of: item(block: "b"))
        XCTAssertNil(failed)
    }

    func testOlderSnapshotDoesNotRewindEvents() async throws {
        let transport = SlowStateTransport(snapshot: try fixture("state_snapshot"))
        let model = model(transport)
        await model.refresh()
        // 2回目の応答を待つ間に、出来事で版が進む。応答は古いまま。
        transport.beforeReply = {
            await model.apply(
                IncomingEnvelope(rev: 3000, at: Date(), event: .unknown(kind: "something_new")))
        }
        await model.refresh()
        XCTAssertEqual(model.state?.rev, 3000)
    }

    func testFetchCoordinatorListPopulatesCoordinatorSessions() async throws {
        let transport = FakeTransport([.status(200, try fixture("coordinator_list"))])
        let model = model(transport)

        // 一覧の取得だけで coordinatorSessions が埋まる（sendToCoordinator の前でも有効）。
        _ = await model.fetchCoordinatorList()

        XCTAssertEqual(
            model.coordinatorSessions["c0ffee00-1111-4222-8333-444455556666"], "projectdeck-dot")
    }

    func testSendToCoordinatorUpdatesCoordinatorSessions() async throws {
        let transport = FakeTransport([.status(200, try fixture("coordinator_send_outcome"))])
        let model = model(transport)

        let sessionId = await model.sendToCoordinator("coord-abc", text: "確認です")

        XCTAssertEqual(sessionId, "c0ffee00-1111-4222-8333-444455556666")
        XCTAssertEqual(model.coordinatorSessions["c0ffee00-1111-4222-8333-444455556666"], "coord-abc")
    }

    func testDeviceFlagUpdatesTheWorkHost() async throws {
        let off = Device(id: "macbook", name: "MacBook Air", kind: .mac, runs_sessions: true, available: false, changed_at: nil, off_at: nil, mounts: [])
        let transport = FakeTransport([
            .status(200, try fixture("device_list")),
            .status(200, try DeckJSON.encoder().encode(off)),
        ])
        let model = model(transport)
        await model.loadDevices()
        XCTAssertEqual(model.devices?.work_host, "macbook")

        await model.setDeviceAvailable("macbook", available: false)
        XCTAssertNil(model.notice)
        XCTAssertNil(model.devices?.work_host)
        XCTAssertEqual(model.devices?.go_ahead, false)
        XCTAssertEqual(model.devices?.devices.map(\.available), [false, false])
        let request = try XCTUnwrap(transport.requests.last)
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.url?.path, "/v2/devices/macbook/available")
        let body = try DeckJSON.decoder().decode(SetDeviceAvailableRequest.self, from: request.httpBody!)
        XCTAssertFalse(body.available)
    }

    /// ほかの端末を切り替えたとき、もう切れた「使っていいよ」を立っていると数えない（#1653）。
    func testAnExpiredGoAheadIsNotCounted() async throws {
        func device(_ id: String, _ kind: DeviceKind, off: Date?) -> Device {
            Device(id: id, name: id, kind: kind, runs_sessions: kind == .mac, available: true, changed_at: nil, off_at: off, mounts: [])
        }
        for (off, goAhead) in [(Date().addingTimeInterval(-60), false), (Date().addingTimeInterval(3600), true)] {
            let list = DeviceList(
                generated_at: Date(), devices: [device("macbook", .mac, off: nil), device("phone", .phone, off: off)],
                work_host: nil, go_ahead: true, project_hosts: [], service_host: "server", service_mounts: [])
            let model = model(
                FakeTransport([
                    .status(200, try DeckJSON.encoder().encode(list)),
                    .status(200, try DeckJSON.encoder().encode(device("macbook", .mac, off: nil))),
                ]))
            await model.loadDevices()
            await model.setDeviceAvailable("macbook", available: true)
            XCTAssertEqual(model.devices?.go_ahead, goAhead)
        }
    }

    func testLoadProgressStoresPage() async throws {
        let transport = FakeTransport([.status(200, try fixture("progress_page"))])
        let model = model(transport)
        await model.loadProgress("project-deck")
        let page = try XCTUnwrap(model.progressPages["project-deck"])
        XCTAssertFalse(page.items.isEmpty, "進捗ページが空になっている")
    }

    // 縮小版のキャッシュ: 2回目は network request なしで同じデータを返す。
    func testThumbnailCacheReturnsCachedValueWithoutNetworkRequest() async throws {
        let thumbData = Data("thumb-bytes".utf8)
        let transport = FakeTransport([.status(200, thumbData)])
        let model = model(transport)

        let first = await model.reportThumbnail("r-00000000-0000")
        let second = await model.reportThumbnail("r-00000000-0000")

        XCTAssertEqual(first, thumbData)
        XCTAssertEqual(second, thumbData, "2回目がキャッシュから返らない")
        XCTAssertEqual(transport.requests.count, 1, "2回目もネットワーク要求が出ている")
    }

    func testWorkDetailCacheReturnsCachedValueOffline() async throws {
        let transport = FakeTransport([
            .status(200, try fixture("state_snapshot")),
            .status(200, try fixture("work_detail")),
            .failure(.notConnectedToInternet),
        ])
        let m = model(transport)
        await m.refresh()
        let ref = try XCTUnwrap(m.state?.works.first { $0.column == .inProgress }?.work)
        // Online: work detail is fetched and cached.
        let first = await m.workDetail(ref)
        XCTAssertNotNil(first)
        XCTAssertNotNil(m.workDetailCache[ref])
        // Offline: returns from cache.
        let second = await m.workDetail(ref)
        XCTAssertNotNil(second)
        XCTAssertEqual(first?.summary.title, second?.summary.title)
    }

    func testSaveNowWritesToDiskImmediately() async throws {
        let cache = try temporaryCache()
        let m = model(FakeTransport([.status(200, try fixture("state_snapshot"))]), cache: cache)
        await m.refresh()
        // saveNow() is called synchronously inside refresh(); file must exist without any Task suspension.
        XCTAssertTrue(FileManager.default.fileExists(atPath: cache.file.path))
    }

    func testMessageTagsCacheRoundtrip() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let cache = MessageTagsCache(directory: dir, server: URL(string: "http://deck.example:1")!)
        let tags: [SessionId: String] = ["s-abc": "\"etag-1\"", "s-xyz": "\"etag-2\""]
        try cache.save(tags)
        let loaded = cache.load()
        XCTAssertEqual(loaded, tags)
    }

    func testStartSessionForWorkSendsCorrectRequest() async throws {
        let transport = FakeTransport([
            .status(200, try fixture("state_snapshot")),
            .status(200, try fixture("session_response_owned")),
            .status(200, try fixture("state_snapshot")),
        ])
        let model = model(transport)
        await model.refresh()
        let work = WorkRef(
            project: "project-deck",
            repo: RepoRef(owner: "example", name: "project-deck"),
            issue: 1)

        let sessionId = await model.startSession(role: .work, work: work)
        XCTAssertNotNil(sessionId)
        XCTAssertNil(model.notice)

        let req = try XCTUnwrap(transport.requests.dropFirst().first)
        XCTAssertEqual(req.url?.path, "/v2/sessions")
        let body = try DeckJSON.decoder().decode(StartSessionRequest.self, from: req.httpBody!)
        XCTAssertEqual(body.role, .work)
        XCTAssertEqual(body.target, .work(work))
    }

    func testStartSessionForChatUsesWorkTarget() async throws {
        let transport = FakeTransport([
            .status(200, try fixture("state_snapshot")),
            .status(200, try fixture("session_response_owned")),
            .status(200, try fixture("state_snapshot")),
        ])
        let model = model(transport)
        await model.refresh()
        let work = WorkRef(
            project: "project-deck",
            repo: RepoRef(owner: "example", name: "project-deck"),
            issue: 1)

        let sessionId = await model.startSession(role: .chat, work: work)
        XCTAssertNotNil(sessionId)

        let req = try XCTUnwrap(transport.requests.dropFirst().first)
        let body = try DeckJSON.decoder().decode(StartSessionRequest.self, from: req.httpBody!)
        XCTAssertEqual(body.role, .chat)
        XCTAssertEqual(body.target, .work(work))
    }

    func testStartSessionRetriesWithSameKey() async throws {
        let transport = FakeTransport([
            .status(200, try fixture("state_snapshot")),
            .failure(.timedOut),
            .status(200, try fixture("session_response_owned")),
            .status(200, try fixture("state_snapshot")),
        ])
        let model = model(transport)
        await model.refresh()
        let work = WorkRef(
            project: "project-deck",
            repo: RepoRef(owner: "example", name: "project-deck"),
            issue: 1)

        let first = await model.startSession(role: .work, work: work)
        XCTAssertNil(first)
        let second = await model.startSession(role: .work, work: work)
        XCTAssertNotNil(second)

        let keys = try transport.requests.dropFirst().filter { $0.url?.path == "/v2/sessions" }.map {
            try DeckJSON.decoder().decode(StartSessionRequest.self, from: $0.httpBody!).idempotency_key
        }
        XCTAssertEqual(keys.count, 2)
        XCTAssertEqual(keys[0], keys[1], "失敗後の再試行で同じ idempotency_key を使う")
    }

    // 省データモードと理由のプロパティ。
    func testSaverReasonInitiallyNil() {
        let m = model(FakeTransport([]))
        XCTAssertFalse(m.saver)
        XCTAssertNil(m.saverReason)
    }

    func testSaverReasonClearedWhenSaverTurnedOff() {
        let m = model(FakeTransport([]))
        m.saver = true
        m.saverReason = "省データモード"
        XCTAssertTrue(m.saver)
        XCTAssertEqual(m.saverReason, "省データモード")

        m.saver = false
        m.saverReason = nil
        XCTAssertFalse(m.saver)
        XCTAssertNil(m.saverReason)
    }

    private func wait(_ condition: () -> Bool) async throws {
        for _ in 0..<200 where !condition() {
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTAssertTrue(condition())
    }
}

/// 応答を返す前に、テストの処理を挟める偽物。
private final class SlowStateTransport: DeckTransport, @unchecked Sendable {
    let snapshot: Data
    var beforeReply: (@Sendable () async -> Void)?

    init(snapshot: Data) {
        self.snapshot = snapshot
    }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        await beforeReply?()
        let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: [:])!
        return (snapshot, response)
    }

    func stream(_ request: URLRequest) -> StreamConnection {
        let (parts, continuation) = AsyncThrowingStream<StreamPart, Error>.makeStream()
        continuation.finish()
        return StreamConnection(parts: parts, cancel: {})
    }
}
