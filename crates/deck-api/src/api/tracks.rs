lane_routes! {
    /// Track のルート。
    pub enum TrackRoute {
        /// [`crate::CreateTrackRequest`] → [`crate::Track`]。つなぐ Issue・PR がほかの Track に
        /// 入っていれば `conflict`。
        CreateTrack = (Post, "/v2/tracks", "create_track"),
        /// [`crate::UpdateTrackRequest`] → [`crate::Track`]。列を変えると、GitHub Projects へ書く待ちも積む。
        UpdateTrack = (Post, "/v2/tracks/{track}", "update_track"),
        /// [`crate::TrackLinkRequest`] → [`crate::Track`]
        AddTrackLink = (Post, "/v2/tracks/{track}/links", "add_track_link"),
        /// [`crate::TrackLinkRequest`] → [`crate::Track`]
        RemoveTrackLink = (Post, "/v2/tracks/{track}/links/remove", "remove_track_link"),
        /// [`crate::SetTrackAfterRequest`] → [`crate::Track`]。前の Track と自動で始める設定を置き換える。
        SetTrackAfter = (Post, "/v2/tracks/{track}/after", "set_track_after"),
        /// [`crate::TriageTrackRequest`] → [`crate::Track`]。Idea の列の Track を保留か見送りにする
        /// （#163）。採用は [`TrackRoute::UpdateTrack`] で行う。
        TriageTrack = (Post, "/v2/tracks/{track}/triage", "triage_track"),
        /// → [`crate::SlowRunSettingList`]。企画ごとの「遅い」のしきい値（#1769）。
        GetSlowRunSettings = (Get, "/v2/slow-run-settings", "get_slow_run_settings"),
        /// [`crate::SetSlowRunSettingRequest`] → [`crate::SlowRunSetting`]
        SetSlowRunSetting = (Post, "/v2/slow-run-settings", "set_slow_run_setting"),
        /// `?track=`（[`crate::SlowRunQuery`]）→ [`crate::SlowRunList`]。「遅い」の警告が出た実行の記録。
        ListSlowRuns = (Get, "/v2/slow-runs", "list_slow_runs"),
    }
}
