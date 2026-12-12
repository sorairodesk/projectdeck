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
    }
}
