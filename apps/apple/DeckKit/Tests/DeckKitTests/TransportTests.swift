// `URLSession` を通した確認。手元に立てる試験用のサーバー（python3）を使うので、macOS と Linux だけで動く。
#if os(macOS) || os(Linux)
    import Foundation
    import XCTest

    @testable import DeckKit

    final class TransportTests: XCTestCase {
        private var server: Process!
        private var client: DeckAPIClient!

        override func setUpWithError() throws {
            let script = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
                .appendingPathComponent("test_server.py")
            let output = Pipe()
            server = Process()
            server.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            server.arguments = ["python3", script.path, fixtureDirectory.path]
            server.standardOutput = output
            try server.run()
            // サーバーは待ち受けを始めてから、ポート番号を1行で出す。
            var line = Data()
            while !line.contains(0x0A) {
                let chunk = output.fileHandleForReading.availableData
                if chunk.isEmpty { break }
                line.append(chunk)
            }
            let text = String(decoding: line, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            let port = try XCTUnwrap(Int(text), "試験用のサーバーが起動しない")
            client = DeckAPIClient(baseURL: URL(string: "http://127.0.0.1:\(port)")!)
        }

        override func tearDown() {
            server?.terminate()
            server?.waitUntilExit()
        }

        func testReadsGzipAndGets304() async throws {
            guard case .changed(let snapshot) = try await client.state() else {
                return XCTFail("スナップショットが返らない")
            }
            XCTAssertEqual(snapshot.rev, 1204)
            let second = try await client.state(ifNoneMatch: snapshot.rev)
            XCTAssertEqual(second, .notModified)
        }

        /// 接続を開いたままの SSE から、届いた順に受け取れる。
        func testReceivesEventsWhileTheConnectionStaysOpen() async throws {
            let events = client.events(since: 1)
            let reader = Task {
                var items: [EventStreamItem] = []
                for await item in events {
                    items.append(item)
                    switch item {
                    case .event, .disconnected, .failed, .resync:
                        // 接続は開いたままなので、読んでいる Task を取り消して終える。
                        withUnsafeCurrentTask { $0?.cancel() }
                    case .connected, .keepAlive:
                        break
                    }
                }
                return items
            }
            let items = await reader.value
            XCTAssertEqual(items.count, 3, "\(items)")
            guard case .event(let envelope) = items.last else { return XCTFail("\(items)") }
            XCTAssertEqual(envelope.rev, 1212)
        }
    }
#endif
