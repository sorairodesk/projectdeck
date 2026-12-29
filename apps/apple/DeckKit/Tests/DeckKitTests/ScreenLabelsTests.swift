import Foundation
import XCTest

@testable import DeckKit

/// Shared の画面から移した、文字と判定の関数。移す前の画面と同じ結果になることを確かめる。
final class ScreenLabelsTests: XCTestCase {
    private let now = date("2026-12-14T10:00:00Z")

    // MARK: 深いリンク

    func testDeepLinksOpenTheirTab() throws {
        XCTAssertEqual(DeepLink.parse(try XCTUnwrap(URL(string: "deck://idea"))), .tab(.ideas))
        XCTAssertEqual(DeepLink.parse(try XCTUnwrap(URL(string: "deck://dot"))), .tab(.dot))
        XCTAssertEqual(DeepLink.parse(try XCTUnwrap(URL(string: "deck://deck"))), .tab(.deck))
        XCTAssertEqual(DeepLink.parse(try XCTUnwrap(URL(string: "deck://agent"))), .tab(.agent))
    }

    func testAReportLinkNamesItsProjectAndReport() throws {
        XCTAssertEqual(
            DeepLink.parse(try XCTUnwrap(URL(string: "deck://report/plant-log/r-001"))),
            .report(project: "plant-log", report: "r-001"))
        // 余計な段は見ない（前と同じく、初めの2つだけを使う）。
        XCTAssertEqual(
            DeepLink.parse(try XCTUnwrap(URL(string: "deck://report/plant-log/r-001/extra"))),
            .report(project: "plant-log", report: "r-001"))
    }

    func testUnknownOrBrokenLinksDoNothing() throws {
        XCTAssertNil(DeepLink.parse(try XCTUnwrap(URL(string: "deck://settings"))))
        XCTAssertNil(DeepLink.parse(try XCTUnwrap(URL(string: "deck://attention"))))
        XCTAssertNil(DeepLink.parse(try XCTUnwrap(URL(string: "deck:"))))
        // 報告のパスが欠けている。
        XCTAssertNil(DeepLink.parse(try XCTUnwrap(URL(string: "deck://report"))))
        XCTAssertNil(DeepLink.parse(try XCTUnwrap(URL(string: "deck://report/plant-log"))))
        XCTAssertNil(DeepLink.parse(try XCTUnwrap(URL(string: "deck://report/"))))
    }

    // MARK: 起動の引数

    func testWithoutArgumentsTheAppOpensOnAgent() {
        let route = LaunchRoute(arguments: ["ProjectDeck"])
        XCTAssertEqual(route.tab, .agent)
        XCTAssertNil(route.project)
        XCTAssertNil(route.demoReport)
        XCTAssertNil(route.coordinator)
        XCTAssertFalse(route.agentSettings)
    }

    func testAProjectOpensOnDeckWithItsDemoReport() {
        let plain = LaunchRoute(arguments: ["app", "-project-id", "plant-log"])
        XCTAssertEqual(plain.tab, .deck)
        XCTAssertEqual(plain.project, "plant-log")
        XCTAssertNil(plain.demoReport)

        let video = LaunchRoute(arguments: ["app", "-project-id", "p", "-report-video"])
        XCTAssertEqual(video.demoReport, LaunchRoute.DemoReport(id: "r-video-001", kind: .video))
        let image = LaunchRoute(arguments: ["app", "-project-id", "p", "-report-image", "-report-id", "r-9"])
        XCTAssertEqual(image.demoReport, LaunchRoute.DemoReport(id: "r-9", kind: .image))
        // 動画と画像の両方があれば、前と同じく動画。
        let both = LaunchRoute(arguments: ["app", "-report-image", "-report-video", "-project-id", "p"])
        XCTAssertEqual(both.demoReport?.kind, .video)
    }

    func testMissingValuesAreIgnored() {
        // 値のない -project-id は企画を開かないが、タブは Deck のまま（前と同じ）。
        let project = LaunchRoute(arguments: ["app", "-project-id"])
        XCTAssertEqual(project.tab, .deck)
        XCTAssertNil(project.project)
        XCTAssertNil(project.demoReport)
        // 値のない -report-id は既定の ID。
        let report = LaunchRoute(arguments: ["app", "-project-id", "p", "-report-image", "-report-id"])
        XCTAssertEqual(report.demoReport?.id, "r-image-001")
        // 企画がなければ見本の報告も開かない。
        XCTAssertNil(LaunchRoute(arguments: ["app", "-report-video"]).demoReport)
        XCTAssertNil(LaunchRoute(arguments: ["app", "-dot-id"]).coordinator)
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-tab"]).tab, .agent)
    }

    func testTabsBotsAndSettingsFromArguments() {
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-tab", "idea"]).tab, .ideas)
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-tab", "dot"]).tab, .dot)
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-tab", "deck"]).tab, .deck)
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-tab", "agent"]).tab, .agent)
        // 判断待ちのタブは引数では開かない（前と同じく Agent）。
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-tab", "attention"]).tab, .agent)
        // -project-id は -tab より強い。
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-tab", "idea", "-project-id", "p"]).tab, .deck)
        XCTAssertEqual(LaunchRoute(arguments: ["app", "-dot-id", "coord-1"]).coordinator, "coord-1")
        XCTAssertTrue(LaunchRoute(arguments: ["app", "-agent-settings"]).agentSettings)
    }

    // MARK: 文字

    func testReportLinkLabels() {
        let repo = RepoRef(owner: "sample", name: "plant-log")
        let issue = ReportLink(kind: .issue, repo: repo, number: 12)
        let pr = ReportLink(kind: .pullRequest, repo: repo, number: 3)
        XCTAssertEqual(Presentation.reportLinkLabel(issue, withRepo: false), "#12")
        XCTAssertEqual(Presentation.reportLinkLabel(pr, withRepo: false), "PR #3")
        XCTAssertEqual(Presentation.reportLinkLabel(issue, withRepo: true), "sample/plant-log #12")
        XCTAssertEqual(Presentation.reportLinkLabel(pr, withRepo: true), "sample/plant-log PR #3")
    }

    func testPrLabels() {
        func pr(_ state: PrState) -> PrRef {
            PrRef(number: 1234, url: "https://example.com", state: state, head_sha: nil, ci: nil, ci_note: nil, origin: nil)
        }
        XCTAssertEqual(Presentation.prLabel(pr(.draft)), "Draft #1234")
        XCTAssertEqual(Presentation.prLabel(pr(.open)), "PR #1234")
        XCTAssertEqual(Presentation.prLabel(pr(.merged)), "マージ済み #1234")
        XCTAssertEqual(Presentation.prLabel(pr(.closed)), "閉じた PR #1234")
    }

    func testProjectCountsFollowTheBoard() {
        let state = DeckState(Sample.snapshot(now: now))
        let expected = [Column.inProgress, .todo, .preview]
            .map { "\(Presentation.columnTitle($0)) \(state.works(of: "plant-log", in: $0).count)" }
            .joined(separator: "・")
        XCTAssertEqual(Presentation.projectCounts("plant-log", state: state), expected)
        XCTAssertTrue(Presentation.projectCounts("plant-log", state: state).hasPrefix("\(Presentation.columnTitle(.inProgress)) 2・"))
        XCTAssertEqual(
            Presentation.projectCounts("nothing", state: state),
            "\(Presentation.columnTitle(.inProgress)) 0・\(Presentation.columnTitle(.todo)) 0・\(Presentation.columnTitle(.preview)) 0")
    }

    func testVideoFileExtensions() {
        XCTAssertEqual(Presentation.videoFileExtension(for: "video/mp4"), "mp4")
        XCTAssertEqual(Presentation.videoFileExtension(for: "video/quicktime"), "mov")
        XCTAssertEqual(Presentation.videoFileExtension(for: "video/x-m4v"), "m4v")
        XCTAssertEqual(Presentation.videoFileExtension(for: "video/webm"), "mp4")
        XCTAssertEqual(Presentation.videoFileExtension(for: ""), "mp4")
    }

    func testThreadMediaSizes() {
        XCTAssertEqual(Presentation.threadMediaSize(0), "0 KB")
        XCTAssertEqual(Presentation.threadMediaSize(51_200), "50 KB")
        XCTAssertEqual(Presentation.threadMediaSize(1_048_575), "1024 KB")
        XCTAssertEqual(Presentation.threadMediaSize(1_048_576), "1.0 MB")
        XCTAssertEqual(Presentation.threadMediaSize(5_400_000), "5.1 MB")
    }

    func testDeviceCaptionsAndIcons() {
        func device(_ kind: DeviceKind, runs: Bool) -> Device {
            Device(id: "d", name: "端末", kind: kind, runs_sessions: runs, available: true, changed_at: nil, off_at: nil, mounts: [])
        }
        XCTAssertEqual(
            Presentation.deviceCaption(device(.phone, runs: true)), "使っていいよ：ON の間、bot は承認を待たずに作業を始めます")
        XCTAssertEqual(Presentation.deviceCaption(device(.mac, runs: true)), "ON の間、新しい作業はこの端末の Claude で動きます")
        XCTAssertEqual(Presentation.deviceCaption(device(.other, runs: false)), "印だけ（この端末では Claude を動かしません）")
        XCTAssertEqual(Presentation.deviceIcon(.mac), "laptopcomputer")
        XCTAssertEqual(Presentation.deviceIcon(.phone), "iphone")
        XCTAssertEqual(Presentation.deviceIcon(.other), "desktopcomputer")
    }

    /// 「使っていいよ」は、切れる時刻を出し、開いたままでも過ぎたら OFF に見せる（#1653）。
    func testTheGoAheadShowsWhenItTurnsOffAndIsOffAfterThat() {
        let off = date("2027-01-07T11:17:00Z")
        func phone(available: Bool = true, off: Date?) -> Device {
            Device(
                id: "p", name: "携帯", kind: .phone, runs_sessions: false, available: available, changed_at: nil,
                off_at: off, mounts: [])
        }
        let tokyo = TimeZone(identifier: "Asia/Tokyo")!
        let before = off.addingTimeInterval(-1)
        XCTAssertTrue(phone(off: off).isOn(at: before))
        XCTAssertEqual(
            Presentation.deviceOffLine(phone(off: off), now: before, timeZone: tokyo),
            "1/7 20:17 に自動で OFF になります。続けるときは、いちど OFF にしてから ON にすると、そこからまた7日です。")
        // ちょうどの時刻から OFF（サービスと同じ）。
        XCTAssertFalse(phone(off: off).isOn(at: off))
        XCTAssertNil(Presentation.deviceOffLine(phone(off: off), now: off, timeZone: tokyo))
        // 切れる時刻のない印（Mac など）は、立っている間ずっと ON。
        XCTAssertTrue(phone(off: nil).isOn(at: off))
        XCTAssertNil(Presentation.deviceOffLine(phone(off: nil), now: before))
        XCTAssertFalse(phone(available: false, off: nil).isOn(at: before))
    }

    func testEffortLabels() {
        XCTAssertEqual(
            [Effort.low, .medium, .high, .xhigh, .max].map(Presentation.effortLabel),
            ["low", "medium", "high", "xhigh", "max"])
    }

    // MARK: 判定

    func testOnlySessionsWithAModelOrEffortAreListed() {
        let state = DeckState(Sample.snapshot(now: now))
        let listed = state.sessionsWithAgentSettings
        XCTAssertEqual(listed.map(\.id), state.sessions.filter { $0.model != nil || $0.effort != nil }.map(\.id))
        XCTAssertFalse(listed.isEmpty)
        XCTAssertTrue(listed.allSatisfy { $0.model != nil || $0.effort != nil })
    }

    @MainActor
    func testPlateToneTakesTheFirstKnownSessionColour() async throws {
        let model = DeckModel(client: SampleTransport.client(), isSample: true)
        let loaded = await model.refresh(full: true)
        XCTAssertTrue(loaded)
        let state = try XCTUnwrap(model.state)
        for work in state.works.map(\.work) {
            let tones = state.sessions(work: work).map { model.status(of: $0, now: now).badge.plate }
            XCTAssertEqual(model.plateTone(of: work, state: state, now: now), tones.first { $0 != .unknown } ?? .unknown)
        }
        // セッションのない作業は不明。
        let lonely = try XCTUnwrap(state.works.first { state.sessions(work: $0.work).isEmpty })
        XCTAssertEqual(model.plateTone(of: lonely.work, state: state, now: now), .unknown)
    }
}
