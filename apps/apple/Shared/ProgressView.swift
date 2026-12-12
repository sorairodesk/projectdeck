import AVKit
import DeckKit
import SwiftUI

#if os(iOS)
    import UIKit
#else
    import AppKit
#endif

/// 企画の進捗の一覧。ProjectView の下部に埋め込む。
struct ProgressSectionView: View {
    let projectID: ProjectId
    let open: (AppRoute) -> Void
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now

    var body: some View {
        // Color.clear の frame(height: 0) を anchor にして、空の Group でも task が確実に動く。
        Color.clear.frame(height: 0)
            .task(id: projectID) { await model.loadProgress(projectID) }
        if let page = model.progressPages[projectID], !page.items.isEmpty {
            ColumnHeading("進捗", count: page.items.count, tone: .finished)
            ForEach(page.items.indices, id: \.self) { i in
                progressItem(page.items[i])
            }
        }
    }

    @ViewBuilder
    private func progressItem(_ item: ProgressItem) -> some View {
        switch item.content {
        case .report(let report):
            Button {
                open(.report(report))
            } label: {
                ReportRow(report: report)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .plateStyle(.finished)
        case .done(let work):
            WorkProgressRow(work: work, label: "Done", open: open)
                .plateStyle(.finished)
        case .pullRequest(let work):
            WorkProgressRow(work: work, label: "PR", open: open)
                .plateStyle(.working)
        case .attention(let attention):
            Text("判断待ち：\(Presentation.attentionTitle(attention))")
                .foregroundStyle(Theme.ink2)
                .plateStyle(.waiting)
        case .thread(let item):
            Button {
                open(.threadDetail(item))
            } label: {
                ThreadListRow(item: item)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .plateStyle(.finished)
        }
    }
}

// MARK: - 進捗一覧の行

private struct ReportRow: View {
    let report: ProgressReport
    @Environment(DeckModel.self) var model
    @State private var thumbnail: Image? = nil

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            thumbnailView
            VStack(alignment: .leading, spacing: 3) {
                Text(report.title).font(.headline)
                if !report.summary.isEmpty {
                    Text(report.summary)
                        .font(.subheadline)
                        .foregroundStyle(Theme.ink2)
                        .lineLimit(2)
                }
                linksLine
            }
        }
        .task {
            if let data = await model.reportThumbnail(report.id) {
                thumbnail = makeImage(data)
            }
        }
    }

    @ViewBuilder private var thumbnailView: some View {
        Group {
            if let thumbnail {
                thumbnail
                    .resizable()
                    .scaledToFill()
            } else {
                RoundedRectangle(cornerRadius: 4)
                    .fill(Theme.line)
            }
        }
        .frame(width: 80, height: 56)
        .clipShape(RoundedRectangle(cornerRadius: 4))
    }

    @ViewBuilder private var linksLine: some View {
        if !report.links.isEmpty {
            HStack(spacing: 6) {
                ForEach(report.links, id: \.number) { link in
                    Text(linkLabel(link))
                        .font(.caption)
                        .foregroundStyle(Theme.ink2)
                }
            }
        }
    }

    private func linkLabel(_ link: ReportLink) -> String {
        switch link.kind {
        case .issue: return "#\(link.number)"
        case .pullRequest: return "PR #\(link.number)"
        }
    }
}

private struct WorkProgressRow: View {
    let work: WorkSummary
    let label: String
    let open: (AppRoute) -> Void

    var body: some View {
        Button {
            open(.work(work.work))
        } label: {
            HStack(spacing: 8) {
                TagView(text: label)
                Text("#\(work.work.issue) \(work.title)")
                    .font(.subheadline)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

// MARK: - 報告の詳細

struct ReportDetailView: View {
    let report: ProgressReport
    @Environment(DeckModel.self) var model
    @Environment(\.deckNow) var now
    @State private var thumbnail: Image? = nil
    @State private var player: AVPlayer? = nil
    @State private var showFullImage = false
    @State private var fullImageData: Data? = nil

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                mediaSection
                metaSection
                if !report.links.isEmpty {
                    linksSection
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(14)
        }
        .deckScreen()
        .inlineTitle(report.title)
        .sheet(isPresented: $showFullImage) {
            fullImageSheet
        }
        .task {
            if let data = await model.reportThumbnail(report.id) {
                thumbnail = makeImage(data)
            }
            if !model.saver, report.media.kind == .video, let url = model.reportMediaURL(report.id) {
                player = makeMediaPlayer(url, headers: model.mediaHeaders)
            }
        }
    }

    // MARK: - メディア

    @ViewBuilder private var mediaSection: some View {
        Group {
            if model.saver {
                thumbnailView
            } else {
                switch report.media.kind {
                case .video:
                    if let player {
                        VideoPlayer(player: player)
                            .aspectRatio(aspectRatio, contentMode: .fit)
                    } else {
                        thumbnailView
                    }
                case .image:
                    thumbnailView
                        .onTapGesture { showFullImage = true }
                }
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    @ViewBuilder private var thumbnailView: some View {
        if let thumbnail {
            thumbnail
                .resizable()
                .scaledToFit()
        } else {
            RoundedRectangle(cornerRadius: 8)
                .fill(Theme.line)
                .aspectRatio(aspectRatio, contentMode: .fit)
        }
    }

    private var aspectRatio: CGFloat {
        guard report.media.height > 0 else { return 16.0 / 9.0 }
        return CGFloat(report.media.width) / CGFloat(report.media.height)
    }

    // MARK: - メタ情報

    private var metaSection: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(report.title).font(.title3.weight(.semibold))
            if !report.summary.isEmpty {
                Text(report.summary).foregroundStyle(Theme.ink2)
            }
            HStack(spacing: 8) {
                if let author = report.author {
                    Text(author).font(.caption).foregroundStyle(Theme.ink2)
                }
                Text(Presentation.clock(report.posted_at)).font(.caption).foregroundStyle(Theme.ink2)
            }
        }
    }

    // MARK: - 関連

    @ViewBuilder private var linksSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("関連").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink2)
            ForEach(report.links, id: \.number) { link in
                Text(linkLabel(link)).font(.subheadline)
            }
        }
    }

    private func linkLabel(_ link: ReportLink) -> String {
        let repo = "\(link.repo.owner)/\(link.repo.name)"
        switch link.kind {
        case .issue: return "\(repo) #\(link.number)"
        case .pullRequest: return "\(repo) PR #\(link.number)"
        }
    }

    // MARK: - 全画面イメージ

    @ViewBuilder private var fullImageSheet: some View {
        Group {
            if let data = fullImageData, let image = makeImage(data) {
                image
                    .resizable()
                    .scaledToFit()
            } else {
                ProgressView()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .background(Color.black)
        .task {
            if fullImageData == nil {
                fullImageData = await model.reportMedia(report.id)
            }
        }
    }
}

// MARK: - 共通

private func makeImage(_ data: Data) -> Image? {
    #if os(iOS)
        guard let uiImage = UIImage(data: data) else { return nil }
        return Image(uiImage: uiImage)
    #else
        guard let nsImage = NSImage(data: data) else { return nil }
        return Image(nsImage: nsImage)
    #endif
}
