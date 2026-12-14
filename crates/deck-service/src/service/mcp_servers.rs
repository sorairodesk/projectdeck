//! Deck の側が使う MCP サーバーの一覧（#88）。足す・直す・消す・つながるか試す・取り込む。利用者の操作だけで、
//! bot の道具には出さない。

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
}
