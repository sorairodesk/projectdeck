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
                Text("\(AttentionMerge.plainLine(undelivered.title, max: 80))：\(undelivered.reason)").font(.caption).foregroundStyle(Theme.ink2)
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
/// 届いたか分からない文は、送り直さず、外すか書き戻すかを選ぶ（Web と同じ、#1639）。送って応答を待っている間は
/// 「送信中」とだけ出し、書き戻させない（#2352）。
struct OutboxNotice: View {
    let target: OutboxTarget
    @Binding var draft: String
    @Environment(DeckModel.self) var model
    @State private var sending = false

    var body: some View {
        let pending = model.outbox.pending(target)
        if !pending.isEmpty {
            let failure = model.outbox.failure(target)
            let unconfirmed = model.outbox.unconfirmed(target) != nil
            let inFlight = model.sendingMessage(target) != nil
            VStack(alignment: .leading, spacing: 6) {
                Text(MessageOutbox.countLine(pending.count, unconfirmed: unconfirmed, sending: inFlight))
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(failure != nil ? Theme.red : inFlight ? Theme.ink2 : Theme.amber)
                if !inFlight {
                    Text(failure ?? "つながったら押した順に送ります。")
                        .font(.caption)
                        .foregroundStyle(Theme.ink2)
                }
                if unconfirmed || inFlight {
                    // 会話と照らし合わせられるように、どの文かを見せる。止まるのは送り先の先頭の文。
                    Text(pending[0].text)
                        .font(.subheadline)
                        .lineLimit(3)
                }
                if unconfirmed || (!inFlight && model.mayHaveArrived(target)) {
                    Text(unconfirmed ? MessageOutbox.unconfirmedNote : MessageOutbox.waitingNote)
                        .font(.caption)
                        .foregroundStyle(Theme.ink2)
                }
                if !inFlight {
                    buttons(unconfirmed: unconfirmed)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 12)
        }
    }

    private func buttons(unconfirmed: Bool) -> some View {
        HStack(spacing: 8) {
            Button(unconfirmed ? "届いていたので外す" : "今すぐ送る") {
                sending = true
                Task {
                    if unconfirmed {
                        await model.takeUnconfirmed(target)
                    } else {
                        await model.retryOutbox(target)
                    }
                    sending = false
                }
            }
            .disabled(sending)
            Button(unconfirmed ? "欄に書き戻す" : "取りやめて書き戻す") {
                draft = MessageOutbox.writtenBack(model.discardOutbox(target), before: draft)
            }
            .disabled(sending)
        }
        .buttonStyle(DeckButtonStyle())
    }
}
