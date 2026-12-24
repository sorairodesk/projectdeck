import Foundation
import XCTest

@testable import DeckKit

final class ClientTests: XCTestCase {
    private let base = URL(string: "http://deck.example:18765/")!

    func testStateSendsETagAndReads304() async throws {
        let transport = FakeTransport([.status(200, try fixture("state_snapshot")), .status(304, Data())])
        let client = DeckAPIClient(baseURL: base, transport: transport)

        guard case .changed(let snapshot) = try await client.state() else {
            return XCTFail("スナップショットが返らない")
        }
        let second = try await client.state(ifNoneMatch: snapshot.rev)

        XCTAssertEqual(second, .notModified)
        XCTAssertEqual(transport.requests[0].url?.absoluteString, "http://deck.example:18765/v2/state")
        XCTAssertNil(transport.requests[0].value(forHTTPHeaderField: "If-None-Match"))
        XCTAssertEqual(transport.requests[1].value(forHTTPHeaderField: "If-None-Match"), "\"1204\"")
    }

    func testTokenIsSentAsBearer() async throws {
        let transport = FakeTransport([.status(200, try fixture("state_snapshot"))])
        let client = DeckAPIClient(baseURL: base, token: " secret-token \n", transport: transport)

        _ = try await client.state()

        XCTAssertEqual(transport.requests[0].value(forHTTPHeaderField: "Authorization"), "Bearer secret-token")
        XCTAssertEqual(client.mediaHeaders, ["Authorization": "Bearer secret-token"])
    }

    func testEmptyTokenSendsNoAuthorization() async throws {
        let transport = FakeTransport([.status(200, try fixture("state_snapshot"))])
        let client = DeckAPIClient(baseURL: base, token: "  ", transport: transport)

        _ = try await client.state()

        XCTAssertNil(transport.requests[0].value(forHTTPHeaderField: "Authorization"))
        XCTAssertEqual(client.mediaHeaders, [:])
    }

    func testUnauthorizedIsItsOwnError() async throws {
        let transport = FakeTransport([.status(401, try fixture("api_error_forbidden"))])
        let client = DeckAPIClient(baseURL: base, transport: transport)

        do {
            _ = try await client.state()
            XCTFail("401 で失敗しない")
        } catch let error as DeckClientError {
            XCTAssertEqual(error, .unauthorized)
        }
    }

    func testPathAndQuery() async throws {
        let transport = FakeTransport([
            .status(200, try fixture("message_page")), .status(200, try fixture("work_detail")),
        ])
        let client = DeckAPIClient(baseURL: base, transport: transport)

        _ = try await client.messages("a/b c", before: 5, limit: 20)
        _ = try await client.workDetail(
            WorkRef(project: "project-deck", repo: RepoRef(owner: "example", name: "deck"), issue: 46),
            detail: .full)

        XCTAssertEqual(
            transport.requests[0].url?.absoluteString,
            "http://deck.example:18765/v2/sessions/a%2Fb%20c/messages?before=5&limit=20&detail=summary")
        XCTAssertEqual(
            transport.requests[1].url?.absoluteString,
            "http://deck.example:18765/v2/projects/project-deck/works/example/deck/46?detail=full")
    }

    func testLatestMessagesSendsETagAndReads304() async throws {
        let transport = FakeTransport([
            .tagged(200, try fixture("message_page"), etag: "\"abc\""), .status(304, Data()),
        ])
        let client = DeckAPIClient(baseURL: base, transport: transport)

        guard case .changed(_, let etag) = try await client.latestMessages("s", limit: 50) else {
            return XCTFail("ページが返らない")
        }
        let second = try await client.latestMessages("s", limit: 50, ifNoneMatch: etag)

        XCTAssertEqual(etag, "\"abc\"")
        XCTAssertEqual(second, .notModified)
        XCTAssertNil(transport.requests[0].value(forHTTPHeaderField: "If-None-Match"))
        XCTAssertEqual(transport.requests[1].value(forHTTPHeaderField: "If-None-Match"), "\"abc\"")
    }

    func testPostSendsJSON() async throws {
        let transport = FakeTransport([.status(200, try fixture("attention_item_decision"))])
        let client = DeckAPIClient(baseURL: base, transport: transport)
        let body = try DeckJSON.decoder().decode(AnswerRequest.self, from: fixture("answer_request_allow"))

        _ = try await client.answer("att-1", body)

        let request = transport.requests[0]
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.url?.path, "/v2/attention/att-1/answer")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertEqual(
            try JSONValue.parse(request.httpBody!),
            try JSONValue.parse(fixture("answer_request_allow")))
    }

    func testSetAgentSettingsSendsRequest() async throws {
        let transport = FakeTransport([.status(200, try fixture("agent_settings"))])
        let client = DeckAPIClient(baseURL: base, transport: transport)
        let body = try DeckJSON.decoder().decode(
            SetAgentSettingsRequest.self, from: fixture("set_agent_settings_request"))

        _ = try await client.setAgentSettings(body)

        let request = transport.requests[0]
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.url?.path, "/v2/agent-settings")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertEqual(
            try JSONValue.parse(request.httpBody!),
            try JSONValue.parse(fixture("set_agent_settings_request")))
    }

    func testFailures() async throws {
        let apiError = try fixture("api_error_forbidden")
        let transport = FakeTransport([
            .status(403, apiError),
            .status(502, Data("bad gateway".utf8)),
            .status(200, Data("{}".utf8)),
            .failure(.notConnectedToInternet),
        ])
        let client = DeckAPIClient(baseURL: base, transport: transport)

        var errors: [DeckClientError] = []
        for _ in 0..<4 {
            do {
                _ = try await client.coordinators()
                XCTFail("失敗しない")
            } catch let error as DeckClientError {
                errors.append(error)
            }
        }

        XCTAssertEqual(errors[0], .api(try DeckJSON.decoder().decode(ApiError.self, from: apiError)))
        XCTAssertEqual(errors[1], .http(status: 502))
        guard case .decode = errors[2] else { return XCTFail("\(errors[2])") }
        guard case .offline = errors[3] else { return XCTFail("\(errors[3])") }
    }

    func testSendCoordinatorMessagePostsToCorrectPath() async throws {
        let transport = FakeTransport([.status(200, try fixture("coordinator_send_outcome"))])
        let client = DeckAPIClient(baseURL: base, transport: transport)
        let body = SendRequest(text: "確認です", attachments: nil, interrupt: nil, idempotency_key: "key-1")

        let outcome = try await client.sendCoordinatorMessage("coord-abc", body)

        let request = transport.requests[0]
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.url?.path, "/v2/coordinators/coord-abc/messages")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertEqual(
            try JSONValue.parse(request.httpBody!),
            try JSONValue.parse(DeckJSON.encoder().encode(body)))
        XCTAssertEqual(outcome.session, "c0ffee00-1111-4222-8333-444455556666")
    }

    // 省通信モードでは thumbnail だけを取る（media 本体は取らない）ことを、エンドポイントで確認。
    func testReportThumbnailUsesOwnEndpoint() async throws {
        let thumbData = Data("thumbnail-bytes".utf8)
        let transport = FakeTransport([.status(200, thumbData)])
        let client = DeckAPIClient(baseURL: base, transport: transport)

        let result = try await client.reportThumbnail("r-00000000-0000")

        XCTAssertEqual(result, thumbData)
        XCTAssertEqual(transport.requests.count, 1)
        XCTAssertEqual(transport.requests[0].url?.path, "/v2/reports/r-00000000-0000/thumbnail")
        XCTAssertNotEqual(transport.requests[0].url?.path, "/v2/reports/r-00000000-0000/media")
    }
}
