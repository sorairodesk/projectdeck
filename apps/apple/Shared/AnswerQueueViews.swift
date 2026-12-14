import DeckKit
import SwiftUI

/// 未送信の答えの件数と「今送ってみる」、届かなかった答えの知らせ（#219②）。判断待ちの一覧の上に出す。
struct AnswerQueueNotice: View {
    @Environment(DeckModel.self) var model
    @State private var sending = false

    var body: some View {
        if !model.answerQueue.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                Text(Presentation.queuedAnswersLine(model.answerQueue.count))
                    .font(.subheadline)
                    .foregroundStyle(Theme.amber)
                Button("今送ってみる") {
                    sending = true
                    Task {
                        await model.sendQueuedAnswers()
                        sending = false
                    }
                }
                .buttonStyle(DeckButtonStyle())
                .disabled(sending)
            }
        }
        // 似た判断待ちへまとめて送った結果（#711）。
        ForwardReportNotice()
        ForEach(model.undeliveredAnswers) { undelivered in
            VStack(alignment: .leading, spacing: 4) {
                Text("「\(undelivered.label)」は届きませんでした").font(.subheadline.weight(.semibold))
                Text("\(undelivered.title)：\(undelivered.reason)").font(.caption).foregroundStyle(Theme.ink2)
                Button("消す") { model.dismissUndelivered(undelivered.attention) }
                    .buttonStyle(DeckButtonStyle())
            }
        }
    }
}

/// 答えの欄に出す、まだ送っていない答えの一行。
struct QueuedAnswerLine: View {
    let item: AttentionItem
    @Environment(DeckModel.self) var model

    var body: some View {
        if let queued = model.answerQueue.queued(item.id) {
            Text(Presentation.queuedAnswerLine(queued))
                .font(.caption)
                .foregroundStyle(Theme.amber)
        }
    }
}
