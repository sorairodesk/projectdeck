lane_routes! {
    /// 設定のルート。
    pub enum SettingsRoute {
        /// 役割ごとの既定のモデルと推論の強さ。→ [`crate::AgentDefaults`]。`ETag` を付け、
        /// `If-None-Match` が同じなら 304 を返す（サービスの設定の値で、`rev` では変化が分からないため）。
        GetAgentDefaults = (Get, "/v2/agent-defaults", "get_agent_defaults"),
        /// 企画かセッションのモデルと推論の強さを置き換える。
        /// [`crate::SetAgentSettingsRequest`] → [`crate::AgentSettings`]
        SetAgentSettings = (Post, "/v2/agent-settings", "set_agent_settings"),
        /// 選べるハーネスと企画ごとの選択（#296）。→ [`crate::HarnessesResponse`]
        GetHarnesses = (Get, "/v2/harnesses", "get_harnesses"),
        /// 企画のハーネスを選ぶ・既定に戻す。利用者の操作だけで、bot の道具には出さない。
        /// [`crate::SetProjectHarnessRequest`] → [`crate::HarnessesResponse`]
        SetProjectHarness = (Post, "/v2/project-harness", "set_project_harness"),
        /// 選べる Claude のアカウントの名前と、企画ごとの今の選択とその出どころ（#646）。フォルダの道のりは
        /// 返さない。→ [`crate::ClaudeAccountsResponse`]
        GetClaudeAccounts = (Get, "/v2/claude-accounts", "get_claude_accounts"),
        /// 企画の Claude のアカウントを選ぶ・既定のログインにする・ファイルの対応に戻す。利用者の操作
        /// だけで、bot の道具には出さない。
        /// [`crate::SetProjectClaudeAccountRequest`] → [`crate::ClaudeAccountsResponse`]
        SetProjectClaudeAccount = (Post, "/v2/project-claude-account", "set_project_claude_account"),
        /// 判断待ちの通知（ntfy）の設定と、最後に送った結果（#355）。→ [`crate::NotificationSettings`]
        GetNotificationSettings = (Get, "/v2/notification-settings", "get_notification_settings"),
        /// 通知の設定を変える。利用者の操作だけで、bot の道具には出さない。
        /// [`crate::SetNotificationSettingsRequest`] → [`crate::NotificationSettings`]
        SetNotificationSettings = (Post, "/v2/notification-settings", "set_notification_settings"),
        /// 今の設定でテストの通知を1通送る。→ [`crate::NotificationAttempt`]
        TestNotification = (Post, "/v2/notification-settings/test", "test_notification"),
        /// おやすみモード（#412）の今の状態と、最後に終わった夜。→ [`crate::OvernightMode`]
        GetOvernight = (Get, "/v2/overnight", "get_overnight"),
        /// おやすみモードを ON・OFF にする。利用者の操作だけで、bot の道具には出さない。
        /// [`crate::SetOvernightRequest`] → [`crate::OvernightMode`]
        SetOvernight = (Post, "/v2/overnight", "set_overnight"),
        /// 最後に終わった夜のまとめ。まだ一度も終わっていなければ `not_found`。
        /// → [`crate::OvernightSummary`]
        GetOvernightSummary = (Get, "/v2/overnight/summary", "get_overnight_summary"),
        /// 企画ごとの判断待ちの上限と1日の目安（#272）。→ [`crate::AttentionLimits`]
        GetAttentionLimits = (Get, "/v2/attention-limits", "get_attention_limits"),
        /// 企画の判断待ちの上限と1日の目安を決める・消す。利用者の操作だけで、bot の道具には出さない。
        /// [`crate::SetAttentionLimitRequest`] → [`crate::AttentionLimits`]
        SetAttentionLimit = (Post, "/v2/attention-limits", "set_attention_limit"),
        /// 企画の注意予算と背圧の今の状態（#272）。副作用なし（読むだけ）。クエリは `project`。
        /// → [`crate::AttentionPressureResponse`]
        GetAttentionPressure = (Get, "/v2/attention-pressure", "get_attention_pressure"),
        /// 企画の新ポリシーの保存状態と設定世代（強い `ETag`）。→ [`crate::AttentionPressurePolicySnapshot`]
        GetAttentionPressurePolicy = (Get, "/v2/attention-pressure/{project}/policy", "get_attention_pressure_policy"),
        /// 企画の新ポリシーを置き換えずに更新する。`If-Match` と `idempotency_key` が必須。利用者の操作だけで、
        /// bot の道具には出さない。[`crate::SetPressurePolicyRequest`] → [`crate::AttentionPressureResponse`]
        SetAttentionPressurePolicy = (Put, "/v2/attention-pressure/{project}/policy", "set_attention_pressure_policy"),
        /// Deck の側が使う MCP サーバーの一覧（#88）。値の鍵は返さない。→ [`crate::McpServerList`]
        ListMcpServers = (Get, "/v2/mcp-servers", "list_mcp_servers"),
        /// MCP サーバーを足すか直す。利用者の操作だけで、bot の道具には出さない。
        /// [`crate::SetMcpServerRequest`] → [`crate::McpServerList`]
        SetMcpServer = (Post, "/v2/mcp-servers", "set_mcp_server"),
        /// MCP サーバーを消す。[`crate::McpServerNameRequest`] → [`crate::McpServerList`]
        DeleteMcpServer = (Post, "/v2/mcp-servers/delete", "delete_mcp_server"),
        /// MCP サーバーにつながるか試す（`initialize` と `tools/list`）。
        /// [`crate::McpServerNameRequest`] → [`crate::McpServerTest`]
        TestMcpServer = (Post, "/v2/mcp-servers/test", "test_mcp_server"),
        /// MCP サーバーの取り込みの候補を見る（#88 の②）。値の鍵は返さない。
        /// [`crate::McpImportRequest`] → [`crate::McpImportPreview`]
        PreviewMcpImport = (Post, "/v2/mcp-servers/import/preview", "preview_mcp_import"),
        /// 選んだ候補を取り込む。同じ名前があれば置き換える。
        /// [`crate::McpImportRequest`] → [`crate::McpServerList`]
        ImportMcpServers = (Post, "/v2/mcp-servers/import", "import_mcp_servers"),
    }
}
