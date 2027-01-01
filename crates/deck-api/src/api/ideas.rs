lane_routes! {
    /// Idea のルート。
    pub enum IdeaRoute {
        /// → [`crate::IdeaList`]（新しい順）。`ETag` を付け、`If-None-Match` が同じなら 304 を返す。
        ListIdeas = (Get, "/v2/ideas", "list_ideas"),
        /// [`crate::CreateIdeaRequest`] → [`crate::Idea`]。サービスの保存先に置いて返し、下書きは
        /// そのあとで作る。応答の時点では GitHub に書いていない。
        CreateIdea = (Post, "/v2/ideas", "create_idea"),
        /// [`crate::PromoteIdeaRequest`] → [`crate::Idea`]。GitHub に Issue を作り、Idea 列に入れる
        /// （クライアントは利用者がボタンを押したときだけ呼ぶ。設定が「自動」の企画では、サービスが
        /// 下書きのできたあとに同じ処理をする）。結果は応答の `state` で見分ける。同じ Idea から
        /// Issue は1つしか作らないので、`idempotency_key` は持たない。
        PromoteIdea = (Post, "/v2/ideas/{idea}/issue", "promote_idea"),
        /// → [`crate::Idea`]。下書きの状態を取り直す。
        GetIdea = (Get, "/v2/ideas/{idea}", "get_idea"),
        /// 本文なし → [`crate::Idea`]。下書きを作り直す。作成中ならそのまま返す。Issue の作成を
        /// 始めた Idea では `conflict`。
        CreateIdeaDraft = (Post, "/v2/ideas/{idea}/draft", "create_idea_draft"),
        /// [`crate::UpdateIdeaRequest`] → [`crate::Idea`]。本文を書き直し、下書きを作り直す（作り直した
        /// 下書きは、自動の設定の企画でも Issue にしない）。同じ本文ならそのまま返す。Issue の作成を
        /// 始めた Idea では `conflict`（Issue の方を直す）。
        UpdateIdea = (Put, "/v2/ideas/{idea}/text", "update_idea"),
        /// 本文なし → [`crate::Idea`]（消す前の Idea）。一覧から消す。保存先のファイルは
        /// `.deleted/` に移すだけで、手で戻せる。作った Issue は GitHub に残る。Issue の作成の
        /// 途中（`creating`・`column_pending`）では `conflict`。
        DeleteIdea = (Post, "/v2/ideas/{idea}/delete", "delete_idea"),
        /// [`crate::SetIdeaIssueSettingRequest`] → [`crate::IdeaIssueSetting`]
        SetIdeaIssueSetting = (Post, "/v2/idea-issue-settings", "set_idea_issue_setting"),
        /// → [`crate::IdeaConfidenceSettingList`]。企画ごとの確度のしきい値。
        GetIdeaConfidenceSettings =
            (Get, "/v2/idea-confidence-settings", "get_idea_confidence_settings"),
        /// [`crate::SetIdeaConfidenceSettingRequest`] → [`crate::IdeaConfidenceSetting`]。確度は目安で
        /// 権限の境界ではない。
        SetIdeaConfidenceSetting =
            (Post, "/v2/idea-confidence-settings", "set_idea_confidence_setting"),
    }
}
