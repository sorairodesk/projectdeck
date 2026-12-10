lane_routes! {
    /// 判断待ちのルート。
    pub enum AttentionRoute {
        /// [`crate::AnswerRequest`] → [`crate::AttentionItem`]
        AnswerAttention = (Post, "/v2/attention/{attention}/answer", "answer_attention"),
        /// → [`crate::ResolvedAttentionList`]。`ETag` を付け、`If-None-Match` が同じなら 304 を返す。
        ListResolvedAttention = (Get, "/v2/attention/resolved", "list_resolved_attention"),
    }
}
