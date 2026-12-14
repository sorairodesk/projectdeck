import DeckKit
import SwiftUI

/// 接続先と表示の設定。
struct SettingsView: View {
    @Environment(DeckModel.self) var model
    @Environment(\.dismiss) var dismiss
    @AppStorage(SettingsKey.address) var savedAddress = ServerSettings.defaultAddress
    @AppStorage(SettingsKey.usesSample) var savedUsesSample = ServerSettings.defaultUsesSample
    @AppStorage(Appearance.settingsKey) var appearance = Appearance.dark
    @AppStorage(CodeFont.settingsKey) var codeFont = CodeFont.standard.rawValue
    @AppStorage(Density.settingsKey) var density = Density.standard.rawValue
    @AppStorage(SettingsKey.tokenRevision) var tokenRevision = 0
    @State var address = ""
    @State var usesSample = ServerSettings.defaultUsesSample
    @State var token = ""

    #if os(macOS)
        static let isMac = true
    #else
        static let isMac = false
    #endif

    /// 保存した名前と選択欄をつなぐ。この端末にない字体は標準として出す。
    private var densitySelection: Binding<Density> {
        Binding(get: { Density.stored(density) }, set: { density = $0.rawValue })
    }

    private var codeFontSelection: Binding<CodeFont> {
        Binding(get: { CodeFont.stored(codeFont, isMac: Self.isMac) }, set: { codeFont = $0.rawValue })
    }

    var body: some View {
        @Bindable var model = model
        NavigationStack {
            Form {
                Section {
                    Toggle("見本のデータを表示", isOn: $usesSample).tint(Theme.select)
                    TextField("接続先（アドレス:ポート）", text: $address)
                        .autocorrectionDisabled()
                        #if os(iOS)
                            .textInputAutocapitalization(.never)
                            .keyboardType(.URL)
                        #endif
                } header: {
                    Text("接続先")
                } footer: {
                    Text(
                        isValid
                            ? "本番の Deck の Tailscale のアドレスとポート（例：100.x.x.x:18765）を入れます。" : "接続先の形を読めません。")
                }
                .deckRow()
                Section {
                    SecureField("トークン", text: $token)
                        .autocorrectionDisabled()
                        #if os(iOS)
                            .textInputAutocapitalization(.never)
                        #endif
                } header: {
                    Text("API のトークン")
                } footer: {
                    Text("サービスにトークンを設定しているときに入れます（Web の /login で入れるものと同じ）。この端末の Keychain にだけ置きます。")
                }
                .deckRow()
                Section("通信") {
                    Toggle("通信量を抑える", isOn: $model.saver).tint(Theme.select)
                }
                .deckRow()
                DeviceSection()
                Section("エージェント") {
                    NavigationLink {
                        AgentSettingsView()
                    } label: {
                        Label("モデルと推論の設定", systemImage: "cpu")
                    }
                }
                .deckRow()
                // 外観は選んだ時点で保存し、すぐに変わる。
                Section {
                    Picker("外観", selection: $appearance) {
                        ForEach(Appearance.allCases, id: \.self) { Text($0.label).tag($0) }
                    }
                    Picker("表示の密度", selection: densitySelection) {
                        ForEach(Density.allCases, id: \.self) { Text($0.label).tag($0) }
                    }
                    Picker("コードの字体", selection: codeFontSelection) {
                        ForEach(CodeFont.choices(isMac: Self.isMac), id: \.self) { font in
                            Text(font.label).font(Font.code(font, style: .body)).tag(font)
                        }
                    }
                } header: {
                    Text("表示")
                } footer: {
                    Text("この端末にだけ保存します。表示の密度は一覧の余白と補足の項目だけを変え、判断待ちの答える欄はいつも全部出します。文字の大きさは端末の「テキストサイズを変更」（Dynamic Type）に合わせます。")
                }
                .deckRow()
            }
            .formStyle(.grouped)
            .deckScreen()
            .inlineTitle("設定")
            .task { await model.loadDevices() }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("閉じる") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存") {
                        savedAddress = address
                        savedUsesSample = usesSample
                        if token != TokenStore.load() {
                            TokenStore.save(token)
                            tokenRevision += 1
                        }
                        dismiss()
                    }
                    .disabled(!isValid)
                }
            }
        }
        .frame(minWidth: 360, minHeight: 320)
        // シートを開いたまま外観を変えても、この画面が追従するようにする。
        .preferredColorScheme(appearance.colorScheme)
        .onAppear {
            address = savedAddress
            usesSample = savedUsesSample
            token = TokenStore.load()
        }
    }

    private var isValid: Bool { ServerSettings.url(from: address) != nil }
}

/// 端末ごとの「開発に使える」の印。Mac の印を立てると、新しい作業用のセッションはその Mac の Claude で動く。
/// 携帯の印は「使っていいよ」で、bot から頼まれたときは判断待ちにも出る。
private struct DeviceSection: View {
    @Environment(DeckModel.self) var model

    var body: some View {
        Section {
            if let list = model.devices {
                if list.devices.isEmpty {
                    Text("サービスの設定（devices）に端末がありません。")
                        .foregroundStyle(.secondary)
                }
                ForEach(list.devices, id: \.id) { device in
                    Toggle(isOn: binding(device)) {
                        Label {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(device.name)
                                Text(Self.caption(device))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            }
                        } icon: {
                            Image(systemName: Self.icon(device.kind))
                        }
                    }
                    .tint(Theme.select)
                }
            } else {
                ProgressView()
            }
        } header: {
            Text("開発に使う端末")
        } footer: {
            Text(footer)
        }
        .deckRow()
    }

    private var footer: String {
        guard let list = model.devices else { return "" }
        if let host = list.work_host, let device = list.devices.first(where: { $0.id == host }) {
            return "新しい作業は \(device.name) で動きます。動いている作業は、OFF にしても止めません。"
        }
        return "使える Mac がないときは、新しい作業はサービスの PC で動きます。"
    }

    private func binding(_ device: Device) -> Binding<Bool> {
        Binding(
            get: { device.available },
            set: { on in Task { await model.setDeviceAvailable(device.id, available: on) } })
    }

    static func caption(_ device: Device) -> String {
        if device.kind == .phone {
            return "使っていいよ：ON の間、bot は承認を待たずに作業を始めます"
        }
        return device.runs_sessions
            ? "ON の間、新しい作業はこの端末の Claude で動きます"
            : "印だけ（この端末では Claude を動かしません）"
    }

    static func icon(_ kind: DeviceKind) -> String {
        switch kind {
        case .mac: return "laptopcomputer"
        case .phone: return "iphone"
        case .other: return "desktopcomputer"
        }
    }
}

/// 右上の dot と設定の入口。
private struct DeckToolbar: ViewModifier {
    @State var showsSettings = false
    @State var showsDot = false
    @State private var dotPath: [AppRoute] = []

    func body(content: Content) -> some View {
        content
            .toolbar {
                ToolbarItemGroup(placement: .primaryAction) {
                    Button("統括 bot", systemImage: "smallcircle.filled.circle") { showsDot = true }
                    Button("設定", systemImage: "gearshape") { showsSettings = true }
                }
            }
            .sheet(isPresented: $showsSettings) {
                SettingsView()
            }
            .sheet(isPresented: $showsDot) {
                NavigationStack(path: $dotPath) {
                    CoordinatorListView(open: { dotPath.append($0) })
                        .navigationDestination(for: AppRoute.self) { route in
                            RouteView(route: route, open: { dotPath.append($0) })
                        }
                        .toolbar {
                            ToolbarItem(placement: .cancellationAction) {
                                Button("閉じる") { showsDot = false }
                            }
                        }
                }
            }
    }
}

extension View {
    func deckToolbar() -> some View {
        modifier(DeckToolbar())
    }
}
