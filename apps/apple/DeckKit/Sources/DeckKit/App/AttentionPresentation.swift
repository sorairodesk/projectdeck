import Foundation

/// 権限の確認で、許可するかを決めるために読む内容。
public struct PermissionPreview: Sendable, Equatable {
    public let toolName: String
    public let text: String
    /// 内容を全部表示できているか。できていないときは、許可のボタンを出さない。
    public let isComplete: Bool
    public let blockedPath: String?

    /// `display` はサービスが作った画面の文。入力が省かれていなければ、サービスが読む形にした入力（改行した
    /// 本文など。Web と CLI と同じ）を出す。省かれているときは使わず、受け取った入力のまま出して許可させない。
    public init(_ request: PermissionRequest, display: AttentionDisplay? = nil) {
        toolName = request.tool_name
        isComplete = request.truncation == nil
        blockedPath = request.blocked_path
        let shown = isComplete ? display?.permission_input : nil
        text = shown ?? Self.readable(request.input_preview)
    }

    /// 取り直した全文が、この確認で省かれた入力と同じものなら、表示する文字を返す。
    ///
    /// 全文は `block_id` のブロックから別に取るので、確認を求められた入力の先頭と全体の大きさが
    /// 合わないときは使わない（表示と違う内容を許可しないため）。
    public static func verifiedFullText(_ full: String, for request: PermissionRequest) -> String? {
        guard let truncation = request.truncation, full.hasPrefix(request.input_preview),
            full.utf8.count == Int(truncation.total_bytes)
        else { return nil }
        return readable(full)
    }

    /// ツールの入力（JSON）が1欄だけなら、その値を読む。ほかは受け取ったまま出す（欄を隠さないため）。
    public static func readable(_ input: String) -> String {
        guard let data = input.data(using: .utf8),
            let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
            object.count == 1,
            let value = object.values.first as? String
        else { return input }
        return value
    }
}

extension Presentation {
    public static func attentionKindLabel(_ kind: AttentionKind) -> String {
        switch kind {
        case .permission: return "権限の確認"
        case .decision: return "決めてほしいこと"
        case .question: return "質問"
        case .reviewRequest: return "レビューの依頼"
        case .blocked: return "止まっている"
        }
    }

    public static func attentionSymbol(_ kind: AttentionKind) -> String {
        switch kind {
        case .permission: return "lock"
        case .decision, .question: return "questionmark.circle"
        case .reviewRequest: return "arrow.triangle.pull"
        case .blocked: return "exclamationmark.triangle"
        }
    }

    /// 答えのないまま期限が来た権限の確認を保留にしたものか（#841、`deck-api` の `is_held_permission` と同じ）。
    /// 許可できるのは1回だけで、何をするかは `ask` が述べる。
    public static func isHeldPermission(_ id: AttentionId) -> Bool { id.hasPrefix("held-permission:") }

    /// 判断待ちの題。サービスが付けた題があれば、それを使う。bot の書き込みの承認では、道具の名前ではなく、
    /// どこへ何を書くかの問いになる（Web と同じ、#906）。
    public static func attentionTitle(_ item: AttentionItem) -> String {
        if let title = item.display?.title { return title }
        if item.kind == .permission, !isHeldPermission(item.id), let permission = item.permission {
            return "\(permission.tool_name) の実行を許可しますか"
        }
        return item.ask
    }

    /// 一覧に出す推奨の1行。
    public static func recommendation(_ item: AttentionItem) -> String? {
        guard let options = item.options, let index = item.recommended, Int(index) < options.count
        else { return nil }
        let others = options.count - 1
        return "推奨：\(options[Int(index)])" + (others > 0 ? "（ほか\(others)案）" : "")
    }

    /// 「回答済み」に出す答えの1行。サービスの要約があれば、それを使う（期限切れや自動の答えと、版を確かめる確認の
    /// 答えが届いたかも言う。Web と同じ、#2176）。
    public static func answerSummary(_ item: AttentionItem) -> String {
        if let summary = item.display?.answer_summary { return summary }
        guard let answer = item.answer else { return item.status == .dismissed ? "取り下げ" : "回答済み" }
        let label = answerLabel(answer, options: item.options)
        // 要約が来るまで、届いたと取り違えないようにする。
        return item.permission?.approval == nil ? label : "\(label)（届いたかは確かめています）"
    }

    /// 答えの短い言い方（「データのフォルダに置く」「許可」「拒否：理由」など）。
    public static func answerLabel(_ answer: AttentionAnswer, options: [String]?) -> String {
        switch answer {
        case .choice(let choice):
            let options = options ?? []
            return choice.indexes.compactMap { Int($0) < options.count ? options[Int($0)] : nil }
                .joined(separator: "、")
        case .text(let text): return text.text
        case .allow(let allow): return allow.remember ? "許可（以後も）" : "許可"
        case .deny(let deny): return deny.message.isEmpty ? "拒否" : "拒否：\(deny.message)"
        case .dismiss: return "取り下げ"
        }
    }
}
