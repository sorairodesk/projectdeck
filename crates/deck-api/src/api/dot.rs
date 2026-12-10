lane_routes! {
    /// 統括 dot のルート。
    pub enum DotRoute {
        /// → [`crate::CoordinatorList`]
        ListCoordinators = (Get, "/v2/coordinators", "list_coordinators"),
        /// → [`crate::CoordinatorDetail`]
        GetCoordinator = (Get, "/v2/coordinators/{coordinator}", "get_coordinator"),
        /// [`crate::CreateCoordinatorRequest`] → [`crate::Coordinator`]。企画の dot を作る（あれば返す）。
        CreateCoordinator = (Post, "/v2/coordinators", "create_coordinator"),
        /// [`crate::SendRequest`] → [`crate::CoordinatorSendOutcome`]。dot のプロセスがなければ起こす。
        /// 引き継ぎの途中は `conflict`。
        SendCoordinatorMessage = (Post, "/v2/coordinators/{coordinator}/messages", "send_coordinator_message"),
        /// 企画の dot の書き込み1種類の承認を「自動」か「手動」にする。
        /// [`crate::SetDotApprovalRequest`] → [`crate::DotApproval`]
        SetDotApproval = (Post, "/v2/dot-approvals", "set_dot_approval"),
        /// → [`crate::DotReport`]。企画の画面の dot の報告欄（進捗の報告と、注意が要るもの）。
        GetDotReport = (Get, "/v2/projects/{project}/dot-report", "get_dot_report"),
    }
}
