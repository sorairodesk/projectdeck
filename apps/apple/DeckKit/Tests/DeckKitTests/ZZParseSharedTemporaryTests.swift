// 一時的：scripts/parse-shared.sh を CI で流して結果を見るためだけの試験。PR に入れる前に消す。
#if os(Linux)
import Foundation
import XCTest

final class ZZParseSharedTemporaryTests: XCTestCase {
    func testParseShared() throws {
        let apple = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/bash")
        process.arguments = [apple.appendingPathComponent("scripts/parse-shared.sh").path]
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = pipe
        try process.run()
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        let output = String(decoding: data, as: UTF8.self)
        print("PARSE-SHARED-BEGIN\n\(output)\nPARSE-SHARED-END")
        XCTAssertEqual(process.terminationStatus, 0, output)
    }
}
#endif
