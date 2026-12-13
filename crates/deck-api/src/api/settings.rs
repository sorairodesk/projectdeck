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
    }
}
