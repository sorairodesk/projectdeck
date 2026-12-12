import CoreGraphics
import Foundation
import ImageIO
import Testing

struct ImageProcessingTests {
    // MARK: - ヘルパー

    private func makePNG(width: Int, height: Int, orientation: Int? = nil) -> Data {
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: nil, width: width, height: height, bitsPerComponent: 8,
            bytesPerRow: width * 4, space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { fatalError("CGContext 失敗") }
        // 色を塗ってピクセルが入力サイズと向きで判別できるようにする。
        ctx.setFillColor(CGColor(red: 1, green: 0, blue: 0, alpha: 1))
        ctx.fill(CGRect(x: 0, y: 0, width: width / 2, height: height))
        ctx.setFillColor(CGColor(red: 0, green: 0, blue: 1, alpha: 1))
        ctx.fill(CGRect(x: width / 2, y: 0, width: width - width / 2, height: height))
        guard let image = ctx.makeImage() else { fatalError("CGImage 失敗") }

        let dest = NSMutableData()
        guard let d = CGImageDestinationCreateWithData(
            dest as CFMutableData, "public.png" as CFString, 1, nil
        ) else { fatalError("CGImageDestination 失敗") }
        var props: [CFString: Any] = [:]
        if let o = orientation {
            props[kCGImagePropertyOrientation] = o
        }
        CGImageDestinationAddImage(d, image, props.isEmpty ? nil : (props as CFDictionary))
        CGImageDestinationFinalize(d)
        return dest as Data
    }

    private func dimensions(of pngData: Data) -> (width: Int, height: Int)? {
        guard let src = CGImageSourceCreateWithData(pngData as CFData, nil),
              let props = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any],
              let w = props[kCGImagePropertyPixelWidth] as? Int,
              let h = props[kCGImagePropertyPixelHeight] as? Int
        else { return nil }
        return (w, h)
    }

    // MARK: - テスト

    @Test func squareInputGivesSquare512() throws {
        let png = makePNG(width: 1000, height: 1000)
        let result = try #require(squareCroppedPNG(from: png))
        let (w, h) = try #require(dimensions(of: result))
        #expect(w == h)
        #expect(w <= 512)
    }

    @Test func portraitInputGivesSquareWithin512() throws {
        let png = makePNG(width: 600, height: 1200)
        let result = try #require(squareCroppedPNG(from: png))
        let (w, h) = try #require(dimensions(of: result))
        #expect(w == h)
        #expect(w <= 512)
    }

    @Test func landscapeInputGivesSquareWithin512() throws {
        let png = makePNG(width: 1200, height: 600)
        let result = try #require(squareCroppedPNG(from: png))
        let (w, h) = try #require(dimensions(of: result))
        #expect(w == h)
        #expect(w <= 512)
    }

    // EXIF orientation 6 = 90° CW（縦撮り iOS 写真の典型）。
    @Test func orientedPortraitGivesSquareWithin512() throws {
        // 論理サイズ 400x800 の横長画像に orientation=6（90° CW）を付ける。
        // CGImageSourceCreateThumbnailAtIndex が向きを適用して 400x800 相当に直す。
        let png = makePNG(width: 800, height: 400, orientation: 6)
        let result = try #require(squareCroppedPNG(from: png))
        let (w, h) = try #require(dimensions(of: result))
        #expect(w == h)
        #expect(w <= 512)
    }

    @Test func smallInputIsNotUpscaled() throws {
        let png = makePNG(width: 100, height: 200)
        let result = try #require(squareCroppedPNG(from: png))
        let (w, h) = try #require(dimensions(of: result))
        #expect(w == h)
        // 入力が小さくても 512 より小さいまま（拡大しない）。
        #expect(w <= 100)
    }
}
