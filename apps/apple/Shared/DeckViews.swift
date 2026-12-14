import DeckKit
import SwiftUI

private struct SourceLines: View {
    let sources: [SourceStatus]

    var body: some View {
        HStack {
            ForEach(sources, id: \.self) { source in
                Text(Presentation.sourceLine(source))
                    .foregroundStyle(source.state == .failed ? Theme.red : Theme.ink2)
                if source != sources.last {
                    Spacer()
                }
            }
        }
        .font(.caption)
    }
}

/// 企画のアイコン（小）。
private struct ProjectIcon: View {
    let projectID: ProjectId
    @Environment(DeckModel.self) var model

    var body: some View {
        Group {
            if let data = model.projectIcons[projectID],
               let uiImage = PlatformImage(data: data)
            {
                Image(platformImage: uiImage)
                    .resizable()
                    .scaledToFill()
                    .frame(width: 36, height: 36)
                    .clipShape(RoundedRectangle(cornerRadius: 8))
            }
        }
        .task(id: projectID) { await model.loadProjectIcon(projectID) }
    }
}

/// 二層 Deck の上の層：企画。Active と非アクティブの2段。
struct DeckView: View {
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now
    /// 表示の密度（#238）。一覧の間隔と、補足の項目を出すか。
    @AppStorage(Density.settingsKey) private var densityRaw = Density.standard.rawValue
    private var density: Density { Density.stored(densityRaw) }
    @State private var showsInactive = false

    var body: some View {
        Group {
#if os(macOS)
            macBody
#else
            phoneBody
#endif
        }
        .deckScreen()
        .navigationTitle("Deck")
        .refreshable { await model.refreshSources() }
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                HStack(spacing: 6) {
                    Button("Idea", systemImage: "lightbulb") { open(.ideas) }
                        .help("Idea の一覧")
                    Button("bot", systemImage: "dot.radiowaves.right") { open(.coordinatorList) }
                        .help("統括 bot の一覧")
                }
            }
        }
    }

    // MARK: - iPhone: 縦一覧（Active / 非アクティブ）

    private var phoneBody: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: density.listSpacing(10)) {
                if let state = model.state {
                    SourceLines(sources: state.sources)
                    let active = state.activeProjects
                    let inactive = state.inactiveProjects
                    ColumnHeading("アクティブ", count: active.count, tone: .unknown)
                    ForEach(active, id: \.id) { project in
                        projectCard(project, state: state)
                    }
                    DisclosureGroup(
                        isExpanded: $showsInactive,
                        content: {
                            ForEach(inactive, id: \.id) { project in
                                projectCard(project, state: state)
                            }
                        },
                        label: {
                            ColumnHeading("非アクティブ", count: inactive.count, tone: .unknown)
                        }
                    )
                } else {
                    Text("まだ取得していません").foregroundStyle(Theme.ink2)
                }
            }
            .padding(14)
        }
    }

    // MARK: - Mac: 横並び（Active / 非アクティブ）

    private var macBody: some View {
        ScrollView([.horizontal, .vertical]) {
            if let state = model.state {
                HStack(alignment: .top, spacing: 20) {
                    VStack(alignment: .leading, spacing: density.listSpacing(10)) {
                        let active = state.activeProjects
                        ColumnHeading("アクティブ", count: active.count, tone: .unknown)
                        ForEach(active, id: \.id) { project in
                            projectCard(project, state: state)
                        }
                    }
                    .frame(minWidth: 260, maxWidth: 320, alignment: .top)
                    VStack(alignment: .leading, spacing: density.listSpacing(10)) {
                        let inactive = state.inactiveProjects
                        ColumnHeading("非アクティブ", count: inactive.count, tone: .unknown)
                        ForEach(inactive, id: \.id) { project in
                            projectCard(project, state: state)
                        }
                    }
                    .frame(minWidth: 260, maxWidth: 320, alignment: .top)
                }
                .padding(14)
            } else {
                Text("まだ取得していません").foregroundStyle(Theme.ink2).padding(14)
            }
        }
    }

    // MARK: - カード

    private func projectCard(_ project: ProjectSummary, state: DeckState) -> some View {
        let waiting = state.openAttention(project: project.id).count
        return VStack(alignment: .leading, spacing: 6) {
            Button {
                open(.project(project.id))
            } label: {
                HStack(alignment: .top, spacing: 10) {
                    if project.icon_version != nil {
                        ProjectIcon(projectID: project.id)
                    }
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            if let priority = project.priority {
                                TagView(text: Presentation.priorityLabel(priority))
                            }
                            if waiting > 0 {
                                WaitingLine(text: "判断待ち \(waiting)")
                            }
                            Spacer()
                            if let updated = project.updated_at {
                                Text(Presentation.relative(updated, now: now))
                                    .font(.caption).foregroundStyle(Theme.ink2)
                            }
                        }
                        Text(project.name).font(.title3.weight(.semibold))
                        ForEach(project.repos ?? [], id: \.self) { repo in
                            Text("\(repo.owner)/\(repo.name)").font(.caption).foregroundStyle(Theme.ink2)
                        }
                        Text(counts(project.id, state: state)).font(.caption).foregroundStyle(Theme.ink2)
                        TagList(project.tags, limit: 6)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            Divider().overlay(Theme.line)
            EntryRow {
                Button("Claude に相談", systemImage: "bubble.left") {
                    consult(project.id, state: state)
                }
                .buttonStyle(EntryButtonStyle(kind: .chat))
                ProjectDotButton(projectID: project.id, open: open)
            }
        }
        .plateStyle(.unknown, strength: 0.5)
    }

    private func counts(_ project: ProjectId, state: DeckState) -> String {
        [DeckKit.Column.inProgress, .todo, .preview]
            .map { "\(Presentation.columnTitle($0)) \(state.works(of: project, in: $0).count)" }
            .joined(separator: "・")
    }

    private func consult(_ project: ProjectId, state: DeckState) {
        if let chat = state.sessions(projectOnly: project).first(where: { $0.role == .chat }) {
            open(.session(chat.id))
            return
        }
        Task {
            if let started = await model.startChat(project: project) {
                open(.session(started))
            }
        }
    }
}

private let mainColumns: [DeckKit.Column] = [.idea, .todo, .inProgress, .preview]

/// 二層 Deck の下の層：作業。全列を縦に並べる。
struct ProjectView: View {
    let projectID: ProjectId
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now
    /// 表示の密度（#238）。一覧の間隔と、補足の項目を出すか。
    @AppStorage(Density.settingsKey) private var densityRaw = Density.standard.rawValue
    private var density: Density { Density.stored(densityRaw) }
    @State private var showsDone = false
    @State private var togglingActive = false
    @State private var enqueueTarget: EnqueueTarget?
    @State private var triageTarget: IdeaTriageTarget?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: density.listSpacing(10)) {
                if let state = model.state {
                    iconAndActiveRow(state)
                    MergeQueueSection(projectID: projectID)
                    ForEach(mainColumns, id: \.self) { col in
                        let works = state.works(of: projectID, in: col)
                        if !works.isEmpty {
                            ColumnHeading(col, count: works.count)
                            ForEach(works, id: \.work) { work in
                                workCard(work, state: state)
                            }
                        }
                    }
                    if showsDone {
                        let done = state.works(of: projectID, in: .done)
                        if !done.isEmpty {
                            ColumnHeading(.done, count: done.count)
                            ForEach(done, id: \.work) { work in
                                workCard(work, state: state)
                            }
                        }
                    }
                    chats(state)
                    ProgressSectionView(projectID: projectID, open: open)
                }
            }
            .padding(14)
        }
        .deckScreen()
        .enqueueConfirmation($enqueueTarget, model: model)
        .sheet(item: $triageTarget) { target in
            NavigationStack {
                IdeaTriageSheet(target: target)
            }
            .frame(minWidth: 320, minHeight: 360)
        }
        .inlineTitle(model.state?.project(projectID)?.name ?? "企画")
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Menu {
                    Toggle("Done を表示", isOn: $showsDone)
                } label: {
                    Label("表示", systemImage: "ellipsis.circle")
                }
            }
        }
    }

    @ViewBuilder private func iconAndActiveRow(_ state: DeckState) -> some View {
        if let project = state.project(projectID) {
            HStack(spacing: 12) {
                if let data = model.projectIcons[projectID],
                   let img = PlatformImage(data: data)
                {
                    Image(platformImage: img)
                        .resizable()
                        .scaledToFill()
                        .frame(width: 56, height: 56)
                        .clipShape(RoundedRectangle(cornerRadius: 10))
                }
                VStack(alignment: .leading, spacing: 4) {
                    Text(project.name).font(.title3.weight(.semibold))
                    HStack {
                        Button {
                            Task {
                                togglingActive = true
                                defer { togglingActive = false }
                                await model.setProjectActive(projectID, active: !project.active)
                            }
                        } label: {
                            Label(
                                project.active ? "アクティブ" : "非アクティブ",
                                systemImage: project.active ? "checkmark.circle.fill" : "circle"
                            )
                            .font(.subheadline)
                        }
                        .buttonStyle(.bordered)
                        .disabled(togglingActive)
                        if togglingActive { ProgressView().scaleEffect(0.7) }
                    }
                }
                Spacer()
            }
            .padding(.bottom, 4)
            ProjectIconView(projectID: projectID)
        }
    }

    private func workCard(_ summary: WorkSummary, state: DeckState) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("#\(String(summary.work.issue))")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Theme.accent(.column(summary.column)))
                // 提案したエージェント（Muse など）の札。Web の看板と同じく、番号の隣に置く（#464）。
                // 詰めるときは補足として畳む（#238）。開いた作業の詳細には出る。
                if density.showsDetails, let proposer = state.proposedBy(summary) {
                    TagView(text: proposer)
                }
                if let priority = summary.priority {
                    TagView(text: Presentation.priorityLabel(priority))
                }
                if let queue = state.queueBadge(summary) {
                    TagView(text: queue)
                }
                if !state.openAttention(work: summary.work).isEmpty {
                    WaitingLine(text: "判断待ち")
                }
            }
            Text(summary.title).font(.headline)
            // Idea の精査の勧めと保留の期限の札（#480）。Web の看板と同じく、サービスが決めた値を描くだけ。
            if let idea = state.cardIdea(summary) {
                HStack(spacing: 6) { IdeaTriageTags(idea: idea) }
            }
            if density.showsDetails {
                TagList(summary.tags, limit: 3)
            }
            Divider().overlay(Theme.line)
            EntryRow {
                Button("要件", systemImage: "doc.text") { open(.work(summary.work)) }
                    .buttonStyle(EntryButtonStyle(kind: .requirements))
                if let pr = summary.pr, let url = URL(string: pr.url) {
                    Link(destination: url) {
                        Label(prLabel(pr), systemImage: "arrow.triangle.pull")
                    }
                    .buttonStyle(EntryButtonStyle(kind: .pr))
                }
                if state.queueBadge(summary) == nil, let pr = state.enqueueable(summary.work) {
                    Button("キューに入れる", systemImage: "arrow.triangle.merge") {
                        enqueueTarget = EnqueueTarget(project: projectID, pr: pr, title: summary.title)
                    }
                    .buttonStyle(EntryButtonStyle(kind: .pr))
                    .disabled(!model.isOnline)
                }
                if let track = state.triageTrack(summary) {
                    Button("保留", systemImage: "moon.zzz") {
                        triageTarget = IdeaTriageTarget(track: track, title: summary.title, kind: .hold)
                    }
                    .buttonStyle(EntryButtonStyle(kind: .requirements))
                    .disabled(!model.isOnline)
                    Button("見送り", systemImage: "xmark.circle") {
                        triageTarget = IdeaTriageTarget(track: track, title: summary.title, kind: .decline)
                    }
                    .buttonStyle(EntryButtonStyle(kind: .requirements))
                    .disabled(!model.isOnline)
                }
                ForEach(state.sessions(work: summary.work), id: \.id) { session in
                    Button("Claude・\(model.status(of: session, now: now).badge.label)", systemImage: "bubble.left") {
                        open(.session(session.id))
                    }
                    .buttonStyle(EntryButtonStyle(kind: .chat))
                }
                Menu {
                    Button("作業用", systemImage: "terminal") {
                        startWork(summary.work)
                    }
                    Button("会話用", systemImage: "bubble.left") {
                        startChat(summary.work)
                    }
                } label: {
                    Label("Claude で始める", systemImage: "plus.bubble")
                }
                .buttonStyle(EntryButtonStyle(kind: .chat))
                .disabled(!model.isOnline)
            }
        }
        .plateStyle(tone(of: summary.work, state: state))
    }

    private func startWork(_ work: WorkRef) {
        Task {
            if let id = await model.startSession(role: .work, work: work) {
                open(.session(id))
            }
        }
    }

    private func startChat(_ work: WorkRef) {
        Task {
            if let id = await model.startSession(role: .chat, work: work) {
                open(.session(id))
            }
        }
    }

    private func tone(of work: WorkRef, state: DeckState) -> PlateTone {
        let tones = state.sessions(work: work).map { model.status(of: $0, now: now).badge.plate }
        return tones.first { $0 != .unknown } ?? .unknown
    }

    private func prLabel(_ pr: PrRef) -> String {
        switch pr.state {
        case .draft: return "Draft #\(pr.number)"
        case .open: return "PR #\(pr.number)"
        case .merged: return "マージ済み #\(pr.number)"
        case .closed: return "閉じた PR #\(pr.number)"
        }
    }

    @ViewBuilder private func chats(_ state: DeckState) -> some View {
        let sessions = state.sessions(projectOnly: projectID)
        if !sessions.isEmpty {
            Text("企画の会話").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink2)
            ForEach(sessions, id: \.id) { session in
                Button {
                    open(.session(session.id))
                } label: {
                    SessionRow(session: session, state: state)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .plateStyle(model.status(of: session, now: now).badge.plate)
            }
        }
    }
}

/// Issue と PR の本文を読む。
struct WorkDetailView: View {
    let work: WorkRef
    @Environment(DeckModel.self) var model
    @State private var detail: WorkDetail?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                if let detail {
                    Text(detail.summary.title).font(.title3.weight(.semibold))
                    // 一覧で「詰める」にすると畳む補足（提案した人・付け札、#238）は、開いた先ではいつも出す。
                    let proposer = model.state?.proposedBy(detail.summary)
                    if proposer != nil || !CardTags.visible(detail.summary.tags, limit: 6).isEmpty {
                        HStack(spacing: 6) {
                            if let proposer { TagView(text: proposer) }
                            TagList(detail.summary.tags, limit: 6)
                        }
                    }
                    Text("GitHub \(Presentation.clock(detail.fetched_at)) 取得")
                        .font(.caption)
                        .foregroundStyle(Theme.ink2)
                    MarkdownBody(content: detail.body_markdown)
                    if let triage = detail.summary.triage {
                        IdeaTriageSection(triage: triage)
                    }
                    if let card = model.state?.trackCard(for: work) {
                        Divider()
                        TrackCostSection(track: card.track.id)
                    }
                    if let pr = detail.pr {
                        Divider()
                        Text("PR #\(String(pr.pr.number)) \(pr.title)").font(.headline)
                        MarkdownBody(content: pr.body_markdown)
                        ForEach(pr.files, id: \.path) { file in
                            Text("\(file.path)　+\(file.additions) −\(file.deletions)").codeFont(.caption)
                        }
                    }
                } else {
                    Text(model.isOnline ? "読み込んでいます" : "接続が戻ると読み込みます").foregroundStyle(Theme.ink2)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(14)
        }
        .deckScreen()
        .inlineTitle("#\(work.issue)")
        .onAppear {
            // キャッシュがあれば接続を待たずに前回の内容を出す。
            if detail == nil { detail = model.workDetailCache[work] }
        }
        .task(id: model.isOnline) {
            if model.isOnline {
                detail = await model.workDetail(work)
            }
        }
    }
}
