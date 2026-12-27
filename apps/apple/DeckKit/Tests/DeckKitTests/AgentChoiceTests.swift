import Foundation
import XCTest

@testable import DeckKit

/// 企画のモデルと推論の強さの選び方（#864）。Web の models.rs と同じ場合を見る。
final class AgentChoiceTests: XCTestCase {
    private let defaults = AgentDefaults(
        chat: RoleDefault(model: "sonnet", effort: nil), work: RoleDefault(model: "sonnet", effort: nil),
        coordinator: RoleDefault(model: "opus", effort: .high),
        models: [
            ModelChoice(model: "opus", efforts: [.low, .medium, .high, .xhigh, .max]),
            ModelChoice(model: "haiku", efforts: [.low, .medium]),
        ],
        efforts: [.low, .medium, .high])

    func testChoicesComeFromTheServiceAndKeepASavedNameThatIsGone() {
        XCTAssertEqual(AgentChoice().modelOptions(defaults), ["opus", "haiku"])
        XCTAssertEqual(AgentChoice(model: "opus").modelOptions(defaults), ["opus", "haiku"])
        XCTAssertEqual(AgentChoice(model: "old-model").modelOptions(defaults), ["opus", "haiku", "old-model"])
        // 選べる値をまだ読めていなくても、保存してある値は見せる。
        XCTAssertEqual(AgentChoice(model: "opus").modelOptions(nil), ["opus"])
        XCTAssertEqual(AgentChoice(effort: .max).effortOptions(nil), [.max])

        XCTAssertEqual(AgentChoice(model: "haiku").effortOptions(defaults), [.low, .medium])
        XCTAssertEqual(AgentChoice(model: "haiku", effort: .max).effortOptions(defaults), [.low, .medium, .max])
        XCTAssertEqual(AgentChoice().effortOptions(defaults), [.low, .medium, .high])
        XCTAssertEqual(AgentChoice(model: "old-model").effortOptions(defaults), [.low, .medium, .high])
    }

    func testAnEffortTheNewModelLacksGoesBackToInherit() {
        let choice = AgentChoice(model: "opus", effort: .max)
        XCTAssertEqual(choice.choosing(model: "haiku", defaults), AgentChoice(model: "haiku"))
        XCTAssertEqual(
            AgentChoice(model: "opus", effort: .low).choosing(model: "haiku", defaults),
            AgentChoice(model: "haiku", effort: .low))
        XCTAssertEqual(choice.choosing(model: nil, defaults), AgentChoice())
    }

    private func snapshot(rev: Rev, model: String) throws -> FakeTransport.Reply {
        var object = try XCTUnwrap(JSONSerialization.jsonObject(with: fixture("state_snapshot")) as? [String: Any])
        object["rev"] = rev
        object["agent_settings"] = [["target": ["kind": "project", "data": "p"], "model": model]]
        return .status(200, try JSONSerialization.data(withJSONObject: object))
    }

    private func changed(rev: Rev, model: String) -> IncomingEnvelope {
        IncomingEnvelope(
            rev: rev, at: date("2026-12-26T00:00:00Z"),
            event: .known(.agentSettingsUpdated(AgentSettings(target: .project("p"), model: model, effort: nil))))
    }

    @MainActor
    private func shown(_ model: DeckModel) -> AgentChoice {
        AgentChoice(saved: model.state?.agentSettings.first { $0.target == .project("p") })
    }

    /// 保存したら、出来事を待たずに今の値を取り直す。取り直したあとに遅れて届いた前の変更では、戻らない。
    /// ほかの端末のあとからの変更は追いかける。
    @MainActor
    func testASavedChoiceIsReadBackAndLateEventsDoNotUndoIt() async throws {
        let transport = FakeTransport([
            try snapshot(rev: 100, model: "opus"), .status(200, try fixture("agent_settings")),
            try snapshot(rev: 102, model: "haiku"),
        ])
        let model = DeckModel(client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport))
        await model.refresh(full: true)
        XCTAssertEqual(shown(model), AgentChoice(model: "opus"))

        let saved = await model.saveAgentChoice(.project("p"), AgentChoice(model: "haiku"))
        XCTAssertTrue(saved)
        XCTAssertEqual(transport.requests.compactMap { $0.url?.path }, ["/v2/state", "/v2/agent-settings", "/v2/state"])
        XCTAssertEqual(shown(model), AgentChoice(model: "haiku"))

        model.apply(changed(rev: 101, model: "sonnet"))
        XCTAssertEqual(shown(model), AgentChoice(model: "haiku"))
        model.apply(changed(rev: 102, model: "haiku"))
        XCTAssertEqual(shown(model), AgentChoice(model: "haiku"))
        model.apply(changed(rev: 103, model: "opus"))
        XCTAssertEqual(shown(model), AgentChoice(model: "opus"))
    }

    /// 保存のすぐあとにほかの端末が元へ戻していれば、選んだ値ではなく今の値を出す。
    @MainActor
    func testTheCurrentValueWinsOverTheChoiceThatWasJustSaved() async throws {
        let transport = FakeTransport([
            try snapshot(rev: 100, model: "opus"), .status(200, try fixture("agent_settings")),
            try snapshot(rev: 102, model: "opus"),
        ])
        let model = DeckModel(client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport))
        await model.refresh(full: true)
        await model.saveAgentChoice(.project("p"), AgentChoice(model: "sonnet"))
        XCTAssertEqual(shown(model), AgentChoice(model: "opus"))
        XCTAssertTrue(model.isOnline)
    }

    /// 保存も取り直しもできなければ、つながらない扱いになる（画面は選べなくする）。
    @MainActor
    func testAFailedSaveKeepsTheSavedValueAndGoesOffline() async throws {
        let transport = FakeTransport([try snapshot(rev: 100, model: "opus")])
        let model = DeckModel(client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport))
        await model.refresh(full: true)
        let saved = await model.saveAgentChoice(.project("p"), AgentChoice(model: "sonnet"))
        XCTAssertFalse(saved)
        XCTAssertNotNil(model.notice)
        XCTAssertFalse(model.isOnline)
        XCTAssertEqual(shown(model), AgentChoice(model: "opus"))
    }

    @MainActor
    func testTheSampleHasModelsToChooseFrom() async {
        let model = DeckModel(client: SampleTransport.client(), isSample: true)
        await model.loadAgentDefaults()
        XCTAssertEqual(AgentChoice().modelOptions(model.agentDefaults), ["fable", "opus", "sonnet", "haiku"])
        XCTAssertNil(model.notice)
    }
}
