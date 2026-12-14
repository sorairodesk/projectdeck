import DeckKit
import SwiftUI

/// 判断待ちの戻しやすさの札（#268）。書かれていなければ出さない。
struct ReversalBadge: View {
    let plan: ReversalPlan?
    @Environment(\.deckNow) var now

    var body: some View {
        if let badge = ReversalPresentation.badge(plan, now: now) {
            Text(badge.text)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(color(badge.tone))
                .padding(.horizontal, DesignSpace.s3)
                .padding(.vertical, DesignSpace.s1)
                .background(fill(badge.tone), in: RoundedRectangle(cornerRadius: DesignRadius.chip))
                .overlay(RoundedRectangle(cornerRadius: DesignRadius.chip).strokeBorder(color(badge.tone).opacity(0.6)))
        }
    }

    private func color(_ tone: ReversalPresentation.Tone) -> Color {
        switch tone {
        case .plain: return Theme.ink2
        case .caution: return Theme.amber
        case .danger: return Theme.red
        }
    }

    private func fill(_ tone: ReversalPresentation.Tone) -> Color {
        switch tone {
        case .plain: return Theme.sunken
        case .caution: return Theme.amberFill
        case .danger: return Theme.redFill
        }
    }
}

/// 札と、いつまで戻せるか・戻し方。判断待ちのカードと詳細に出す。
struct ReversalSummary: View {
    let plan: ReversalPlan?
    @Environment(\.deckNow) var now

    var body: some View {
        if plan != nil {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    ReversalBadge(plan: plan)
                    if let deadline = ReversalPresentation.deadlineLine(plan, now: now) {
                        Text(deadline).font(.caption).foregroundStyle(Theme.ink2)
                    }
                }
                if let how = ReversalPresentation.howLine(plan) {
                    Text(how).font(.caption).foregroundStyle(Theme.ink2).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }
}

/// 戻せない判断に答えるときの、もう一度の確かめ。`pending` に答えが入ると出し、決めたら送る。
struct IrreversibleConfirm: ViewModifier {
    let item: AttentionItem
    @Binding var pending: AttentionAnswer?
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now

    func body(content: Content) -> some View {
        content.alert(
            ReversalPresentation.confirmTitle,
            isPresented: Binding(get: { pending != nil }, set: { if !$0 { pending = nil } }),
            presenting: pending
        ) { answer in
            Button(ReversalPresentation.confirmButton, role: .destructive) {
                pending = nil
                Task { await model.answer(item, with: answer) }
            }
            Button("やめる", role: .cancel) { pending = nil }
        } message: { answer in
            Text(ReversalPresentation.confirmMessage(item, answer: answer, now: now))
        }
    }
}

extension View {
    func irreversibleConfirm(_ item: AttentionItem, pending: Binding<AttentionAnswer?>) -> some View {
        modifier(IrreversibleConfirm(item: item, pending: pending))
    }
}
