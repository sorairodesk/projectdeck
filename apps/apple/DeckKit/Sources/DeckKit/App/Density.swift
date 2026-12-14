import Foundation

/// 表示の密度（#238）。Web の `theme::Density`（#642）と同じ3つ・同じ値にする。
///
/// 変えるのは一覧のカードと行の余白、一覧の間隔、補足の項目を出すかだけ。押す場所の大きさと
/// 文字の大きさは変えない（文字の大きさは Dynamic Type に任せる）。判断待ちの答える欄は、
/// どの密度でも全部出す。選んだ値はこの端末にだけ残す。
public enum Density: String, CaseIterable, Sendable {
    /// 余白を詰め、補足の項目を畳む。たくさんを見渡すとき。
    case compact
    /// 今までどおり。
    case standard
    /// 余白を広げる。1件ずつ読むとき。
    case focus

    public static let settingsKey = "density"

    public var label: String {
        switch self {
        case .compact: return "詰める（補足は畳む）"
        case .standard: return "標準"
        case .focus: return "集中（ゆったり・全部開く）"
        }
    }

    /// 保存した値から読む。読めないときは標準。
    public static func stored(_ raw: String?) -> Density {
        raw.flatMap(Density.init(rawValue:)) ?? .standard
    }

    /// カード（板・プレート）の内側の余白。Web の `--card-pad`。
    public var cardPadding: CGFloat {
        switch self {
        case .compact: return DesignSpace.s4
        case .standard: return DesignSpace.s5
        case .focus: return DesignSpace.s6
        }
    }

    /// 行の余白。Web の `--row-pad`。
    public var rowPadding: CGFloat {
        switch self {
        case .compact: return DesignSpace.s3
        case .standard: return DesignSpace.s4
        case .focus: return DesignSpace.s5
        }
    }

    /// 一覧の間隔の倍率。Web の `--list-scale`。
    public var listScale: CGFloat {
        switch self {
        case .compact: return 0.5
        case .standard: return 1
        case .focus: return 1.5
        }
    }

    /// 一覧の間隔。標準の間隔に倍率を掛ける。
    public func listSpacing(_ standard: CGFloat) -> CGFloat {
        standard * listScale
    }

    /// 一覧で補足の項目（Track カードの付け札・提案した人、判断待ちの行の推奨の案、スレッドの写真）を
    /// 出すか。詰めるときだけ畳む。開いた先の画面ではいつも出す。
    public var showsDetails: Bool { self != .compact }
}
