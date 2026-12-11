lane_routes! {
    /// 指示メモと mod のルート。
    pub enum UiPickRoute {
        /// `?url=`（[`crate::PickContextQuery`]）→ [`crate::PickContext`]
        GetPickContext = (Get, "/v2/ui-pick/context", "get_pick_context"),
        /// 本文は画像そのもの、`?idempotency_key=`（[`crate::PickImageUploadQuery`]）→
        /// [`crate::PickImageRef`]
        UploadPickImage = (Post, "/v2/projects/{project}/ui-pick-images", "upload_pick_image"),
        /// → 貼った画像の本体
        GetPickImage = (Get, "/v2/ui-pick-images/{image}", "get_pick_image"),
        /// → [`crate::UiNotePage`]。新しい順。
        ListUiNotes = (Get, "/v2/projects/{project}/ui-notes", "list_ui_notes"),
        /// [`crate::CreateUiNoteRequest`] → [`crate::UiNote`]。保存して送り先へ送る。
        CreateUiNote = (Post, "/v2/projects/{project}/ui-notes", "create_ui_note"),
        /// [`crate::ResendUiNoteRequest`] → [`crate::UiNote`]
        ResendUiNote = (Post, "/v2/ui-notes/{note}/resend", "resend_ui_note"),
        /// [`crate::CreateUiNoteIssueRequest`] → [`crate::UiNote`]。指示メモから Issue を作る。
        CreateUiNoteIssue = (Post, "/v2/ui-notes/{note}/issue", "create_ui_note_issue"),
        /// → [`crate::ProjectModList`]
        ListProjectMods = (Get, "/v2/projects/{project}/mods", "list_project_mods"),
        /// [`crate::SetProjectModRequest`] → [`crate::ProjectMod`]
        SetProjectMod = (Post, "/v2/projects/{project}/mods", "set_project_mod"),
    }
}
