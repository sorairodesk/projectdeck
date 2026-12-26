import Foundation

/// 企画1つのモデルと推論の強さの選択。`nil` は継承（#864）。Web の `models::Choice` と同じ決め方にする。
/// 選べる値はサービスの応答（`AgentDefaults`）だけから作り、アプリには一覧を持たない。
public struct AgentChoice: Sendable, Equatable {
    public var model: String?
    public var effort: Effort?

    public init(model: String? = nil, effort: Effort? = nil) {
        self.model = model
        self.effort = effort
    }

    /// 保存してある設定。なければ、どちらも継承。
    public init(saved: AgentSettings?) {
        self.init(model: saved?.model, effort: saved?.effort)
    }

    /// モデルの選択肢。今のモデルが一覧になければ（前の版の名前など）、それも足して選んだまま見せる。
    public func modelOptions(_ defaults: AgentDefaults?) -> [String] {
        let known = defaults?.models.map(\.model) ?? []
        guard let model, !known.contains(model) else { return known }
        return known + [model]
    }

    /// 推論の強さの選択肢。今の値が選べる中になければ、それも足す。
    public func effortOptions(_ defaults: AgentDefaults?) -> [Effort] {
        let allowed = Self.allowedEfforts(defaults, model: model)
        guard let effort, !allowed.contains(effort) else { return allowed }
        return allowed + [effort]
    }

    /// モデルを選び直す。新しいモデルで選べない推論の強さは、継承に戻す。
    public func choosing(model: String?, _ defaults: AgentDefaults?) -> AgentChoice {
        let allowed = Self.allowedEfforts(defaults, model: model)
        return AgentChoice(model: model, effort: effort.flatMap { allowed.contains($0) ? $0 : nil })
    }

    /// `model` で選べる推論の強さ。継承のときと、一覧にないモデルのときは、共通の選択肢。
    private static func allowedEfforts(_ defaults: AgentDefaults?, model: String?) -> [Effort] {
        guard let defaults else { return [] }
        return defaults.models.first { $0.model == model }?.efforts ?? defaults.efforts
    }
}

/// 選び直してから、保存した値が届くまでの手元の選択（#864）。直していない間は、保存してある値を追いかける。
public struct AgentChoiceEdit: Sendable, Equatable {
    private var picked: AgentChoice?

    public init() {}

    /// 画面に出す値。
    public func shown(saved: AgentChoice) -> AgentChoice {
        picked ?? saved
    }

    /// 選び直した。今出している値と同じなら何もせず `false`。違えば覚えて `true`（保存を送る）。
    public mutating func pick(_ next: AgentChoice, saved: AgentChoice) -> Bool {
        guard next != shown(saved: saved) else { return false }
        picked = next
        return true
    }

    /// 保存してある値が変わった（この画面の保存が届いたか、ほかの端末で変わった）か、保存できなかった。
    /// 保存してある値に戻す。
    public mutating func reset() {
        picked = nil
    }
}
