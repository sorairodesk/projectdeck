import DeckKit
import SwiftUI

/// 判断待ちの一覧。
struct AttentionListView: View {
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now
    @State var showsResolved = false
    /// 表示の密度（#238）。詰めるときは補足の項目を畳む。
    @AppStorage(Density.settingsKey) private var densityRaw = Density.standard.rawValue

    private var open: [AttentionItem] {
        (model.state?.attention ?? []).sorted { $0.created_at > $1.created_at }
    }

    var body: some View {
        List {
            Section {
                Picker("表示", selection: $showsResolved) {
                    Text("未回答 \(open.count)").tag(false)
                    Text("回答済み").tag(true)
                }
                .pickerStyle(.segmented)
            }
            .deckRow()
            if !model.answerQueue.isEmpty || !model.undeliveredAnswers.isEmpty || model.forwardReport != nil {
                Section { AnswerQueueNotice() }
                    .deckRow()
            }
            if !showsResolved, !model.mergeGroups.isEmpty {
                Section { MergeCandidatesView() }
                    .deckRow()
            }
            if showsResolved {
                resolvedList
            } else {
                openList
            }
        }
        .deckScreen()
        .navigationTitle("判断待ち")
        .refreshable { await model.refresh() }
        .task { await model.loadResolved() }
    }

    @ViewBuilder private var openList: some View {
        ForEach(open, id: \.id) { item in
            Section {
                NavigationLink(value: destination(item)) {
                    summary(item)
                }
                .swipeActions {
                    if item.canDismiss {
                        Button("取り下げ", role: .destructive) {
                            Task { await model.answer(item, with: .dismiss(DismissAnswer(reason: nil))) }
                        }
                    }
                }
                if item.kind == .permission, let request = item.permission {
                    PermissionBody(item: item, request: request, compact: true)
                        .id(ApprovalRefusal.viewVersion(request))
                }
                QueuedAnswerLine(item: item)
            }
            .deckRow(Theme.fill(.waiting))
        }
        Section {
        } footer: {
            if open.isEmpty {
                Text("判断待ちはありません。")
            } else if open.contains(where: \.canDismiss) {
                Text("左にスワイプすると「取り下げ」。")
            }
        }
    }

    @ViewBuilder private var resolvedList: some View {
        Section {
            ForEach(model.resolved, id: \.id) { item in
                VStack(alignment: .leading, spacing: 3) {
                    Text(Presentation.attentionTitle(item)).fontWeight(.semibold)
                    Text(Presentation.answerSummary(item)).font(.caption).foregroundStyle(Theme.ink2)
                }
            }
            .deckRow()
        } footer: {
            Text("閉じた判断待ちを、閉じたのが新しい順に出します。")
        }
    }

    private func destination(_ item: AttentionItem) -> AppRoute {
        if let session = item.session {
            return .session(session)
        }
        return .attention(item.id)
    }

    private func summary(_ item: AttentionItem) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: Presentation.attentionSymbol(item.kind)).foregroundStyle(Theme.amber)
            VStack(alignment: .leading, spacing: 3) {
                Text(Presentation.attentionTitle(item)).fontWeight(.semibold)
                Text(meta(item)).font(.caption).foregroundStyle(Theme.ink2)
                ReversalBadge(plan: item.reversal)
                // 推奨の案は補足。開いた答えの欄ではいつも出す（#238）。
                if Density.stored(densityRaw).showsDetails, let recommendation = Presentation.recommendation(item) {
                    Text(recommendation).font(.caption).foregroundStyle(Theme.ink2)
                }
            }
        }
    }

    private func meta(_ item: AttentionItem) -> String {
        var parts = [Presentation.attentionKindLabel(item.kind)]
        if let origin = model.state?.origin(of: item) {
            parts.append(origin)
        }
        parts.append(Presentation.relative(item.created_at, now: now))
        return parts.joined(separator: "・")
    }
}

/// セッションのない判断待ちを読んで答える。
struct AttentionDetailView: View {
    let attentionID: AttentionId
    @Environment(DeckModel.self) var model

    var body: some View {
        ScrollView {
            if let item = model.state?.attention.first(where: { $0.id == attentionID }) {
                VStack(alignment: .leading, spacing: 12) {
                    AskCard(item: item)
                    if let work = item.work {
                        NavigationLink("関係する Issue を読む", value: AppRoute.work(work))
                    }
                }
                .padding(14)
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    Text("この判断待ちは閉じました。").foregroundStyle(Theme.ink2)
                    ForwardReportNotice()
                }
                .padding(14)
            }
        }
        .deckScreen()
        .inlineTitle("判断待ち")
    }
}

/// 戻し方がなく選んで進められない判断待ち（#668）の、理由と次の一手。取り下げると、戻し方を付けて
/// 聞き直すよう頼んだ側に返る。答える前から分かるときと、選んで断られたときに選択肢の上に出す。
struct RollbackNotice: View {
    let item: AttentionItem
    @Environment(DeckModel.self) var model
    @State private var sending = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(RollbackGate.blockedText).font(.subheadline.weight(.semibold))
            Text(RollbackGate.dismissNote).font(.caption).foregroundStyle(Theme.ink2)
            Button(RollbackGate.dismissLabel) {
                sending = true
                Task {
                    await model.answer(item, with: RollbackGate.dismissAnswer)
                    sending = false
                }
            }
            .buttonStyle(DeckButtonStyle())
            .disabled(sending)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.amberFill, in: RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .contain)
    }
}

/// 似た判断待ちの候補（#711）。別のエージェントが同じことを聞いているかもしれないものを組で並べる。
/// 別の問いなら「この組から外す」で外せる（この端末の、アプリを開いているあいだだけ）。
struct MergeCandidatesView: View {
    @Environment(DeckModel.self) var model

    var body: some View {
        let groups = model.mergeGroups
        if !groups.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Text("似た判断待ち").font(.subheadline.weight(.semibold))
                Text("別のエージェントが同じことを聞いているかもしれません。答えが食い違わないよう、続けて見てください。別の問いなら「この組から外す」で外せます（アプリを開いているあいだ）。")
                    .font(.caption)
                    .foregroundStyle(Theme.ink2)
                ForEach(groups, id: \.ids) { group in
                    VStack(alignment: .leading, spacing: 4) {
                        Text("\(group.ids.count) 件・\(group.reason)").font(.caption).foregroundStyle(Theme.ink2)
                        ForEach(group.ids, id: \.self) { id in
                            member(id)
                        }
                    }
                }
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.amberFill, in: RoundedRectangle(cornerRadius: 8))
            .accessibilityElement(children: .contain)
        }
    }

    @ViewBuilder private func member(_ id: AttentionId) -> some View {
        if let item = model.state?.attention.first(where: { $0.id == id }) {
            let title = AttentionMerge.rowTitle(item, origin: model.state?.origin(of: item), max: 60)
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(title).font(.subheadline).frame(maxWidth: .infinity, alignment: .leading)
                Button("この組から外す") { model.excludeFromMerge(id) }
                    .buttonStyle(DeckButtonStyle())
                    .accessibilityLabel("この組から外す：\(title)")
            }
        }
    }
}

/// 選んだ判断待ちが候補の組に入っていれば、ほかの似た判断待ちを添える（#711）。同じ答えを送れるものがあれば、
/// 「似た N 件にも同じ答えを送る」の切り替えを出す（既定は切）。
struct MergeNoteView: View {
    let item: AttentionItem
    @Environment(DeckModel.self) var model

    var body: some View {
        if let note = model.mergeNote(for: item) {
            VStack(alignment: .leading, spacing: 6) {
                Text(note.text).font(.subheadline)
                ForEach(note.others, id: \.id) { other in
                    Text("・\(AttentionMerge.rowTitle(other, origin: model.state?.origin(of: other), max: 60))")
                        .font(.caption)
                        .foregroundStyle(Theme.ink2)
                }
                if let label = note.toggleLabel {
                    Toggle(label, isOn: forwardBinding).font(.subheadline).tint(Theme.select)
                }
                if !note.refused.isEmpty {
                    Text("同じ答えを送らないもの：").font(.caption).foregroundStyle(Theme.ink2)
                    ForEach(Array(note.refused.enumerated()), id: \.offset) { _, line in
                        Text("・\(line.title)（\(line.reason)）").font(.caption).foregroundStyle(Theme.ink2)
                    }
                }
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.sunken, in: RoundedRectangle(cornerRadius: 8))
            .accessibilityElement(children: .contain)
        }
    }

    private var forwardBinding: Binding<Bool> {
        Binding(
            get: { model.mergeForwardOn.contains(item.id) },
            set: { model.setMergeForward(item.id, on: $0) })
    }
}

/// 直近に閉じた似た問いへの答え（#711）。食い違いに気づけるよう、答える前に見せる（送るのは止めない）。
struct EarlierAnswersNote: View {
    let item: AttentionItem
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now

    var body: some View {
        let found = AttentionMerge.earlierAnswers(item, resolved: model.resolved, now: now)
        if !found.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                ForEach(found, id: \.answer) { earlier in
                    Text(earlier.text).font(.subheadline)
                }
                Text(AttentionMerge.earlierHint).font(.caption).foregroundStyle(Theme.ink2)
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.amberFill, in: RoundedRectangle(cornerRadius: 8))
            .accessibilityElement(children: .contain)
        }
    }
}

/// 似た判断待ちへまとめて送った結果（#711）。「閉じる」で消す。
struct ForwardReportNotice: View {
    @Environment(DeckModel.self) var model

    var body: some View {
        if let report = model.forwardReport {
            VStack(alignment: .leading, spacing: 4) {
                Text(report.head).font(.subheadline.weight(.semibold))
                ForEach(Array(report.lines.enumerated()), id: \.offset) { _, line in
                    Text(line).font(.caption).foregroundStyle(Theme.ink2)
                }
                Button("閉じる") { model.dismissForwardReport() }
                    .buttonStyle(DeckButtonStyle())
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                report.failed.isEmpty ? Theme.sunken : Theme.amberFill, in: RoundedRectangle(cornerRadius: 8)
            )
            .accessibilityElement(children: .contain)
        }
    }
}
