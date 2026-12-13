lane_routes! {
    /// 端末・稼働状況・企画の PCのルート。
    pub enum DeviceRoute {
        /// → [`crate::DeviceList`]。開発に使う端末と、その「開発に使える」の印。
        ListDevices = (Get, "/v2/devices", "list_devices"),
        /// → [`crate::HostStatus`]。サービスの PC の稼働状況と、Deck が動かしているものごとの使用量。
        /// 呼ばれたときに測る（CPU の使用率のために約0.5秒かかることがある）。2秒以内の再要求には前の値を返す。
        GetHostStatus = (Get, "/v2/host-status", "get_host_status"),
        /// → [`crate::HostCapacityList`]。ホストごとの空き（CPU、ディスク、作業用のセッションの数、runner）。
        /// サービスが約1分ごとに測った値を返す。まだ一度も測っていなければ、その場で測る。
        GetHostCapacity = (Get, "/v2/host-capacity", "get_host_capacity"),
        /// [`crate::CostLedgerQuery`]（クエリ）→ [`crate::CostLedger`]。Deck が動かしたセッションの
        /// 費用を、企画・Track・実行役ごとに数えた台帳。期間を省けば直近7日。
        GetCostLedger = (Get, "/v2/cost-ledger", "get_cost_ledger"),
        /// [`crate::SetDeviceAvailableRequest`] → [`crate::Device`]。端末の「開発に使える」の印を切り替える。
        /// 設定にない端末は `not_found`。
        SetDeviceAvailable = (Post, "/v2/devices/{device}/available", "set_device_available"),
        /// [`crate::SetProjectHostsRequest`] → [`crate::ProjectHosts`]。企画の作業用のセッションを
        /// 動かす端末を決める。知らない企画と設定にない端末は `not_found`、セッションを動かせない端末は
        /// `conflict`。
        SetProjectHosts = (Post, "/v2/projects/{project}/hosts", "set_project_hosts"),
    }
}
