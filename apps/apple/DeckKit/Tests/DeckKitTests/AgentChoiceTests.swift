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

    func testTheShownValueFollowsTheSavedOneUntilItIsPicked() {
        var edit = AgentChoiceEdit()
        let (old, new) = (AgentChoice(model: "opus", effort: .high), AgentChoice(model: "haiku"))
        XCTAssertEqual(edit.shown(saved: old), old)
        // 開いている間にほかの端末で変わっても、直していなければ、その値になる。
        XCTAssertEqual(edit.shown(saved: new), new)

        // 出している値と同じなら送らない（開いただけ、同じものを選んだだけ）。
        XCTAssertFalse(edit.pick(old, saved: old))
        // 選んだら送り、保存が届くまでは選んだ値を出す。
        XCTAssertTrue(edit.pick(new, saved: old))
        XCTAssertEqual(edit.shown(saved: old), new)
        XCTAssertFalse(edit.pick(new, saved: old))
        // 保存が届く前に前の値へ戻すときも送る。
        XCTAssertTrue(edit.pick(old, saved: old))

        // 保存した値が届いたか、保存できなかったら、保存してある値に戻る。
        edit.reset()
        XCTAssertEqual(edit.shown(saved: new), new)
    }

    /// 保存できたかを画面に返す（できなければ、選んだ値を元に戻す）。
    @MainActor
    func testTheModelSaysWhetherTheSettingsWereSaved() async throws {
        let transport = FakeTransport([.status(200, try fixture("agent_settings"))])
        let model = DeckModel(client: DeckAPIClient(baseURL: URL(string: "http://deck.example")!, transport: transport))
        let saved = await model.setAgentSettings(.project("p"), model: "opus", effort: .high)
        XCTAssertTrue(saved)
        let refused = await model.setAgentSettings(.project("p"), model: "opus", effort: .high)
        XCTAssertFalse(refused)
        XCTAssertNotNil(model.notice)
    }

    @MainActor
    func testTheSampleHasModelsToChooseFrom() async {
        let model = DeckModel(client: SampleTransport.client(), isSample: true)
        await model.loadAgentDefaults()
        XCTAssertEqual(AgentChoice().modelOptions(model.agentDefaults), ["opus", "sonnet", "haiku"])
        XCTAssertNil(model.notice)
    }
}
