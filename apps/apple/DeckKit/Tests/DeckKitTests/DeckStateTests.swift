import Foundation
import XCTest

@testable import DeckKit

final class DeckStateTests: XCTestCase {
    private func snapshot() throws -> StateSnapshot {
        try DeckJSON.decoder().decode(StateSnapshot.self, from: fixture("state_snapshot"))
    }

    private func envelope(_ name: String) throws -> IncomingEnvelope {
        try DeckJSON.decoder().decode(IncomingEnvelope.self, from: fixture(name))
    }

    func testAppliesEvents() throws {
        var state = DeckState(try snapshot())
        let opened = try envelope("event_attention_opened")
        let resolved = try envelope("event_attention_resolved")
        guard case .known(.attentionOpened(let item)) = opened.event,
            case .known(.attentionResolved(let closed)) = resolved.event
        else { return XCTFail("見本の中身が違う") }

        state.apply(opened)
        state.apply(opened)
        XCTAssertEqual(state.attention.filter { $0.id == item.id }.count, 1)
        state.apply(resolved)
        XCTAssertFalse(state.attention.contains { $0.id == closed.id })
        XCTAssertEqual(state.rev, max(try snapshot().rev, opened.rev, resolved.rev))
    }

    func testSourceUpdatedReplacesTheSameSource() throws {
        var state = DeckState(try snapshot())
        let updated = try envelope("event_source_updated")
        guard case .known(.sourceUpdated(let status)) = updated.event else { return XCTFail("見本の中身が違う") }
        let others = state.sources.filter { $0.source != status.source }
        XCTAssertFalse(state.sources.contains(status))

        state.apply(updated)
        state.apply(updated)
        XCTAssertEqual(state.sources.filter { $0.source == status.source }, [status])
        XCTAssertEqual(state.sources.filter { $0.source != status.source }, others)
        XCTAssertEqual(state.snapshot.sources, state.sources)
    }

    // deck-api の `TrackCard::apply_update` と同じく、Track を差し替えても計算した欄は次の取得まで残す（#470）。
    func testTrackUpdatedKeepsComputedFields() throws {
        var state = DeckState(try snapshot())
        guard let old = state.tracks.first(where: { $0.moved_at != nil && $0.lane_lock != nil })
        else { return XCTFail("見本に moved_at と lane_lock のあるカードがない") }
        state.apply(IncomingEnvelope(rev: 2000, at: date("2026-12-01T09:40:00Z"), event: .known(.trackUpdated(old.track))))

        let card = try XCTUnwrap(state.tracks.first { $0.track.id == old.track.id })
        XCTAssertEqual(card.moved_at, old.moved_at)
        XCTAssertEqual(card.lane_lock, old.lane_lock)
        XCTAssertEqual(card.sessions, old.sessions)
        XCTAssertEqual(card.display, old.display)
    }

    func testDisplayFreshness() throws {
        var state = DeckState(try snapshot())
        let session = state.sessions[0]
        XCTAssertEqual(session.freshness, .fresh)
        let later = date("2026-12-01T09:40:00Z")

        XCTAssertEqual(state.displayFreshness(of: session, now: later), .stale)
        // 304 やコメント行を受けた時刻には、まだ最新だと分かる。
        state.confirm(at: later)
        XCTAssertEqual(state.displayFreshness(of: session, now: later), .fresh)
    }

    func testSessionEventHasItsOwnTime() throws {
        var state = DeckState(try snapshot())
        let session = state.sessions[0]
        let at = date("2026-12-01T09:40:00Z")
        state.apply(IncomingEnvelope(rev: 2000, at: at, event: .known(.sessionUpdated(session))))

        XCTAssertEqual(state.displayFreshness(of: session, now: at), .fresh)
        XCTAssertEqual(state.sessions.filter { $0.id == session.id }.count, 1)
    }

    func testAgentSettingsFromSnapshot() throws {
        let state = DeckState(try snapshot())
        let setting = state.agentSettings.first { $0.target == .project("project-deck") }
        XCTAssertNotNil(setting, "スナップショットに企画の設定が入っていない")
        XCTAssertEqual(setting?.effort, .high)
        XCTAssertEqual(setting?.model, "opus")
    }

    // 企画の設定がないときに nil を返すこと（UI では役割の既定を表示する）。
    func testAgentSettingsInheritance() throws {
        let state = DeckState(try snapshot())
        let missing = state.agentSettings.first { $0.target == .project("unknown-project") }
        XCTAssertNil(missing, "設定のない企画で nil が返らない（継承が壊れている）")
    }

    func testAgentSettingsUpdatedEventDeduplicates() throws {
        var state = DeckState(try snapshot())
        let ev = try envelope("event_agent_settings_updated")
        // セッション 0f3c9a51... はスナップショットにすでにある。
        state.apply(ev)
        state.apply(ev)
        let count = state.agentSettings.filter {
            $0.target == .session("0f3c9a51-2d7e-4b8a-9c11-5e6f7a8b9c01")
        }.count
        XCTAssertEqual(count, 1, "同じ対象に複数の設定が残っている")
        XCTAssertEqual(
            state.agentSettings.first {
                $0.target == .session("0f3c9a51-2d7e-4b8a-9c11-5e6f7a8b9c01")
            }?.model,
            "fable")
    }

    func testDotApprovalUpdatedEventReplacesByProject() throws {
        var state = DeckState(try snapshot())
        let ev = try envelope("event_dot_approval_updated")
        state.apply(ev)
        state.apply(ev)
        let approvals = state.dotApprovals.filter { $0.project == "project-deck" }
        XCTAssertEqual(approvals.count, 1, "同じ企画の承認の設定が複数残っている")
        XCTAssertEqual(approvals.first?.manual, [.startSession, .sendMessage])
        XCTAssertEqual(state.snapshot.dot_approvals, state.dotApprovals)
    }
}
