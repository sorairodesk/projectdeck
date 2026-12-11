lane_routes! {
    /// 全体の状態と取得のルート。
    pub enum StateRoute {
        /// → [`crate::StateSnapshot`]
        GetState = (Get, "/v2/state", "get_state"),
        /// `?since=&detail=`（[`crate::EventsQuery`]）→ SSE の [`crate::EventEnvelope`]
        StreamEvents = (Get, "/v2/events", "stream_events"),
        /// `?before=&limit=`（[`crate::TimelineQuery`]）→ [`crate::TimelinePage`]
        ListTimeline = (Get, "/v2/timeline", "list_timeline"),
        /// 本文なし → GitHub の [`crate::SourceStatus`]。企画と作業を取り直す。直近60秒以内に取得して
        /// いれば取り直さず、そのことを `message` に書く。取得の失敗や延期は、応答の `state` と `message`
        /// で返す。
        RefreshSources = (Post, "/v2/sources/refresh", "refresh_sources"),
        /// `?detail=`（[`crate::WorkDetailQuery`]）→ [`crate::WorkDetail`]
        GetWorkDetail = (Get, "/v2/projects/{project}/works/{owner}/{repo}/{issue}", "get_work_detail"),
    }
}
