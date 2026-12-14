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
            if !model.answerQueue.isEmpty || !model.undeliveredAnswers.isEmpty {
                Section { AnswerQueueNotice() }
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
    }

    @ViewBuilder private var openList: some View {
        ForEach(open, id: \.id) { item in
            Section {
                NavigationLink(value: destination(item)) {
                    summary(item)
                }
                .swipeActions {
                    Button("取り下げ", role: .destructive) {
                        Task { await model.answer(item, with: .dismiss(DismissAnswer(reason: nil))) }
                    }
                }
                if item.kind == .permission, let request = item.permission {
                    PermissionBody(item: item, request: request, compact: true)
                }
                QueuedAnswerLine(item: item)
            }
            .deckRow(Theme.fill(.waiting))
        }
        Section {
        } footer: {
            Text(open.isEmpty ? "判断待ちはありません。" : "左にスワイプすると「取り下げ」。")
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
            Text("このアプリを開いてから閉じたものだけを出します。")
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
        if let work = item.work, let state = model.state {
            parts.append(state.label(work))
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
                Text("この判断待ちは閉じました。").foregroundStyle(Theme.ink2).padding(14)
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
