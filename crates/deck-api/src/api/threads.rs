lane_routes! {
    /// スレッドのルート。
    pub enum ThreadRoute {
        /// → [`crate::ThreadListPage`]。新しい順。
        ListThreads = (Get, "/v2/projects/{project}/threads", "list_threads"),
        /// `Content-Type` が動画か画像なら、本文はファイル、クエリに [`crate::CreateThreadQuery`]。
        /// `Content-Type: application/json` なら本文は [`crate::CreateTextThreadRequest`]。
        /// → [`crate::ThreadPage`]
        CreateThread = (Post, "/v2/projects/{project}/threads", "create_thread"),
        /// → [`crate::ThreadPage`]
        GetThread = (Get, "/v2/threads/{thread}", "get_thread"),
        /// `Content-Type` が動画か画像なら本文はファイル、クエリに [`crate::AddThreadPostQuery`]。
        /// `Content-Type: application/json` なら本文は [`crate::AddTextPostRequest`]。
        /// → [`crate::ThreadPost`]
        AddThreadPost = (Post, "/v2/threads/{thread}/posts", "add_thread_post"),
        /// → 投稿の動画か画像の本体
        GetThreadPostMedia = (Get, "/v2/thread-posts/{post}/media", "get_thread_post_media"),
        /// → 投稿の縮小版（JPEG）
        GetThreadPostThumbnail = (Get, "/v2/thread-posts/{post}/thumbnail", "get_thread_post_thumbnail"),
        /// [`crate::UpdateDraftRequest`] → [`crate::ThreadPost`]。下書きを保存し状態を `draft` に戻す。
        /// 空の文字列は `invalid`。
        UpdateThreadPostDraft = (Put, "/v2/thread-posts/{post}/draft", "update_thread_post_draft"),
        /// [`crate::ConfirmDraftRequest`] → [`crate::ThreadPost`]。今の下書きと一致するときだけ
        /// 状態を `confirmed` にする。一致しなければ `conflict`。
        ConfirmThreadPostDraft = (Post, "/v2/thread-posts/{post}/draft/confirm", "confirm_thread_post_draft"),
        /// スレッドで会話する。[`crate::SendRequest`] → [`crate::ThreadSendOutcome`]
        SendThreadMessage = (Post, "/v2/threads/{thread}/messages", "send_thread_message"),
    }
}
