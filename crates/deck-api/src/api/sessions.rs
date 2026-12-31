lane_routes! {
    /// セッションのルート。
    pub enum SessionRoute {
        /// [`crate::StartSessionRequest`] → [`crate::SessionResponse`]
        StartSession = (Post, "/v2/sessions", "start_session"),
        /// → [`crate::SessionResponse`]
        GetSession = (Get, "/v2/sessions/{session}", "get_session"),
        /// → [`crate::AgentList`]。企画をまたいだ Agent の一覧。区分、並び、鮮度はサービスが計算する。
        ListAgents = (Get, "/v2/agents", "list_agents"),
        /// `?before=&after=&limit=&detail=`（[`crate::MessagePageQuery`]）→ [`crate::MessagePage`]。
        /// `ETag` を付け、`If-None-Match` が同じなら 304 を返す。観測しているだけのセッションの会話は、
        /// Claude Code の会話の記録から読んで返す（読むだけ。考えた内容は出さない）。
        ListMessages = (Get, "/v2/sessions/{session}/messages", "list_messages"),
        /// 問い合わせは [`SessionRoute::ListMessages`] と同じ → [`crate::ChatPage`]。話題の会話に出す発言。
        ListChat = (Get, "/v2/sessions/{session}/chat", "list_chat"),
        /// [`crate::SendRequest`] → [`crate::SendOutcome`]。観測しているだけのセッションには `forbidden`。
        SendMessage = (Post, "/v2/sessions/{session}/messages", "send_message"),
        /// 本文は画像そのもの、`?idempotency_key=`（[`crate::AttachmentUploadQuery`]）→
        /// [`crate::AttachmentRef`]。会話に添える画像を上げる（流れは `attachment.rs` の先頭の説明）。
        UploadAttachment = (Post, "/v2/attachments", "upload_attachment"),
        /// → 添えた画像の本体（`Content-Type` は [`crate::AttachmentRef::content_type`] と同じ。HEIC は変換後の `image/jpeg`）
        GetAttachment = (Get, "/v2/attachments/{attachment}", "get_attachment"),
        /// → [`crate::BlockBody`]（添付は本体をそのまま返す）。添付（[`crate::ContentBlock::Attachment`]）の本体は
        /// JSON にせず、PNG・JPEG・GIF・WebP はその `Content-Type`、それ以外は `application/octet-stream`
        /// （`Content-Disposition: attachment`）で返す。`ETag` は中身から作り（`If-None-Match` が同じなら
        /// 304）、`Cache-Control` は `private, max-age=300`（記録が書き直されると同じ ID が別の添付を
        /// 指しうるので immutable にしない）。本体は会話の記録から読むので、記録がない添付と、記録の1行が
        /// 16 MiB を超える添付は 404。
        GetBlock = (Get, "/v2/sessions/{session}/blocks/{block}", "get_block"),
        /// 本文なし → [`crate::SessionResponse`]。ターンを止め、セッションは続けて使える。
        InterruptSession = (Post, "/v2/sessions/{session}/interrupt", "interrupt_session"),
        /// [`crate::ForkSessionRequest`] → [`crate::SessionResponse`]（新しいセッション）
        ForkSession = (Post, "/v2/sessions/{session}/fork", "fork_session"),
        /// 本文なし → [`crate::SessionResponse`]。Deck が持つプロセスを終わらせる（会話の記録は残る）。
        /// 観測しているだけのセッションには `forbidden`。
        CloseSession = (Post, "/v2/sessions/{session}/close", "close_session"),
        /// → [`crate::SessionDiff`]。Deck が持つ作業用のセッションの worktree の、起点のブランチとの
        /// 分かれ目からの変更（コミット済み・未コミット・追跡していないテキストのファイル）。読むだけで、
        /// 上限で切ったところは `truncated` で示す。サービスの PC の worktree だけを読み、ほかの端末で
        /// 動くセッション、会話用・統括のセッション、観測しているだけのセッションには `forbidden`。
        GetSessionDiff = (Get, "/v2/sessions/{session}/diff", "get_session_diff"),
        /// → [`crate::CheckpointList`]。作業のチェックポイント（`checkpoint.rs` の先頭の説明）の一覧。
        /// 新しい順で、ref と残したときの記録だけを読む（worktree は読まない）。使えるセッションは
        /// [`SessionRoute::GetSessionDiff`] と同じ（ほかは `forbidden`）。
        ListCheckpoints = (Get, "/v2/sessions/{session}/checkpoints", "list_checkpoints"),
        /// [`crate::CreateCheckpointRequest`] → [`crate::Checkpoint`]。今の worktree のファイルを残す。
        /// 利用者の索引・`HEAD`・ブランチには触らない。
        CreateCheckpoint = (Post, "/v2/sessions/{session}/checkpoints", "create_checkpoint"),
        /// [`crate::RestoreCheckpointRequest`] → [`crate::RestoreCheckpointOutcome`]。worktree のファイルを
        /// チェックポイントの時点へ戻す（先に今の状態を「戻す前」として残す）。会話・`HEAD`・ブランチは
        /// 戻さない。作業中のセッションには `conflict`、`confirm` が `true` でなければ `invalid`、git が
        /// 無視するファイルとぶつかるときも `conflict`（何も書き換えない）。
        RestoreCheckpoint = (Post, "/v2/sessions/{session}/checkpoints/{checkpoint}/restore", "restore_checkpoint"),
        /// `?to=`（[`crate::CheckpointDiffQuery`]）→ [`crate::CheckpointDiff`]。チェックポイントから、
        /// `to` のチェックポイントか今の worktree までの変更。まだ対応していないので、今は `conflict` を返す。
        GetCheckpointDiff = (Get, "/v2/sessions/{session}/checkpoints/{checkpoint}/diff", "get_checkpoint_diff"),
        /// → [`crate::SessionSkillList`]。入力欄の「/」で出す技能の一覧（`skills.rs` の先頭の説明）。
        /// まだ仮で、ある会話には常に `not_yet` を返す。
        GetSessionSkills = (Get, "/v2/sessions/{session}/skills", "get_session_skills"),
        /// [`crate::BindingRequest`] → [`crate::WorkBinding`]。既存のセッション（観測しているだけのものも）を
        /// 企画・作業に紐づける。
        AddBinding = (Post, "/v2/bindings", "add_binding"),
        /// [`crate::BindingRequest`] → [`crate::WorkBinding`]（外した紐づけ）
        RemoveBinding = (Post, "/v2/bindings/remove", "remove_binding"),
    }
}
