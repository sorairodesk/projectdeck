lane_routes! {
    /// 企画のルート。
    pub enum ProjectRoute {
        /// [`crate::SetProjectActiveRequest`] → [`crate::ProjectSummary`]。企画の Active を切り替える。
        SetProjectActive = (Post, "/v2/projects/{project}/active", "set_project_active"),
        /// [`crate::SetProjectKindsRequest`] → [`crate::ProjectSummary`]。企画の種類のタグを置き換える。
        /// 定義の順にそろえて重複を除き、`pcb` があれば `hardware` を足して保存する。
        SetProjectKinds = (Post, "/v2/projects/{project}/kinds", "set_project_kinds"),
        /// `?v=`（[`crate::ProjectIconQuery`]）→ 画像（PNG か JPEG）。`ETag` を付け、`If-None-Match` が
        /// 同じなら 304 を返す。`v` が今の版と同じなら長く保存してよい `Cache-Control` を付ける。
        /// アイコンがなければ `not_found`。
        GetProjectIcon = (Get, "/v2/projects/{project}/icon", "get_project_icon"),
        /// 本文は画像そのもの（`Content-Type` は `image/png` か `image/jpeg`）→ [`crate::ProjectSummary`]。
        /// 受け付けるのは [`crate::PROJECT_ICON_MAX_BYTES`] 以下で、1辺が
        /// [`crate::PROJECT_ICON_MIN_SIDE`] 以上 [`crate::PROJECT_ICON_MAX_SIDE`] 以下、長い辺が短い辺の
        /// 1.1 倍以下の画像だけ。
        SetProjectIcon = (Post, "/v2/projects/{project}/icon", "set_project_icon"),
        /// 本文なし → [`crate::ProjectSummary`]。アイコンを消す。
        RemoveProjectIcon = (Post, "/v2/projects/{project}/icon/remove", "remove_project_icon"),
        /// → [`crate::BoardDriftList`]。GitHub の看板（Projects の Status と採用のラベル）と Track の
        /// 列のずれ。復旧で管理者が選んで取り込むための一覧で、取り込みは `POST /v2/tracks/{track}`。
        GetBoardDrift = (Get, "/v2/board/drift", "get_board_drift"),
    }
}
