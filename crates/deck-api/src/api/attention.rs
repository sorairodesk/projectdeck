lane_routes! {
    /// 判断待ちのルート。
    pub enum AttentionRoute {
        /// [`crate::AnswerRequest`] → [`crate::AttentionItem`]
        AnswerAttention = (Post, "/v2/attention/{attention}/answer", "answer_attention"),
        /// → [`crate::ResolvedAttentionList`]。`ETag` を付け、`If-None-Match` が同じなら 304 を返す。
        ListResolvedAttention = (Get, "/v2/attention/resolved", "list_resolved_attention"),
        /// [`crate::SeenRequest`] → [`crate::AttentionSeen`]。画面やアプリが判断待ちを開いたときに送る。
        MarkAttentionSeen = (Post, "/v2/attention/{attention}/seen", "mark_attention_seen"),
        /// [`crate::attention_groups::RecordGroupAnswerRequest`] → [`crate::attention_groups::GroupAnswer`]。
        /// 似た判断待ちへ同じ答えをまとめて送ったあとに、画面が送る。
        RecordAttentionGroup = (Post, "/v2/attention/groups", "record_attention_group"),
        /// → [`crate::attention_groups::AttentionGroupLog`]
        ListAttentionGroups = (Get, "/v2/attention/groups", "list_attention_groups"),
    }
}
