import DeckKit
import SwiftUI

/// 作業の詳細の「費用（直近7日）」（#229 の③）。開いたときに1回だけ費用の台帳を読み、
/// この Track の行を出す。看板のカードには出さない。
struct TrackCostSection: View {
    let track: TrackId
    @Environment(DeckModel.self) var model
    @State private var expanded = false
    @State private var line: String?

    var body: some View {
        DisclosureGroup(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: 4) {
                Text(line ?? "読み込み中…").font(.callout).foregroundStyle(Theme.ink2)
                Text(CostPresentation.estimateNote).font(.caption).foregroundStyle(Theme.ink2)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.top, 4)
        } label: {
            Text("費用（直近7日）").font(.headline)
        }
        .task(id: expanded) {
            if expanded && line == nil {
                line = await model.trackCostLine(track)
            }
        }
    }
}
