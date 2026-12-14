import DeckKit
import SwiftUI

/// Idea のカードの「保留」「見送り」で開く判断（#480）。
struct IdeaTriageTarget: Identifiable, Equatable {
    enum Kind {
        case hold
        case decline
    }

    let track: TrackId
    let title: String
    let kind: Kind
    var id: String { "\(track)-\(kind)" }
}

/// Idea のカードの札。AI の精査の勧めと、続いている保留の期限。サービスが表示の時点で決めた値を描くだけにする。
struct IdeaTriageTags: View {
    let idea: CardIdea

    var body: some View {
        if let recommend = idea.recommend {
            TagView(text: IdeaTriagePresentation.recommendLabel(recommend))
        }
        if let until = idea.held_until {
            TagView(text: IdeaTriagePresentation.heldLabel(until), amber: true)
        }
    }
}

/// 保留（日付と理由）か見送り（理由）を決める画面。見送りは取り消しにくいので、もう1回確かめる。
struct IdeaTriageSheet: View {
    let target: IdeaTriageTarget
    @Environment(DeckModel.self) var model
    @Environment(\.dismiss) private var dismiss
    @State private var day = IdeaTriagePresentation.defaultHoldDay(now: Date())
    @State private var reason = ""
    @State private var confirmsDecline = false
    @State private var sending = false

    var body: some View {
        Form {
            Section {
                Text(target.title).font(.headline)
            }
            if target.kind == .hold {
                Section {
                    DatePicker(
                        "戻す日", selection: $day, in: IdeaTriagePresentation.earliestHoldDay(now: Date())...,
                        displayedComponents: .date)
                } footer: {
                    Text("その日の 0 時に、Idea の列で決める対象に戻ります。")
                }
            }
            Section {
                TextField("理由（なくてもよい）", text: $reason, axis: .vertical)
                    .lineLimit(2...6)
            } footer: {
                if let problem = IdeaTriagePresentation.reasonProblem(reason) {
                    Text(problem).foregroundStyle(Theme.amber)
                } else {
                    Text(footer)
                }
            }
        }
        .inlineTitle(target.kind == .hold ? "保留" : "見送り")
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("やめる") { dismiss() }
            }
            ToolbarItem(placement: .confirmationAction) {
                Button(target.kind == .hold ? "保留にする" : "見送る") {
                    if target.kind == .decline {
                        confirmsDecline = true
                    } else {
                        send(IdeaTriagePresentation.hold(day: day, reason: reason))
                    }
                }
                .disabled(sending || !model.isOnline || IdeaTriagePresentation.reasonProblem(reason) != nil)
            }
        }
        .confirmationDialog("「\(target.title)」を見送りますか", isPresented: $confirmsDecline, titleVisibility: .visible) {
            Button("見送る", role: .destructive) {
                send(IdeaTriagePresentation.decline(reason: reason))
            }
            Button("やめる", role: .cancel) {}
        } message: {
            Text("Issue に理由のコメントと「見送り」ラベルが付き、看板からしまわれます。Issue は閉じません。")
        }
    }

    private var footer: String {
        switch target.kind {
        case .hold: return "理由は Issue の保留のコメントに書きます。"
        case .decline: return "理由は Issue の見送りのコメントに書きます。"
        }
    }

    private func send(_ decision: TriageDecision) {
        sending = true
        Task {
            let ok = await model.triage(target.track, decision: decision)
            sending = false
            if ok { dismiss() }
        }
    }
}

/// 作業の画面の「精査と保留」。正本は Issue のコメントなので、コメントへの入口を付ける。
/// 保留が続いているかは看板のカードの札が出す（サービスが決める）ので、ここでは記録として出すだけにする。
struct IdeaTriageSection: View {
    let triage: IdeaTriage

    var body: some View {
        if triage.review != nil || triage.hold != nil {
            Divider()
            Text("精査と保留").font(.headline)
            if let review = triage.review {
                HStack(spacing: 8) {
                    TagView(text: IdeaTriagePresentation.recommendLabel(review.recommend))
                    Text(IdeaTriagePresentation.reviewNote(review)).font(.caption).foregroundStyle(Theme.ink2)
                    if let url = URL(string: review.url) {
                        Link("コメントを開く", destination: url).font(.caption)
                    }
                }
                MarkdownBody(content: review.text_markdown)
            }
            if let hold = triage.hold {
                HStack(spacing: 8) {
                    TagView(text: "保留の記録")
                    Text(IdeaTriagePresentation.holdNote(hold)).font(.caption).foregroundStyle(Theme.ink2)
                    if let url = URL(string: hold.url) {
                        Link("コメントを開く", destination: url).font(.caption)
                    }
                }
                if let reason = hold.reason {
                    Text(reason).font(.callout).foregroundStyle(Theme.ink2)
                }
            }
        }
    }
}
