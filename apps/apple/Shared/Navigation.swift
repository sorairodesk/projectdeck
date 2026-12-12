import DeckKit
import SwiftUI

/// 画面の行き先。
enum AppRoute: Hashable {
    case session(SessionId)
    case project(ProjectId)
    case work(WorkRef)
    case attention(AttentionId)
    case coordinatorList
    case coordinator(CoordinatorId)
    case ideas
    case report(ProgressReport)
    case threadDetail(ThreadListItem)
    case agentSettings
}

struct RouteView: View {
    let route: AppRoute
    /// 分岐や会話の開始で、別の画面を開く。
    let open: (AppRoute) -> Void

    var body: some View {
        switch route {
        case .session(let id):
            ConversationView(sessionID: id, open: open).id(id)
        case .project(let id):
            ProjectView(projectID: id, open: open).id(id)
        case .work(let ref):
            WorkDetailView(work: ref).id(ref)
        case .attention(let id):
            AttentionDetailView(attentionID: id)
        case .coordinatorList:
            CoordinatorListView(open: open)
        case .coordinator(let id):
            CoordinatorDetailView(coordinatorID: id, open: open).id(id)
        case .ideas:
            IdeaListView(open: open)
        case .report(let report):
            ReportDetailView(report: report).id(report.id)
        case .threadDetail(let item):
            ThreadDetailView(item: item).id(item.id)
        case .agentSettings:
            AgentSettingsView()
        }
    }
}
