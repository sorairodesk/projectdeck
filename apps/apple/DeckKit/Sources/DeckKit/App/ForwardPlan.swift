import Foundation

/// 答えが届いたら、似た判断待ちへまとめて送る中身（#711）と、送り終えたときに残す組の記録（#994）の元。
/// 答えたときの顔ぶれで決め、あとから来た似た判断待ちは足さない（Web の `attention_merge::Plan` と同じ）。
struct ForwardPlan {
    /// 同じ答えを送る相手。
    var targets: [AttentionItem] = []
    /// 似ているが、選択肢などが違うので送らないもの。
    var skipped: [AttentionId] = []
    /// 似ているが、利用者が組から外したもの。外さなければこの組に入っていたものだけ。
    var excluded: [AttentionId] = []

    init() {}

    init(item: AttentionItem, note: AttentionMerge.Note?, open: [AttentionItem], excluded ids: Set<AttentionId>) {
        guard let note else { return }
        targets = note.sendable
        skipped = note.others.map(\.id).filter { id in !note.sendable.contains { $0.id == id } }
        let answered = AttentionMerge.Prepared(item)
        excluded = open
            .filter { ids.contains($0.id) && $0.id != item.id }
            .filter { AttentionMerge.similar(answered, AttentionMerge.Prepared($0)) != nil }
            .map(\.id)
    }
}
