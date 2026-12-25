import DeckKit
import SwiftUI

/// 未送信の答えの件数と「今送ってみる」、使われなかった答えの知らせ（#219②）。判断待ちの一覧の上に出す。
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
                Text("「\(undelivered.label)」は使われませんでした").font(.subheadline.weight(.semibold))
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

/// 送る欄の上に出す、まだ送っていない文の行（#219③）。つながらないときに押した文は溜めておき、
/// つながったら押した順に送る。断られた文は消さず理由を出し、取りやめると送る欄に書き戻す。
struct OutboxNotice: View {
    let target: OutboxTarget
    @Binding var draft: String
    @Environment(DeckModel.self) var model
    @State private var sending = false

    var body: some View {
        let pending = model.outbox.pending(target)
        if !pending.isEmpty {
            let failure = model.outbox.failure(target)
            VStack(alignment: .leading, spacing: 6) {
                Text(MessageOutbox.countLine(pending.count))
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(failure == nil ? Theme.amber : Theme.red)
                Text(failure ?? "つながったら押した順に送ります。")
                    .font(.caption)
                    .foregroundStyle(Theme.ink2)
                HStack(spacing: 8) {
                    Button("今すぐ送る") {
                        sending = true
                        Task {
                            await model.retryOutbox(target)
                            sending = false
                        }
                    }
                    .disabled(sending)
                    Button("取りやめて書き戻す") {
                        draft = MessageOutbox.writtenBack(model.discardOutbox(target), before: draft)
                    }
                    .disabled(sending)
                }
                .buttonStyle(DeckButtonStyle())
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 12)
        }
    }
}
