//! Deck の側が使う MCP サーバーの一覧（#88）。足す・直す・消す・つながるか試す。利用者の操作だけで、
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
}
