import Foundation
import Network
import Observation

/// 回線の状態を見て、省データを使うべきかを判定する。
@MainActor
@Observable
final class NetworkWatcher {
    /// iOS の省データモードが ON。
    private(set) var isConstrained = false
    /// 通信量や費用のかかる回線（モバイルデータ通信・テザリング）。
    private(set) var isExpensive = false
    @ObservationIgnored private let monitor = NWPathMonitor()

    /// 省データに切り替えるべき状態か。
    var shouldUseSaver: Bool { isConstrained || isExpensive }

    /// 省データに切り替えた理由の短い説明。`shouldUseSaver` が `false` のときは `nil`。
    var saverReason: String? {
        if isConstrained { return "省データモード" }
        if isExpensive { return "モバイル回線" }
        return nil
    }

    init() {
        monitor.pathUpdateHandler = { [weak self] path in
            let constrained = path.isConstrained
            let expensive = path.isExpensive
            Task { @MainActor in
                self?.isConstrained = constrained
                self?.isExpensive = expensive
            }
        }
        monitor.start(queue: DispatchQueue(label: "projectdeck.network"))
    }

    deinit {
        monitor.cancel()
    }
}
