import Foundation
import XCTest

@testable import DeckKit

/// マージキューの表示の決まりと、見本のデータでの操作。
@MainActor
final class MergeQueueTests: XCTestCase {
    private let repo = RepoRef(owner: "o", name: "r")
    private let base = Date(timeIntervalSince1970: 1_800_000_000)

    private func entry(
        _ id: String, _ number: UInt32, _ state: MergeQueueState, position: UInt32 = 0, updated: TimeInterval = 0,
        repo: RepoRef? = nil, project: ProjectId = "p", updatingFrom: String? = nil
    ) -> MergeQueueEntry {
        MergeQueueEntry(
            id: id, project: project, pr: GitHubItem(repo: repo ?? self.repo, number: number), title: "題\(number)",
            url: "https://example.com/pull/\(number)", base: "develop", head_sha: "h\(number)", state: state,
            position: position, enqueued_at: base, updated_at: base.addingTimeInterval(updated), requested_by: nil,
            updating_from: updatingFrom, merge_sha: nil, message: nil)
    }

    func testLinesOrderWaitingThenGoingThenFinished() {
        let other = RepoRef(owner: "o", name: "s")
        let entries = [
            entry("done-old", 1, .deployed, updated: 10),
            entry("w2", 2, .waiting, position: 5),
            entry("merged", 3, .merged, updated: 20),
            entry("w1", 4, .waiting, position: 1),
            entry("ws", 5, .waiting, position: 0, repo: other),
            entry("failed", 6, .failed, updated: 30),
            entry("elsewhere", 7, .waiting, project: "q"),
        ]
        let lines = MergeQueuePresentation.lines(entries, project: "p")
        XCTAssertEqual(lines.map(\.id), ["w1", "w2", "ws", "merged", "failed", "done-old"])
        XCTAssertEqual(lines.map(\.index), [0, 1, 0, 0, 0, 0])
        XCTAssertEqual(lines.map(\.waitingCount), [2, 2, 1, 0, 0, 0])
        XCTAssertEqual(lines.map(\.waiting), [true, true, true, false, false, false])
        XCTAssertEqual(lines.map(\.finished), [false, false, false, false, true, true])
        XCTAssertEqual(lines.map(\.stopped), [false, false, false, false, true, false])
        XCTAssertEqual(lines[0].title, "#4 題4")
        XCTAssertEqual(lines[3].state, "merge 済み")
        XCTAssertEqual(MergeQueuePresentation.activeCount(lines), 4)
    }

    func testFinishedLinesAreLimited() {
        let entries = (0..<8).map { entry("d\($0)", UInt32($0), .removed, updated: TimeInterval($0)) }
        let lines = MergeQueuePresentation.lines(entries, project: "p")
        XCTAssertEqual(lines.count, MergeQueuePresentation.finishedLines)
        XCTAssertEqual(lines.first?.id, "d7")
    }

    func testBadge() {
        let entries = [
            entry("a", 1, .waiting, position: 0),
            entry("b", 2, .waiting, position: 3, updatingFrom: "old"),
            entry("c", 3, .deploying),
            entry("d", 4, .deployed),
        ]
        func badge(_ number: UInt32) -> String? {
            MergeQueuePresentation.badge(entries, pr: GitHubItem(repo: repo, number: number))
        }
        XCTAssertEqual(badge(1), "キュー 先頭")
        XCTAssertEqual(badge(2), "キュー 2番目・取り込み中")
        XCTAssertEqual(badge(3), "本番に投入中")
        XCTAssertNil(badge(4))
        XCTAssertNil(badge(9))
    }

    func testSampleShowsQueueAndEnqueueButton() throws {
        let state = DeckState(Sample.snapshot(now: base))
        let lines = state.queueLines(project: "inventory")
        XCTAssertEqual(lines.map(\.id), ["q-33", "q-35", "q-29", "q-30"])
        XCTAssertEqual(lines[1].state, "develop を取り込み中")

        let bike = try XCTUnwrap(state.works.first { $0.work.project == "bike" && $0.work.issue == 6 })
        XCTAssertEqual(state.enqueueable(bike.work)?.number, 22)
        XCTAssertNil(state.queueBadge(bike))
        let other = try XCTUnwrap(state.works.first { $0.work.project == "plant-log" && $0.work.issue == 17 })
        XCTAssertNil(state.enqueueable(other.work))
    }

    func testSampleEnqueueMoveAndRemove() async throws {
        let model = DeckModel(client: SampleTransport.client(), isSample: true)
        let loaded = await model.refresh(full: true)
        XCTAssertTrue(loaded)
        let state = try XCTUnwrap(model.state)
        let bike = try XCTUnwrap(state.works.first { $0.work.project == "bike" && $0.work.issue == 6 })
        let pr = try XCTUnwrap(state.enqueueable(bike.work))

        let enqueued = await model.enqueue(project: "bike", pr: pr)
        XCTAssertTrue(enqueued)
        XCTAssertEqual(model.state.flatMap { $0.queueBadge(bike) }, "キュー 先頭")
        XCTAssertEqual(model.state?.queueLines(project: "bike").first?.title, "#22 整備の予定を表示する")

        let second = try XCTUnwrap(model.state?.queueLines(project: "inventory")[1])
        let moved = await model.moveInQueue(second.id, to: 0)
        XCTAssertTrue(moved)
        XCTAssertEqual(model.state?.queueLines(project: "inventory").prefix(2).map(\.id), ["q-35", "q-33"])

        let removed = await model.removeFromQueue("q-33")
        XCTAssertTrue(removed)
        let line = try XCTUnwrap(model.state?.queueLines(project: "inventory").first { $0.id == "q-33" })
        XCTAssertEqual(line.state, "キューから外した")
        XCTAssertTrue(line.finished)

        // 待っていない件は動かせない。
        let failed = await model.removeFromQueue("q-29")
        XCTAssertFalse(failed)
        XCTAssertEqual(model.notice, "見本のデータではできない操作です")
    }

    /// 企画の画面を開くと読む進み具合とスレッドの一覧は、見本でも失敗にしない（開くたびに「失敗しました」が出ていた）。
    func testSampleProjectScreenLoadsWithoutNotice() async throws {
        let model = DeckModel(client: SampleTransport.client(), isSample: true)
        let loaded = await model.refresh(full: true)
        XCTAssertTrue(loaded)
        await model.loadProgress("inventory")
        await model.loadThreadList("inventory")
        XCTAssertNil(model.notice)
        XCTAssertEqual(model.progressPages["inventory"]?.items, [])
        XCTAssertEqual(model.threadListPages["inventory"]?.threads, [])
    }
}
