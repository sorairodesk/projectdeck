import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// 出来事のストリームから届くもの。
public enum EventStreamItem: Sendable, Equatable {
    case connected
    case event(IncomingEnvelope)
    /// コメント行を受けた。手元の状態は、この時刻にもまだ最新。
    case keepAlive(Date)
    /// 切れた。自動でつなぎ直す。
    case disconnected(DeckClientError)
    /// 続きから受けられない。スナップショットを取り直して、新しいストリームを開く。ここで終わる。
    case resync(reason: String)
    /// つなぎ直しても直らない失敗。ここで終わる。
    case failed(DeckClientError)
}

/// 出来事のストリームに、これだけ何も届かなければ切れたとみなす秒数（#61）。サービスは30秒ごとにコメント行を
/// 送るので、それが少し遅れても切らず、黙って切れた接続には60秒以内に気づいてつなぎ直せる長さにする。
let eventStreamSilence: TimeInterval = 45

/// つなぎ直すまでの待ち時間。失敗が続くと倍にし、つながったら戻す。
public struct RetryPolicy: Sendable {
    public let initial: TimeInterval
    public let maximum: TimeInterval

    public init(initial: TimeInterval = 1, maximum: TimeInterval = 30) {
        self.initial = initial
        self.maximum = maximum
    }
}

extension DeckAPIClient {
    /// `GET /v2/events` を受け続ける。つなぎ直すときは、最後に受けた `id:` を `since` にする。
    ///
    /// やめるときは、読んでいる `Task` を取り消す（`for await` を抜けるだけでは接続が閉じない）。
    /// SwiftUI の `.task` で読めば、画面が消えたときに取り消される。
    public func events(
        since: Rev?, detail: Detail = .summary, retry: RetryPolicy = RetryPolicy()
    ) -> AsyncStream<EventStreamItem> {
        AsyncStream { continuation in
            let task = Task {
                await receiveEvents(since: since, detail: detail, retry: retry) { item in
                    continuation.yield(item)
                }
                continuation.finish()
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    private func receiveEvents(
        since: Rev?, detail: Detail, retry: RetryPolicy, emit: (EventStreamItem) -> Void
    ) async {
        // `id:` のない出来事（`MessageDelta`、`Gap`）では進めない。
        var cursor = since
        var delay = retry.initial
        var serverDelay: TimeInterval?

        while !Task.isCancelled {
            var failure = DeckClientError.offline("接続が閉じられた")
            do {
                var request = try makeRequest(
                    .streamEvents,
                    query: [("since", cursor.map { String($0) }), ("detail", detail.rawValue)])
                request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                request.timeoutInterval = eventStreamSilence

                var parser = SSEParser()
                let connection = transport.stream(request)
                defer { connection.cancel() }
                for try await part in connection.parts {
                    switch part {
                    case .response(let response):
                        let status = response.statusCode
                        if status == 401 {
                            emit(.failed(.unauthorized))
                            return
                        }
                        if (400..<500).contains(status) {
                            emit(.failed(.http(status: status)))
                            return
                        }
                        if status != 200 {
                            throw DeckClientError.http(status: status)
                        }
                        delay = retry.initial
                        emit(.connected)
                    case .data(let data):
                        for item in parser.feed(data) {
                            switch item {
                            case .comment:
                                emit(.keepAlive(Date()))
                            case .retry(let milliseconds):
                                serverDelay = TimeInterval(milliseconds) / 1000
                            case .message(let id, let payload):
                                let envelope: IncomingEnvelope
                                do {
                                    envelope = try DeckJSON.decoder().decode(
                                        IncomingEnvelope.self, from: Data(payload.utf8))
                                } catch {
                                    emit(.resync(reason: "出来事を読めない: \(error)"))
                                    return
                                }
                                if case .known(.gap(let gap)) = envelope.event {
                                    emit(.resync(reason: gap.reason))
                                    return
                                }
                                if let id, let rev = Rev(id) {
                                    cursor = rev
                                }
                                emit(.event(envelope))
                            }
                        }
                    }
                }
            } catch {
                guard let clientError = DeckClientError.from(error) as? DeckClientError else { return }
                failure = clientError
            }
            if Task.isCancelled { return }
            emit(.disconnected(failure))
            do {
                try await Task.sleep(nanoseconds: UInt64((serverDelay ?? delay) * 1_000_000_000))
            } catch {
                return
            }
            delay = min(delay * 2, retry.maximum)
        }
    }
}
