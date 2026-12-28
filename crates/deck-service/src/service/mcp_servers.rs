//! Deck の側が使う MCP サーバーの一覧（#88）。足す・直す・消す・つながるか試す・取り込む。利用者の操作だけで、
//! bot の道具には出さない。

use deck_agent::LaunchSpec;
use deck_api::*;

use super::{Service, invalid};

impl Service {
    /// MCP サーバーの一覧。環境変数とヘッダーは名前だけ。
    pub fn mcp_servers(&self) -> McpServerList {
        self.mcp_servers.list()
    }

    /// MCP サーバーを足すか直す。
    pub fn set_mcp_server(&self, request: SetMcpServerRequest) -> Result<McpServerList, ApiError> {
        self.mcp_servers.set(request).map_err(invalid)
    }

    /// MCP サーバーを消す。
    pub fn delete_mcp_server(
        &self,
        request: McpServerNameRequest,
    ) -> Result<McpServerList, ApiError> {
        self.mcp_servers.delete(&request.name).map_err(invalid)
    }

    /// MCP サーバーにつながるか試す。つながらなくても結果を返す（`ok` が `false`）。
    pub fn test_mcp_server(
        &self,
        request: McpServerNameRequest,
    ) -> Result<McpServerTest, ApiError> {
        self.mcp_servers
            .test(&request.name, self.clock.now())
            .map_err(invalid)
    }

    /// ほかの道具の設定から取り込める候補（#88 の②）。値は返さない。
    pub fn preview_mcp_import(
        &self,
        request: McpImportRequest,
    ) -> Result<McpImportPreview, ApiError> {
        self.mcp_servers.preview_import(&request).map_err(invalid)
    }

    /// 選んだ候補を取り込む。同じ名前のサーバーは置き換える。
    pub fn import_mcp_servers(&self, request: McpImportRequest) -> Result<McpServerList, ApiError> {
        self.mcp_servers.import(&request).map_err(invalid)
    }

    /// 利用者が足した MCP サーバーを、作業用のセッションの起動に渡す（#88 の後半）。サービスの PC で動く
    /// 作業用のセッションだけ（別の端末には設定のファイルもコマンドもない。会話用と統括 dot は読み取りだけ）。
    /// 起動と再開の両方で、その時点の一覧を渡す（`--mcp-config` は会話に残らないので、再開でも渡し直す）。
    pub(super) fn add_mcp_servers(&self, spec: &mut LaunchSpec) {
        if spec.role != SessionRole::Work || spec.remote.is_some() || spec.mcp_config.is_some() {
            return;
        }
        // 作っているアプリの画面を開く道具（#1225）。渡すときは、利用者のサーバーも同じファイルに書く。
        let offer = self.screen_offer(spec);
        let with_screen = offer.as_ref().and_then(|offer| {
            let (file, entry) = (offer.file.clone(), offer.entry.clone());
            self.mcp_servers
                .launch_config_with(file, &offer.server, entry)
        });
        let offer = offer.filter(|_| with_screen.is_some());
        let Some(launch) = with_screen.or_else(|| self.mcp_servers.launch_config()) else {
            return;
        };
        let Some(file) = launch.file.to_str() else {
            return;
        };
        spec.mcp_config = Some(file.to_string());
        spec.mcp_server_names = launch.names;
        if let Some(offer) = offer {
            self.accept_screen_offer(spec, offer);
        }
    }
}
