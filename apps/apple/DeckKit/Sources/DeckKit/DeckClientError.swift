import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// 要求の失敗。画面は種類ごとに表示を分ける。
public enum DeckClientError: Error, Sendable, Equatable {
    /// サービスに届かない。前回の表示を残し、オフラインと出す。
    case offline(String)
    /// サービスが失敗を返した。
    case api(ApiError)
    /// `ApiError` の形でない失敗の状態。
    case http(status: Int)
    /// 応答を deck-api の型として読めない。
    case decode(String)
    /// トークンがないか違う（HTTP 401）。設定でトークンを入れ直す。
    case unauthorized

    static func from(_ error: Error) -> Error {
        if error is CancellationError || (error as? URLError)?.code == .cancelled {
            return CancellationError()
        }
        if let error = error as? DeckClientError {
            return error
        }
        return DeckClientError.offline(error.localizedDescription)
    }
}
