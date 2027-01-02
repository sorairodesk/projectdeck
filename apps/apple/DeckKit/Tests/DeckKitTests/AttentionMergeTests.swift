import Foundation
import XCTest

@testable import DeckKit

/// 似た判断待ちの組み分けと、同じ答えをまとめて送ること（#711）。Web の attention_merge.rs の試験と同じ場合を見る。
@MainActor
final class AttentionMergeTests: XCTestCase {
    private let base = date("2026-12-06T00:00:00Z")

    private func item(
        _ id: String, _ created: TimeInterval, _ kind: AttentionKind, _ ask: String, _ options: [String]
    ) -> AttentionItem {
        AttentionItem(
            id: id, kind: kind, status: .open, ask: ask, options: options, multi_select: false, recommended: nil,
            work: nil, session: nil, permission: nil, answer: nil, created_at: base.addingTimeInterval(created),
            resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil,
            risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: nil, display: nil)
    }

    private func permission(
        _ id: String, _ created: TimeInterval, _ tool: String, _ input: String, truncation: Truncation? = nil,
        blockedPath: String? = nil, risk: RiskTier? = nil, why: String = "", session: SessionId? = nil
    ) -> AttentionItem {
        let request = PermissionRequest(
            request_id: "r-\(id)", tool_name: tool, tool_use_id: nil, block_id: nil, input_preview: input,
            truncation: truncation, blocked_path: blockedPath, cwd: nil, approval: nil)
        return AttentionItem(
            id: id, kind: .permission, status: .open, ask: "\(tool) を使ってよいか\(why)", options: [], multi_select: false,
            recommended: nil, work: nil, session: session, permission: request, answer: nil,
            created_at: base.addingTimeInterval(created), resolved_at: nil, deadline: nil, on_timeout: nil,
            premise: nil, replaces: nil, resolution: nil, risk: risk, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil,
            suggestion: nil, display: nil)
    }

    private func choice(_ indexes: [UInt32]) -> AttentionAnswer {
        .choice(ChoiceAnswer(indexes: indexes, edits: nil, reason: nil))
    }

    private func allow(remember: Bool = false, edited: String? = nil) -> AttentionAnswer {
        .allow(AllowAnswer(remember: remember, edited_input: edited, edited_risk: nil))
    }

    private func refusal(_ result: Result<AttentionAnswer, AttentionMerge.Refusal>) -> String? {
        if case .failure(let refusal) = result { return refusal.reason }
        return nil
    }

    func testTheSameQuestionFromTwoSessionsIsACandidate() {
        let a = item("a", 10, .decision, "設定ファイルは **YAML** と TOML のどちらにしますか？", ["YAML", "TOML"])
        let b = item("b", 5, .decision, "設定ファイルは YAML と TOML のどちらにしますか", ["toml", "yaml"])
        let c = item("c", 1, .decision, "ログの保存期間は何日にしますか？", ["7日", "30日"])
        let found = AttentionMerge.groups([a, b, c])
        XCTAssertEqual(found.count, 1)
        XCTAssertEqual(found[0].ids, ["b", "a"])
        XCTAssertEqual(found[0].reason, "問いが似ていて、選択肢が同じ")
        XCTAssertEqual(found[0].others("a"), ["b"])
    }

    func testSameOptionsAloneAreNotEnough() {
        let a = item("a", 1, .decision, "この PR をマージしますか？", ["はい", "いいえ"])
        let b = item("b", 2, .decision, "古いブランチを消しますか？", ["はい", "いいえ"])
        XCTAssertTrue(AttentionMerge.groups([a, b]).isEmpty)
    }

    func testACloselyWordedQuestionNeedsNoOptions() {
        let a = item("a", 1, .question, "API のベース URL は何にしますか？", [])
        let b = item("b", 2, .question, "API のベース URL を何にしますか", [])
        XCTAssertEqual(AttentionMerge.groups([a, b]).first?.reason, "問いがよく似ている")
    }

    func testAnswerConflictsNeverMerge() {
        let ask = "似た質問に、違う答えが出ています。どちらにそろえますか。"
        let options = ["前の答え「はい」にそろえる", "後の答え「いいえ」にそろえる", "別の問いなのでこのまま"]
        let a = item("answer-conflict:dot-ask:p:1", 1, .decision, ask, options)
        let b = item("answer-conflict:dot-ask:p:2", 2, .decision, ask, options)
        XCTAssertTrue(AttentionMerge.groups([a, b]).isEmpty)
    }

    /// 答えのないまま保留にした確認（#841）は、同じ操作でも1件ずつ答え、題は問いの文をそのまま出す。
    func testHeldPermissionsAreAnsweredOneByOne() {
        let a = permission("permission:s:1", 1, "Bash", "npm install x")
        let b = permission("held-permission:permission:s:0", 2, "Bash", "npm install x")
        XCTAssertTrue(AttentionMerge.groups([a, b]).isEmpty)
        XCTAssertEqual(AttentionMerge.canSendTogether(a, b), "1件ずつ答える確認")
        XCTAssertEqual(Presentation.attentionTitle(a), "Bash の実行を許可しますか")
        XCTAssertEqual(Presentation.attentionTitle(b), b.ask)
    }

    func testDifferentKindsNeverMerge() {
        let a = item("a", 1, .question, "API のベース URL は何にしますか？", [])
        let b = item("b", 2, .decision, "API のベース URL は何にしますか？", [])
        XCTAssertTrue(AttentionMerge.groups([a, b]).isEmpty)
    }

    func testPermissionsMergeOnlyOnTheSameOperation() {
        let a = permission("a", 1, "Bash", "cargo test -p deck-web")
        let b = permission("b", 2, "Bash", " cargo test -p deck-web ")
        let c = permission("c", 3, "Bash", "cargo test -p deck-api")
        let d = permission("d", 4, "Write", "cargo test -p deck-web")
        let found = AttentionMerge.groups([a, b, c, d])
        XCTAssertEqual(found.count, 1)
        XCTAssertEqual(found[0].ids, ["a", "b"])
        XCTAssertEqual(found[0].reason, "似た操作の権限の確認")
    }

    func testChainsOfSimilarQuestionsBecomeOneGroup() {
        let a = item("a", 1, .question, "デプロイ先のポート番号は何番にしますか？", [])
        let b = item("b", 2, .question, "デプロイ先のポート番号は何番にしますか", [])
        let c = item("c", 3, .question, "本番のデプロイ先のポート番号は何番にしますか", [])
        let found = AttentionMerge.groups([c, a, b])
        XCTAssertEqual(found.count, 1)
        XCTAssertEqual(found[0].ids, ["a", "b", "c"])
        XCTAssertNotNil(AttentionMerge.group(of: "c", in: found))
        XCTAssertNil(AttentionMerge.group(of: "x", in: found))
    }

    func testAChoiceIsSentToTheSameOptionEvenInAnotherOrder() {
        let a = item("a", 1, .decision, "設定ファイルは YAML と TOML のどちらにしますか", ["YAML", "TOML"])
        let b = item("b", 2, .decision, "設定ファイルは **YAML** と TOML のどちらにしますか？", ["toml", "yaml"])
        XCTAssertNil(AttentionMerge.canSendTogether(a, b))
        XCTAssertEqual(try AttentionMerge.forwarded(from: a, answer: choice([0]), to: b).get(), choice([1]))

        // 選択肢が違う・選択肢がない・1つ選択と複数選択は送らない。
        let other = item("c", 3, .decision, "同じ問い", ["YAML", "JSON"])
        XCTAssertEqual(AttentionMerge.canSendTogether(a, other), "選択肢が違う")
        let multi = AttentionItem(
            id: "m", kind: .decision, status: .open, ask: b.ask, options: b.options, multi_select: true,
            recommended: nil, work: nil, session: nil, permission: nil, answer: nil, created_at: b.created_at,
            resolved_at: nil, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil,
            risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: nil, display: nil)
        XCTAssertEqual(AttentionMerge.canSendTogether(a, multi), "選択肢が違う")
        let open = item("d", 4, .question, "設定は？", [])
        XCTAssertEqual(AttentionMerge.canSendTogether(open, open), "選択肢のない問い")
        XCTAssertEqual(AttentionMerge.canSendTogether(a, open), "種類が違う")
    }

    func testAnswersThatMeanSomethingElseElsewhereAreNotSent() {
        let a = item("a", 1, .decision, "マージする？", ["はい", "いいえ"])
        let b = item("b", 2, .decision, "マージする？", ["いいえ", "はい"])
        let edited = AttentionAnswer.choice(ChoiceAnswer(indexes: [0], edits: "テストを足して", reason: nil))
        XCTAssertEqual(refusal(AttentionMerge.forwarded(from: a, answer: edited, to: b)), "修正を添えた答えは1件ずつ")
        let text = AttentionAnswer.text(TextAnswer(text: "後で"))
        XCTAssertEqual(refusal(AttentionMerge.forwarded(from: a, answer: text, to: b)), "文章の答えは1件ずつ")
        let dismiss = AttentionAnswer.dismiss(DismissAnswer(reason: nil))
        XCTAssertEqual(refusal(AttentionMerge.forwarded(from: a, answer: dismiss, to: b)), "取り下げは1件ずつ")
    }

    func testAPermissionAnswerGoesOnlyToTheSameOperation() throws {
        let a = permission("a", 1, "Bash", "cargo test -p deck-web")
        let b = permission("b", 2, "Bash", "cargo test -p deck-web")
        let c = permission("c", 3, "Bash", "cargo test -p deck-api")
        XCTAssertEqual(try AttentionMerge.forwarded(from: a, answer: allow(), to: b).get(), allow())
        XCTAssertEqual(refusal(AttentionMerge.forwarded(from: a, answer: allow(), to: c)), "ツールか対象が違う")
        XCTAssertEqual(
            refusal(AttentionMerge.forwarded(from: a, answer: allow(remember: true), to: b)), "「以後も許可」は1件ずつ")
        XCTAssertEqual(
            refusal(AttentionMerge.forwarded(from: a, answer: allow(edited: "{}"), to: b)), "入力を直した許可は1件ずつ")
        let deny = AttentionAnswer.deny(DenyAnswer(message: "今はしない"))
        XCTAssertEqual(try AttentionMerge.forwarded(from: a, answer: deny, to: b).get(), deny)
    }

    /// 権限の確認は、中身が全部同じで、全文が見えているときだけ、まとめて答えられる（#1894）。
    func testAPermissionNotSeenInFullIsAnsweredOnItsOwn() {
        func write(
            _ id: String, input: String = #"{"content":"a"}"#, truncation: Truncation? = nil,
            risk: RiskTier = .irreversible, why: String = ""
        ) -> AttentionItem {
            permission(
                id, 1, "Write", input, truncation: truncation, blockedPath: "/outside/note.txt", risk: risk, why: why)
        }
        let shown = write("shown")
        XCTAssertNil(AttentionMerge.canSendTogether(shown, write("same")))
        let cut = write("cut", truncation: Truncation(shown_chars: 15, total_bytes: 900))
        for (other, why) in [
            (write("input", input: #"{"content":"b"}"#), "入力が違う"),
            (cut, "全文が見えていない"),
            (write("ask", why: "（作業フォルダの外に触る）"), "問いの文が違う"),
            (write("risk", risk: .reversibleWrite), "危なさの段階が違う"),
        ] {
            XCTAssertEqual(refusal(AttentionMerge.forwarded(from: shown, answer: allow(), to: other)), why)
            XCTAssertEqual(refusal(AttentionMerge.forwarded(from: other, answer: allow(), to: shown)), why)
            // 似ていることは、今までどおり見せる。
            XCTAssertEqual(AttentionMerge.groups([shown, other]).first?.reason, "似た操作の権限の確認")
        }
        // どちらも省かれていれば、見えている所が同じでも送らない。
        XCTAssertEqual(AttentionMerge.canSendTogether(cut, cut), "全文が見えていない")
        // 伏せた所は、見えている文が同じでも、中身が違うことがある。
        let hidden = write("hidden", input: #"{"command":"curl -H [伏字: トークン]"}"#)
        XCTAssertEqual(AttentionMerge.canSendTogether(hidden, hidden), "伏せた所がある")
        // 前の文字が次の文字とくっつく文字（U+0600）でも、印を見落とさない。
        let joined = write("joined", input: "\u{0600}[伏字: トークン]")
        XCTAssertEqual(AttentionMerge.canSendTogether(joined, joined), "伏せた所がある")
        // 見た目が同じで、中の符号が違う文字は、違う入力にする。
        let (composed, split) = (write("composed", input: "\u{304C}"), write("split", input: "\u{304B}\u{3099}"))
        XCTAssertEqual(AttentionMerge.canSendTogether(composed, split), "入力が違う")
        XCTAssertTrue(
            AttentionMerge.groups([permission("c", 1, "Bash", "\u{304C}"), permission("s", 2, "Bash", "\u{304B}\u{3099}")])
                .isEmpty)
    }

    /// 同じ文の操作でも、どの作業のものかが分かるように出す（#2161）。Web の attention_merge.rs と同じ場合を見る。
    func testAPermissionIsNamedByTheWorkOfItsSession() throws {
        var object = try XCTUnwrap(
            JSONSerialization.jsonObject(with: DeckJSON.encoder().encode(Sample.snapshot(now: base))) as? [String: Any])
        var tracks = try XCTUnwrap(object["tracks"] as? [[String: Any]])
        var plain = tracks[0]
        var track = try XCTUnwrap(plain["track"] as? [String: Any])
        track["id"] = "t-plain"
        track["title"] = "題だけの Track"
        track.removeValue(forKey: "links")
        plain["track"] = track
        tracks.append(plain)
        object["tracks"] = tracks
        func bind(_ kind: String, _ id: String, _ session: String) -> [String: Any] {
            ["target": ["kind": kind, "data": id], "session": session]
        }
        // 作業を先に見ることを確かめるため、見本の紐づけ（作業）より前に並べる。
        let added = [
            bind("track", "t-plain", "s-distance"), bind("track", "t-bike-6", "s-issue"),
            bind("project", "bike", "s-track"), bind("track", "t-plain", "s-track"),
            bind("track", "t-archived", "s-archived"), bind("project", "bike", "s-archived"),
        ]
        object["bindings"] = added + (try XCTUnwrap(object["bindings"] as? [[String: Any]]))
        let data = try JSONSerialization.data(withJSONObject: object)
        let state = DeckState(try DeckJSON.decoder().decode(StateSnapshot.self, from: data))
        let bike = try XCTUnwrap(state.project("bike")?.name)

        func of(_ session: SessionId?) -> String? {
            state.origin(of: permission("a", 1, "Bash", "git push", session: session))
        }
        XCTAssertEqual(of("s-distance"), "\(bike) #8")
        XCTAssertEqual(of("s-issue"), "\(bike) #6")
        XCTAssertEqual(of("s-track"), "\(bike)「題だけの Track」")
        XCTAssertEqual(of("s-archived"), bike)
        XCTAssertEqual(of("s-chat"), state.project("plant-log")?.name)
        XCTAssertNil(of("s-unknown"))
        XCTAssertNil(of(nil))

        let (seen, other) = (permission("a", 1, "Bash", "git push"), permission("b", 2, "Bash", "git push", why: "（別）"))
        let note = AttentionMerge.Note(item: seen, reason: "似た操作の権限の確認", others: [other]) { _ in "企画 #1" }
        XCTAssertEqual(note.refused.map(\.title), ["\(AttentionMerge.title(other))・企画 #1"])
    }

    private func closed(_ id: String, _ ask: String, _ answered: String, _ resolved: TimeInterval) -> AttentionItem {
        closed(id, ask, answered, resolved, byPolicy: nil)
    }

    private func closed(
        _ id: String, _ ask: String, _ answered: String, _ resolved: TimeInterval, byPolicy: Bool?
    ) -> AttentionItem {
        AttentionItem(
            id: id, kind: .decision, status: .answered, ask: ask, options: ["YAML", "TOML"], multi_select: false,
            recommended: nil, work: nil, session: nil, permission: nil, answer: nil, created_at: base,
            resolved_at: base.addingTimeInterval(resolved), deadline: nil, on_timeout: nil, premise: nil,
            replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: byPolicy, reversal: nil,
            suggestion: nil, display: AttentionDisplay(
                kind_label: "判断", title: ask, recommendation: nil, permission_input: nil, answer_summary: answered,
                can_remember: false, one_tap: false, can_edit: false, impact: nil, missing: [],
                explained: nil))
    }

    func testEarlierAnswersToSimilarQuestionsAreShownNewestFirst() {
        let now = base.addingTimeInterval(100_000)
        let open = item("o", 99_000, .decision, "設定ファイルは YAML と TOML のどちらにしますか", ["TOML", "YAML"])
        let ask = "設定ファイルは YAML と TOML のどちらにしますか？"
        let resolved = [
            closed("old", ask, "YAML", 100_000 - AttentionMerge.earlierSeconds - 1),
            closed("y", ask, "YAML", 90_000),
            closed("t", ask, "TOML", 95_000),
            closed("t2", ask, "TOML", 94_000),
            closed("far", "ログの保存期間は何日にしますか", "7日", 96_000),
            closed("p", ask, "TOML", 99_500, byPolicy: true),
        ]
        let found = AttentionMerge.earlierAnswers(open, resolved: resolved, now: now)
        XCTAssertEqual(found.map(\.answer), ["TOML", "YAML"])
        XCTAssertTrue(found[0].title.hasPrefix("設定ファイルは"))
        XCTAssertEqual(found[0].text, "似た問い（設定ファイルは YAML と TOML のどちらにしますか？）には「TOML」と答えています。")
        XCTAssertTrue(AttentionMerge.earlierAnswers(open, resolved: [], now: now).isEmpty)
    }

    func testPlainLineDropsTheMarkdownMarks() {
        XCTAssertEqual(AttentionMerge.plainLine("## 見出し\n- **太字** と `code`\n```\nlet x\n```", max: 40), "見出し 太字 と code let x")
        XCTAssertEqual(AttentionMerge.plainLine("あいうえお", max: 3), "あいう…")
    }

    func testTheNoteSplitsWhatCanBeSentAndTheReportCountsTheResult() {
        let a = item("a", 1, .decision, "マージする？", ["はい", "いいえ"])
        let b = item("b", 2, .decision, "マージする？", ["いいえ", "はい"])
        let c = item("c", 3, .decision, "マージする？", ["はい", "あとで"])
        let note = AttentionMerge.Note(item: a, reason: "問いがよく似ている", others: [b, c])
        XCTAssertEqual(note.sendable.map(\.id), ["b"])
        XCTAssertEqual(note.refused, [AttentionMerge.Line(title: "マージする？", reason: "選択肢が違う")])
        XCTAssertEqual(note.toggleLabel, "似た 1 件にも同じ答えを送る")
        XCTAssertEqual(note.text, "似た判断待ちがほかに 2 件あります（問いがよく似ている）。同じ答えでよいか、合わせて見てください。")

        var report = AttentionMerge.ForwardReport()
        report.sent = 2
        XCTAssertEqual(report.head, "似た 2 件にも同じ答えを送りました。")
        report.failed = [AttentionMerge.Line(title: "マージする？", reason: "届きません")]
        report.skipped = [AttentionMerge.Line(title: "設定は？", reason: "文章の答えは1件ずつ")]
        XCTAssertEqual(report.head, "似た 3 件のうち 2 件に同じ答えを送りました。1 件は送れず、開いたままです。")
        XCTAssertEqual(report.lines, ["送れなかった：マージする？（届きません）", "送らなかった：設定は？（文章の答えは1件ずつ）"])
    }

    func testTheSampleSendsTheSameAnswerToTheSimilarQuestionWhenTurnedOn() async throws {
        let model = DeckModel(
            client: SampleTransport.client(), isSample: true, retry: RetryPolicy(initial: 0.01, maximum: 0.02))
        await model.refresh()
        XCTAssertEqual(model.mergeGroups.map(\.ids), [["a-photo", "a-photo-again"]])
        let photo = try XCTUnwrap(model.state?.attention.first { $0.id == "a-photo" })
        let note = try XCTUnwrap(model.mergeNote(for: photo))
        XCTAssertEqual(note.sendable.map(\.id), ["a-photo-again"])

        // 前の答え（SQLite）との食い違いを、答える前に見せる。
        await model.loadResolved()
        let earlier = AttentionMerge.earlierAnswers(photo, resolved: model.resolved, now: Date())
        XCTAssertEqual(earlier.map(\.answer), ["SQLite に埋め込む"])

        // 切り替えを入れて「データのフォルダに置く」と答えると、並びの違う似た問いにも同じ案を送る。
        model.setMergeForward("a-photo", on: true)
        let answered = await model.answer(photo, with: choice([0]))
        XCTAssertTrue(answered)
        XCTAssertNil(model.state?.attention.first { $0.id == "a-photo-again" })
        let forwarded = try XCTUnwrap(model.resolved.first { $0.id == "a-photo-again" })
        XCTAssertEqual(forwarded.answer, choice([1]))
        XCTAssertEqual(model.forwardReport?.head, "似た 1 件にも同じ答えを送りました。")
        XCTAssertFalse(model.mergeForwardOn.contains("a-photo"))
        model.dismissForwardReport()
        XCTAssertNil(model.forwardReport)
    }

    func testTheSampleLeavesTheSimilarQuestionOpenWhenTurnedOffOrExcluded() async throws {
        let model = DeckModel(
            client: SampleTransport.client(), isSample: true, retry: RetryPolicy(initial: 0.01, maximum: 0.02))
        await model.refresh()
        model.excludeFromMerge("a-photo-again")
        XCTAssertTrue(model.mergeGroups.isEmpty)
        let photo = try XCTUnwrap(model.state?.attention.first { $0.id == "a-photo" })
        XCTAssertNil(model.mergeNote(for: photo))
        model.setMergeForward("a-photo", on: true)
        _ = await model.answer(photo, with: choice([0]))
        XCTAssertNotNil(model.state?.attention.first { $0.id == "a-photo-again" })
        XCTAssertNil(model.forwardReport)
    }
}
