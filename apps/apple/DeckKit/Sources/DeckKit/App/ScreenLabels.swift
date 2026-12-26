import Foundation

/// 画面に出す短い文字と、画面を組み立てずに決められる判定（Shared の画面から移した）。
extension Presentation {
    /// 看板の企画の行の数。「作業中 N・Todo N・Preview N」の順。
    public static func projectCounts(_ project: ProjectId, state: DeckState) -> String {
        [Column.inProgress, .todo, .preview]
            .map { "\(columnTitle($0)) \(state.works(of: project, in: $0).count)" }
            .joined(separator: "・")
    }

    /// 看板のカードの PR の札。
    public static func prLabel(_ pr: PrRef) -> String {
        switch pr.state {
        case .draft: return "Draft #\(pr.number)"
        case .open: return "PR #\(pr.number)"
        case .merged: return "マージ済み #\(pr.number)"
        case .closed: return "閉じた PR #\(pr.number)"
        }
    }

    /// 報告のリンク。一覧では番号だけ、報告の詳細では `owner/name` を前に付ける。
    public static func reportLinkLabel(_ link: ReportLink, withRepo: Bool) -> String {
        let prefix = withRepo ? "\(link.repo.owner)/\(link.repo.name) " : ""
        switch link.kind {
        case .issue: return "\(prefix)#\(link.number)"
        case .pullRequest: return "\(prefix)PR #\(link.number)"
        }
    }

    /// スレッドの動画を保存するときの拡張子。知らない種類は mp4。
    public static func videoFileExtension(for contentType: String) -> String {
        switch contentType {
        case "video/mp4": return "mp4"
        case "video/quicktime": return "mov"
        case "video/x-m4v": return "m4v"
        default: return "mp4"
        }
    }

    /// スレッドの動画の大きさ。1 MB 以上は小数1桁の MB、それより小さいと整数の KB（`byteSize` とは形が違う）。
    public static func threadMediaSize(_ bytes: UInt32) -> String {
        let mb = Double(bytes) / 1_048_576
        if mb >= 1 {
            return String(format: "%.1f MB", mb)
        } else {
            let kb = Double(bytes) / 1024
            return String(format: "%.0f KB", kb)
        }
    }

    /// 設定の「開発に使う端末」の行の説明。
    public static func deviceCaption(_ device: Device) -> String {
        if device.kind == .phone {
            return "使っていいよ：ON の間、bot は承認を待たずに作業を始めます"
        }
        return device.runs_sessions
            ? "ON の間、新しい作業はこの端末の Claude で動きます"
            : "印だけ（この端末では Claude を動かしません）"
    }

    /// 「使っていいよ」が立っている間、いつ自動で切れるか（#1653）。切れる時刻がないか、もう過ぎていれば `nil`。
    public static func deviceOffLine(_ device: Device, now: Date, timeZone: TimeZone = .current) -> String? {
        guard let at = device.off_at, device.isOn(at: now) else { return nil }
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = timeZone
        let part = calendar.dateComponents([.month, .day, .hour, .minute], from: at)
        let time = String(format: "%d/%d %d:%02d", part.month ?? 0, part.day ?? 0, part.hour ?? 0, part.minute ?? 0)
        return "\(time) に自動で OFF になります。続けるときは、いちど OFF にしてから ON にすると、そこからまた7日です。"
    }

    /// 設定の「開発に使う端末」の行のアイコン（SF Symbols の名前）。
    public static func deviceIcon(_ kind: DeviceKind) -> String {
        switch kind {
        case .mac: return "laptopcomputer"
        case .phone: return "iphone"
        case .other: return "desktopcomputer"
        }
    }

    /// 推論の強さの表示名。
    public static func effortLabel(_ effort: Effort) -> String {
        switch effort {
        case .low: return "low"
        case .medium: return "medium"
        case .high: return "high"
        case .xhigh: return "xhigh"
        case .max: return "max"
        }
    }
}

extension Device {
    /// `now` に印が立っているか。受け取ってから時間がたち、自動で下りる時刻を過ぎていれば立っていない
    /// （deck-api の `Device::is_on` と同じ）。
    public func isOn(at now: Date) -> Bool {
        available && (off_at.map { now < $0 } ?? true)
    }
}

extension DeckState {
    /// エージェントの設定の画面に出す、モデルか推論の強さを持つセッション（並びはそのまま）。
    public var sessionsWithAgentSettings: [AgentSession] {
        sessions.filter { $0.model != nil || $0.effort != nil }
    }
}

extension DeckModel {
    /// 看板のカードの色。作業のセッションのうち、色の分かる最初のもの。なければ不明。
    public func plateTone(of work: WorkRef, state: DeckState, now: Date) -> PlateTone {
        let tones = state.sessions(work: work).map { status(of: $0, now: now).badge.plate }
        return tones.first { $0 != .unknown } ?? .unknown
    }
}
