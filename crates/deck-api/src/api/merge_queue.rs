lane_routes! {
    /// マージキューのルート。
    pub enum MergeQueueRoute {
        /// [`crate::EnqueuePrRequest`] → [`crate::MergeQueueEntry`]。PR をマージキューに入れる。入れることが
        /// develop への merge と、そのあとの本番投入の承認になる。同じ PR がもうキューにあれば `conflict`。
        EnqueuePr = (Post, "/v2/merge-queue", "enqueue_pr"),
        /// [`crate::MergeQueueEntryRequest`] → [`crate::MergeQueueEntry`]。待っている PR をキューから外す。
        /// merge したあとの PR は外せない（`conflict`）。
        RemoveMergeQueueEntry = (Post, "/v2/merge-queue/{entry}/remove", "remove_merge_queue_entry"),
        /// [`crate::MoveMergeQueueEntryRequest`] → [`crate::MergeQueueEntry`]。待っている PR の順番を変える。
        MoveMergeQueueEntry = (Post, "/v2/merge-queue/{entry}/move", "move_merge_queue_entry"),
    }
}
