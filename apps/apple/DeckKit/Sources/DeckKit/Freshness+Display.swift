import Foundation

extension Freshness {
    /// 手元に残っている応答を表示するときの新しさ。Rust の `Freshness::for_display` と同じ決まり。
    ///
    /// `generatedAt` から `DeckConstants.staleAfterSecs` 秒以上たっていたら、`fresh` を `stale` に下げる。
    /// 比べる前に、Rust の `Timestamp` と同じく秒に切り捨てる。
    public func forDisplay(generatedAt: Date, now: Date) -> Freshness {
        let age = now.timeIntervalSince1970.rounded(.down) - generatedAt.timeIntervalSince1970.rounded(.down)
        if self == .fresh && age >= Double(DeckConstants.staleAfterSecs) {
            return .stale
        }
        return self
    }

    /// 画面で状態を事実として出してよいか。
    public var isFresh: Bool { self == .fresh }
}
