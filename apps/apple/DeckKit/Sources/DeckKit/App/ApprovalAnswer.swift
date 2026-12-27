import Foundation

/// 版を確かめて答える権限の確認（#90）への答え方。deck-api の `approval_offer.rs` と、Web の
/// `answer::permission_buttons` と同じ決め方にする。
///
/// 今のサービスは版（`PermissionRequest.approval`）を出さない。版のない確認の答え方は、今までと変わらない。
extension ApprovalOffer {
    /// この答えを選べるか。
    public func offers(_ choice: ApprovalChoice) -> Bool {
        choices.contains(choice.rawValue)
    }

    /// 断るときの答え。`deny` があれば、`cancel` は出さない。
    public var refusal: ApprovalChoice? {
        [ApprovalChoice.deny, .cancel].first { offers($0) }
    }
}

/// 選べない答えなので、送らずに断った。
public struct ApprovalNotOffered: Error, Equatable, Sendable {
    public let reason = "この確認では選べない答え"
    public init() {}
}

extension AttentionItem {
    /// 版を確かめる確認の答えが、エージェントに渡ったと分かるまでの段階（#2176）。答えた応答は「渡している途中」で返り、
    /// 渡り終わったことは、判断待ちの出来事では届かない。
    enum Handover: Int, Comparable {
        /// 答えたことだけ分かる（ほかの画面で答えて、閉じた出来事だけが届いた）。
        case unheard
        case going
        /// 渡した、渡していない、分からないのどれかに決まった。版のない判断待ちは、いつもこれ。
        case settled

        static func < (a: Handover, b: Handover) -> Bool { a.rawValue < b.rawValue }
    }

    var handover: Handover {
        guard let approval = permission?.approval else { return .settled }
        // 渡さずに閉じた確認には、段階がない。サービスの要約が付いていれば、それで決まり。
        guard let delivery = approval.delivery else { return display?.answer_summary == nil ? .unheard : .settled }
        return delivery.state == "pending" ? .going : .settled
    }

    /// 「拒否」で送られる答え。権限の確認でないか、断れなければ `nil`。版のない確認は、いつも `deny`。
    public var refusal: ApprovalChoice? {
        guard kind == .permission, let permission else { return nil }
        guard let offer = permission.approval else { return .deny }
        return offer.refusal
    }

    /// 許可のボタンを出すか。権限の確認でなければ `false`。
    var offersAllow: Bool { permission.map { PermissionButtons($0).allow } ?? false }

    /// 取り下げられるか。版を確かめる確認は、許可か拒否でだけ答える。
    public var canDismiss: Bool { permission?.approval == nil }

    /// `answer` に添える、見ていた版と選んだ答え。版を確かめる確認でなければ `nil`。選べない答えなら投げる。
    public func approvalRef(for answer: AttentionAnswer) throws -> ApprovalRef? {
        guard let offer = permission?.approval else { return nil }
        let picked: ApprovalChoice?
        switch answer {
        // 「以後も許可」と、入力を直した許可は、受け付けない。
        case .allow(let allow) where !allow.remember && allow.edited_input == nil:
            picked = offer.offers(.allowOnce) ? .allowOnce : nil
        case .deny:
            picked = offer.refusal
        default:
            picked = nil
        }
        guard let picked else { throw ApprovalNotOffered() }
        return ApprovalRef(generation: offer.generation, fingerprint: offer.fingerprint, choice: picked)
    }
}

/// 権限の確認に出すボタン。
public struct PermissionButtons: Equatable, Sendable {
    /// 「許可」を出すか。
    public let allow: Bool
    /// 断るボタンの文。断れなければ `nil`。
    public let deny: String?
    /// 断る理由の欄と「以後も許可」を出すか。版を確かめる確認では、どちらもエージェントに渡らないので出さない。
    public let extras: Bool

    /// 断ると作業も止まるときの文。
    public static let denyAndStop = "拒否して作業を止める"

    public init(_ request: PermissionRequest) {
        guard let offer = request.approval else {
            allow = true
            deny = "拒否"
            extras = true
            return
        }
        allow = offer.offers(.allowOnce)
        deny = offer.refusal.map { $0 == .cancel ? Self.denyAndStop : "拒否" }
        extras = false
    }

    /// 許可のボタンを出さないわけ。出しているなら `nil`。
    public var note: String? {
        if allow { return nil }
        return deny == nil ? Self.emptyText : Self.denyOnlyText
    }

    /// 許可は選べず、断ることだけできるときの文（Web と同じ文）。
    static let denyOnlyText = "この確認は、Deck からは許可できません。断ることだけできます。"

    /// 出せるボタンが1つもない（知らない選択肢だけの、新しいサービス）ときの文。
    static let emptyText = "この確認には、このアプリでは答えられません。アプリを新しくしてください。"
}
