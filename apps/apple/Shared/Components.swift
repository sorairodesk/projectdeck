import AVFoundation
import DeckKit
import SwiftUI

#if os(iOS)
    typealias PlatformImage = UIImage
    extension Image {
        init(platformImage: UIImage) { self.init(uiImage: platformImage) }
    }
#else
    typealias PlatformImage = NSImage
    extension Image {
        init(platformImage: NSImage) { self.init(nsImage: platformImage) }
    }
#endif

extension View {
    /// 画面の中の見出し（iPhone は小さい題）。
    func inlineTitle(_ title: String) -> some View {
        #if os(iOS)
            return navigationTitle(title).navigationBarTitleDisplayMode(.inline)
        #else
            return navigationTitle(title)
        #endif
    }
}

/// オフライン、省データ、見本のデータを画面の上で知らせる。
struct ConnectionBanner: View {
    let reconnect: () -> Void
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now

    var body: some View {
        if case .offline(let reason) = model.connection {
            banner("wifi.slash", "オフライン", fetched ?? reason, action: ("再接続", reconnect))
        } else if model.saver {
            let detail = model.saverReason.map { "\($0)：途中の文字・長いツール出力を省略" }
                ?? "途中の文字・長いツール出力を省略しています"
            banner(
                "antenna.radiowaves.left.and.right.slash", "省データで表示中", detail,
                action: ("通常に戻す", { model.saver = false; model.saverReason = nil }))
        } else if model.isSample {
            banner("doc.text", "見本のデータ", "実在しません。設定で接続先に切り替えます", action: nil)
        }
    }

    private var fetched: String? {
        model.lastFetched.map { "最終取得 \(Presentation.clock($0))（\(Presentation.relative($0, now: now))）" }
    }

    private func banner(
        _ symbol: String, _ title: String, _ detail: String, action: (String, () -> Void)?
    ) -> some View {
        HStack(spacing: 10) {
            Image(systemName: symbol)
            VStack(alignment: .leading) {
                Text(title).font(.subheadline.weight(.semibold))
                Text(detail).font(.caption).foregroundStyle(Theme.ink2).lineLimit(2)
            }
            Spacer()
            if let action {
                Button(action.0, action: action.1).font(.subheadline.weight(.semibold))
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(Theme.fill)
        .overlay(alignment: .bottom) { Theme.line.frame(height: 1) }
    }
}

/// サービスの動画を開く `AVPlayer`。トークンがあるときは見出しを付ける（`AVPlayer(url:)` は付けない）。
func makeMediaPlayer(_ url: URL, headers: [String: String]) -> AVPlayer {
    guard !headers.isEmpty else { return AVPlayer(url: url) }
    let asset = AVURLAsset(url: url, options: ["AVURLAssetHTTPHeaderFieldsKey": headers])
    return AVPlayer(playerItem: AVPlayerItem(asset: asset))
}
