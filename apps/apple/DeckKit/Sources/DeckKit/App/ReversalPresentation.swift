import Foundation

/// 判断待ちの戻しやすさ（#268）の見せ方。戻しやすさは判断を出した側が書く（`reversal`）。
///
/// - すぐ戻せる：今のまま答える。
/// - 期限つきで戻せる：いつまで戻せるかと戻し方を出す。期限を過ぎていれば戻せないものとして扱う。
/// - 戻せない：答えを選んだあと、戻し方（通したあとの手当て）を見せて、もう一度押して決める。
public enum ReversalPresentation {
    /// 札の色の強さ。
    public enum Tone: Sendable, Equatable {
        case plain
        case caution
        case danger
    }

    /// 札に出す言葉と色。
    public struct Badge: Sendable, Equatable {
        public let text: String
        public let tone: Tone
    }

    public static func label(_ reversibility: Reversibility) -> String {
        switch reversibility {
        case .instant: return "すぐ戻せる"
        case .windowed: return "期限つきで戻せる"
        case .irreversible: return "戻せない"
        }
    }

    /// 札。戻しやすさが書かれていなければ出さない。期限を過ぎた「期限つき」は「戻せない（期限切れ）」。
    public static func badge(_ plan: ReversalPlan?, now: Date) -> Badge? {
        guard let plan else { return nil }
        switch plan.reversibility {
        case .instant: return Badge(text: label(.instant), tone: .plain)
        case .windowed:
            if isExpired(plan, now: now) { return Badge(text: "戻せない（期限切れ）", tone: .danger) }
            return Badge(text: label(.windowed), tone: .caution)
        case .irreversible: return Badge(text: label(.irreversible), tone: .danger)
        }
    }

    /// 期限の1行（「12月20日 9:30 まで戻せる」「12月8日 18:30 に戻せる期限を過ぎた」）。期限つきだけ。
    public static func deadlineLine(_ plan: ReversalPlan?, now: Date, timeZone: TimeZone = .current) -> String? {
        guard let plan, plan.reversibility == .windowed else { return nil }
        guard let until = plan.until else { return "戻せる期限が書かれていません" }
        let when = "\(IdeaTriagePresentation.monthDay(until, timeZone: timeZone)) \(Presentation.clock(until, timeZone: timeZone))"
        return until > now ? "\(when) まで戻せる" : "\(when) に戻せる期限を過ぎた"
    }

    /// 戻し方の見出しと中身。戻せない判断では、通したあとに傷を小さくする手が書かれる。
    /// すぐ戻せる判断で書かれていなければ出さない。期限つき・戻せないで書かれていなければ、欠けていると出す。
    public static func howLine(_ plan: ReversalPlan?) -> String? {
        guard let plan else { return nil }
        let how = plan.how?.trimmingCharacters(in: .whitespacesAndNewlines)
        let heading = plan.reversibility == .irreversible ? "通したあとの手当て" : "戻し方"
        if let how, !how.isEmpty { return "\(heading)：\(how)" }
        return plan.reversibility == .instant ? nil : "\(heading)が書かれていません"
    }

    /// 期限つきで期限を過ぎた。
    public static func isExpired(_ plan: ReversalPlan, now: Date) -> Bool {
        plan.reversibility == .windowed && (plan.until.map { $0 <= now } ?? false)
    }

    /// 戻せないものとして扱う（戻せない、または期限を過ぎた期限つき）。
    public static func isIrreversible(_ plan: ReversalPlan?, now: Date) -> Bool {
        guard let plan else { return false }
        return plan.reversibility == .irreversible || isExpired(plan, now: now)
    }

    /// この答えを送る前に、もう一度押して確かめるか。戻せない判断を通す答えだけ。
    /// 拒否と取り下げは何も通さないので確かめない。
    public static func needsSecondConfirm(_ item: AttentionItem, answer: AttentionAnswer, now: Date) -> Bool {
        guard isIrreversible(item.reversal, now: now) else { return false }
        switch answer {
        case .deny, .dismiss: return false
        case .choice, .text, .allow: return true
        }
    }

    /// 確かめの題。
    public static let confirmTitle = "この判断は戻せません"

    /// 確かめの本文。選んだ答えと、通したあとの手当て（戻し方）を出す。
    public static func confirmMessage(_ item: AttentionItem, answer: AttentionAnswer, now: Date) -> String {
        var lines = ["選んだ答え：\(Presentation.answerLabel(answer, options: item.options))"]
        if let plan = item.reversal, isExpired(plan, now: now) {
            lines.append("戻せる期限を過ぎているので、通したあとは戻せません。")
        } else {
            lines.append("通したあとは戻せません。")
        }
        if let how = howLine(item.reversal) { lines.append(how) }
        return lines.joined(separator: "\n")
    }

    /// 確かめで決めるボタン。
    public static let confirmButton = "戻せないと分かって決める"
}
