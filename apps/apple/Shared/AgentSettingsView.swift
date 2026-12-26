import DeckKit
import SwiftUI

/// モデルと推論の強さの設定。役割の既定と、企画・セッションの上書きを表示・変更する。
struct AgentSettingsView: View {
    @Environment(DeckModel.self) var model

    var body: some View {
        Form {
            defaultsSection
            if let state = model.state {
                projectsSection(state)
                sessionsSection(state)
            }
        }
        .formStyle(.grouped)
        .deckScreen()
        .inlineTitle("モデルと推論")
        .task { await model.loadAgentDefaults() }
    }

    // MARK: - 役割の既定（読み取り専用）

    @ViewBuilder private var defaultsSection: some View {
        if let defaults = model.agentDefaults {
            Section("役割の既定") {
                RoleDefaultRow(label: "会話用", roleDefault: defaults.chat)
                RoleDefaultRow(label: "作業用", roleDefault: defaults.work)
                RoleDefaultRow(label: "統括 bot", roleDefault: defaults.coordinator)
            }
        } else {
            Section("役割の既定") {
                Text(model.isOnline ? "読み込んでいます" : "接続を待っています")
                    .foregroundStyle(Theme.ink2)
            }
        }
    }

    // MARK: - 企画の設定

    private func projectsSection(_ state: DeckState) -> some View {
        let projects = state.projects
        return Group {
            if !projects.isEmpty {
                Section("企画の設定") {
                    ForEach(projects, id: \.id) { project in
                        let current = state.agentSettings.first {
                            $0.target == .project(project.id)
                        }
                        ProjectSettingsRow(
                            projectName: project.name,
                            target: .project(project.id),
                            current: current,
                            roleDefault: model.agentDefaults?.work
                        )
                    }
                }
            }
        }
    }

    // MARK: - セッションの設定（実際のモデル・推論を表示）

    private func sessionsSection(_ state: DeckState) -> some View {
        let sessions = state.sessionsWithAgentSettings
        return Group {
            if !sessions.isEmpty {
                Section("セッションの実際の設定") {
                    ForEach(sessions, id: \.id) { session in
                        SessionModelRow(session: session, state: state)
                    }
                }
            }
        }
    }
}

// MARK: - 役割の既定の行（読み取り専用）

private struct RoleDefaultRow: View {
    let label: String
    let roleDefault: RoleDefault

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(label).fontWeight(.medium)
            HStack(spacing: 12) {
                Text(roleDefault.model).font(.caption.monospaced()).foregroundStyle(Theme.ink2)
                if let effort = roleDefault.effort {
                    Text(Presentation.effortLabel(effort)).font(.caption).foregroundStyle(Theme.ink2)
                } else {
                    Text("推論の強さ：既定").font(.caption).foregroundStyle(Theme.ink2)
                }
            }
        }
        .padding(.vertical, 2)
    }
}

// MARK: - 企画の設定の行（編集可能）

private struct ProjectSettingsRow: View {
    let projectName: String
    let target: SettingsTarget
    let current: AgentSettings?
    let roleDefault: RoleDefault?

    @Environment(DeckModel.self) var model
    /// 選び直している間だけの手元の選択。直していない間は、保存してある値を追いかける（#864）。
    @State private var edit = AgentChoiceEdit()
    @State private var saving = false

    private var saved: AgentChoice { AgentChoice(saved: current) }
    private var shown: AgentChoice { edit.shown(saved: saved) }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(projectName).fontWeight(.medium)
                Spacer()
                if saving { ProgressView().scaleEffect(0.7) }
            }
            Picker("モデル", selection: modelSelection) {
                Text(inheritedModelLabel).tag(String?.none)
                ForEach(shown.modelOptions(model.agentDefaults), id: \.self) { m in
                    Text(m).tag(String?.some(m))
                }
            }
            .pickerStyle(.menu)
            Picker("推論の強さ", selection: effortSelection) {
                Text(inheritedEffortLabel).tag(Effort?.none)
                ForEach(shown.effortOptions(model.agentDefaults), id: \.self) { e in
                    Text(Presentation.effortLabel(e)).tag(Effort?.some(e))
                }
            }
            .pickerStyle(.menu)
        }
        .padding(.vertical, 2)
        // 選べる値を読めるまでと、保存している間は選び直せない。
        .disabled(saving || model.agentDefaults == nil)
        // 保存が届いたときも、ほかの端末で変わったときも、保存してある値に合わせる。
        .onChange(of: saved) { _, _ in edit.reset() }
    }

    // 選んだときだけ保存する。画面を開いたときや、保存してある値が変わったときには送らない。
    private var modelSelection: Binding<String?> {
        Binding(get: { shown.model }, set: { save(shown.choosing(model: $0, model.agentDefaults)) })
    }

    private var effortSelection: Binding<Effort?> {
        Binding(get: { shown.effort }, set: { save(AgentChoice(model: shown.model, effort: $0)) })
    }

    private var inheritedModelLabel: String {
        "継承 (\(roleDefault?.model ?? "既定"))"
    }

    private var inheritedEffortLabel: String {
        if let e = roleDefault?.effort { return "継承 (\(Presentation.effortLabel(e)))" }
        return "継承 (既定)"
    }

    private func save(_ next: AgentChoice) {
        guard edit.pick(next, saved: saved) else { return }
        saving = true
        Task {
            if await !model.setAgentSettings(target, model: next.model, effort: next.effort) {
                edit.reset()
            }
            saving = false
        }
    }
}

// MARK: - セッションの実際のモデル・推論を表示

private struct SessionModelRow: View {
    let session: AgentSession
    let state: DeckState

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(state.title(of: session)).fontWeight(.medium)
            HStack(spacing: 12) {
                if let m = session.model {
                    Text(m).font(.caption.monospaced()).foregroundStyle(Theme.ink2)
                }
                if let e = session.effort {
                    Text(Presentation.effortLabel(e)).font(.caption).foregroundStyle(Theme.ink2)
                }
            }
        }
        .padding(.vertical, 2)
    }
}
