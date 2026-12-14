import AVKit
import DeckKit
import SwiftUI

#if os(iOS)
    import UIKit
#else
    import AppKit
#endif

// MARK: - 進捗ページに出るスレッドの行

struct ThreadListRow: View {
    let item: ThreadListItem
    @Environment(DeckModel.self) var model
    @State private var thumbnail: Image? = nil
    /// 表示の密度（#238）。詰めるときは補足の項目を畳む。
    @AppStorage(Density.settingsKey) private var densityRaw = Density.standard.rawValue

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            // 写真は補足。詰めるときは畳み、開いたスレッドでは出す（#238）。
            if Density.stored(densityRaw).showsDetails {
                thumbnailView
            }
            VStack(alignment: .leading, spacing: 3) {
                Text(item.title).font(.headline)
                HStack(spacing: 8) {
                    Text("\(item.post_count) 件")
                        .font(.subheadline)
                        .foregroundStyle(Theme.ink2)
                    Text(Presentation.clock(item.last_post_at))
                        .font(.subheadline)
                        .foregroundStyle(Theme.ink2)
                }
            }
        }
        .task(id: item.latest_post_id) {
            if item.latest_media != nil, let data = await model.threadPostThumbnail(item.latest_post_id) {
                thumbnail = makeThreadImage(data)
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
                    .fill(item.latest_media != nil ? Theme.line : Color.clear)
            }
        }
        .frame(width: 80, height: 56)
        .clipShape(RoundedRectangle(cornerRadius: 4))
    }
}

// MARK: - スレッドの詳細

struct ThreadDetailView: View {
    let item: ThreadListItem
    @Environment(DeckModel.self) var model
    @State private var postBody = ""
    @State private var isSending = false

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                if let page = model.threadPages[item.id] {
                    ForEach(page.posts, id: \.id) { post in
                        ThreadPostRow(post: post, threadId: item.id)
                    }
                } else {
                    ProgressView()
                        .frame(maxWidth: .infinity)
                        .padding(.top, 40)
                }
                textInputSection
            }
            .padding(14)
        }
        .deckScreen()
        .inlineTitle(item.title)
        .task(id: item.id) { await model.loadThread(item.id) }
    }

    private var textInputSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("投稿を追加").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink2)
            OutboxNotice(target: .thread(item.id), draft: $postBody)
            TextEditor(text: $postBody)
                .frame(minHeight: 80)
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(Theme.line))
            Button {
                guard !postBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
                isSending = true
                let body = postBody
                postBody = ""
                Task {
                    // つながらなくても文は送り待ちに預かり、つながったら押した順に送る（#219③）。
                    await model.addTextPost(item.id, body: body)
                    isSending = false
                }
            } label: {
                Text(isSending ? "送信中…" : "送信")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .disabled(isSending || postBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .padding(.top, 8)
    }
}

// MARK: - スレッドの1件の投稿の行

private struct ThreadPostRow: View {
    let post: ThreadPost
    let threadId: ThreadId
    @Environment(DeckModel.self) var model
    @State private var thumbnail: Image? = nil
    @State private var player: AVPlayer? = nil
    @State private var draftText: String = ""
    @State private var isSavingDraft = false
    @State private var isConfirmingDraft = false
    @State private var isEditingConfirmed = false
    @State private var showShareConfirm = false
    @State private var isDownloading = false
    @State private var downloadedVideoURL: URL? = nil
    @State private var downloadTask: Task<Void, Never>? = nil
    #if os(iOS)
        @State private var showShareSheet = false
    #endif

    private var isConfirmed: Bool { post.draft?.state == .confirmed }
    private var inEditMode: Bool { !isConfirmed || isEditingConfirmed }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let media = post.media {
                mediaView(media)
                    .clipShape(RoundedRectangle(cornerRadius: 8))
            }
            if !post.body.isEmpty {
                Text(post.body)
                    .font(.body)
            }
            draftSection
            HStack(spacing: 8) {
                if let author = post.author {
                    Text(author).font(.caption).foregroundStyle(Theme.ink2)
                }
                Text(Presentation.clock(post.posted_at)).font(.caption).foregroundStyle(Theme.ink2)
                Spacer()
                Text("\(post.pos + 1) / ?").font(.caption).foregroundStyle(Theme.ink2)
            }
        }
        .padding(10)
        .background(Theme.surface)
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .task(id: post.id) {
            draftText = post.draft?.text ?? ""
            guard let media = post.media else { return }
            if let data = await model.threadPostThumbnail(post.id) {
                thumbnail = makeThreadImage(data)
            }
            if !model.saver, media.kind == .video, let url = model.threadPostMediaURL(post.id) {
                player = makeMediaPlayer(url, headers: model.mediaHeaders)
            }
        }
        .onChange(of: post.draft?.text) { _, newText in
            if let newText { draftText = newText }
        }
        .onChange(of: post.draft?.state) { _, state in
            if state != .confirmed { isEditingConfirmed = false }
        }
        .onDisappear {
            cleanUpTempFile()
            downloadTask?.cancel()
        }
        .confirmationDialog(
            shareConfirmTitle,
            isPresented: $showShareConfirm,
            titleVisibility: .visible
        ) {
            Button("取得して共有") {
                if let media = post.media { startVideoDownload(media: media) }
            }
            Button("キャンセル", role: .cancel) {}
        }
        #if os(iOS)
        .sheet(isPresented: $showShareSheet, onDismiss: cleanUpTempFile) {
            if let url = downloadedVideoURL {
                ShareActivityView(text: post.draft?.text ?? "", fileURL: url)
            }
        }
        #endif
    }

    private var shareConfirmTitle: String {
        if let media = post.media {
            return "動画 \(formatBytes(media.size_bytes)) を取得して共有します"
        }
        return "動画を取得して共有します"
    }

    // MARK: - 下書きセクション

    @ViewBuilder
    private var draftSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("報告文").font(.caption.weight(.semibold)).foregroundStyle(Theme.ink2)
            TextEditor(text: $draftText)
                .frame(minHeight: 60)
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(Theme.line))
                .disabled(!inEditMode)
            HStack(spacing: 8) {
                if inEditMode {
                    editModeButtons
                } else {
                    confirmedModeButtons
                }
            }
        }
    }

    @ViewBuilder
    private var editModeButtons: some View {
        Button {
            isSavingDraft = true
            let text = draftText
            Task {
                await model.updateDraft(post.id, text: text, threadId: threadId)
                isSavingDraft = false
                isEditingConfirmed = false
            }
        } label: {
            Text(isSavingDraft ? "保存中…" : "保存")
        }
        .buttonStyle(.bordered)
        .disabled(isSavingDraft || draftText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

        if post.draft != nil {
            let textMatches = draftText == post.draft?.text
            Button {
                isConfirmingDraft = true
                let text = draftText
                Task {
                    await model.confirmDraft(post.id, text: text, threadId: threadId)
                    isConfirmingDraft = false
                }
            } label: {
                Text(isConfirmingDraft ? "確認中…" : (textMatches ? "確認" : "保存してから確認"))
            }
            .buttonStyle(.borderedProminent)
            .disabled(isConfirmingDraft || !textMatches)
        }

        if isEditingConfirmed {
            Button {
                isEditingConfirmed = false
                draftText = post.draft?.text ?? ""
            } label: {
                Text("キャンセル")
            }
            .buttonStyle(.bordered)
        }
    }

    @ViewBuilder
    private var confirmedModeButtons: some View {
        Button { isEditingConfirmed = true } label: { Text("編集") }
            .buttonStyle(.bordered)

        shareButton
    }

    // MARK: - 共有

    @ViewBuilder
    private var shareButton: some View {
        if post.media?.kind == .video {
            if isDownloading {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("取得中…").font(.caption2).foregroundStyle(Theme.ink2)
                    Button {
                        downloadTask?.cancel()
                        downloadTask = nil
                        isDownloading = false
                    } label: {
                        Text("取消")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                }
            } else if let url = downloadedVideoURL {
                #if os(iOS)
                Button {
                    showShareSheet = true
                } label: {
                    Label("今すぐ共有", systemImage: "square.and.arrow.up")
                }
                .buttonStyle(.bordered)
                #else
                ShareLink(item: url, message: Text(post.draft?.text ?? "")) {
                    Label("今すぐ共有", systemImage: "square.and.arrow.up")
                }
                .buttonStyle(.bordered)
                #endif
            } else {
                Button {
                    showShareConfirm = true
                } label: {
                    Label("共有", systemImage: "square.and.arrow.up")
                }
                .buttonStyle(.bordered)
            }
        }
    }

    private func startVideoDownload(media: ReportMedia) {
        isDownloading = true
        cleanUpTempFile()
        let ext = fileExtension(for: media.content_type)
        let tempURL = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString)
            .appendingPathExtension(ext)
        let postId = post.id
        downloadTask = Task {
            guard let data = await model.threadPostMedia(postId) else {
                isDownloading = false
                return
            }
            guard !Task.isCancelled else {
                isDownloading = false
                return
            }
            do {
                try data.write(to: tempURL)
                downloadedVideoURL = tempURL
                #if os(iOS)
                showShareSheet = true
                #endif
            } catch {
                // 書き込みに失敗してもダウンロード状態だけ解除する
            }
            isDownloading = false
        }
    }

    private func cleanUpTempFile() {
        if let url = downloadedVideoURL {
            try? FileManager.default.removeItem(at: url)
            downloadedVideoURL = nil
        }
    }

    // MARK: - メディア表示

    @ViewBuilder
    private func mediaView(_ media: ReportMedia) -> some View {
        let aspect = media.height > 0 ? CGFloat(media.width) / CGFloat(media.height) : 16.0 / 9.0
        Group {
            if model.saver {
                VStack(spacing: 4) {
                    thumbnailView(aspect: aspect)
                    if media.kind == .video {
                        Text(formatBytes(media.size_bytes))
                            .font(.caption2)
                            .foregroundStyle(Theme.ink2)
                    }
                }
            } else {
                switch media.kind {
                case .video:
                    if let player {
                        VideoPlayer(player: player).aspectRatio(aspect, contentMode: .fit)
                    } else {
                        thumbnailView(aspect: aspect)
                    }
                case .image:
                    thumbnailView(aspect: aspect)
                }
            }
        }
    }

    @ViewBuilder
    private func thumbnailView(aspect: CGFloat) -> some View {
        if let thumbnail {
            thumbnail.resizable().scaledToFit()
        } else {
            RoundedRectangle(cornerRadius: 8)
                .fill(Theme.line)
                .aspectRatio(aspect, contentMode: .fit)
        }
    }
}

// MARK: - 共有シート（iOS）

#if os(iOS)
    private struct ShareActivityView: UIViewControllerRepresentable {
        let text: String
        let fileURL: URL

        func makeUIViewController(context: Context) -> UIActivityViewController {
            UIActivityViewController(activityItems: [text, fileURL], applicationActivities: nil)
        }

        func updateUIViewController(_ vc: UIActivityViewController, context: Context) {}
    }
#endif

// MARK: - 共通

private func fileExtension(for contentType: String) -> String {
    switch contentType {
    case "video/mp4": return "mp4"
    case "video/quicktime": return "mov"
    case "video/x-m4v": return "m4v"
    default: return "mp4"
    }
}

private func formatBytes(_ bytes: UInt32) -> String {
    let mb = Double(bytes) / 1_048_576
    if mb >= 1 {
        return String(format: "%.1f MB", mb)
    } else {
        let kb = Double(bytes) / 1024
        return String(format: "%.0f KB", kb)
    }
}

private func makeThreadImage(_ data: Data) -> Image? {
    #if os(iOS)
        guard let uiImage = UIImage(data: data) else { return nil }
        return Image(uiImage: uiImage)
    #else
        guard let nsImage = NSImage(data: data) else { return nil }
        return Image(nsImage: nsImage)
    #endif
}
