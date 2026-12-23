import Foundation

/// 費用の台帳（`GET /v2/cost-ledger`）の見せ方。Web の `cost_ledger` と同じ文言にする。
public enum CostPresentation {
    /// 作業の詳細に出す、その Track の期間の費用（#229 の③）。台帳の Track の行から作る。
    /// 「12/7〜12/13：$1.23・ターン 5・セッション 2（Deck の費用の 12.5%）」。この期間に動いて
    /// いなければ「12/7〜12/13：この Track で Deck が動かした分はない」。
    public static func trackCostLine(
        _ ledger: CostLedger, track: TrackId, timeZone: TimeZone = .current
    ) -> String {
        let lastDay = ledger.until.addingTimeInterval(-1)
        let period = "\(monthDay(ledger.since, timeZone: timeZone))〜\(monthDay(lastDay, timeZone: timeZone))"
        guard let row = ledger.by_track.first(where: { $0.track == track && $0.tally.turns > 0 }) else {
            return "\(period)：この Track で Deck が動かした分はない"
        }
        let permille = share(row.tally, of: ledger.total)
        return "\(period)：\(usd(row.tally.cost_micro_usd))・ターン \(row.tally.turns)・セッション \(row.tally.sessions)"
            + "（Deck の費用の \(permille / 10).\(permille % 10)%）"
    }

    /// 金額が API の単価での目安だという注記。
    public static let estimateNote = "Claude Code がターンごとに出す API の単価での目安。サブスクリプションの請求とは一致しない"

    /// 100万分の1ドルを「$18.42」にする。$1,000 からはドルまで（「$1,235」）。1セント未満で 0 でなければ「$0.01 未満」。
    public static func usd(_ micro: Int64) -> String {
        let micro = max(micro, 0)
        if micro == 0 { return "$0" }
        let cents = (micro + 5_000) / 10_000
        if cents == 0 { return "$0.01 未満" }
        if cents >= 100_000 { return "$\(grouped((cents + 50) / 100))" }
        let rest = cents % 100
        return "$\(grouped(cents / 100)).\(rest < 10 ? "0" : "")\(rest)"
    }

    /// 合計に占める割合（千分率）。金額がなければトークンで比べる。
    public static func share(_ part: CostTally, of total: CostTally) -> Int64 {
        let (numerator, whole) = total.cost_micro_usd > 0
            ? (part.cost_micro_usd, total.cost_micro_usd)
            : (tokens(part), tokens(total))
        guard whole > 0 else { return 0 }
        return min(max(numerator, 0) * 1000 / whole, 1000)
    }

    /// 「12/7」。
    public static func monthDay(_ date: Date, timeZone: TimeZone = .current) -> String {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = timeZone
        let parts = calendar.dateComponents([.month, .day], from: date)
        return "\(parts.month ?? 0)/\(parts.day ?? 0)"
    }

    private static func tokens(_ tally: CostTally) -> Int64 {
        tally.input_tokens + tally.output_tokens + tally.cache_read_tokens
    }

    private static func grouped(_ value: Int64) -> String {
        let digits = Array(String(value))
        var out = ""
        for (index, digit) in digits.enumerated() {
            if index > 0 && (digits.count - index) % 3 == 0 { out.append(",") }
            out.append(digit)
        }
        return out
    }
}
