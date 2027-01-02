import Foundation
import XCTest

@testable import DeckKit

final class PresentationTests: XCTestCase {
    private let now = date("2026-12-01T09:41:00Z")

    func testStaleStateIsShownAsUnconfirmed() {
        XCTAssertEqual(Presentation.badge(for: .working, freshness: .fresh).label, "作業中")
        XCTAssertEqual(Presentation.badge(for: .working, freshness: .stale), Presentation.unconfirmed)
        XCTAssertEqual(Presentation.badge(for: .failed, freshness: .unobserved), Presentation.unconfirmed)
    }

    func testFormats() {
        XCTAssertEqual(Presentation.relative(now.addingTimeInterval(-59), now: now), "たった今")
        XCTAssertEqual(Presentation.relative(now.addingTimeInterval(-120), now: now), "2分前")
        XCTAssertEqual(Presentation.relative(now.addingTimeInterval(-7200), now: now), "2時間前")
        XCTAssertEqual(Presentation.relative(now.addingTimeInterval(-90000), now: now), "1日前")
        XCTAssertEqual(Presentation.clock(now, timeZone: TimeZone(secondsFromGMT: 9 * 3600)!), "18:41")
        XCTAssertEqual(Presentation.byteSize(912), "912 B")
        XCTAssertEqual(Presentation.byteSize(4300), "4.2 KB")
        XCTAssertEqual(Presentation.byteSize(11264), "11 KB")
        XCTAssertEqual(Presentation.contextSize(62000), "文脈 62k")
        XCTAssertEqual(Presentation.priorityLabel(.p4), "いつか")
    }

    func testPermissionPreview() {
        func preview(_ input: String, truncated: Bool = false) -> PermissionPreview {
            PermissionPreview(
                PermissionRequest(
                    request_id: "r", tool_name: "Bash", tool_use_id: nil, block_id: nil, input_preview: input,
                    truncation: truncated ? Truncation(shown_chars: 5, total_bytes: 900) : nil, blocked_path: nil, cwd: nil,
                    approval: nil))
        }
        XCTAssertEqual(preview(#"{"command":"ls -l"}"#).text, "ls -l")
        // 欄が2つ以上なら、どれも隠さない。
        let edit = #"{"file_path":"a","content":"b"}"#
        XCTAssertEqual(preview(edit).text, edit)
        XCTAssertTrue(preview("x").isComplete)
        XCTAssertFalse(preview(#"{"comma"#, truncated: true).isComplete)
    }

    /// サービスが読む形にした入力があれば、それを出す（#906）。省かれた入力では使わず、許可もさせない。
    func testPermissionPreviewShowsTheTextTheServiceMadeReadable() throws {
        func preview(_ input: String, shown: String?, truncated: Bool = false) -> PermissionPreview {
            PermissionPreview(
                PermissionRequest(
                    request_id: "r", tool_name: "report_deck_issue", tool_use_id: nil, block_id: nil,
                    input_preview: input,
                    truncation: truncated ? Truncation(shown_chars: 5, total_bytes: 900) : nil, blocked_path: nil, cwd: nil,
                    approval: nil),
                display: AttentionDisplay(
                    kind_label: "権限の確認", title: "題", recommendation: nil, permission_input: shown,
                    answer_summary: nil, can_remember: false, one_tap: nil, can_edit: nil, impact: nil, missing: nil,
                    explained: nil))
        }
        let report = #"{"op":"report_deck_issue","title":"止まる","body":"1行目\n2行目"}"#
        XCTAssertEqual(preview(report, shown: "題：止まる\n\n1行目\n2行目").text, "題：止まる\n\n1行目\n2行目")
        XCTAssertTrue(preview(report, shown: "題：止まる").isComplete)
        // 前の版のサービスは渡さない。今までどおり、受け取った入力から作る。
        XCTAssertEqual(preview(report, shown: nil).text, report)
        XCTAssertEqual(preview(#"{"command":"ls -l"}"#, shown: nil).text, "ls -l")

        let cut = preview(#"{"comma"#, shown: "全部のように見える文", truncated: true)
        XCTAssertEqual(cut.text, #"{"comma"#)
        XCTAssertFalse(cut.isComplete)
    }

    /// 一覧の行にも「許可」が出るので、題で出す先が分かるようにする（#906）。
    func testTheTitleIsTheOneTheServiceMade() throws {
        var object = try XCTUnwrap(
            JSONSerialization.jsonObject(with: fixture("attention_item_editable_permission")) as? [String: Any])
        var (permission, display) = (
            try XCTUnwrap(object["permission"] as? [String: Any]), try XCTUnwrap(object["display"] as? [String: Any])
        )
        permission["tool_name"] = "mcp__deck__report_deck_issue"
        display["title"] = "だれでも読める Issue を作ってよいか"
        object["permission"] = permission
        object["display"] = display
        func title() throws -> String {
            let data = try JSONSerialization.data(withJSONObject: object)
            return Presentation.attentionTitle(try DeckJSON.decoder().decode(AttentionItem.self, from: data))
        }
        XCTAssertEqual(try title(), "だれでも読める Issue を作ってよいか")
        // 題を付けない前の版のサービスでは、今までどおり道具の名前で聞く。
        object["display"] = nil
        XCTAssertEqual(try title(), "mcp__deck__report_deck_issue の実行を許可しますか")
    }

    func testFullTextMustMatchTheRequest() {
        let full = #"{"command":"echo 1234567890 && rm x"}"#
        func request(_ preview: String, bytes: Int) -> PermissionRequest {
            PermissionRequest(
                request_id: "r", tool_name: "Bash", tool_use_id: "t", block_id: "t", input_preview: preview,
                truncation: Truncation(shown_chars: UInt32(preview.count), total_bytes: UInt32(bytes)),
                blocked_path: nil, cwd: nil, approval: nil)
        }
        XCTAssertEqual(
            PermissionPreview.verifiedFullText(full, for: request(#"{"command":"echo"#, bytes: full.utf8.count)),
            "echo 1234567890 && rm x")
        XCTAssertNil(PermissionPreview.verifiedFullText(full, for: request(#"{"command":"ls"#, bytes: full.utf8.count)))
        XCTAssertNil(PermissionPreview.verifiedFullText(full, for: request(#"{"command":"echo"#, bytes: 10)))
    }

    func testOldExternalSessionsAreNotListed() {
        let snapshot = Sample.snapshot(now: now)
        let later = StateSnapshot(
            rev: snapshot.rev, generated_at: now.addingTimeInterval(8 * 24 * 60 * 60), projects: snapshot.projects,
            works: snapshot.works, sessions: snapshot.sessions, bindings: snapshot.bindings,
            attention: snapshot.attention, sources: snapshot.sources, agent_settings: snapshot.agent_settings,
            dot_approvals: snapshot.dot_approvals, tracks: snapshot.tracks,
            idea_issue_settings: snapshot.idea_issue_settings,
            merge_queue: snapshot.merge_queue, pr_reviews: snapshot.pr_reviews, said: nil)

        let listed = DeckState(later).agentSections(offline: false).flatMap(\.sessions).map(\.id)

        XCTAssertFalse(listed.contains("s-terminal"))
        XCTAssertFalse(listed.contains("s-ci"))
        XCTAssertTrue(listed.contains("s-csv"))
    }

    /// 保留の確認（#841）では会話は止まらないので「対応が必要」に出さず、会話を止める確認を先に出す。
    func testHeldPermissionsDoNotStopTheSession() {
        let snapshot = Sample.snapshot(now: now)
        func ask(_ id: String, _ after: TimeInterval) -> AttentionItem {
            AttentionItem(
                id: id, kind: .permission, status: .open, ask: "?", options: nil, multi_select: nil, recommended: nil,
                work: nil, session: "s-csv", permission: nil, answer: nil, created_at: now.addingTimeInterval(after),
                resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil,
                risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: nil, display: nil)
        }
        func state(_ attention: [AttentionItem]) -> DeckState {
            DeckState(
                StateSnapshot(
                    rev: snapshot.rev, generated_at: snapshot.generated_at, projects: snapshot.projects,
                    works: snapshot.works, sessions: snapshot.sessions, bindings: snapshot.bindings,
                    attention: attention, sources: snapshot.sources, agent_settings: snapshot.agent_settings,
                    dot_approvals: snapshot.dot_approvals, tracks: snapshot.tracks,
                    idea_issue_settings: snapshot.idea_issue_settings,
                    merge_queue: snapshot.merge_queue, pr_reviews: snapshot.pr_reviews, said: nil))
        }
        let (held, plain) = (ask("held-permission:permission:s:1", -60), ask("permission:s:2", 0))
        let both = state([held, plain])
        XCTAssertEqual(both.openAttention(session: "s-csv").map(\.id), [plain.id, held.id])
        func waits(_ state: DeckState) -> Bool {
            state.agentSections(offline: true).contains { section in
                section.kind == .needsAction && section.sessions.contains { $0.id == "s-csv" }
            }
        }
        XCTAssertTrue(waits(both))
        XCTAssertFalse(waits(state([held])))
    }

    func testBoard() throws {
        let state = DeckState(Sample.snapshot(now: now))
        let sections = state.agentSections(offline: false)
        XCTAssertEqual(sections.map(\.kind), [.needsAction, .active, .outside])
        XCTAssertEqual(sections[0].sessions.map(\.id), ["s-csv", "s-photo"])
        // 紐づけのない端末と、失敗した外部のセッションは「外で開いたもの」。
        XCTAssertEqual(sections[2].sessions.map(\.id), ["s-ci", "s-terminal"])
        XCTAssertEqual(state.agentSections(offline: true).map(\.kind), [.needsAction, .others])

        XCTAssertEqual(state.projects(in: .inProgress).map(\.name), ["棚の在庫帳", "植物観察ログ", "自転車の整備記録"])
        XCTAssertEqual(state.works(of: "plant-log", in: .inProgress).map(\.work.issue), [14, 17])
        // 写真の保存先は、別のセッションからも似た問いが来ている（#711 の見本）。
        XCTAssertEqual(state.openAttention(project: "plant-log").map(\.id), ["a-photo", "a-photo-again"])
        XCTAssertEqual(state.contextLabel(of: "s-csv"), "棚の在庫帳 #31")
        XCTAssertEqual(state.contextLabel(of: "s-chat"), "植物観察ログ")
        XCTAssertEqual(state.title(of: try XCTUnwrap(state.session("s-terminal"))), "thinkpad-server の端末")
        XCTAssertEqual(state.sidebarGroups().last?.title, "紐づけなし")
    }

    // Muse が提案した Track の作業には札を出し、ほかの作業には出さない（#464）。
    func testProposedByBadge() throws {
        let state = DeckState(Sample.snapshot(now: now))
        let proposed = try XCTUnwrap(state.works.first { $0.work.project == "plant-log" && $0.work.issue == 12 })
        XCTAssertEqual(state.proposedBy(proposed), "Muse")
        let bike = try XCTUnwrap(state.works.first { $0.work.project == "bike" && $0.work.issue == 6 })
        XCTAssertNil(state.proposedBy(bike))
        let unlinked = try XCTUnwrap(state.works.first { $0.work.project == "plant-log" && $0.work.issue == 14 })
        XCTAssertNil(state.proposedBy(unlinked))
    }

    func testAttentionText() {
        let items = Sample.attention(now: now)
        XCTAssertEqual(Presentation.attentionTitle(items[0]), "Bash の実行を許可しますか")
        XCTAssertEqual(Presentation.recommendation(items[1]), "推奨：データのフォルダに置く（ほか1案）")
        XCTAssertNil(Presentation.recommendation(items[2]))
    }

    func testServerAddress() {
        let settings = ServerSettings()
        XCTAssertFalse(settings.usesSample)
        XCTAssertEqual(settings.token, "")
        XCTAssertEqual(ServerSettings.url(from: " 100.64.0.1:18765 ")?.absoluteString, "http://100.64.0.1:18765")
        XCTAssertEqual(ServerSettings.url(from: "https://deck.example")?.absoluteString, "https://deck.example")
        XCTAssertNil(ServerSettings.url(from: ""))
        XCTAssertNil(ServerSettings.url(from: "ftp://deck.example"))
        XCTAssertNil(ServerSettings.url(from: "http://"))
    }
}
