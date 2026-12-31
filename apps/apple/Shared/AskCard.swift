import DeckKit
import SwiftUI

/// 判断待ち1件に答える部品。
struct AskCard: View {
    let item: AttentionItem
    @Environment(DeckModel.self) var model

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(Presentation.attentionKindLabel(item.kind), systemImage: Presentation.attentionSymbol(item.kind))
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(Theme.amber)
            MarkdownBody(content: item.ask)
            ReversalSummary(plan: item.reversal)
            // 直近に答えた似た問いがあれば、食い違いに気づけるよう答える前に見せる（#711）。
            EarlierAnswersNote(item: item)
            if item.kind == .permission, let request = item.permission {
                PermissionBody(item: item, request: request)
                    .id(ApprovalRefusal.viewVersion(request))
            } else {
                QuestionBody(item: item)
            }
            // 似た判断待ちがほかにあれば添え、同じ答えを送る切り替えを出す（#711）。
            MergeNoteView(item: item)
            // つながらなくても答えられる。送れなかった答えは未送信として待ち、つながったら送る（#219②）。
            QueuedAnswerLine(item: item)
        }
        .plateStyle(.waiting)
        // 前の答えの注意（#711）のために、閉じた判断待ちを読む。1分以内に読んでいれば読まない。
        .task(id: item.id) { await model.loadResolved() }
    }
}

/// 権限の確認。内容を全部表示できるときだけ、許可できる。
struct PermissionBody: View {
    let item: AttentionItem
    let request: PermissionRequest
    /// 一覧では「以後も許可」を出さない。
    var compact = false
    @Environment(DeckModel.self) var model
    @State var fullText: String?
    @State var remember = false
    @State var denying = false
    @State var reason = ""
    /// 戻せない判断で、確かめを待っている答え（#268）。
    @State var pending: AttentionAnswer?
    @Environment(\.deckNow) var now
    /// 内容の1行の高さ。文字の大きさの設定に合わせて伸びる。
    @ScaledMetric(relativeTo: .caption) var lineHeight: CGFloat = 17

    private var preview: PermissionPreview { PermissionPreview(request, display: item.display) }

    private var buttons: PermissionButtons { PermissionButtons(request) }

    private var canAllow: Bool { preview.isComplete || fullText != nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            // 内容が画面の外へはみ出さないように、決まった高さまでの枠の中をスクロールして読む。
            ScrollView { command }
                .frame(height: min(CGFloat(estimatedLines) * lineHeight + 16, 180))
                .background(Theme.sunken, in: RoundedRectangle(cornerRadius: 8))
            if CGFloat(estimatedLines) * lineHeight + 16 > 180 {
                Text("枠の中をスクロールして、全部読んでください。").font(.caption).foregroundStyle(Theme.ink2)
            }
            if let path = preview.blockedPath {
                Text("作業フォルダの外：\(path)").font(.caption).foregroundStyle(Theme.ink2)
            }
            if let note = buttons.note {
                Text(note).font(.caption).foregroundStyle(Theme.red)
            }
            if !canAllow {
                Text(buttons.allow ? "内容の一部が省かれています。全体を表示できるまで許可できません。" : "内容の一部が省かれています。")
                    .font(.caption)
                    .foregroundStyle(Theme.red)
            }
            if !compact, buttons.extras, !Presentation.isHeldPermission(item.id) {
                Toggle("このセッションでは以後も許可", isOn: $remember).font(.subheadline).tint(Theme.select)
            }
            HStack(spacing: 8) {
                if let deny = buttons.deny {
                    Button("\(deny)…") { denying = true }
                        .buttonStyle(DeckButtonStyle(kind: .danger))
                }
                if buttons.allow, canAllow {
                    Button("許可") { reply(.allow(AllowAnswer(remember: remember, edited_input: nil, edited_risk: nil))) }
                        .buttonStyle(DeckButtonStyle(kind: .primary))
                        // 「拒否」だけだった所へ出たばかりの間は、押し間違えないよう押せない（#2176）。
                        .disabled(model.lateAllows.contains(item.id))
                }
            }
            // 拒否の確かめと同じ view に重ねないよう、ボタンの列に付ける。
            .irreversibleConfirm(item, pending: $pending)
        }
        // 届かなくて取れなかったときは、つながり直したら取り直す。
        .task(id: model.isOnline) {
            guard model.isOnline, !preview.isComplete, fullText == nil else { return }
            fullText = await model.fullInput(of: item)
        }
        .alert(buttons.deny == PermissionButtons.denyAndStop ? "拒否して、作業を止める" : "拒否する", isPresented: $denying) {
            if buttons.extras {
                TextField("Agent に伝える理由（任意）", text: $reason)
            }
            Button(buttons.deny ?? "拒否", role: .destructive) { reply(.deny(DenyAnswer(message: reason))) }
            Button("やめる", role: .cancel) {}
        }
    }

    private var shownText: String { fullText ?? preview.text }

    /// 折り返しを含めた行数の見積もり。多めに数え、足りないときも枠の中でスクロールできる。
    private var estimatedLines: Int {
        shownText.split(separator: "\n", omittingEmptySubsequences: false)
            .reduce(0) { $0 + 1 + $1.count / 32 }
    }

    private var command: some View {
        Text(shownText)
            .codeFont(.caption)
            .textSelection(.enabled)
            .padding(8)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func reply(_ answer: AttentionAnswer) {
        if ReversalPresentation.needsSecondConfirm(item, answer: answer, now: now) {
            pending = answer
        } else {
            Task { await model.answer(item, with: answer) }
        }
    }
}

/// 選択肢と推奨、自由回答。
struct QuestionBody: View {
    let item: AttentionItem
    @Environment(DeckModel.self) var model
    @State var selected: Set<UInt32>
    @State var writing = false
    @State var text = ""
    /// 戻せない判断で、確かめを待っている答え（#268）。
    @State var pending: AttentionAnswer?
    @Environment(\.deckNow) var now

    init(item: AttentionItem) {
        self.item = item
        _selected = State(initialValue: Set(item.recommended.map { [$0] } ?? []))
    }

    private var options: [String] { item.options ?? [] }

    /// 戻し方がなく、選んで進められない（#668）。選択肢は押せない形で出し、文章で答えるのは残す。
    private var blocked: Bool { !options.isEmpty && model.choicesBlocked(item) }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if blocked {
                RollbackNotice(item: item)
            }
            ForEach(Array(options.enumerated()), id: \.offset) { index, option in
                optionRow(UInt32(index), option)
                    .disabled(blocked)
            }
            if writing {
                MarkdownInput(text: $text, placeholder: "答えを入力")
                Button("この文章で回答") { reply(.text(TextAnswer(text: text))) }
                    .buttonStyle(DeckButtonStyle(kind: .primary))
                    .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            HStack(spacing: 8) {
                Button(writing ? "文章をやめる" : "文章で答える") { writing.toggle() }
                    .buttonStyle(DeckButtonStyle())
                if !options.isEmpty && !writing {
                    Button("この案で回答") { reply(.choice(ChoiceAnswer(indexes: selected.sorted(), edits: nil, reason: nil))) }
                        .buttonStyle(DeckButtonStyle(kind: .primary))
                        .disabled(selected.isEmpty || blocked)
                }
            }
        }
        .irreversibleConfirm(item, pending: $pending)
    }

    private func optionRow(_ index: UInt32, _ option: String) -> some View {
        // 選べないときは、推奨の印は残し、選んだ形にはしない。
        let isSelected = !blocked && selected.contains(index)
        return Button {
            if item.multi_select == true {
                selected.formSymmetricDifference([index])
            } else {
                selected = [index]
            }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: isSelected ? "largecircle.fill.circle" : "circle")
                Text(option).fontWeight(.semibold).multilineTextAlignment(.leading)
                if item.recommended == index {
                    TagView(text: "推奨")
                }
                Spacer()
            }
            .contentShape(Rectangle())
            .padding(10)
            .overlay(
                RoundedRectangle(cornerRadius: 8)
                    .stroke(
                        isSelected ? Theme.link : Theme.strongLine,
                        lineWidth: isSelected ? 1.5 : 1))
            .opacity(blocked ? 0.5 : 1)
        }
        .buttonStyle(.plain)
    }

    private func reply(_ answer: AttentionAnswer) {
        if ReversalPresentation.needsSecondConfirm(item, answer: answer, now: now) {
            pending = answer
        } else {
            Task { await model.answer(item, with: answer) }
        }
    }
}
