import Foundation

/// 手元に持つ全体の状態。スナップショットから作り、出来事を順に当てて保つ。
///
/// 画面がセッションの新しさを出すときは、`displayFreshness(of:now:)` を使う。
public struct DeckState: Sendable, Equatable {
    public private(set) var rev: Rev
    public private(set) var projects: [ProjectSummary]
    public private(set) var works: [WorkSummary]
    public private(set) var sessions: [AgentSession]
    public private(set) var bindings: [WorkBinding]
    /// 開いている判断待ち。
    public private(set) var attention: [AttentionItem]
    public private(set) var sources: [SourceStatus]
    /// 企画とセッションに保存した、モデルと推論の強さの設定。
    public private(set) var agentSettings: [AgentSettings]
    /// 企画の dot の書き込みのうち、「手動」にした種類。すべて「自動」の企画は持たない。
    public private(set) var dotApprovals: [DotApproval]
    /// 看板のカード（1枚が1つの Track）。
    public private(set) var tracks: [TrackCard]
    /// Idea の下書きから自動で Issue を作る企画の設定（手動の企画は入らない）。
    public private(set) var ideaIssueSettings: [IdeaIssueSetting]
    /// マージキューの件（処理中のものと、終わった最近のもの）。
    public private(set) var mergeQueue: [MergeQueueEntry]
    /// マージキューの前の独立レビューと bot の判断（PR ごとに一番新しい件）。
    public private(set) var prReviews: [PrReview]

    /// 状態全体が最新だと最後に分かった時刻（スナップショット、304、コメント行）。
    public private(set) var confirmedAt: Date
    /// それより後に出来事で届いたセッションの、その出来事の時刻。
    private var sessionTimes: [SessionId: Date] = [:]
    /// 元にしたスナップショットの版。
    private let snapshotRev: Rev
    /// 開いている確認の中身を最後に替えたスナップショットの版（`takeApprovals`）。
    private var approvalsRev: Rev

    public init(_ snapshot: StateSnapshot) {
        rev = snapshot.rev
        snapshotRev = snapshot.rev
        approvalsRev = snapshot.rev
        projects = snapshot.projects
        works = snapshot.works
        sessions = snapshot.sessions
        bindings = snapshot.bindings
        attention = snapshot.attention
        sources = snapshot.sources
        agentSettings = snapshot.agent_settings ?? []
        dotApprovals = snapshot.dot_approvals ?? []
        tracks = snapshot.tracks ?? []
        ideaIssueSettings = snapshot.idea_issue_settings ?? []
        mergeQueue = snapshot.merge_queue ?? []
        prReviews = snapshot.pr_reviews ?? []
        confirmedAt = snapshot.generated_at
    }

    /// 今の状態をスナップショットの形にする（端末への保存に使う）。
    public var snapshot: StateSnapshot {
        StateSnapshot(
            rev: rev, generated_at: confirmedAt, projects: projects, works: works, sessions: sessions,
            bindings: bindings, attention: attention, sources: sources,
            agent_settings: agentSettings.isEmpty ? nil : agentSettings,
            dot_approvals: dotApprovals.isEmpty ? nil : dotApprovals, tracks: tracks.isEmpty ? nil : tracks,
            idea_issue_settings: ideaIssueSettings.isEmpty ? nil : ideaIssueSettings,
            merge_queue: mergeQueue.isEmpty ? nil : mergeQueue,
            pr_reviews: prReviews.isEmpty ? nil : prReviews, said: nil)
    }

    /// 開いている、版を確かめる確認を、取り直したスナップショットの中身に替える（#2176）。選べる答えが変わったことは、
    /// 会話の出来事でしか届かない。閉じた・開いたは出来事で届くので、ここでは足したり外したりしない。
    /// 前に入れたもののほうが新しければ、変わったあとの中身がもう入っているので、何もしない。
    mutating func takeApprovals(from fetched: StateSnapshot) {
        guard fetched.rev >= approvalsRev else { return }
        approvalsRev = fetched.rev
        for item in fetched.attention where item.permission?.approval != nil {
            if let index = attention.firstIndex(where: { $0.id == item.id }) {
                attention[index] = item
            }
        }
    }

    /// 回答の応答を受けた判断待ちを、出来事を待たずに外す。
    public mutating func removeAttention(_ id: AttentionId) {
        attention.removeAll { $0.id == id }
    }

    /// API の応答で返った企画を手元に反映する（SSE を待たずに更新）。
    /// マージキューの操作の応答を、出来事を待たずに当てる。
    public mutating func upsertMergeQueueEntry(_ entry: MergeQueueEntry) {
        Self.upsert(entry, in: &mergeQueue) { $0.id == entry.id }
    }

    public mutating func upsertProject(_ project: ProjectSummary) {
        if let i = projects.firstIndex(where: { $0.id == project.id }) {
            projects[i] = project
        } else {
            projects.append(project)
        }
    }

    /// 304 や SSE のコメント行を受けた。
    public mutating func confirm(at time: Date) {
        confirmedAt = max(confirmedAt, time)
    }

    /// 出来事を当てる。会話と全体の流れの出来事は、ここでは持たないので版番号だけを進める。
    public mutating func apply(_ envelope: IncomingEnvelope) {
        rev = max(rev, envelope.rev)
        guard case .known(let event) = envelope.event else { return }

        switch event {
        case .projectUpdated(let project):
            Self.upsert(project, in: &projects) { $0.id == project.id }
        case .workUpdated(let work):
            Self.upsert(work, in: &works) { $0.work == work.work }
        case .sessionUpdated(let session):
            Self.upsert(session, in: &sessions) { $0.id == session.id }
            sessionTimes[session.id] = envelope.at
        case .bindingAdded(let binding):
            Self.upsert(binding, in: &bindings) { $0 == binding }
        case .bindingRemoved(let binding):
            bindings.removeAll { $0 == binding }
        case .attentionOpened(let item):
            Self.upsert(item, in: &attention) { $0.id == item.id }
        case .attentionResolved(let resolved):
            attention.removeAll { $0.id == resolved.id }
        case .sourceUpdated(let status):
            Self.upsert(status, in: &sources) { $0.source == status.source }
        case .agentSettingsUpdated(let settings):
            // スナップショットにもう入っている変更が遅れて届いても、前の値に戻さない（#864）。
            guard envelope.rev > snapshotRev else { break }
            agentSettings.removeAll { $0.target == settings.target }
            if settings.model != nil || settings.effort != nil {
                agentSettings.append(settings)
            }
        case .ideaIssueSettingUpdated(let setting):
            ideaIssueSettings.removeAll { $0.project == setting.project }
            if setting.mode == .auto {
                ideaIssueSettings.append(setting)
            }
        case .mergeQueueUpdated(let entry):
            Self.upsert(entry, in: &mergeQueue) { $0.id == entry.id }
        case .prReviewUpdated(let review):
            // PR ごとに一番新しい件だけを持つ（サービスの応答と同じ）。
            prReviews.removeAll { $0.pr == review.pr && $0.base == review.base && $0.id != review.id }
            Self.upsert(review, in: &prReviews) { $0.id == review.id }
        case .dotApprovalUpdated(let approval):
            dotApprovals.removeAll { $0.project == approval.project }
            if !(approval.manual ?? []).isEmpty {
                dotApprovals.append(approval)
            }
        case .trackUpdated(let track):
            // deck-api の `TrackCard::apply_update` と同じ。しまった Track は外し、あるカードは Track だけを
            // 差し替えて計算した欄を次の取得まで残し、ないカードは計算していないカードとして足す。
            if track.archived_at != nil {
                tracks.removeAll { $0.track.id == track.id }
            } else if let index = tracks.firstIndex(where: { $0.track.id == track.id }) {
                let old = tracks[index]
                tracks[index] = TrackCard(
                    track: track, activity: old.activity, freshness: old.freshness,
                    observed_at: old.observed_at, moved_at: old.moved_at, done_at: old.done_at, running_since: old.running_since, slow_at: old.slow_at, open_attention: old.open_attention, pr: old.pr,
                    sort_key: old.sort_key, display: old.display, lane_lock: old.lane_lock, sessions: old.sessions)
            } else {
                tracks.append(TrackCard(
                    track: track, activity: nil, freshness: .unobserved,
                    observed_at: nil, moved_at: nil, done_at: nil, running_since: nil, slow_at: nil, open_attention: 0, pr: nil, sort_key: "", display: nil, lane_lock: nil, sessions: nil))
            }
        // 型を生成し直して `case` が増えても、ビルドは通る。状態に持つ値の出来事は、ここに `case` を足す。
        default:
            break
        }
    }

    public func displayFreshness(of session: AgentSession, now: Date) -> Freshness {
        let generatedAt = max(confirmedAt, sessionTimes[session.id] ?? confirmedAt)
        return session.freshness.forDisplay(generatedAt: generatedAt, now: now)
    }

    private static func upsert<T>(_ value: T, in list: inout [T], matching: (T) -> Bool) {
        if let index = list.firstIndex(where: matching) {
            list[index] = value
        } else {
            list.append(value)
        }
    }
}
