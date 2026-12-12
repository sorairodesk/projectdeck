import Foundation

/// マージキューの一覧の1行。Web の `cards::QueueLine` と同じ決まり。
public struct QueueLine: Identifiable, Sendable, Equatable, Hashable {
    public let id: MergeQueueEntryId
    /// `#12 題`。
    public let title: String
    public let url: String
    /// 状態の短い文字（`キューで待ち` など）。
    public let state: String
    /// 最後の動きか、止まった理由。
    public let message: String?
    /// 待っている件か（外す・並びを変えるが使える）。
    public let waiting: Bool
    /// 待っている件の中の何番目か（0 が先頭）。待っていない件では 0。
    public let index: UInt32
    /// 同じリポジトリで待っている件の数。待っていない件では 0。
    public let waitingCount: UInt32
    /// 終わった件か（本番に入った、止まった、外した）。
    public let finished: Bool
    /// 途中で止まった件か（理由は `message`）。
    public let stopped: Bool
}

/// マージキューの表示の決まり。Web（`crates/deck-web/src/cards.rs` の `queue_lines`）と
/// サービス（`merge_queue::card_badge`、`MergeQueueEntry::state_label`）に合わせる。
public enum MergeQueuePresentation {
    /// 終わった件を一覧に出す数。
    public static let finishedLines = 5

    public static func isActive(_ state: MergeQueueState) -> Bool {
        switch state {
        case .waiting, .merged, .deploying: return true
        case .deployed, .failed, .removed: return false
        }
    }

    public static func stateLabel(_ entry: MergeQueueEntry) -> String {
        switch entry.state {
        case .waiting: return entry.updating_from == nil ? "キューで待ち" : "develop を取り込み中"
        case .merged: return "merge 済み"
        case .deploying: return "本番に投入中"
        case .deployed: return "本番に投入済み"
        case .failed: return "キューで停止"
        case .removed: return "キューから外した"
        }
    }

    /// 企画のマージキュー。待っている件をリポジトリと並びの順に、次に merge したあとの件、
    /// 最後に終わった件を新しい順に（いくつかだけ）並べる。
    public static func lines(_ entries: [MergeQueueEntry], project: ProjectId) -> [QueueLine] {
        let mine = entries.filter { $0.project == project }
        let waiting = mine.filter { $0.state == .waiting }.sorted {
            let a = repoKey($0.pr.repo), b = repoKey($1.pr.repo)
            return a != b ? a < b : $0.position < $1.position
        }
        let going = mine.filter { $0.state == .merged || $0.state == .deploying }
            .sorted { $0.updated_at > $1.updated_at }
        let finished = mine.filter { !isActive($0.state) }
            .sorted { $0.updated_at > $1.updated_at }
            .prefix(finishedLines)

        var counts: [String: UInt32] = [:]
        for entry in waiting { counts[repoKey(entry.pr.repo), default: 0] += 1 }

        var lines: [QueueLine] = []
        var index: UInt32 = 0
        var repo: String?
        for entry in waiting {
            let key = repoKey(entry.pr.repo)
            if repo != key {
                repo = key
                index = 0
            }
            lines.append(line(entry, index: index, waitingCount: counts[key] ?? 0))
            index += 1
        }
        lines += going.map { line($0, index: 0, waitingCount: 0) }
        lines += finished.map { line($0, index: 0, waitingCount: 0) }
        return lines
    }

    /// PR がキューで処理中なら、カードに出す短い文字（`キュー 先頭`、`キュー 2番目`、`本番に投入中` など）。
    public static func badge(_ entries: [MergeQueueEntry], pr: GitHubItem) -> String? {
        guard
            let entry = entries
                .filter({ isActive($0.state) && $0.pr == pr })
                .max(by: { $0.enqueued_at < $1.enqueued_at })
        else { return nil }
        guard entry.state == .waiting else { return stateLabel(entry) }
        let rank = entries.filter {
            $0.state == .waiting && $0.pr.repo == entry.pr.repo && $0.base == entry.base
                && $0.position < entry.position
        }.count
        let place = rank == 0 ? "キュー 先頭" : "キュー \(rank + 1)番目"
        return entry.updating_from == nil ? place : "\(place)・取り込み中"
    }

    /// 処理中の件の数（一覧の見出しに出す）。
    public static func activeCount(_ lines: [QueueLine]) -> Int {
        lines.filter { !$0.finished }.count
    }

    private static func line(_ entry: MergeQueueEntry, index: UInt32, waitingCount: UInt32) -> QueueLine {
        QueueLine(
            id: entry.id, title: "#\(entry.pr.number) \(entry.title)", url: entry.url, state: stateLabel(entry),
            message: entry.message, waiting: entry.state == .waiting, index: index, waitingCount: waitingCount,
            finished: !isActive(entry.state), stopped: entry.state == .failed)
    }

    private static func repoKey(_ repo: RepoRef) -> String {
        "\(repo.owner)/\(repo.name)"
    }
}

extension DeckState {
    /// 企画のマージキューの一覧。キューに件がなければ空。
    public func queueLines(project: ProjectId) -> [QueueLine] {
        MergeQueuePresentation.lines(mergeQueue, project: project)
    }

    /// 作業の Issue をつないだ看板のカード。
    public func trackCard(for work: WorkRef) -> TrackCard? {
        tracks.first { card in
            card.track.project == work.project && card.track.archived_at == nil
                && (card.track.links ?? []).contains { link in
                    if case .issue(let item) = link.item {
                        return item.repo == work.repo && item.number == work.issue
                    }
                    return false
                }
        }
    }

    /// 作業の PR をマージキューに入れられるなら、その PR。サービスがカードに付けた値を使う
    /// （開いていて Draft でなく、キューを設定したリポジトリのもので、まだキューにない）。
    public func enqueueable(_ work: WorkRef) -> GitHubItem? {
        trackCard(for: work)?.display?.enqueue
    }

    /// 作業の PR がキューで処理中なら、その短い文字。
    public func queueBadge(_ work: WorkSummary) -> String? {
        guard let pr = work.pr else { return nil }
        return MergeQueuePresentation.badge(
            mergeQueue, pr: GitHubItem(repo: work.work.repo, number: pr.number))
    }
}
