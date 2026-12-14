import Foundation

/// 戻し方のない戻せない判断待ちを、選んで進めさせない（#668）。Web の `answer::refuses_choice` と
/// `answer::needs_rollback`（deck-web の answer.rs）と同じ決め方にする。
///
/// サービスは、戻し方を添えるべきなのに添えていない判断待ちへの選択肢の答えを `rollback_needed` で断る。
/// 画面は答える前からそれと分かる判断待ちの選択肢を押せない形で出し、「取り下げて聞き直す」（取り下げ）
/// だけを出す。見落としても、断りが返れば同じ表示に切り替える。
public enum RollbackGate {
    /// 選んで進められない理由（「。」まで）。
    public static let blockedText = "戻し方がないので、このままでは進められません。"
    /// 取り下げたあとどうなるか。
    public static let dismissNote = "取り下げると、戻し方を付けて聞き直すよう頼んだ側に返します。"
    /// 取り下げのボタン。
    public static let dismissLabel = "取り下げて聞き直す"
    /// 取り下げで送る答え。
    public static let dismissAnswer = AttentionAnswer.dismiss(DismissAnswer(reason: nil))

    /// 戻し方のない戻せない判断か（deck-api の `AttentionItem::lacks_rollback`）。戻しやすさがあれば、
    /// すぐ戻せる以外で戻し方の欄が空のとき。なければ、リスクが戻せないとき。権限の確認は除く。
    public static func lacksRollback(_ item: AttentionItem) -> Bool {
        guard item.kind != .permission else { return false }
        guard let plan = item.reversal else { return item.risk == .irreversible }
        let how = plan.how?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return plan.reversibility != .instant && how.isEmpty
    }

    /// 選択肢で答えてもサービスが断る判断待ちか。Deck 自身が中身を決めて出す承認（bot の書き込みと
    /// マージキューの採用）はサービスと同じく除く。
    public static func refusesChoice(_ item: AttentionItem) -> Bool {
        lacksRollback(item)
            && !item.id.hasPrefix("dot-write:")
            && !item.id.hasPrefix("merge-queue-promote:")
    }

    /// 選んで答えたら、戻し方がないので進められないと断られたか（`rollback_needed`）。
    public static func needsRollback(_ error: Error) -> Bool {
        guard let error = error as? DeckClientError, case .api(let api) = error else { return false }
        return api.hint == .rollbackNeeded
    }
}
