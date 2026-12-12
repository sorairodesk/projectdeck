import DeckKit
import PhotosUI
import SwiftUI

/// 企画のアイコンの表示・登録・削除。
struct ProjectIconView: View {
    let projectID: ProjectId
    @Environment(DeckModel.self) var model
    @State private var pickerItem: PhotosPickerItem?
    @State private var showsFilePicker = false
    @State private var uploading = false
    @State private var removing = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("アイコン").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink2)
            HStack(spacing: 14) {
                iconPreview
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        PhotosPicker(
                            selection: $pickerItem,
                            matching: .images,
                            photoLibrary: .shared()
                        ) {
                            Label(hasIcon ? "変更（写真）" : "登録（写真）", systemImage: "photo.badge.plus")
                        }
                        .buttonStyle(.bordered)
                        .disabled(uploading)
                        Button {
                            showsFilePicker = true
                        } label: {
                            Label("ファイル", systemImage: "folder.badge.plus")
                        }
                        .buttonStyle(.bordered)
                        .disabled(uploading)
                    }
                    if hasIcon {
                        Button(role: .destructive) {
                            Task { await removeIcon() }
                        } label: {
                            Label("削除", systemImage: "trash")
                        }
                        .buttonStyle(.bordered)
                        .disabled(removing)
                    }
                }
                Spacer()
                if uploading || removing {
                    ProgressView()
                }
            }
        }
        .onChange(of: pickerItem) { _, item in
            guard let item else { return }
            Task { await uploadIconFromPicker(item) }
        }
        .fileImporter(
            isPresented: $showsFilePicker,
            allowedContentTypes: [.image],
            allowsMultipleSelection: false
        ) { result in
            if case .success(let urls) = result, let url = urls.first {
                Task { await uploadIconFromFile(url) }
            }
        }
        .task(id: projectID) { await model.loadProjectIcon(projectID) }
    }

    private var hasIcon: Bool {
        model.state?.project(projectID)?.icon_version != nil
    }

    @ViewBuilder private var iconPreview: some View {
        if let data = model.projectIcons[projectID],
           let img = PlatformImage(data: data)
        {
            Image(platformImage: img)
                .resizable()
                .scaledToFill()
                .frame(width: 64, height: 64)
                .clipShape(RoundedRectangle(cornerRadius: 12))
        } else {
            RoundedRectangle(cornerRadius: 12)
                .fill(Theme.fill)
                .frame(width: 64, height: 64)
                .overlay {
                    Image(systemName: "photo")
                        .foregroundStyle(Theme.ink2)
                }
        }
    }

    private func uploadIconFromPicker(_ item: PhotosPickerItem) async {
        guard let data = try? await item.loadTransferable(type: Data.self),
              let png = squareCroppedPNG(from: data)
        else { return }
        uploading = true
        defer { uploading = false; pickerItem = nil }
        await model.setProjectIcon(projectID, pngData: png)
    }

    private func uploadIconFromFile(_ url: URL) async {
        guard url.startAccessingSecurityScopedResource() else { return }
        defer { url.stopAccessingSecurityScopedResource() }
        guard let data = try? Data(contentsOf: url),
              let png = squareCroppedPNG(from: data)
        else { return }
        uploading = true
        defer { uploading = false }
        await model.setProjectIcon(projectID, pngData: png)
    }

    private func removeIcon() async {
        removing = true
        defer { removing = false }
        await model.removeProjectIcon(projectID)
    }
}

