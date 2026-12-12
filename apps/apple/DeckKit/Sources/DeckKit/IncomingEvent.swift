import Foundation

/// SSE で届く出来事。サービスが先に `kind` を増やしても、知らないものは読み飛ばせる。
///
/// 知っている `kind` の中身が読めないときは、読み飛ばさずに失敗する。
public enum IncomingEvent: Decodable, Sendable, Equatable {
    case known(DeckEvent)
    case unknown(kind: String)

    private enum Keys: String, CodingKey {
        case kind
    }

    public init(from decoder: Decoder) throws {
        let kind = try decoder.container(keyedBy: Keys.self).decode(String.self, forKey: .kind)
        // 知っている kind の一覧は、生成した型の CodingKeys を正にする（手で写さない）。
        if DeckEvent.CodingKeys(rawValue: kind) == nil {
            self = .unknown(kind: kind)
        } else {
            self = .known(try DeckEvent(from: decoder))
        }
    }
}

/// 生成した `EventEnvelope` の、知らない `kind` を受けられる版。
public struct IncomingEnvelope: Decodable, Sendable, Equatable {
    public let rev: Rev
    public let at: Date
    public let event: IncomingEvent

    public init(rev: Rev, at: Date, event: IncomingEvent) {
        self.rev = rev
        self.at = at
        self.event = event
    }
}
