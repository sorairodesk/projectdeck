import Foundation
import Observation

/// サービスとの接続の状態。
public enum ConnectionStatus: Sendable, Equatable {
    case connecting
    case online
    /// 届かない。前回の表示を残す。
    case offline(reason: String)
}

/// 画面が持つ状態と操作。iPhone と Mac で共通。
@MainActor
@Observable
public final class DeckModel {
    public private(set) var state: DeckState?
    public private(set) var connection: ConnectionStatus = .connecting
    /// 状態を最後にサービスから受けた時刻。
    public private(set) var lastFetched: Date?
    /// 全体の流れ。新しい順。
    public private(set) var timeline: [TimelineEntry] = []
    public private(set) var conversations: [SessionId: Conversation] = [:]
    /// 作業の詳細のキャッシュ。起動直後や接続待ちでも前回の内容を出す。
    public private(set) var workDetailCache: [WorkRef: WorkDetail] = [:]
    /// 保存した Idea の一覧。新しい順。
    public private(set) var ideas: [Idea] = []
    /// 企画の進捗のページ。企画ごとにキャッシュ。
    public private(set) var progressPages: [ProjectId: ProgressPage] = [:]
    /// スレッドの一覧。企画ごとにキャッシュ。
    public private(set) var threadListPages: [ProjectId: ThreadListPage] = [:]
    /// スレッドの詳細（投稿一覧）。スレッドごとにキャッシュ。
    public private(set) var threadPages: [ThreadId: ThreadPage] = [:]
    @ObservationIgnored private var thumbnailCache: [ReportId: Data] = [:]
    @ObservationIgnored private var threadPostThumbnailCache: [ThreadPostId: Data] = [:]
    /// 役割ごとの既定。画面で保存すると変わるので、設定の画面を開いたときに読む。
    public private(set) var agentDefaults: AgentDefaults?
    /// 開発に使う端末と、その「開発に使える」の印。設定画面を開いたときに読む。
    public private(set) var devices: DeviceList?
    /// 会話の最新のページの `ETag`。変わっていなければ本文を受け取らない。
    @ObservationIgnored private var messageTags: [SessionId: String] = [:]
    /// dot のセッション ID から coordinator ID への対応。ConversationView が送信経路を選ぶために使う。
    public private(set) var coordinatorSessions: [SessionId: CoordinatorId] = [:]
    /// 閉じた判断待ち。新しい順。このアプリで閉じたものと、サービスから読んだもの（`loadResolved`）。
    public private(set) var resolved: [AttentionItem] = []
    /// 「この組から外す」で、似た判断待ちの候補から外したもの（#711）。この端末の、アプリを開いているあいだだけ。
    public private(set) var mergeExcluded: Set<AttentionId> = []
    /// 「似た N 件にも同じ答えを送る」を入れた判断待ち（#711）。既定は切。
    public private(set) var mergeForwardOn: Set<AttentionId> = []
    /// 最後に似た判断待ちへまとめて送った結果（#711）。利用者が閉じるまで出す。
    public private(set) var forwardReport: AttentionMerge.ForwardReport?
    /// 企画のアイコン画像のキャッシュ。
    public private(set) var projectIcons: [ProjectId: Data] = [:]
    /// つながらずに送れていない判断待ちへの答え（#219②）。待った順。この端末の中だけに残す。
    public private(set) var answerQueue = AnswerQueue()
    /// 待ち行列から送ったが、受け付けられなかった答え。新しい順。利用者が消すまで出す。
    public private(set) var undeliveredAnswers: [UndeliveredAnswer] = []
    /// つながらずに送れていない文（セッション・bot・スレッドの返信、#219③）。押した順。この端末の中だけに残す。
    public private(set) var outbox = MessageOutbox()
    /// 選んで答えたら、戻し方がないので進められないと断られた判断待ち（`rollback_needed`、#668）。
    /// 答える前から分かるものは [`RollbackGate.refusesChoice`] で見る。この端末の中だけ。
    public private(set) var rollbackRefused: Set<AttentionId> = []
    /// 直前の操作の失敗。画面に出したら `nil` にする。
    public var notice: String?
    /// 省データモードで動いている。途中経過の文字・画像・長いツール出力をサービスから受け取らない（#47）。
    public var saver = false
    /// 省データに切り替えた理由。自動検出時は理由の説明、手動でオフにした場合は `nil`。
    public var saverReason: String? = nil
    @ObservationIgnored private var iconETags: [ProjectId: String] = [:]

    public let isSample: Bool
    @ObservationIgnored private let client: DeckAPIClient
    @ObservationIgnored private let cache: SnapshotCache?
    @ObservationIgnored private let messageTagsCache: MessageTagsCache?
    @ObservationIgnored private let answerQueueStore: AnswerQueueStore?
    @ObservationIgnored private let outboxStore: MessageOutboxStore?
    /// 送り待ちの文を送っている間は `true`。同時に2本流さない（順番が崩れる）。
    @ObservationIgnored private var sendingOutbox = false
    /// 送って応答を待っている文。
    private var deliveringKey: IdempotencyKey?
    /// 一度送って届かず、つながるのを待っている文。前に開いたときに待っていた文も入れる。
    @ObservationIgnored private var waitedKeys: Set<IdempotencyKey> = []
    /// 送り待ちから届いた bot への文の、届いた先のセッション（鍵ごと）。
    /// その場で待っている bot 宛ての文の鍵と、届いた先のセッション。後から送り待ちで届いた文は残さない。
    @ObservationIgnored private var deliveredCoordinatorSessions: [IdempotencyKey: SessionId?] = [:]
    /// 待ち行列を送っている間は `true`。同時に2本流さない（順番が崩れる）。
    @ObservationIgnored private var sendingQueuedAnswers = false
    @ObservationIgnored private let retry: RetryPolicy
    /// 待ち行列に入れた答えのうち、届いたら似た判断待ちへも送るもの（答えた判断待ちと送る中身）。
    @ObservationIgnored private var pendingForwards: [AttentionId: (item: AttentionItem, plan: ForwardPlan)] = [:]
    /// 最後にまとめて送った組の記録（#994）を残している途中のもの。試験が終わりを待つのに使う。
    @ObservationIgnored private(set) var groupRecording: Task<Void, Never>?
    /// 変わったかもしれないと知った回数と、そのうち取り直して読んだところまで。読む間にまた変わったことが分かる。
    private struct Changes {
        private(set) var noted = 0
        private var read = 0
        var isBehind: Bool { read < noted }
        mutating func note() { noted += 1 }
        /// `noted` が `upTo` だったときに頼んだものを読めた。
        mutating func caughtUp(_ upTo: Int) { read = max(read, upTo) }
    }

    /// 開いている、版を確かめる確認の選べる答え（#2176）。
    @ObservationIgnored private var choiceChanges = Changes()
    /// 「回答済み」の答えが渡ったか（#2176）。
    @ObservationIgnored private var handoverChanges = Changes()
    /// 上の2つの取り直しの途中のもの。同時に2本流さない。試験が終わりを待つのにも使う。
    @ObservationIgnored private(set) var approvalReading: Task<Void, Never>?
    /// 最後に取り直した時刻。
    @ObservationIgnored private var approvalReadAt: Date?
    /// 取り直しの間隔（秒）。この間に届いた変化は1回にまとめる。省データでは10倍空ける（Web と同じ）。
    @ObservationIgnored var approvalReadInterval: TimeInterval = 1
    /// 許可が後から選べるようになったか、省かれた内容を読めたばかりの確認。「拒否」のあった所に「許可」が来るので、「拒否」を押そうとしていた指で
    /// 許可しないよう、少しの間だけ押せなくする（Web の `LateAllows` と同じ）。
    public private(set) var lateAllows: Set<AttentionId> = []
    @ObservationIgnored private var lateAllowTimers: [AttentionId: Task<Void, Never>] = [:]
    /// 押せなくしておく時間（秒）。
    @ObservationIgnored var lateAllowDelay: TimeInterval = 1
    /// 閉じた判断待ちをサービスから最後に読んだ時刻。読みすぎないようにする。
    @ObservationIgnored private var resolvedLoadedAt: Date?
    /// 同じ操作のやり直しで同じ鍵を使い、二重に処理されないようにする。
    @ObservationIgnored private var pendingKeys: [String: IdempotencyKey] = [:]
    /// 判断待ちごとの、答えを押した回数。遅れて着いた前の答えの断りを、新しい答えの断りと取り違えない（#90）。
    @ObservationIgnored private var answerPresses: [AttentionId: Int] = [:]
    /// `notice` に出している「答え直してください」の判断待ち。
    @ObservationIgnored private var freshNotice: AttentionId?
    /// 保存のデバウンス用 Task。最後の変更から2秒後に1回だけ書き込む。
    @ObservationIgnored private var saveTask: Task<Void, Never>?

    public init(
        client: DeckAPIClient, cache: SnapshotCache? = nil, messageTagsCache: MessageTagsCache? = nil,
        answerQueueStore: AnswerQueueStore? = nil, outboxStore: MessageOutboxStore? = nil, isSample: Bool = false,
        retry: RetryPolicy = RetryPolicy()
    ) {
        self.client = client
        self.cache = cache
        self.messageTagsCache = messageTagsCache
        self.answerQueueStore = answerQueueStore
        if let saved = answerQueueStore?.load() {
            answerQueue = saved
        }
        self.outboxStore = outboxStore
        if let saved = outboxStore?.load() {
            outbox = saved
            // 送り先ごとの先頭は、送ってみたかもしれない。断られて止まった文は、届いていない。
            waitedKeys = saved.headKeys
        }
        self.isSample = isSample
        self.retry = retry
        if let snapshot = cache?.load() {
            state = DeckState(snapshot)
            lastFetched = snapshot.generated_at
            // 選べる答えの変化を取り直す前に終わっていたかもしれない。版だけが先に進んでいて、添えると「変わっていない」と返る。
            if snapshot.attention.contains(where: { $0.permission?.approval != nil }) { choiceChanges.note() }
        }
        if let saved = messageTagsCache?.load() {
            messageTags = saved
        }
    }

    public var isOnline: Bool { connection == .online }

    /// 画面に出すセッションの状態。届かないとき、観測が古いときは「未確認」にし、最後の状態を添える。
    public func status(of session: AgentSession, now: Date) -> (badge: StatusBadge, last: String?) {
        var freshness = state?.displayFreshness(of: session, now: now) ?? .unobserved
        if case .offline = connection, freshness == .fresh {
            freshness = .stale
        }
        if freshness.isFresh {
            return (Presentation.badge(of: session), nil)
        }
        let last = session.state == .unknown ? nil : "最後は \(Presentation.badge(of: session).label)"
        return (Presentation.unconfirmed, last)
    }

    // MARK: 受信

    /// 取り消されるまで、状態の取得と出来事の受信を続ける。未送信の答えがあれば、つながるたびと
    /// 15秒おきに送る。
    public func run() async {
        async let resending: Void = resendQueuedAnswersPeriodically()
        await receive()
        await resending
    }

    private func receive() async {
        var needsFullFetch = state == nil
        var delay = retry.initial
        while !Task.isCancelled {
            if await refresh(full: needsFullFetch) {
                delay = retry.initial
                // つながったら、待っている答えを先に送る。
                if !answerQueue.isEmpty { await sendQueuedAnswers() }
                if !outbox.isEmpty { await sendOutbox() }
                // 先読みは follow() の SSE が追いつくまでの間に並行して動かす。
                async let prefetch: Void = prefetchWorkDetails()
                needsFullFetch = await follow()
                await prefetch
            }
            if Task.isCancelled { return }
            do {
                try await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            } catch {
                return
            }
            // 届かない間は、間隔を広げて通信を減らす。
            delay = min(delay * 2, retry.maximum)
        }
    }

    /// 全体を取り直す。成功したら `true`。
    @discardableResult
    public func refresh(full: Bool = false) async -> Bool {
        let before = state?.rev
        let changes = choiceChanges.noted
        // 選べる答えが変わったと知らせた出来事で、版だけが先に進んでいる。版を添えると「変わっていない」と返る。
        let known = full || choiceChanges.isBehind ? nil : before
        do {
            let fetched = try await client.state(ifNoneMatch: known)
            let now = Date()
            switch fetched {
            case .changed(let snapshot):
                // 応答を待つ間に出来事で先へ進んでいたら、それより古いスナップショットは使わない。
                if !full, let current = state?.rev, current != before, snapshot.rev < current {
                    changingState { state?.takeApprovals(from: snapshot) }
                    choiceChanges.caughtUp(changes)
                    break
                }
                changingState { state = DeckState(snapshot) }
                choiceChanges.caughtUp(changes)
                saveNow()
                await reloadAfterGap()
            case .notModified:
                state?.confirm(at: now)
            }
            dropClosedFreshAsks()
            lastFetched = now
            connection = .online
            readApprovals()
            return true
        } catch is CancellationError {
            return false
        } catch {
            connection = .offline(reason: Self.describe(error))
            return false
        }
    }

    /// サービスに GitHub を取り直させてから、全体を取り直す。
    public func refreshSources() async {
        // 失敗（古いサービス、オフライン）は、全体の取り直しの結果で画面に出る。
        _ = try? await client.refreshSources()
        // 最終取得の時刻だけが変わると版が進まないので、版を指定しない。
        await refresh(full: true)
    }

    /// 出来事を受け続ける。全体の取り直しが要るときは `true` を返す。
    private func follow() async -> Bool {
        guard let rev = state?.rev else { return true }
        for await item in client.events(since: rev, detail: saver ? .summary : .full, retry: retry) {
            switch item {
            case .connected:
                connection = .online
            case .keepAlive(let time):
                state?.confirm(at: time)
                lastFetched = time
                connection = .online
                // 前の取り直しに失敗していれば、もう一度読む。
                readApprovals()
            case .event(let envelope):
                apply(envelope)
            case .disconnected(let error):
                connection = .offline(reason: Self.describe(error))
            case .resync:
                return true
            case .failed(let error):
                connection = .offline(reason: Self.describe(error))
                return false
            }
        }
        return false
    }

    func apply(_ envelope: IncomingEnvelope) {
        guard case .known(let event) = envelope.event else {
            state?.apply(envelope)
            return
        }
        if case .attentionResolved(let closed) = event,
            let item = state?.attention.first(where: { $0.id == closed.id })
        {
            remember(
                AttentionItem(
                    id: item.id, kind: item.kind, status: closed.status, ask: item.ask, options: item.options,
                    multi_select: item.multi_select, recommended: item.recommended, work: item.work,
                    session: item.session, permission: item.permission, answer: closed.answer,
                    created_at: item.created_at, resolved_at: closed.resolved_at, deadline: nil, on_timeout: nil, premise: nil, replaces: nil, resolution: nil, risk: nil, high_impact: nil, touches_main: nil, by_policy: nil, reversal: nil, suggestion: item.suggestion, display: item.display))
        }
        changingState { state?.apply(envelope) }
        dropClosedFreshAsks()
        lastFetched = Date()

        switch event {
        case .sessionUpdated(let session):
            noteApprovalChange(in: session.id)
        case .messageAppended(let message):
            conversations[message.session]?.insert(message)
        case .messageDelta(let delta):
            conversations[delta.session]?.append(delta)
            return
        case .turnFinished(let turn):
            conversations[turn.session]?.finish(turn.turn_id)
        case .timelineAppended(let entry):
            if !timeline.contains(entry) {
                timeline.insert(entry, at: 0)
            }
        default:
            break
        }
        save()
    }

    /// 会話の出来事を受けた。版を確かめる確認が開いていれば選べる答えが、答えたものが渡っている途中なら渡ったかが、変わった
    /// かもしれないので取り直す（#2176）。どちらも、出来事は会話のものしか届かない（Web も同じところで取り直す）。
    private func noteApprovalChange(in session: SessionId) {
        if state?.attention.contains(where: { $0.session == session && $0.permission?.approval != nil }) ?? false {
            choiceChanges.note()
        }
        if resolved.contains(where: { $0.session == session && $0.handover != .settled }) {
            handoverChanges.note()
        }
        readApprovals()
    }

    /// 閉じた確認に、答えが渡ったかまだ分からないものがあるか。
    private var hasHandingOver: Bool { resolved.contains { $0.handover != .settled } }

    /// 変わったかもしれない確認を取り直す。読んでいる間にまた変わったら、間を空けてもう一度読む。読めなければ、次の
    /// 出来事か、コメント行か、全体の取り直しのときに読む。
    private func readApprovals() {
        guard approvalReading == nil, choiceChanges.isBehind || handoverChanges.isBehind else { return }
        approvalReading = Task {
            defer { approvalReading = nil }
            while choiceChanges.isBehind || handoverChanges.isBehind {
                let interval = approvalReadInterval * (saver ? 10 : 1)
                if let last = approvalReadAt, case let left = interval - Date().timeIntervalSince(last), left > 0 {
                    // 時計が戻っても、長く待たない。
                    try? await Task.sleep(nanoseconds: UInt64(min(left, interval) * 1_000_000_000))
                }
                approvalReadAt = Date()
                // 片方を読めなくても、もう片方は読む。
                var failed = false
                if handoverChanges.isBehind, !(await readResolved()) { failed = true }
                if choiceChanges.isBehind {
                    let changes = choiceChanges.noted
                    if !(state?.attention.contains { $0.permission?.approval != nil } ?? false) {
                        // 待つ間に閉じた。
                        choiceChanges.caughtUp(changes)
                    } else if case .changed(let snapshot)? = try? await client.state(ifNoneMatch: nil) {
                        changingState { state?.takeApprovals(from: snapshot) }
                        choiceChanges.caughtUp(changes)
                        save()
                    } else {
                        failed = true
                    }
                }
                if failed { return }
            }
        }
    }

    /// 状態を替える。許可が後から選べるようになった確認は、少しの間「許可」を押せなくする。
    private func changingState(_ change: () -> Void) {
        let refusing = Set((state?.attention ?? []).filter { !$0.offersAllow }.map(\.id))
        change()
        for item in state?.attention ?? [] where refusing.contains(item.id) && item.offersAllow {
            holdAllow(item.id)
        }
    }

    /// 出たばかりの「許可」を、少しの間押せなくする。
    private func holdAllow(_ id: AttentionId) {
        lateAllows.insert(id)
        lateAllowTimers[id]?.cancel()
        lateAllowTimers[id] = Task {
            do {
                try await Task.sleep(nanoseconds: UInt64(lateAllowDelay * 1_000_000_000))
            } catch {
                return
            }
            lateAllows.remove(id)
            lateAllowTimers[id] = nil
        }
    }

    /// 全体を取り直したときは、開いた会話と全体の流れも取り直す（その間の出来事は届かないため）。
    private func reloadAfterGap() async {
        await withTaskGroup(of: Void.self) { group in
            for id in conversations.keys {
                group.addTask { await self.loadConversation(id) }
            }
            if !timeline.isEmpty {
                group.addTask { await self.loadTimeline() }
            }
            if hasHandingOver {
                handoverChanges.note()
                group.addTask { await self.readResolved() }
            }
        }
    }

    /// 即座に端末へ書き込む（スナップショット取得後など1回の操作に使う）。
    private func saveNow() {
        saveTask?.cancel()
        guard let cache, let snapshot = state?.snapshot else { return }
        do {
            try cache.save(snapshot)
        } catch {
            notice = "端末への保存に失敗しました：\(error.localizedDescription)"
        }
    }

    /// 2秒後に1回だけ端末へ書き込む。SSE 出来事が連続するときのディスク負荷を抑える。
    private func save() {
        guard let cache, let snapshot = state?.snapshot else { return }
        saveTask?.cancel()
        let tagsToSave = messageTags
        saveTask = Task.detached(priority: .background) { [cache, messageTagsCache] in
            do {
                try await Task.sleep(nanoseconds: 2_000_000_000)
            } catch {
                return
            }
            try? cache.save(snapshot)
            try? messageTagsCache?.save(tagsToSave)
        }
    }

    /// In Progress / Preview の作業の詳細を先読みする。
    private func prefetchWorkDetails() async {
        guard let state else { return }
        let refs = state.projects.flatMap { project in
            [DeckKit.Column.inProgress, .preview].flatMap { col in
                state.works(of: project.id, in: col).map(\.work)
            }
        }.filter { workDetailCache[$0] == nil }.prefix(8)
        guard !refs.isEmpty else { return }
        await withTaskGroup(of: Void.self) { group in
            for ref in refs {
                group.addTask { await self.workDetail(ref) }
            }
        }
    }

    // MARK: 読み取り

    public func loadTimeline() async {
        await perform { self.timeline = try await self.client.timeline(limit: 50).entries }
    }

    public func loadConversation(_ id: SessionId) async {
        await perform {
            let tag = self.conversations[id] == nil ? nil : self.messageTags[id]
            // 省データでは1度に受け取る件数も減らす。
            let fetched = try await self.client.latestMessages(
                id, limit: self.saver ? 20 : 50, ifNoneMatch: tag)
            guard case .changed(let page, let etag) = fetched else { return }
            var conversation = self.conversations[id] ?? Conversation()
            // 取り直した最新のページが手元とつながらないときは、作り直す。
            if let last = conversation.messages.last?.seq, let first = page.messages.first?.seq,
                first > last + 1
            {
                conversation = Conversation()
            }
            conversation.merge(page, earlier: false)
            self.conversations[id] = conversation
            self.messageTags[id] = etag
            // ETag を端末に残して次回起動時の取得を省く。
            let tags = self.messageTags
            Task.detached(priority: .background) { [messageTagsCache = self.messageTagsCache] in
                try? messageTagsCache?.save(tags)
            }
        }
    }

    public func loadEarlier(_ id: SessionId) async {
        guard let first = conversations[id]?.firstSeq else { return }
        await perform {
            let page = try await self.client.messages(id, before: first, limit: 50)
            self.conversations[id]?.merge(page, earlier: true)
        }
    }

    @discardableResult
    public func workDetail(_ work: WorkRef) async -> WorkDetail? {
        var detail: WorkDetail?
        await perform {
            let fetched = try await self.client.workDetail(work, detail: self.saver ? .summary : .full)
            self.workDetailCache[work] = fetched
            detail = fetched
        }
        return detail ?? workDetailCache[work]
    }

    /// 作業の詳細の「費用（直近7日）」の1行（#229 の③）。費用の台帳の、この Track の行から作る。
    /// 読めなければ理由を返す（判断待ちの通知には出さない）。
    public func trackCostLine(_ track: TrackId) async -> String {
        do {
            return CostPresentation.trackCostLine(try await client.costLedger(), track: track)
        } catch {
            return "費用の台帳を取得できません：\(Self.describe(error))"
        }
    }

    public func fetchCoordinatorList() async -> [Coordinator]? {
        var result: [Coordinator]?
        await perform {
            result = try await self.client.coordinators().coordinators
            // 一覧の取得時に dot のセッション ID と coordinator ID の対応を作る。
            // sendToCoordinator の前にセッションを開いても coordinator 経由で送れるようにする。
            if let list = result {
                for c in list {
                    if let s = c.session { self.coordinatorSessions[s] = c.id }
                }
            }
        }
        return result
    }

    public func coordinatorDetail(_ id: CoordinatorId) async -> CoordinatorDetail? {
        var detail: CoordinatorDetail?
        await perform {
            detail = try await self.client.coordinator(id)
            if let s = detail?.coordinator.session {
                self.coordinatorSessions[s] = id
            }
        }
        return detail
    }

    public func loadIdeas() async {
        await perform { self.ideas = try await self.client.ideas().ideas }
    }

    public func loadProgress(_ project: ProjectId) async {
        await perform { self.progressPages[project] = try await self.client.listProgress(project) }
    }

    public func loadThreadList(_ project: ProjectId) async {
        await perform { self.threadListPages[project] = try await self.client.listThreads(project) }
    }

    public func loadThread(_ id: ThreadId) async {
        await perform { self.threadPages[id] = try await self.client.getThread(id) }
    }

    public func threadPostThumbnail(_ post: ThreadPostId) async -> Data? {
        if let cached = threadPostThumbnailCache[post] { return cached }
        var data: Data?
        await perform { data = try await self.client.threadPostThumbnail(post) }
        if let data { threadPostThumbnailCache[post] = data }
        return data
    }

    /// 動画を `AVPlayer` で直接開くときに付ける見出し（トークン）。
    public var mediaHeaders: [String: String] { client.mediaHeaders }

    public func threadPostMediaURL(_ post: ThreadPostId) -> URL? {
        try? client.threadPostMediaURL(post)
    }

    public func threadPostMedia(_ post: ThreadPostId) async -> Data? {
        var data: Data?
        await perform { data = try await self.client.threadPostMedia(post) }
        return data
    }

    /// スレッドに返信を残す。つながらなければ送り待ちに入れ、つながったら押した順に送る（#219③）。
    /// 文は送り待ちに預けるので、送る欄は空にしてよい。届かないか断られたら `false`（文は送り待ちに残る）。
    @discardableResult
    public func addTextPost(_ thread: ThreadId, body: String) async -> Bool {
        await submit(body, to: .thread(thread)) == .sent
    }

    @discardableResult
    public func updateDraft(_ post: ThreadPostId, text: String, threadId: ThreadId) async -> ThreadPost? {
        var updated: ThreadPost?
        await perform {
            updated = try await self.client.updateDraft(post, UpdateDraftRequest(text: text))
            if updated != nil { await self.loadThread(threadId) }
        }
        return updated
    }

    @discardableResult
    public func confirmDraft(_ post: ThreadPostId, text: String, threadId: ThreadId) async -> ThreadPost? {
        var confirmed: ThreadPost?
        await perform {
            confirmed = try await self.client.confirmDraft(post, ConfirmDraftRequest(text: text))
            if confirmed != nil { await self.loadThread(threadId) }
        }
        return confirmed
    }

    public func reportThumbnail(_ report: ReportId) async -> Data? {
        if let cached = thumbnailCache[report] { return cached }
        var data: Data?
        await perform { data = try await self.client.reportThumbnail(report) }
        if let data { thumbnailCache[report] = data }
        return data
    }

    public func reportMediaURL(_ report: ReportId) -> URL? {
        try? client.reportMediaURL(report)
    }

    public func reportMedia(_ report: ReportId) async -> Data? {
        var data: Data?
        await perform { data = try await self.client.reportMedia(report) }
        return data
    }

    public func loadAgentDefaults() async {
        await perform { self.agentDefaults = try await self.client.agentDefaults() }
    }

    /// 企画またはセッションの設定を保存する。値が `nil` のときは継承に戻る。成功したら `true`。
    /// 保存した値は、出来事のストリームで `state` に届く。
    @discardableResult
    public func setAgentSettings(_ target: SettingsTarget, model: String?, effort: Effort?) async -> Bool {
        await perform {
            let req = SetAgentSettingsRequest(
                target: target, model: model, effort: effort,
                idempotency_key: DeckAPIClient.newIdempotencyKey())
            _ = try await self.client.setAgentSettings(req)
        }
    }

    /// 画面で選んだ設定を保存し、今の値を取り直してから返す（#864）。出来事が届くのを待つと、遅れているか切れている間に
    /// 画面が古い値を出し続け、次の操作で書き戻すため。保存できなくても取り直す（届いていたかもしれない）。
    @discardableResult
    public func saveAgentChoice(_ target: SettingsTarget, _ choice: AgentChoice) async -> Bool {
        let saved = await setAgentSettings(target, model: choice.model, effort: choice.effort)
        await refresh()
        return saved
    }

    // MARK: Idea の操作

    /// 一言の Idea を保存する。成功したら保存した Idea を返す。
    public func createIdea(text: String) async -> Idea? {
        let operation = "createIdea \(text)"
        var created: Idea?
        await perform {
            created = try await self.client.createIdea(
                CreateIdeaRequest(
                    text: text, idempotency_key: self.key(for: operation), project: nil, repo: nil))
            if let idea = created {
                self.ideas.insert(idea, at: 0)
            }
        }
        if created != nil { pendingKeys[operation] = nil }
        return created
    }

    /// Idea を Issue にする。成功したら更新した Idea を返す。
    public func promoteIdea(_ id: IdeaId, project: ProjectId, repo: RepoRef?) async -> Idea? {
        var updated: Idea?
        await perform {
            updated = try await self.client.promoteIdea(
                id, PromoteIdeaRequest(project: project, repo: repo, content: nil))
            if let idea = updated {
                self.ideas = self.ideas.map { $0.id == idea.id ? idea : $0 }
            }
        }
        return updated
    }

    // MARK: Coordinator の操作

    /// 企画の dot を作る（またはすでに存在すれば取得する）。
    public func createCoordinator(project: ProjectId) async -> Coordinator? {
        var result: Coordinator?
        await perform {
            result = try await self.client.createCoordinator(CreateCoordinatorRequest(project: project))
        }
        return result
    }

    /// 会話の画面から送る文の送り先。bot のセッションへは coordinator 経由で送る（ウェイクアップとセッション切り替えを
    /// 処理する）。それ以外はセッションへ直接送る（#219③）。
    public func messageTarget(for session: SessionId) -> OutboxTarget {
        coordinatorSessions[session].map(OutboxTarget.coordinator) ?? .session(session)
    }

    /// dot に発言を送る。成功したら dot のセッション ID を返す。
    /// つながらなければ送り待ちに入れ、つながったら押した順に送る（#219③）。届かないか断られたら `nil`
    /// （文は送り待ちに残る）。
    public func sendToCoordinator(_ id: CoordinatorId, text: String) async -> SessionId? {
        let key = DeckAPIClient.newIdempotencyKey()
        deliveredCoordinatorSessions[key] = .some(nil)
        let result = await submit(text, to: .coordinator(id), key: key)
        let session = deliveredCoordinatorSessions.removeValue(forKey: key) ?? nil
        return result == .sent ? session : nil
    }

    /// 省かれた本文を取る。
    public func blockText(_ session: SessionId, _ block: BlockId) async -> String? {
        var text: String?
        await perform { text = try await self.client.block(session, block: block).text }
        return text
    }

    /// 権限の確認で省かれた入力の全文を取る。`block_id` がないとき、取れないとき、
    /// 取れた文が確認の入力と合わないときは `nil`（許可できないままにする）。
    public func fullInput(of item: AttentionItem) async -> String? {
        guard let session = item.session, let request = item.permission, request.truncation != nil,
            let block = request.block_id, let text = await blockText(session, block)
        else { return nil }
        guard let full = PermissionPreview.verifiedFullText(text, for: request) else { return nil }
        // 読めると、「拒否」だけだった所に「許可」が出る。
        holdAllow(item.id)
        return full
    }

    // MARK: 操作

    /// 判断待ちに答える。成功したら `true`。
    @discardableResult
    /// 判断待ちに答える。サービスに届かなければ失敗にせず、未送信として待ち行列に入れて `true` を返す
    /// （つながったら待った順に送る）。前に待っている答えがあれば、追い越さないように後ろに並べる。
    public func answer(_ item: AttentionItem, with answer: AttentionAnswer) async -> Bool {
        let approval: ApprovalRef?
        do {
            approval = try item.approvalRef(for: answer)
        } catch {
            notice = "\(ApprovalNotOffered().reason)です。"
            return false
        }
        // 前の答えの「答え直してください」は消し、その断りがこれから着いても受け取らない。
        clearFreshAsk(item.id)
        let queued = answerQueue.queued(item.id)
        if queued == nil || queued?.answer != answer || queued?.approval != approval {
            // 前の答えと一緒に送る相手は、この答えには引き継がない。
            pendingForwards[item.id] = nil
            answerPresses[item.id, default: 0] += 1
        }
        // 待っている答えと同じなら番号を進めない。送っている途中なら、その返事がこの答えの返事になる。
        let press = answerPresses[item.id, default: 0]
        let operation = "answer \(item.id) \(String(describing: answer)) \(String(describing: approval))"
        let key = self.key(for: operation)
        // 似た判断待ちへも送る相手は、答える前の顔ぶれで決める（答えると組から消えるため、#711）。
        let plan = mergeForwardOn.contains(item.id) ? forwardPlan(for: item) : ForwardPlan()
        if !answerQueue.isEmpty {
            pendingKeys[operation] = nil
            queueAnswer(item, answer: answer, approval: approval, key: key)
            holdForward(item, plan: plan)
            await sendQueuedAnswers()
            return true
        }
        do {
            let updated = try await client.answer(item.id, AnswerRequest(answer: answer, idempotency_key: key, approval: approval))
            state?.removeAttention(item.id)
            rollbackRefused.remove(item.id)
            undeliveredAnswers.removeAll { $0.attention == item.id }
            remember(updated)
            pendingKeys[operation] = nil
            mergeForwardOn.remove(item.id)
            // 待つ間に答え直していたら、前の答えはほかへ送らない。
            if answerPresses[item.id, default: 0] == press {
                await forward(from: item, answer: answer, plan: plan)
            }
            return true
        } catch is CancellationError {
            return false
        } catch DeckClientError.offline(_) {
            // 待つ間に答え直していたら、前の答えは送り直さない（新しい答えの返事が、今の答えの返事になる）。
            guard answerPresses[item.id, default: 0] == press else { return false }
            // 届いたかもしれないので、同じ鍵で送り直す。
            pendingKeys[operation] = nil
            queueAnswer(item, answer: answer, approval: approval, key: key)
            holdForward(item, plan: plan)
            return true
        } catch let error where RollbackGate.needsRollback(error) {
            // 断りの文ではなく、選べない理由と取り下げて聞き直す道を答えの欄に出す（#668）。
            pendingKeys[operation] = nil
            rollbackRefused.insert(item.id)
            return false
        } catch let error where ApprovalRefusal.asksFreshAnswer(error) {
            // 前の中身に答えた鍵は使い回さない。カードを取り直して、答え直してもらう。
            pendingKeys[operation] = nil
            let reason = await freshAnswerReason(for: item.id)
            if answerPresses[item.id, default: 0] == press {
                notice = reason
                freshNotice = reason == ApprovalRefusal.freshAnswerText ? item.id : nil
            }
            return false
        } catch {
            notice = Self.describe(error)
            return false
        }
    }

    /// 待っている答えを、待った順に1件ずつ送る。届かなければそこで止め、後ろは追い越さない。
    /// 受け付けられなかった答えは外して `undeliveredAnswers` で知らせる。待ち行列が空になれば `true`。
    @discardableResult
    public func sendQueuedAnswers() async -> Bool {
        guard !sendingQueuedAnswers else { return false }
        sendingQueuedAnswers = true
        defer { sendingQueuedAnswers = false }
        while let next = answerQueue.first {
            let press = answerPresses[next.attention, default: 0]
            let outcome: QueuedAnswerOutcome
            var asksFreshAnswer = false
            do {
                let updated = try await client.answer(
                    next.attention, AnswerRequest(answer: next.answer, idempotency_key: next.key, approval: next.approval))
                state?.removeAttention(next.attention)
                rollbackRefused.remove(next.attention)
                undeliveredAnswers.removeAll { $0.attention == next.attention }
                remember(updated)
                outcome = .delivered
            } catch is CancellationError {
                return false
            } catch {
                outcome = QueuedAnswerOutcome.of(error)
                asksFreshAnswer = ApprovalRefusal.asksFreshAnswer(error)
            }
            switch outcome {
            case .delivered:
                answerQueue.remove(next.attention, key: next.key)
                mergeForwardOn.remove(next.attention)
                // 送っている間に答え直していたら、残っている相手は新しい答えのもの。前の答えは送らない。
                if answerPresses[next.attention, default: 0] == press,
                    let pending = pendingForwards.removeValue(forKey: next.attention)
                {
                    await forward(from: pending.item, answer: next.answer, plan: pending.plan)
                }
            case .retryLater:
                return false
            case .rollbackNeeded:
                // 判断待ちは開いたまま。届かなかった知らせではなく、直接答えたときと同じ表示にする（#668）。
                answerQueue.remove(next.attention, key: next.key)
                rollbackRefused.insert(next.attention)
                pendingForwards[next.attention] = nil
            case .rejected(var reason):
                answerQueue.remove(next.attention, key: next.key)
                // 送っている間に答え直していたら、その答えと一緒に送る相手は残す。
                if answerPresses[next.attention, default: 0] == press { pendingForwards[next.attention] = nil }
                if asksFreshAnswer {
                    // 取り直しを待つ間に押した答えを一緒に外したり、アプリが終わって断られた答えを送り直したりしないよう、
                    // 先に外して保存する。
                    answerQueueStore?.save(answerQueue)
                    reason = await freshAnswerReason(for: next.attention)
                    // 待つ間に答え直していたら、前の答えの断りは知らせない。
                    guard answerPresses[next.attention, default: 0] == press else { continue }
                }
                undeliveredAnswers.removeAll { $0.attention == next.attention }
                undeliveredAnswers.insert(
                    UndeliveredAnswer(attention: next.attention, title: next.title, label: next.label, reason: reason),
                    at: 0)
            }
            answerQueueStore?.save(answerQueue)
        }
        return true
    }

    /// 中身が変わったと断られたあと、カードを取り直して、知らせる理由を決める（#90）。もう閉じていれば、
    /// 答え直しは頼まない。
    private func freshAnswerReason(for id: AttentionId) async -> String {
        // 取り直せなくても、待つ間に閉じたと届いていれば分かる。
        await refresh()
        guard let open = state?.attention else { return ApprovalRefusal.freshAnswerText }
        return open.contains { $0.id == id } ? ApprovalRefusal.freshAnswerText : ApprovalRefusal.changedThenClosedText
    }

    /// 選択肢で答えても進められない判断待ちか（#668）。答える前から分かるときと、選んで断られたとき。
    public func choicesBlocked(_ item: AttentionItem) -> Bool {
        RollbackGate.refusesChoice(item) || rollbackRefused.contains(item.id)
    }

    /// 似た判断待ちの候補（#711）。今開いているもののうち、外していないものの中だけで探す。
    public var mergeGroups: [AttentionMerge.Group] {
        AttentionMerge.groups((state?.attention ?? []).filter { !mergeExcluded.contains($0.id) })
    }

    /// `item` が候補の組に入っていれば、組のほかの判断待ちを、同じ答えを送れるものと送れないものに分ける。
    public func mergeNote(for item: AttentionItem) -> AttentionMerge.Note? {
        guard let group = AttentionMerge.group(of: item.id, in: mergeGroups) else { return nil }
        let others = group.others(item.id).compactMap { id in state?.attention.first { $0.id == id } }
        return AttentionMerge.Note(item: item, reason: group.reason, others: others) { state?.origin(of: $0) }
    }

    /// 似た判断待ちの候補から外す。この端末の、アプリを開いているあいだだけ覚える。サービスへは、まとめて送ったときの
    /// 記録（#994）にだけ入れる。
    public func excludeFromMerge(_ id: AttentionId) {
        mergeExcluded.insert(id)
    }

    /// 「似た N 件にも同じ答えを送る」を入れる・切る。
    public func setMergeForward(_ id: AttentionId, on: Bool) {
        if on {
            mergeForwardOn.insert(id)
        } else {
            mergeForwardOn.remove(id)
        }
    }

    /// まとめて送った結果の知らせを閉じる。
    public func dismissForwardReport() {
        forwardReport = nil
    }

    /// 閉じた判断待ちをサービスから読み、このアプリで閉じたものと合わせる。読めなければ今のまま（知らせない）。
    /// 1分以内に読んでいれば読まない。ただし、答えが渡っている途中のものがあれば読む（#2176）。
    public func loadResolved(now: Date = Date()) async {
        if let at = resolvedLoadedAt, now.timeIntervalSince(at) < 60, !hasHandingOver { return }
        await readResolved(now: now)
    }

    /// 閉じた判断待ちを読み、手元の行をサービスの行に替える（要約と、答えが渡ったかが入っている）。サービスにまだない行は
    /// 残す。前の要求の遅れた応答で、渡り終わったものを「渡している途中」へ戻さない。
    @discardableResult
    private func readResolved(now: Date = Date()) async -> Bool {
        let changes = handoverChanges.noted
        guard let list = try? await client.resolvedAttention() else { return false }
        handoverChanges.caughtUp(changes)
        resolvedLoadedAt = now
        var merged = resolved
        for item in list.items {
            if let index = merged.firstIndex(where: { $0.id == item.id }) {
                if item.handover >= merged[index].handover { merged[index] = item }
            } else {
                merged.append(item)
            }
        }
        resolved = merged.sorted { ($0.resolved_at ?? .distantPast) > ($1.resolved_at ?? .distantPast) }
        return true
    }

    /// 待ち行列に入れた答えが届いたときに、似た判断待ちへも送るよう覚える。
    private func holdForward(_ item: AttentionItem, plan: ForwardPlan) {
        mergeForwardOn.remove(item.id)
        if !plan.targets.isEmpty {
            pendingForwards[item.id] = (item, plan)
        }
    }

    /// `item` に答えたら、似た判断待ちへまとめて送る中身。
    private func forwardPlan(for item: AttentionItem) -> ForwardPlan {
        ForwardPlan(
            item: item, note: mergeNote(for: item), open: state?.attention ?? [], excluded: mergeExcluded)
    }

    /// 答えた判断待ち `item` と同じ答えを、`plan` の相手へ1件ずつ送る。送れなかったものは開いたまま残し、
    /// 何件送れて何件送れなかったかを `forwardReport` に出す（Web の `forward.rs` と同じ）。1件でも届いたら、
    /// 組の記録を残す（#994）。
    private func forward(from item: AttentionItem, answer: AttentionAnswer, plan: ForwardPlan) async {
        // 答えが届くのを待つ間に組から外したものへは送らない。答えた1件を外したら、どれにも送らない（Web と同じ）。
        guard !mergeExcluded.contains(item.id) else { return }
        let left = plan.targets.map(\.id).filter(mergeExcluded.contains)
        let targets = plan.targets.filter { !left.contains($0.id) }
        guard !targets.isEmpty else { return }
        var report = AttentionMerge.ForwardReport()
        var (sent, failed, skipped) = ([AttentionId](), [AttentionId](), plan.skipped)
        for target in targets {
            let title = AttentionMerge.plainLine(AttentionMerge.title(target), max: 40)
            // 送るまでにほかで答えられていれば、送らない。
            guard state?.attention.contains(where: { $0.id == target.id }) ?? false else {
                report.skipped.append(.init(title: title, reason: "もう閉じている"))
                skipped.append(target.id)
                continue
            }
            switch AttentionMerge.forwarded(from: item, answer: answer, to: target) {
            case .failure(let refusal):
                report.skipped.append(.init(title: title, reason: refusal.reason))
                skipped.append(target.id)
            case .success(let forwarded):
                // 見ていた版を添える。待っている間に中身が変わっていれば、サービスが断る。
                let approval: ApprovalRef?
                do {
                    approval = try target.approvalRef(for: forwarded)
                } catch {
                    report.skipped.append(.init(title: title, reason: ApprovalNotOffered().reason))
                    skipped.append(target.id)
                    continue
                }
                do {
                    let updated = try await client.answer(
                        target.id,
                        AnswerRequest(
                            answer: forwarded, idempotency_key: DeckAPIClient.newIdempotencyKey(), approval: approval))
                    state?.removeAttention(target.id)
                    clearFreshAsk(target.id)
                    remember(updated)
                    report.sent += 1
                    sent.append(target.id)
                } catch {
                    let reason = ApprovalRefusal.asksFreshAnswer(error)
                        ? ApprovalRefusal.freshAnswerText : Self.describe(error)
                    report.failed.append(.init(title: title, reason: reason))
                    failed.append(target.id)
                }
            }
        }
        forwardReport = report
        if !sent.isEmpty {
            recordGroup(
                RecordGroupAnswerRequest(
                    idempotency_key: DeckAPIClient.newIdempotencyKey(), first: item.id, sent: sent, failed: failed,
                    skipped: skipped, excluded: plan.excluded + left))
        }
    }

    /// まとめて送った組の記録を残す（#994）。1件ずつの答えはもう届いているので、待たせず、残せなくても知らせない。
    /// 1度だけ送り直す（同じ鍵なので、2件にはならない）。
    private func recordGroup(_ record: RecordGroupAnswerRequest) {
        groupRecording = Task { [client] in
            do {
                try await client.recordGroupAnswer(record)
            } catch {
                try? await client.recordGroupAnswer(record)
            }
        }
    }

    /// 判断待ち `id` の「答え直してください」を消す（答え直した、閉じた）。閉じていたなどの、ほかの知らせは残す。
    private func clearFreshAsk(_ id: AttentionId) {
        undeliveredAnswers.removeAll { $0.attention == id && $0.reason == ApprovalRefusal.freshAnswerText }
        if freshNotice == id {
            if notice == ApprovalRefusal.freshAnswerText { notice = nil }
            freshNotice = nil
        }
    }

    /// ほかで答えた・期限が切れたなどで閉じた判断待ちの「答え直してください」を消す。
    private func dropClosedFreshAsks() {
        guard let open = state?.attention else { return }
        for id in undeliveredAnswers.map(\.attention) + [freshNotice].compactMap({ $0 })
        where !open.contains(where: { $0.id == id }) {
            clearFreshAsk(id)
        }
    }

    /// 使われなかった答えの知らせを消す。
    public func dismissUndelivered(_ attention: AttentionId) {
        undeliveredAnswers.removeAll { $0.attention == attention }
    }

    private func queueAnswer(
        _ item: AttentionItem, answer: AttentionAnswer, approval: ApprovalRef?, key: IdempotencyKey
    ) {
        answerQueue.enqueue(item, answer: answer, approval: approval, key: key, now: Date())
        answerQueueStore?.save(answerQueue)
    }

    /// 15秒おきに、待っている答えを送ってみる。
    private func resendQueuedAnswersPeriodically() async {
        while !Task.isCancelled {
            do {
                try await Task.sleep(nanoseconds: 15_000_000_000)
            } catch {
                return
            }
            if !answerQueue.isEmpty { await sendQueuedAnswers() }
            if !outbox.isEmpty { await sendOutbox() }
        }
    }

    /// セッションに文を送る。つながらなければ送り待ちに入れ、つながったら押した順に送る（#219③）。
    /// 届かないか断られたら `false`（文は送り待ちに残る）。
    @discardableResult
    public func send(_ text: String, to session: SessionId) async -> Bool {
        await submit(text, to: .session(session)) == .sent
    }

    /// 押した文を送り待ちに並べ、押した順に送る。結果は、この文が届いたか・待っているか・断られたか。
    /// 断られたときは理由を `notice` にも出す。
    @discardableResult
    public func submit(
        _ text: String, to target: OutboxTarget, key: IdempotencyKey = DeckAPIClient.newIdempotencyKey()
    ) async -> SubmitResult {
        outbox.enqueue(target, text: text, key: key, now: Date())
        outboxStore?.save(outbox)
        await sendOutbox()
        if !outbox.contains(key) {
            return .sent
        }
        if let reason = outbox.failure(target) {
            notice = reason
            return .refused
        }
        return .waiting
    }

    /// 押した文の結果。
    public enum SubmitResult: Sendable, Equatable {
        /// 届いた。
        case sent
        /// つながるのを待っている（または前の文の後ろで待っている）。
        case waiting
        /// 断られたか、届いたか分からない（または同じ送り先の前の文がそうなって止まっている）。
        case refused
    }

    /// 送り待ちの文を、押した順に1件ずつ送る。届かなければそこで止め、後ろは追い越さない。断られた文は
    /// 理由を付けて残し、その送り先の後ろも止める（ほかの送り先は送る）。待ちが空になれば `true`。
    @discardableResult
    public func sendOutbox() async -> Bool {
        guard !sendingOutbox else { return false }
        sendingOutbox = true
        defer { sendingOutbox = false }
        while let next = outbox.next {
            let outcome: MessageSendOutcome
            deliveringKey = next.key
            defer { deliveringKey = nil }
            do {
                try await deliver(next)
                outcome = .delivered
            } catch is CancellationError {
                waitedKeys.insert(next.key)
                return false
            } catch {
                outcome = MessageSendOutcome.of(error)
            }
            switch outcome {
            case .delivered:
                outbox.sent(next.key)
            case .waiting:
                waitedKeys.insert(next.key)
                outboxStore?.save(outbox)
                return false
            case .refused(let reason):
                outbox.fail(next.key, reason: reason)
            case .unconfirmed(let reason):
                outbox.fail(next.key, reason: reason, unconfirmed: true)
            }
            waitedKeys.remove(next.key)
            outboxStore?.save(outbox)
        }
        return outbox.isEmpty
    }

    /// 断られて止めた送り先を、同じ鍵で今すぐ送り直す。
    public func retryOutbox(_ target: OutboxTarget) async {
        outbox.retry(target)
        outboxStore?.save(outbox)
        await sendOutbox()
    }

    /// 届いたか分からない文を、届いていたと見て外し、残りを送る（#1639）。
    public func takeUnconfirmed(_ target: OutboxTarget) async {
        guard let key = outbox.unconfirmed(target) else { return }
        outbox.sent(key)
        outboxStore?.save(outbox)
        await sendOutbox()
    }

    /// 送り先の先頭の文を、今送って応答を待っているか（#2352）。待っている間は「送信中」と出し、書き戻させない。
    /// つながらない間と、待っている文の送り直しでは、応答を長く待つことがあるので、`nil` にして取りやめられるままにする。
    public func sendingMessage(_ target: OutboxTarget) -> IdempotencyKey? {
        guard let key = deliveringKey, outbox.pending(target).first?.key == key, !waitedKeys.contains(key)
        else { return nil }
        if case .offline = connection { return nil }
        return key
    }

    /// 送り先の先頭の文が、もう届いているかもしれないか。一度送って届いたか分からないまま待っているときと、
    /// 取りやめられる形で送り直しているとき。取りやめて送り直すと、2回届くことがある。
    public func mayHaveArrived(_ target: OutboxTarget) -> Bool {
        guard let key = outbox.pending(target).first?.key, outbox.failure(target) == nil else { return false }
        return deliveringKey == key || waitedKeys.contains(key)
    }

    /// 送り先の送り待ちをやめ、残っていた文を押した順に空行でつないで返す（送る欄に書き戻す）。送っている途中の文は
    /// やめない（`sendingMessage`）。
    public func discardOutbox(_ target: OutboxTarget) -> String {
        let text = outbox.discard(target, except: sendingMessage(target))
        waitedKeys.formIntersection(outbox.items.map(\.key))
        outboxStore?.save(outbox)
        return text
    }

    /// 送り待ちの文1つを、送り先の道で送る。
    private func deliver(_ message: PendingMessage) async throws {
        let request = SendRequest(
            text: message.text, attachments: nil, interrupt: nil, idempotency_key: message.key)
        switch message.target {
        case .session(let session):
            _ = try await client.sendMessage(session, request)
        case .coordinator(let id):
            let outcome = try await client.sendCoordinatorMessage(id, request)
            coordinatorSessions[outcome.session] = id
            if deliveredCoordinatorSessions[message.key] != nil {
                deliveredCoordinatorSessions[message.key] = .some(outcome.session)
            }
        case .thread(let thread):
            _ = try await client.addTextPost(
                thread, AddTextPostRequest(idempotency_key: message.key, body: message.text, author: nil))
            await loadThread(thread)
        }
    }

    public func interrupt(_ session: SessionId) async {
        await perform { _ = try await self.client.interrupt(session) }
    }

    /// 観測しているだけのセッションを、新しいセッションに分岐して続ける。新しいセッションの ID を返す。
    public func fork(_ session: SessionId) async -> SessionId? {
        let operation = "fork \(session)"
        var forked: SessionId?
        await perform {
            let response = try await self.client.fork(
                session, ForkSessionRequest(prompt: nil, idempotency_key: self.key(for: operation)))
            forked = response.session.id
        }
        if forked != nil {
            pendingKeys[operation] = nil
            await refresh()
        }
        return forked
    }

    public func loadDevices() async {
        await perform { self.devices = try await self.client.devices() }
    }

    /// 端末の「開発に使える」の印を切り替える。Mac の印を立てると、新しい作業用のセッションはその Mac で動く。
    /// 携帯の印は「使っていいよ」で、立っている間、統括 dot は承認を待たずに作業を始めてよい。
    public func setDeviceAvailable(_ id: HostId, available: Bool) async {
        let ok = await perform {
            let updated = try await self.client.setDeviceAvailable(id, available: available)
            if let list = self.devices {
                let now = Date()
                let devices = list.devices.map { $0.id == updated.id ? updated : $0 }
                self.devices = DeviceList(
                    generated_at: list.generated_at, devices: devices,
                    work_host: devices.first { $0.available && $0.runs_sessions }?.id,
                    go_ahead: devices.contains { $0.kind == .phone && $0.isOn(at: now) },
                    project_hosts: list.project_hosts, service_host: list.service_host,
                    service_mounts: list.service_mounts)
            }
        }
        // 失敗したら、サービスの今の値に戻す。
        if !ok { await loadDevices() }
    }

    /// Idea の列の Track を保留か見送りにする（#163）。保留の期限と見送りでしまったことはサービスが看板の
    /// カードに出すので、成功したら状態を取り直す。失敗して同じ判断をやり直すときは、同じ冪等キーで送る。
    @discardableResult
    public func triage(_ track: TrackId, decision: TriageDecision) async -> Bool {
        let operation = "triage \(track) \(decision)"
        let ok = await perform {
            _ = try await self.client.triageTrack(track, decision: decision, idempotencyKey: self.key(for: operation))
        }
        if ok {
            pendingKeys[operation] = nil
            await refresh()
        }
        return ok
    }

    /// PR をマージキューに入れる。入れると merge まで進むので、画面で確かめてから呼ぶ。
    @discardableResult
    public func enqueue(project: ProjectId, pr: GitHubItem) async -> Bool {
        await perform {
            let entry = try await self.client.enqueuePr(project: project, pr: pr)
            self.state?.upsertMergeQueueEntry(entry)
        }
    }

    /// 待っている件をマージキューから外す。
    @discardableResult
    public func removeFromQueue(_ id: MergeQueueEntryId) async -> Bool {
        await perform {
            let entry = try await self.client.removeMergeQueueEntry(id)
            self.state?.upsertMergeQueueEntry(entry)
        }
    }

    /// 待っている件の並びを変える。ほかの件の並びも変わるので、状態を取り直す。
    @discardableResult
    public func moveInQueue(_ id: MergeQueueEntryId, to index: UInt32) async -> Bool {
        let ok = await perform {
            let entry = try await self.client.moveMergeQueueEntry(id, to: index)
            self.state?.upsertMergeQueueEntry(entry)
        }
        if ok { await refresh() }
        return ok
    }

    /// 企画の Active を切り替える。
    public func setProjectActive(_ id: ProjectId, active: Bool) async {
        await perform {
            let updated = try await self.client.setProjectActive(id, active: active)
            self.state?.upsertProject(updated)
        }
    }

    /// 企画のアイコンを読み込む。ETag で変化がなければキャッシュを使う。
    public func loadProjectIcon(_ id: ProjectId) async {
        guard let project = state?.project(id), let version = project.icon_version else { return }
        let etag = iconETags[id]
        await perform {
            let result = try await self.client.projectIcon(id, version: version, ifNoneMatch: etag)
            if case .changed(let data, _, let newEtag) = result {
                self.projectIcons[id] = data
                self.iconETags[id] = newEtag
            }
        }
    }

    /// 企画のアイコンを PNG 画像で登録する。
    public func setProjectIcon(_ id: ProjectId, pngData: Data) async {
        await perform {
            let updated = try await self.client.setProjectIcon(id, pngData: pngData)
            self.state?.upsertProject(updated)
            self.projectIcons.removeValue(forKey: id)
            self.iconETags.removeValue(forKey: id)
            await self.loadProjectIcon(id)
        }
    }

    /// 企画のアイコンを外す。
    public func removeProjectIcon(_ id: ProjectId) async {
        await perform {
            let updated = try await self.client.removeProjectIcon(id)
            self.state?.upsertProject(updated)
            self.projectIcons.removeValue(forKey: id)
            self.iconETags.removeValue(forKey: id)
        }
    }

    /// 企画の会話用のセッションを始める。
    public func startChat(project: ProjectId) async -> SessionId? {
        let operation = "start \(project)"
        var started: SessionId?
        await perform {
            let response = try await self.client.startSession(
                StartSessionRequest(
                    role: .chat, target: .project(project), prompt: nil, model: nil,
                    effort: nil, provider: nil, idempotency_key: self.key(for: operation)))
            started = response.session.id
        }
        if started != nil {
            pendingKeys[operation] = nil
            await refresh()
        }
        return started
    }

    /// Issue の作業用または会話用のセッションを始める。
    public func startSession(role: SessionRole, work: WorkRef) async -> SessionId? {
        let operation = "start \(role) \(work.project)/\(work.repo.owner)/\(work.repo.name)#\(work.issue)"
        var started: SessionId?
        await perform {
            let response = try await self.client.startSession(
                StartSessionRequest(
                    role: role, target: .work(work), prompt: nil, model: nil,
                    effort: nil, provider: nil, idempotency_key: self.key(for: operation)))
            started = response.session.id
        }
        if started != nil {
            pendingKeys[operation] = nil
            await refresh()
        }
        return started
    }

    private func key(for operation: String) -> IdempotencyKey {
        if let key = pendingKeys[operation] {
            return key
        }
        let key = DeckAPIClient.newIdempotencyKey()
        pendingKeys[operation] = key
        return key
    }

    private func remember(_ item: AttentionItem) {
        // 答えの応答より先に、渡り終わったことを読んでいれば、そのままにする（#2176）。
        if let shown = resolved.first(where: { $0.id == item.id }), shown.handover > item.handover { return }
        resolved.removeAll { $0.id == item.id }
        resolved.insert(item, at: 0)
    }

    @discardableResult
    private func perform(_ body: () async throws -> Void) async -> Bool {
        do {
            try await body()
            return true
        } catch is CancellationError {
            return false
        } catch {
            notice = Self.describe(error)
            return false
        }
    }

    nonisolated static func describe(_ error: Error) -> String {
        guard let error = error as? DeckClientError else { return error.localizedDescription }
        switch error {
        case .offline(let reason): return "サービスに届きません：\(reason)"
        case .api(let api): return api.message
        case .http(let status): return "サービスが失敗を返しました（HTTP \(status)）"
        case .decode(let detail): return "応答を読めません。アプリが古い可能性があります：\(detail)"
        case .unauthorized: return "サービスに入れません。設定でトークンを入れてください"
        }
    }
}
