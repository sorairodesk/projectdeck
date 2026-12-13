lane_routes! {
    /// 進捗・報告・動きのルート。
    pub enum ReportRoute {
        /// → [`crate::ProgressPage`]
        ListProgress = (Get, "/v2/projects/{project}/progress", "list_progress"),
        /// `?before=&limit=`（[`crate::ProjectActivityQuery`]）→ [`crate::ProjectActivity`]。
        /// 企画の出来事を、枝（Track など）と項目（Issue・PR・セッション）の木で返す。
        GetProjectActivity = (Get, "/v2/projects/{project}/activity", "get_project_activity"),
        /// `?before=&limit=`（[`crate::ProjectHistoryQuery`]）→ [`crate::ProjectHistory`]。
        /// 企画の履歴（Issue の列の移動、PR、報告の投稿）を、期間で切らずに新しい方から返す。
        GetProjectHistory = (Get, "/v2/projects/{project}/history", "get_project_history"),
        /// 本文はファイル、`?idempotency_key=&title=…`（[`crate::ReportUploadQuery`]）→
        /// [`crate::ProgressReport`]
        PostReport = (Post, "/v2/projects/{project}/reports", "post_report"),
        /// `?before=&limit=&server=&caller=&tool=&failed=`（[`crate::McpCallQuery`]）→
        /// [`crate::McpCallPage`]。Deck の MCP の窓口で呼ばれた道具の履歴を、新しい順に返す。
        ListMcpCalls = (Get, "/v2/mcp-calls", "list_mcp_calls"),
        /// → 報告の動画か画像の本体
        GetReportMedia = (Get, "/v2/reports/{report}/media", "get_report_media"),
        /// → 報告の縮小版（JPEG）
        GetReportThumbnail = (Get, "/v2/reports/{report}/thumbnail", "get_report_thumbnail"),
    }
}
