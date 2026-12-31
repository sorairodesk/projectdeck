import Foundation

/// 似た判断待ちを、合流の候補として見つける（#270・#711。Web の `attention_merge.rs` と同じ決まり）。
///
/// 並列に走るエージェントが、同じことを別々に聞いてくることがある。開いている判断待ち同士を比べ、同じ種類で、
/// 問いの文がよく似ているもの（選択肢が同じなら少し似ているだけでよい）と、似た操作の権限の確認を組にする。
/// 自動では合流せず、画面に候補として並べるだけにする（似ていても別の問いのことがあるため）。
///
/// 利用者が切り替えを入れたときだけ、1件への答えを組のほかへも1件ずつ送る。送れるのは選択肢が同じ問い
/// と、中身が全部同じ権限の確認だけで（`canSendTogether`）、答えは選択肢の文で突き合わせ直す（`forwarded`）。
/// 修正を添えた答え・文章・取り下げ・「以後も許可」は、相手ごとに意味が変わるので送らない。送る前には、直近に
/// 閉じた似た問いの答え（`earlierAnswers`）を見せ、食い違いに気づけるようにする（送るのは止めない）。
///
/// 文の似かたは、記号と空白を除いた文字の2文字ずつの組（日本語でも分かち書きなしで比べられる）の
/// 重なり（Jaccard 係数）で測る。
public enum AttentionMerge {
    /// 問いの文だけで候補にする似かたの下限。
    static let askAlone = 0.7
    /// 選択肢が同じときに候補にする、問いの文の似かたの下限。
    static let askWithOptions = 0.4
    /// 比べる問いの文の長さの上限（文字）。
    static let askChars = 400
    /// 似た質問への答えの食い違いを知らせる判断待ちの ID の頭。
    static let answerConflictPrefix = "answer-conflict:"
    /// 画面に出す前に伏せた所の印の頭（`deck-api` の `REDACTED_HEAD` と同じ）。
    static let redactedHead = "[伏字"
    /// 食い違いを見る、閉じた判断待ちの古さの上限（秒）。
    public static let earlierSeconds: TimeInterval = 24 * 60 * 60
    /// 食い違いの注意に出す、前の答えの数の上限。
    static let earlierMax = 2
    /// 食い違いの注意に出す、似た問いの題の長さの上限（文字）。
    static let earlierTitleChars = 40

    /// 合流の候補1つ（2件以上の判断待ち）。
    public struct Group: Equatable, Sendable {
        /// 古い順。
        public let ids: [AttentionId]
        /// 似ていると見た理由。
        public let reason: String

        /// この組の、`id` 以外の判断待ち。
        public func others(_ id: AttentionId) -> [AttentionId] {
            ids.filter { $0 != id }
        }
    }

    /// 直近に閉じた似た問いへの、利用者の答え1つ。
    public struct EarlierAnswer: Equatable, Sendable {
        /// 似た問いの題（記号を外した1行）。
        public let title: String
        /// そのときの答え。
        public let answer: String

        /// 「似た問い（題）には『答え』と答えています。」
        public var text: String { "似た問い（\(title)）には「\(answer)」と答えています。" }
    }

    /// 前の答えの注意の結び。
    public static let earlierHint = "同じでよければそのまま答え、違う答えにするなら選び直してください。"

    /// 選んだ判断待ちに添える、組のほかの似た判断待ち。
    public struct Note: Equatable, Sendable {
        /// 似ていると見た理由。
        public let reason: String
        /// 組のほかの判断待ち（古い順）。
        public let others: [AttentionItem]
        /// そのうち、同じ答えを送れるもの。
        public let sendable: [AttentionItem]
        /// 同じ答えを送らないものと、その理由。
        public let refused: [Line]

        /// `origin` は判断待ちの出所（`DeckState.origin(of:)`）。
        public init(
            item: AttentionItem, reason: String, others: [AttentionItem], origin: (AttentionItem) -> String? = { _ in nil }
        ) {
            self.reason = reason
            self.others = others
            var sendable: [AttentionItem] = []
            var refused: [Line] = []
            for other in others {
                if let why = AttentionMerge.canSendTogether(item, other) {
                    refused.append(
                        Line(title: AttentionMerge.rowTitle(other, origin: origin(other), max: 40), reason: why))
                } else {
                    sendable.append(other)
                }
            }
            self.sendable = sendable
            self.refused = refused
        }

        /// 「似た判断待ちがほかに N 件あります（理由）。…」
        public var text: String {
            "似た判断待ちがほかに \(others.count) 件あります（\(reason)）。同じ答えでよいか、合わせて見てください。"
        }

        /// 切り替えの文。送れるものがなければ `nil`。
        public var toggleLabel: String? {
            sendable.isEmpty ? nil : "似た \(sendable.count) 件にも同じ答えを送る"
        }
    }

    /// 問いの題と理由の1行。
    public struct Line: Equatable, Sendable {
        public let title: String
        public let reason: String
        public init(title: String, reason: String) {
            self.title = title
            self.reason = reason
        }
    }

    /// まとめて送った結果。
    public struct ForwardReport: Equatable, Sendable {
        /// 届いた数。
        public var sent = 0
        /// 送ったが届かなかったもの。開いたまま残る。
        public var failed: [Line] = []
        /// 答えの種類などのために送らなかったもの。
        public var skipped: [Line] = []

        public init() {}

        /// 知らせの1行目。
        public var head: String {
            let total = sent + failed.count
            if failed.isEmpty {
                return "似た \(total) 件にも同じ答えを送りました。"
            }
            return "似た \(total) 件のうち \(sent) 件に同じ答えを送りました。\(failed.count) 件は送れず、開いたままです。"
        }

        /// 送れなかった・送らなかったものの行。
        public var lines: [String] {
            failed.map { "送れなかった：\($0.title)（\($0.reason)）" }
                + skipped.map { "送らなかった：\($0.title)（\($0.reason)）" }
        }
    }

    /// 開いている判断待ちから、合流の候補を作る。似ている組をつないだまとまりごとに1つ。
    /// 古い判断待ちを含むまとまりが先。
    public static func groups(_ items: [AttentionItem]) -> [Group] {
        let sorted = items.sorted {
            $0.created_at != $1.created_at ? $0.created_at < $1.created_at : $0.id < $1.id
        }
        let prepared = sorted.map(Prepared.init)
        var parent = Array(prepared.indices)
        var reasons = [String?](repeating: nil, count: prepared.count)
        for i in prepared.indices {
            for j in prepared.indices where j > i {
                guard prepared[i].id != prepared[j].id, let reason = similar(prepared[i], prepared[j]) else {
                    continue
                }
                let (a, b) = (find(&parent, i), find(&parent, j))
                if a != b {
                    let (root, child) = (min(a, b), max(a, b))
                    parent[child] = root
                    reasons[root] = reasons[root] ?? reasons[child] ?? reason
                }
            }
        }
        var found: [(root: Int, ids: [AttentionId], reason: String)] = []
        for (i, item) in prepared.enumerated() {
            let root = find(&parent, i)
            if let index = found.firstIndex(where: { $0.root == root }) {
                found[index].ids.append(item.id)
            } else {
                found.append((root, [item.id], reasons[root] ?? ""))
            }
        }
        return found.filter { $0.ids.count >= 2 }.map { Group(ids: $0.ids, reason: $0.reason) }
    }

    /// `id` を含む候補。
    public static func group(of id: AttentionId, in groups: [Group]) -> Group? {
        groups.first { $0.ids.contains(id) }
    }

    /// `from` への答えを、`to` にも同じ答えとして送れるか。送れないときは、その理由。
    /// 送れるのは、同じ種類で、選択肢が同じ（並びは問わない）問いと、ツール・止められたパス・入力・
    /// 問いの文・危なさの段階が全部同じで、省いた所も伏せた所もない権限の確認だけ。1件を見て許可した中身と
    /// 違うものへ、見ないままの許可を送らない（#1894）。版を確かめる確認（#90）は、いつも1件ずつ答える。
    public static func canSendTogether(_ from: AttentionItem, _ to: AttentionItem) -> String? {
        if from.kind != to.kind {
            return "種類が違う"
        }
        if Presentation.isHeldPermission(from.id) || Presentation.isHeldPermission(to.id) {
            return "1件ずつ答える確認"
        }
        let (a, b) = (Prepared(from), Prepared(to))
        if from.kind == .permission {
            if a.operation == nil || a.operation != b.operation {
                return "ツールか対象が違う"
            }
            if from.permission?.approval != nil || to.permission?.approval != nil {
                return "1件ずつ答える確認"
            }
            if from.permission?.truncation != nil || to.permission?.truncation != nil {
                return "全文が見えていない"
            }
            let input = { (item: AttentionItem) in
                (item.permission?.input_preview ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            }
            if bytes(input(from)) != bytes(input(to)) {
                return "入力が違う"
            }
            // 見えるのは伏せた後の文なので、伏せた所だけが違う操作が、同じに見える（#90）。
            if contains(bytes(input(from)), bytes(redactedHead)) {
                return "伏せた所がある"
            }
            if bytes(from.ask) != bytes(to.ask) {
                return "問いの文が違う"
            }
            if from.risk != to.risk {
                return "危なさの段階が違う"
            }
            return nil
        }
        let fromOptions = from.options ?? []
        if fromOptions.isEmpty {
            return "選択肢のない問い"
        }
        if a.options.count != fromOptions.count || a.options != b.options
            || b.options.count != (to.options ?? []).count
            || (from.multi_select ?? false) != (to.multi_select ?? false)
        {
            return "選択肢が違う"
        }
        return nil
    }

    /// `from` に送った `answer` を、`to` に送る答えに直す。選んだ案は選択肢の文で `to` の添字に直す。
    /// 送れないときは、その理由。
    public static func forwarded(
        from: AttentionItem, answer: AttentionAnswer, to: AttentionItem
    ) -> Result<AttentionAnswer, Refusal> {
        if let reason = canSendTogether(from, to) {
            return .failure(Refusal(reason))
        }
        switch answer {
        case .choice(let choice):
            if choice.edits != nil {
                return .failure(Refusal("修正を添えた答えは1件ずつ"))
            }
            let fromOptions = from.options ?? []
            let toOptions = (to.options ?? []).map(normalize)
            var indexes: [UInt32] = []
            for index in choice.indexes {
                guard Int(index) < fromOptions.count,
                    let found = toOptions.firstIndex(of: normalize(fromOptions[Int(index)]))
                else {
                    return .failure(Refusal("選択肢が違う"))
                }
                indexes.append(UInt32(found))
            }
            return .success(.choice(ChoiceAnswer(indexes: indexes, edits: nil, reason: nil)))
        case .allow(let allow):
            if allow.edited_input != nil {
                return .failure(Refusal("入力を直した許可は1件ずつ"))
            }
            if allow.remember {
                return .failure(Refusal("「以後も許可」は1件ずつ"))
            }
            return .success(.allow(AllowAnswer(remember: false, edited_input: nil, edited_risk: nil)))
        case .deny(let deny):
            return .success(.deny(deny))
        case .text:
            return .failure(Refusal("文章の答えは1件ずつ"))
        case .dismiss:
            return .failure(Refusal("取り下げは1件ずつ"))
        }
    }

    /// 送らない理由。
    public struct Refusal: Error, Equatable, Sendable {
        public let reason: String
        public init(_ reason: String) { self.reason = reason }
    }

    /// `item` と同じ決まりで似ていて、直近24時間に利用者が答えて閉じた判断待ちの答え。新しい順で、同じ答えは
    /// 1つにまとめ、2件まで。Deck が設定で答えたものは入れない。
    public static func earlierAnswers(
        _ item: AttentionItem, resolved: [AttentionItem], now: Date
    ) -> [EarlierAnswer] {
        let open = Prepared(item)
        let closed = resolved
            .filter { $0.id != item.id && $0.status == .answered && $0.by_policy != true }
            .filter { closed in
                guard let at = closed.resolved_at else { return false }
                let age = now.timeIntervalSince(at)
                return age >= 0 && age <= earlierSeconds
            }
            .filter { similar(open, Prepared($0)) != nil }
            .sorted { ($0.resolved_at ?? .distantPast) > ($1.resolved_at ?? .distantPast) }
        var found: [EarlierAnswer] = []
        for earlier in closed {
            let answer = answerText(earlier)
            guard !answer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                !found.contains(where: { $0.answer == answer })
            else { continue }
            found.append(EarlierAnswer(title: plainLine(title(earlier), max: earlierTitleChars), answer: answer))
            if found.count == earlierMax {
                break
            }
        }
        return found
    }

    /// 一覧や知らせに出す判断待ちの題。サービスが付けた題があればそれを使う。
    public static func title(_ item: AttentionItem) -> String {
        Presentation.attentionTitle(item)
    }

    /// 組の行に出す題。同じ文の操作でも、作業が違えば触る場所が違うので、出所を添える。
    public static func rowTitle(_ item: AttentionItem, origin: String?, max: Int) -> String {
        let text = plainLine(title(item), max: max)
        return origin.map { "\(text)・\($0)" } ?? text
    }

    /// 閉じた判断待ちの答えの要約。サービスが付けた要約があればそれを使う。
    static func answerText(_ item: AttentionItem) -> String {
        if let summary = item.display?.answer_summary {
            return summary
        }
        return item.answer == nil ? "" : Presentation.answerSummary(item)
    }

    /// Markdown の問いを、記号（``` や `、見出し・引用・箇条書きの印、強調の * など）を外した1行の文にする。
    /// `max` 文字を超えたら切って「…」を付ける。
    public static func plainLine(_ markdown: String, max: Int) -> String {
        var parts: [String] = []
        for raw in markdown.split(whereSeparator: \.isNewline) {
            var line = raw.trimmingCharacters(in: .whitespaces)
            if line.hasPrefix("```") {
                continue
            }
            while let first = line.first, first == "#" || first == ">" {
                line = String(line.dropFirst()).trimmingCharacters(in: .whitespaces)
            }
            for marker in ["- ", "* ", "+ "] where line.hasPrefix(marker) {
                line = String(line.dropFirst(marker.count))
            }
            parts.append(line)
        }
        var text = parts.joined(separator: " ")
        for mark in ["**", "__", "~~", "`"] {
            text = text.replacingOccurrences(of: mark, with: "")
        }
        let joined = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return joined.count > max ? String(joined.prefix(max)) + "…" : joined
    }

    /// 操作の中身を比べるための形。`String` の `==` は、見た目が同じで中の符号が違う文字も「同じ」にする。
    static func bytes(_ text: String) -> [UInt8] { Array(text.utf8) }

    /// `text` の中に `mark` があるか。文字の単位で探すと、前の文字とくっつく文字のあとの印を見落とす。
    static func contains(_ text: [UInt8], _ mark: [UInt8]) -> Bool {
        text.indices.contains { text[$0...].starts(with: mark) }
    }

    /// 比べるために整えた判断待ち。
    struct Prepared {
        let id: AttentionId
        let kind: AttentionKind
        let grams: Set<String>
        let options: Set<String>
        /// 権限の確認の、ツールと対象（止められたパス、なければ入力）。
        let operation: [[UInt8]]?

        init(_ item: AttentionItem) {
            id = item.id
            kind = item.kind
            grams = AttentionMerge.grams(AttentionMerge.normalize(item.ask))
            options = Set((item.options ?? []).map(AttentionMerge.normalize).filter { !$0.isEmpty })
            operation = item.permission.map { permission in
                [
                    AttentionMerge.bytes(permission.tool_name),
                    AttentionMerge.bytes(
                        permission.blocked_path
                            ?? permission.input_preview.trimmingCharacters(in: .whitespacesAndNewlines)),
                ]
            }
        }
    }

    /// 2件が似ているか。似ていれば、その理由。
    static func similar(_ a: Prepared, _ b: Prepared) -> String? {
        if a.kind != b.kind {
            return nil
        }
        // 食い違いの判断待ち（#270）は1件ずつ別のことを聞いているので、文が似ていても組にしない。
        if a.id.hasPrefix(answerConflictPrefix) || b.id.hasPrefix(answerConflictPrefix) {
            return nil
        }
        // 保留の確認（#841）は、許可すると別の時に別の会話で動くので、1件ずつ答える。
        if Presentation.isHeldPermission(a.id) || Presentation.isHeldPermission(b.id) {
            return nil
        }
        if a.kind == .permission {
            return a.operation != nil && a.operation == b.operation ? "似た操作の権限の確認" : nil
        }
        let ask = jaccard(a.grams, b.grams)
        let sameOptions = a.options.count >= 2 && a.options == b.options
        if sameOptions && ask >= askWithOptions {
            return "問いが似ていて、選択肢が同じ"
        }
        return ask >= askAlone ? "問いがよく似ている" : nil
    }

    private static func find(_ parent: inout [Int], _ start: Int) -> Int {
        var i = start
        while parent[i] != i {
            parent[i] = parent[parent[i]]
            i = parent[i]
        }
        return i
    }

    /// Markdown の記法・記号・空白を除き、英字を小文字にする。
    static func normalize(_ text: String) -> String {
        let plain = plainLine(text, max: askChars)
        var out = String.UnicodeScalarView()
        for scalar in plain.unicodeScalars
        where scalar.properties.isAlphabetic || scalar.properties.numericType != nil {
            out.append(contentsOf: String(scalar).lowercased().unicodeScalars)
        }
        return String(out)
    }

    /// 2文字ずつの組。1文字だけなら、その1文字と空白の組。
    static func grams(_ text: String) -> Set<String> {
        let chars = Array(text)
        switch chars.count {
        case 0: return []
        case 1: return [String(chars[0]) + " "]
        default: return Set((0..<chars.count - 1).map { String(chars[$0]) + String(chars[$0 + 1]) })
        }
    }

    static func jaccard(_ a: Set<String>, _ b: Set<String>) -> Double {
        if a.isEmpty || b.isEmpty {
            return 0
        }
        let shared = a.intersection(b).count
        return Double(shared) / Double(a.count + b.count - shared)
    }
}

extension DeckState {
    /// 判断待ちの出所（「在庫帳 #31」）。分からなければ `nil`。
    ///
    /// セッションの権限の確認は作業を持たないので、セッションの紐づけ先から、作業・Track・企画の順に探す
    /// （Web の `attention_merge::origin` と同じ）。Issue のない Track は題を出す。
    public func origin(of item: AttentionItem) -> String? {
        if let work = item.work {
            return label(work)
        }
        let targets = bindings.filter { $0.session == item.session }.map(\.target)
        for case .work(let work) in targets {
            return label(work)
        }
        for case .track(let id) in targets {
            guard let found = track(id) else { continue }
            let name = project(found.project)?.name ?? found.project
            for link in found.links ?? [] {
                if case .issue(let issue) = link.item {
                    return "\(name) #\(issue.number)"
                }
            }
            return "\(name)「\(AttentionMerge.plainLine(found.title, max: AttentionMerge.earlierTitleChars))」"
        }
        for case .project(let id) in targets {
            return project(id)?.name ?? id
        }
        return nil
    }
}
