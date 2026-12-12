import CoreGraphics
import Foundation
import ImageIO

/// 画像データを中央で正方形に切り抜き、512px 以下の PNG に変換する。
/// EXIF の向きを反映し、メタデータは出力に含まれない。
/// iOS と macOS で同じ実装。倍率は常に 1（pt ではなく px で出力）。
func squareCroppedPNG(from data: Data) -> Data? {
    guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }

    // EXIF 向きを適用した縮小版を作る（max 512px でスケールダウン）。
    let thumbOptions: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: 512,
    ]
    guard let oriented = CGImageSourceCreateThumbnailAtIndex(source, 0, thumbOptions as CFDictionary)
    else { return nil }

    // 中央を正方形に切り抜く（CGImage の操作はピクセル単位）。
    let w = oriented.width
    let h = oriented.height
    let side = min(w, h)
    let cropRect = CGRect(x: (w - side) / 2, y: (h - side) / 2, width: side, height: side)
    guard let cropped = oriented.cropping(to: cropRect) else { return nil }

    // PNG として書き出す（メタデータなし）。
    let dest = NSMutableData()
    guard let dst = CGImageDestinationCreateWithData(dest as CFMutableData, "public.png" as CFString, 1, nil)
    else { return nil }
    CGImageDestinationAddImage(dst, cropped, nil)
    guard CGImageDestinationFinalize(dst) else { return nil }
    return dest as Data
}
