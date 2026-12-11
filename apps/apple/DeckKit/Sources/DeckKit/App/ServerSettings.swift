import Foundation

/// 接続先の設定。
public struct ServerSettings: Sendable, Equatable {
    /// 既定の接続先（アドレス:ポート）。アプリの `Info.plist` の `DeckDefaultAddress`（ビルドの設定
    /// `DECK_DEFAULT_ADDRESS`、`Local.xcconfig` に書く）から読む。公開のリポジトリに自分のアドレスを
    /// 入れないため、書いていなければ空で、設定の画面で入れる。
    public static let defaultAddress: String = {
        let value = Bundle.main.object(forInfoDictionaryKey: "DeckDefaultAddress") as? String
        return value?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }()
    /// 最初は本物のサービスにつなぐ。見本のデータは設定か起動の引数で選ぶ。
    public static let defaultUsesSample = false
    /// 接続先が読めないときに使う、届かない場所。モデルはオフラインを出し、設定へ案内する。
    public static let fallbackURL = URL(string: "http://127.0.0.1:18765")!

    public var address: String
    /// サービスにつながず、見本のデータを表示する。
    public var usesSample: Bool
    /// サービスの API のトークン（README の「API のトークン」）。空なら付けない。端末では Keychain に置く。
    public var token: String

    public init(
        address: String = ServerSettings.defaultAddress, usesSample: Bool = ServerSettings.defaultUsesSample,
        token: String = ""
    ) {
        self.address = address
        self.usesSample = usesSample
        self.token = token
    }

    /// この設定でつなぐ、Deck の API のクライアント。
    public func client(transport: any DeckTransport = URLSessionTransport()) -> DeckAPIClient {
        DeckAPIClient(baseURL: Self.url(from: address) ?? Self.fallbackURL, token: token, transport: transport)
    }

    /// 入力された接続先を URL にする。`http://` は省ける。読めなければ `nil`。
    public static func url(from address: String) -> URL? {
        var text = address.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.isEmpty { return nil }
        if !text.contains("://") {
            text = "http://" + text
        }
        guard let components = URLComponents(string: text),
            components.scheme == "http" || components.scheme == "https",
            let host = components.host, !host.isEmpty, !host.contains(" "),
            components.query == nil, components.fragment == nil
        else { return nil }
        return components.url
    }
}

/// 前回のスナップショットを端末に残す。起動してすぐと、つながらないときに表示する。
public struct SnapshotCache: Sendable {
    public let file: URL

    public init(file: URL) {
        self.file = file
    }

    /// 接続先ごとに別のファイルにする。
    public init(directory: URL, server: URL) {
        let name = server.absoluteString.map { $0.isLetter || $0.isNumber ? String($0) : "-" }.joined()
        file = directory.appendingPathComponent("snapshot-\(name).json")
    }

    /// 読めないファイル（古い型など）は、ないものとして扱う。次の取得で書き直す。
    public func load() -> StateSnapshot? {
        guard let data = try? Data(contentsOf: file) else { return nil }
        return try? DeckJSON.decoder().decode(StateSnapshot.self, from: data)
    }

    public func save(_ snapshot: StateSnapshot) throws {
        let data = try DeckJSON.encoder().encode(snapshot)
        try data.write(to: file, options: .atomic)
    }
}

/// Orca の概要を端末に残す。起動してすぐに表示できるようにする。
public struct OrcaOverviewCache: Sendable {
    public let file: URL

    public init(directory: URL, server: URL) {
        let name = server.absoluteString.map { $0.isLetter || $0.isNumber ? String($0) : "-" }.joined()
        file = directory.appendingPathComponent("orca-overview-\(name).json")
    }

    public func load() -> OrcaOverview? {
        guard let data = try? Data(contentsOf: file) else { return nil }
        return try? DeckJSON.decoder().decode(OrcaOverview.self, from: data)
    }

    public func save(_ overview: OrcaOverview) throws {
        let data = try DeckJSON.encoder().encode(overview)
        try data.write(to: file, options: .atomic)
    }
}

/// セッションごとの会話の ETag を端末に残す。再起動後に 304 で確認できる。
public struct MessageTagsCache: Sendable {
    public let file: URL

    public init(directory: URL, server: URL) {
        let name = server.absoluteString.map { $0.isLetter || $0.isNumber ? String($0) : "-" }.joined()
        file = directory.appendingPathComponent("message-tags-\(name).json")
    }

    public func load() -> [SessionId: String] {
        guard let data = try? Data(contentsOf: file) else { return [:] }
        return (try? DeckJSON.decoder().decode([SessionId: String].self, from: data)) ?? [:]
    }

    public func save(_ tags: [SessionId: String]) throws {
        let data = try DeckJSON.encoder().encode(tags)
        try data.write(to: file, options: .atomic)
    }
}
