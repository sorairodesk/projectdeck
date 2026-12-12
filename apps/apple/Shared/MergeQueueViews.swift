import DeckKit
import SwiftUI

/// 企画のマージキュー。待っている件の並びを変えたり外したりでき、merge したあとと終わった件も出す。
/// キューに件がなければ出さない。Web の `MergeQueuePanel` と同じ中身。
struct MergeQueueSection: View {
    let projectID: ProjectId
    @Environment(DeckModel.self) var model
    /// 開閉。利用者が触るまでは、処理中の件があれば開く。
    @State private var expanded: Bool?
    @State private var busy = false

    var body: some View {
        let lines = model.state?.queueLines(project: projectID) ?? []
        if !lines.isEmpty {
            let active = MergeQueuePresentation.activeCount(lines)
            DisclosureGroup(isExpanded: Binding(get: { expanded ?? (active > 0) }, set: { expanded = $0 })) {
                VStack(alignment: .leading, spacing: DesignSpace.s4) {
                    ForEach(lines) { line in
                        row(line)
                        if line.id != lines.last?.id {
                            Divider().overlay(Theme.line)
                        }
                    }
                }
                .padding(.top, DesignSpace.s4)
            } label: {
                Text("マージキュー（処理中 \(active) 件）")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.ink)
            }
            .cardStyle()
        }
    }

    private func row(_ line: QueueLine) -> some View {
        VStack(alignment: .leading, spacing: DesignSpace.s3) {
            HStack(alignment: .firstTextBaseline, spacing: DesignSpace.s4) {
                if let url = URL(string: line.url) {
                    Link(line.title, destination: url).font(.subheadline)
                } else {
                    Text(line.title).font(.subheadline)
                }
                Spacer(minLength: DesignSpace.s4)
                TagView(text: line.state, amber: line.stopped)
            }
            if let message = line.message {
                Text(message).font(.caption).foregroundStyle(line.stopped ? Theme.amber : Theme.ink2)
            }
            if line.waiting {
                HStack(spacing: DesignSpace.s4) {
                    Button("前へ", systemImage: "arrow.up") {
                        move(line, to: line.index > 0 ? line.index - 1 : 0)
                    }
                    .disabled(line.index == 0)
                    Button("後ろへ", systemImage: "arrow.down") {
                        move(line, to: line.index + 1)
                    }
                    .disabled(line.index + 1 >= line.waitingCount)
                    Button("外す", systemImage: "xmark.circle", role: .destructive) {
                        run { await model.removeFromQueue(line.id) }
                    }
                }
                .font(.caption)
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(busy || !model.isOnline)
            }
        }
        .opacity(line.finished && !line.stopped ? 0.6 : 1)
    }

    private func move(_ line: QueueLine, to index: UInt32) {
        run { await model.moveInQueue(line.id, to: index) }
    }

    private func run(_ action: @escaping () async -> Bool) {
        busy = true
        Task {
            _ = await action()
            busy = false
        }
    }
}

/// 作業のカードの「キューに入れる」で確かめる PR。
struct EnqueueTarget: Identifiable, Equatable {
    let project: ProjectId
    let pr: GitHubItem
    let title: String
    var id: String { "\(project)/\(pr.repo.owner)/\(pr.repo.name)#\(pr.number)" }
}

extension View {
    /// 「キューに入れる」の確認。入れると merge と本番投入まで進むので、必ず確かめてから入れる。
    func enqueueConfirmation(_ target: Binding<EnqueueTarget?>, model: DeckModel) -> some View {
        confirmationDialog(
            target.wrappedValue.map { "#\($0.pr.number) をマージキューに入れますか" } ?? "",
            isPresented: Binding(get: { target.wrappedValue != nil }, set: { if !$0 { target.wrappedValue = nil } }),
            titleVisibility: .visible,
            presenting: target.wrappedValue
        ) { item in
            Button("入れる") {
                Task { await model.enqueue(project: item.project, pr: item.pr) }
            }
            Button("やめる", role: .cancel) {}
        } message: { item in
            Text("「\(item.title)」の PR を入れると、順番が来て CI が通ったら develop に merge し、本番にも入れます。")
        }
    }
}
