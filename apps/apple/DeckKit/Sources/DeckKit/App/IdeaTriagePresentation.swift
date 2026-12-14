import Foundation

/// Idea の列のカードで、精査を見て保留・見送りを決める（#163 の Swift 側、#480）。
extension DeckState {
    /// カードに出す Idea の精査の勧めと保留の期限。Idea の列の作業で、つないだ看板のカードに値があるときだけ。
    /// サービスが表示の時点で決めた値をそのまま使い、保留中かを決め直さない。
    public func cardIdea(_ work: WorkSummary) -> CardIdea? {
        guard work.column == .idea, let idea = trackCard(for: work.work)?.display?.idea else { return nil }
        if idea.recommend == nil && idea.held_until == nil { return nil }
        return idea
    }

    /// 保留・見送りを決められる Track。Idea の列にある作業の、Idea の列にあるつないだ Track。
    /// ほかの列の Track はサービスが `Conflict` で断るので、ボタンを出さない。
    public func triageTrack(_ work: WorkSummary) -> TrackId? {
        guard work.column == .idea, let card = trackCard(for: work.work), card.track.column == .idea else {
            return nil
        }
        return card.track.id
    }
}

public enum IdeaTriagePresentation {
    /// 理由の長さの上限（文字数）。deck-api の `TRIAGE_REASON_MAX_CHARS` と同じ。
    public static let reasonLimit = 2000

    /// 「精査：採用を勧める」の形の札。
    public static func recommendLabel(_ recommend: IdeaRecommendation) -> String {
        switch recommend {
        case .adopt: return "精査：採用を勧める"
        case .hold: return "精査：保留を勧める"
        case .decline: return "精査：見送りを勧める"
        }
    }

    /// 「12月20日まで保留」の形の札。
    public static func heldLabel(_ until: Date, timeZone: TimeZone = .current) -> String {
        "\(monthDay(until, timeZone: timeZone))まで保留"
    }

    /// 「12月20日」の形の日付。
    public static func monthDay(_ date: Date, timeZone: TimeZone = .current) -> String {
        let parts = calendar(timeZone).dateComponents([.month, .day], from: date)
        return "\(parts.month ?? 0)月\(parts.day ?? 0)日"
    }

    /// 選んだ日の、利用者の地域でのその日の 0 時。送るときに UTC の時刻になる。
    public static func holdUntil(day: Date, timeZone: TimeZone = .current) -> Date {
        calendar(timeZone).startOfDay(for: day)
    }

    /// 日付を選ばせるときの、選べるいちばん早い日（明日の 0 時）。今日の 0 時は今より前なので、サービスが断る。
    public static func earliestHoldDay(now: Date, timeZone: TimeZone = .current) -> Date {
        let cal = calendar(timeZone)
        return cal.date(byAdding: .day, value: 1, to: cal.startOfDay(for: now)) ?? now
    }

    /// 日付を選ばせるときの、はじめに選んでおく日（1週間後）。
    public static func defaultHoldDay(now: Date, timeZone: TimeZone = .current) -> Date {
        let cal = calendar(timeZone)
        return cal.date(byAdding: .day, value: 7, to: cal.startOfDay(for: now)) ?? now
    }

    /// 前後の空白を除いた理由。空なら省く。
    public static func reason(_ text: String) -> String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    /// 理由の文字数（サービスと同じく Unicode のスカラー値で数える）。
    public static func reasonLength(_ text: String) -> Int {
        reason(text)?.unicodeScalars.count ?? 0
    }

    /// 理由が長すぎて送れないときの一言。送れるなら `nil`。
    public static func reasonProblem(_ text: String) -> String? {
        let length = reasonLength(text)
        return length > reasonLimit ? "理由は \(reasonLimit) 字までです（今 \(length) 字）" : nil
    }

    /// 保留の判断。日付は選んだ日の 0 時にする。
    public static func hold(day: Date, reason text: String, timeZone: TimeZone = .current) -> TriageDecision {
        .hold(TriageHold(until: holdUntil(day: day, timeZone: timeZone), reason: reason(text)))
    }

    /// 見送りの判断。
    public static func decline(reason text: String) -> TriageDecision {
        .decline(TriageDecline(reason: reason(text)))
    }

    /// 精査の書き手と時刻（「muse・12月10日 9:38」）。Web の作業の画面と同じく、書き手の名前は目印のまま出す。
    public static func reviewNote(_ review: IdeaReview, timeZone: TimeZone = .current) -> String {
        let when = "\(monthDay(review.at, timeZone: timeZone)) \(Presentation.clock(review.at, timeZone: timeZone))"
        guard let by = review.by, !by.isEmpty else { return when }
        return "\(by)・\(when)"
    }

    /// 保留の記録の一行（「12月20日に戻す保留を置いた（12月14日）」）。続いているかは看板のカードの札が出す。
    public static func holdNote(_ hold: IdeaHold, timeZone: TimeZone = .current) -> String {
        "\(monthDay(hold.until, timeZone: timeZone))に戻す保留を置いた（\(monthDay(hold.at, timeZone: timeZone))）"
    }

    private static func calendar(_ timeZone: TimeZone) -> Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = timeZone
        return calendar
    }
}
