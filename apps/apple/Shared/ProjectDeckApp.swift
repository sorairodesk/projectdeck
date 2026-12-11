import DeckKit
import OSLog
import SwiftUI

private let appLog = Logger(subsystem: "projectdeck", category: "app-perf")

@main
struct ProjectDeckApp: App {
    init() { appLog.info("app-launch") }

    var body: some Scene {
        WindowGroup {
            RootView()
        }
        #if os(macOS)
            // Orca の窓は Deck 本体と別のウィンドウにする。
            Window("Orca", id: OrcaWindowRoot.windowID) {
                OrcaWindowRoot()
            }
        #endif
    }
}

/// 接続先の設定を読み、設定が変わったらモデルを作り直す。
struct RootView: View {
    @AppStorage(SettingsKey.address) var address = ServerSettings.defaultAddress
    @AppStorage(SettingsKey.usesSample) var usesSample = ServerSettings.defaultUsesSample
    /// トークンは Keychain にあり、変えたことはこの数で知る。
    @AppStorage(SettingsKey.tokenRevision) var tokenRevision = 0

    var body: some View {
        ModelHost(settings: ServerSettings(address: address, usesSample: usesSample, token: TokenStore.load()))
            .id("\(usesSample)|\(address)|\(tokenRevision)")
            .deckTheme()
    }
}

enum SettingsKey {
    static let address = "serverAddress"
    static let usesSample = "usesSample"
    static let tokenRevision = "tokenRevision"
}

/// モデルを持ち、前面にある間だけサービスから受け続ける。
struct ModelHost: View {
    @State var model: DeckModel
    /// Orca の窓の状態。Deck の一覧の案内と、iPhone の Orca タブで使う。
    @State var orca: OrcaModel
    @State var network = NetworkWatcher()
    @State var attempt = 0
    @Environment(\.scenePhase) var scenePhase

    init(settings: ServerSettings) {
        let (model, orcaCache) = Self.makeModel(settings)
        _model = State(initialValue: model)
        _orca = State(initialValue: OrcaModel(client: settings.orcaClient(), cache: orcaCache))
    }

    private struct RunKey: Equatable {
        let active: Bool
        let saver: Bool
        let attempt: Int
    }

    var body: some View {
        TimelineView(.periodic(from: .now, by: 30)) { context in
            content.environment(\.deckNow, context.date)
        }
        .environment(model)
        .environment(orca)
        .task(id: RunKey(active: scenePhase != .background, saver: model.saver, attempt: attempt)) {
            if scenePhase != .background {
                await model.run()
            }
        }
        .onChange(of: network.shouldUseSaver, initial: true) { _, active in
            // 省データモードか費用のかかる回線を検出したら省データに切り替える（#47）。
            // 手動でオフにした場合、次に回線の状態が変わるまで自動切り替えを再発火しない。
            let forceSaver = ProcessInfo.processInfo.arguments.contains("-saver")
            if forceSaver || active {
                model.saver = true
                model.saverReason = forceSaver ? "テスト" : network.saverReason
            } else {
                model.saver = false
                model.saverReason = nil
            }
        }
        .alert("失敗しました", isPresented: noticeShown) {
            Button("閉じる", role: .cancel) {}
        } message: {
            Text(model.notice ?? "")
        }
    }

    private var content: some View {
        VStack(spacing: 0) {
            ConnectionBanner(reconnect: { attempt += 1 })
            #if os(macOS)
                MacRootView()
            #else
                PhoneRootView()
            #endif
        }
    }

    private var noticeShown: Binding<Bool> {
        Binding(get: { model.notice != nil }, set: { if !$0 { model.notice = nil } })
    }

    private static func makeModel(_ settings: ServerSettings) -> (DeckModel, OrcaOverviewCache?) {
        if settings.usesSample {
            return (DeckModel(client: SampleTransport.client(), isSample: true), nil)
        }
        // 設定の画面は読める接続先だけを保存する。まだ入れていなければ届かない場所につなぎ、オフラインと出す。
        let url = ServerSettings.url(from: settings.address) ?? ServerSettings.fallbackURL
        let directory = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        var snapshotCache: SnapshotCache?
        var tagsCache: MessageTagsCache?
        var orcaCache: OrcaOverviewCache?
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            snapshotCache = SnapshotCache(directory: directory, server: url)
            tagsCache = MessageTagsCache(directory: directory, server: url)
            orcaCache = OrcaOverviewCache(directory: directory, server: url)
        } catch {}
        let model = DeckModel(
            client: settings.client(),
            cache: snapshotCache,
            messageTagsCache: tagsCache)
        return (model, orcaCache)
    }
}
