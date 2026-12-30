import Foundation
import XCTest

@testable import DeckKit

/// Idea の列のカードで、精査を見て保留・見送りを決める（#480）。
@MainActor
final class IdeaTriageTests: XCTestCase {
    private let now = date("2026-12-01T09:41:00Z")
    private let tokyo = TimeZone(identifier: "Asia/Tokyo")!
    private let utc = TimeZone(identifier: "UTC")!

    func testCardsShowTheServiceValues() throws {
        let state = DeckState(Sample.snapshot(now: now))
        let reviewed = try XCTUnwrap(state.works.first { $0.work.project == "plant-log" && $0.work.issue == 21 })
        let held = try XCTUnwrap(state.works.first { $0.work.project == "plant-log" && $0.work.issue == 23 })
        let todo = try XCTUnwrap(state.works.first { $0.work.project == "plant-log" && $0.work.issue == 12 })

        XCTAssertEqual(state.cardIdea(reviewed), CardIdea(recommend: .adopt, held_until: nil, confidence: nil, vetted: nil))
        XCTAssertEqual(state.triageTrack(reviewed), "t-plant-21")
        XCTAssertEqual(state.cardIdea(held)?.held_until, now.addingTimeInterval(5 * 86400))
        XCTAssertEqual(state.triageTrack(held), "t-plant-23")
        // Idea の列にない作業には札もボタンも出さない。
        XCTAssertNil(state.cardIdea(todo))
        XCTAssertNil(state.triageTrack(todo))
        // 精査の本文は作業の写しから取る。
        XCTAssertEqual(reviewed.triage?.review?.by, "muse")
        XCTAssertNil(held.triage)
    }

    func testTrackOutsideTheIdeaColumnGetsNoButtons() throws {
        var state = DeckState(Sample.snapshot(now: now))
        let old = try XCTUnwrap(state.track("t-plant-21"))
        let moved = Track(
            id: old.id, project: old.project, title: old.title, column: .todo, priority: old.priority, tags: old.tags,
            links: old.links, created_at: old.created_at, updated_at: now, archived_at: nil, after: nil,
            auto_start: nil, lanes: nil, model: nil)
        state.apply(IncomingEnvelope(rev: 2, at: now, event: .known(.trackUpdated(moved))))
        let work = try XCTUnwrap(state.works.first { $0.work.project == "plant-log" && $0.work.issue == 21 })
        XCTAssertNil(state.triageTrack(work))
    }

    func testLabels() {
        XCTAssertEqual(IdeaTriagePresentation.recommendLabel(.adopt), "精査：採用を勧める")
        XCTAssertEqual(IdeaTriagePresentation.recommendLabel(.hold), "精査：保留を勧める")
        XCTAssertEqual(IdeaTriagePresentation.recommendLabel(.decline), "精査：見送りを勧める")
        // 東京の 12月20日 0時（UTC では 19日 15時）。
        XCTAssertEqual(
            IdeaTriagePresentation.heldLabel(date("2026-12-19T15:00:00Z"), timeZone: tokyo), "12月20日まで保留")

        let review = IdeaReview(
            recommend: .hold, text_markdown: "本文", by: "muse", at: date("2026-12-10T00:38:00Z"), url: "https://example.com", confidence: nil)
        XCTAssertEqual(IdeaTriagePresentation.reviewNote(review, timeZone: tokyo), "muse・12月10日 9:38")
        let unnamed = IdeaReview(
            recommend: .hold, text_markdown: "本文", by: nil, at: date("2026-12-10T00:38:00Z"), url: "https://example.com", confidence: nil)
        XCTAssertEqual(IdeaTriagePresentation.reviewNote(unnamed, timeZone: tokyo), "12月10日 9:38")

        let hold = IdeaHold(
            until: date("2026-12-19T15:00:00Z"), reason: nil, at: date("2026-12-14T01:00:00Z"), url: "https://example.com")
        XCTAssertEqual(IdeaTriagePresentation.holdNote(hold, timeZone: tokyo), "12月20日に戻す保留を置いた（12月14日）")
    }

    func testHoldDaysAreLocalMidnight() {
        // 東京の 12月1日 18:41。選べるのは翌日の 0 時から、はじめは1週間後。
        XCTAssertEqual(
            IdeaTriagePresentation.earliestHoldDay(now: now, timeZone: tokyo), date("2026-12-01T15:00:00Z"))
        XCTAssertEqual(
            IdeaTriagePresentation.defaultHoldDay(now: now, timeZone: tokyo), date("2026-12-07T15:00:00Z"))
        // 選んだ日のどの時刻でも、その日の 0 時にする。
        XCTAssertEqual(
            IdeaTriagePresentation.holdUntil(day: date("2027-01-15T10:30:00Z"), timeZone: tokyo),
            date("2027-01-14T15:00:00Z"))
    }

    func testDecisionsMatchTheServiceShape() throws {
        let hold = TriageTrackRequest(
            decision: IdeaTriagePresentation.hold(
                day: date("2027-01-15T09:00:00Z"), reason: "  看板の同期が落ち着いてから考える\n", timeZone: utc),
            idempotency_key: "9b2d6c1e-track-0005")
        XCTAssertEqual(
            try JSONValue.parse(DeckJSON.encoder().encode(hold)),
            try JSONValue.parse(fixture("triage_track_request_hold")))

        let decline = TriageTrackRequest(
            decision: IdeaTriagePresentation.decline(reason: "今の方針（bot は列を動かさない）と合わない"),
            idempotency_key: "9b2d6c1e-track-0006")
        XCTAssertEqual(
            try JSONValue.parse(DeckJSON.encoder().encode(decline)),
            try JSONValue.parse(fixture("triage_track_request_decline")))

        // 空の理由は送らない。
        XCTAssertEqual(IdeaTriagePresentation.decline(reason: " \n "), .decline(TriageDecline(reason: nil)))
    }

    func testReasonLimit() {
        let limit = IdeaTriagePresentation.reasonLimit
        XCTAssertEqual(limit, 2000)
        XCTAssertNil(IdeaTriagePresentation.reasonProblem(String(repeating: "あ", count: limit)))
        XCTAssertEqual(
            IdeaTriagePresentation.reasonProblem(String(repeating: "あ", count: limit + 1)),
            "理由は 2000 字までです（今 2001 字）")
        // 前後の空白は数えない。
        XCTAssertNil(IdeaTriagePresentation.reasonProblem("  " + String(repeating: "a", count: limit) + "\n"))
        XCTAssertEqual(IdeaTriagePresentation.reasonLength(""), 0)
    }

    func testClientPostsToTheTrack() async throws {
        let transport = FakeTransport([.status(200, try fixture("track"))])
        let client = DeckAPIClient(baseURL: URL(string: "http://deck.example:18765/")!, transport: transport)
        let decision = IdeaTriagePresentation.decline(reason: "合わない")

        _ = try await client.triageTrack("t 1", decision: decision, idempotencyKey: "key-1")

        let request = transport.requests[0]
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.url?.absoluteString, "http://deck.example:18765/v2/tracks/t%201/triage")
        XCTAssertEqual(
            try JSONValue.parse(request.httpBody!),
            try JSONValue.parse(DeckJSON.encoder().encode(TriageTrackRequest(decision: decision, idempotency_key: "key-1"))))
    }

    func testModelRetriesWithTheSameKeyAndRefreshes() async throws {
        let transport = FakeTransport([
            .status(200, try fixture("state_snapshot")), .failure(.timedOut), .status(200, try fixture("track")),
            .status(304, Data()),
        ])
        let model = DeckModel(
            client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport),
            retry: RetryPolicy(initial: 0.01, maximum: 0.02))
        await model.refresh()
        let decision = IdeaTriagePresentation.hold(day: date("2027-01-15T09:00:00Z"), reason: "", timeZone: utc)

        let first = await model.triage("t-1", decision: decision)
        XCTAssertFalse(first)
        XCTAssertNotNil(model.notice)
        let second = await model.triage("t-1", decision: decision)
        XCTAssertTrue(second)

        let sent = transport.requests.filter { $0.url?.path == "/v2/tracks/t-1/triage" }
        XCTAssertEqual(sent.count, 2)
        let keys = try sent.map {
            try DeckJSON.decoder().decode(TriageTrackRequest.self, from: $0.httpBody!).idempotency_key
        }
        XCTAssertEqual(keys[0], keys[1])
        // 成功したら状態を取り直す。
        XCTAssertEqual(transport.requests.last?.url?.path, "/v2/state")
    }
}
