lane_routes! {
    /// Deck 内 bot の一時停止（#773）のルート。
    pub enum BotControlRoute {
        /// → [`crate::BotControlStatus`]。状態・理由・操作者・時刻・保留・解除条件。Web・CLI・MCP が同じ
        /// 状態を読む。通信断は成功扱いしない（クライアントが最終確認時刻と状態未確認を出す）。
        GetBotControl = (Get, "/v2/bot-control", "get_bot_control"),
        /// [`crate::BotControlCommand`] → [`crate::BotControlResponse`]。操作は所有者（または grant を持つ
        /// 運用管理者）のみ。トークンのない要求・mod のオリジンだけで通した要求は `forbidden`。版違い・
        /// 範囲の保留・世代違いは `conflict`（理由コードは `message` の先頭）。
        PostBotControl = (Post, "/v2/bot-control", "post_bot_control"),
    }
}
