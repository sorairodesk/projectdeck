//! 作業のセッションや bot が使う MCP サーバーを、画面から足して直し、つながるか試す（#88 の最初の段）。
//!
//! Deck の MCP の窓口（Deck を外に見せる口）とは向きが逆で、こちらは Deck の側が使うサーバーの一覧。
//! 形は Claude Code の `.mcp.json` の `mcpServers` と同じにして、サービスの PC の
//! `<data_dir>/mcp-servers.json` に残す。そのまま `--mcp-config` に渡せる形にしておき、作業のセッションへ
//! 渡すのは次の段で足す。
//!
//! 環境変数（`env`）とヘッダー（`headers`）の値は鍵を含むことが多いので、画面には名前だけを返し、値は
//! 返さない。直すときに値を省いた項目は、前の値のままにする。値には `${VAR}` か `${VAR:-既定}` と書いて、
//! サービスの環境変数から読ませることもできる（Claude Code と同じ書き方）。
//!
//! 画面からの操作だけで、bot の道具には出さない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::Timestamp;

/// 名前の長さの上限（文字数）。英数字と `-`・`_` だけ（Claude Code と同じ）。
pub const MCP_SERVER_NAME_CHARS: u32 = 64;
/// 置けるサーバーの数の上限。
pub const MCP_SERVERS_MAX: u32 = 50;
/// 接続を試した結果に並べる道具の名前の数の上限。
pub const MCP_SERVER_TEST_TOOLS: u32 = 50;
/// Deck 自身の MCP の窓口に使う名前。ほかのサーバーには使えない。
pub const MCP_SERVER_RESERVED_NAME: &str = "deck";

/// サーバーとのつなぎ方。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    /// サービスの PC でコマンドを起こし、標準入出力でつなぐ（`command`・`args`・`env`）。
    Stdio,
    /// URL に HTTP でつなぐ（Streamable HTTP。`url`・`headers`）。
    Http,
}

/// 置いてあるサーバー1つ。`env`・`headers` は名前だけで、値は返さない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServer {
    pub name: String,
    pub transport: McpTransport,
    /// 起こすコマンド（`stdio` のとき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// コマンドの引数（`stdio` のとき）。
    #[serde(default)]
    pub args: Vec<String>,
    /// つなぐ URL（`http` のとき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 置いてある環境変数の名前。
    #[serde(default)]
    pub env: Vec<String>,
    /// 置いてあるヘッダーの名前。
    #[serde(default)]
    pub headers: Vec<String>,
    /// サービスが起きてから最後に試した結果。まだ試していなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_test: Option<McpServerTest>,
}

/// サーバーの一覧（`GET /v2/mcp-servers` と、足す・直す・消すの応答）。名前の順。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerList {
    pub servers: Vec<McpServer>,
}

/// 環境変数かヘッダーの1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSecretEntry {
    pub name: String,
    /// 値。直すときに省くと、同じ名前の前の値のままにする（前の値がなければ失敗）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// サーバーを足すか直す（`POST /v2/mcp-servers`）。`env`・`headers` は、書いたものだけが残る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetMcpServerRequest {
    /// 英数字と `-`・`_` の1〜64文字。`deck` は使えない。
    pub name: String,
    /// 直すときの今の名前（名前を変えるときは新しい名前と違う）。省くと新しく足し、同じ名前があれば
    /// 失敗にする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_name: Option<String>,
    pub transport: McpTransport,
    /// `stdio` では必ず書く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// `http` では必ず書く。`http://` か `https://` で始める。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `stdio` のときだけ使える。
    #[serde(default)]
    pub env: Vec<McpSecretEntry>,
    /// `http` のときだけ使える。
    #[serde(default)]
    pub headers: Vec<McpSecretEntry>,
}

/// サーバーを名前で指す（`POST /v2/mcp-servers/delete`・`POST /v2/mcp-servers/test`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerNameRequest {
    pub name: String,
}

/// つながるか試した結果。`initialize` に答え、`tools/list` で道具の一覧が取れたら `ok`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerTest {
    pub at: Timestamp,
    pub ok: bool,
    /// 試し始めてから終わるまで（ミリ秒）。
    pub duration_ms: u32,
    /// サーバーが名乗った名前（`serverInfo.name`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// サーバーが選んだ MCP の版。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    /// 道具の名前（先頭の [`MCP_SERVER_TEST_TOOLS`] 個まで）。
    #[serde(default)]
    pub tools: Vec<String>,
    /// 道具の数（並べなかったものも数える）。
    pub tool_count: u32,
    /// つながらなかったわけ。鍵らしい文字は伏せてある。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 取り込みで一度に読む候補の数の上限。
pub const MCP_IMPORT_CANDIDATES_MAX: u32 = 200;
/// 貼った設定の長さの上限（バイト）。
pub const MCP_IMPORT_TEXT_BYTES: u32 = 1_000_000;

/// どこから取り込むか（#88 の②）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpImportSource {
    /// 貼った設定（[`McpImportRequest::text`]）。Claude Desktop の `claude_desktop_config.json`、
    /// Claude Code の `.mcp.json`・`~/.claude.json`、Cursor の `mcp.json`（`mcpServers`）と、
    /// VS Code の `mcp.json`（`servers`）を読む。
    Pasted,
    /// サービスの PC の Claude Code の設定（`~/.claude.json`、`CLAUDE_CONFIG_DIR` があればその中）。
    /// 全部の企画で使う分（user）と、企画ごとの分（local）を読む。
    ClaudeCode,
}

/// 取り込みの候補を見る（`POST /v2/mcp-servers/import/preview`）か、選んで取り込む
/// （`POST /v2/mcp-servers/import`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpImportRequest {
    pub source: McpImportSource,
    /// 貼った設定（[`McpImportSource::Pasted`] のとき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 取り込む候補の [`McpImportCandidate::key`]。見るだけのときは空。同じ名前のサーバーが
    /// あれば置き換える。
    #[serde(default)]
    pub keys: Vec<String>,
}

/// 取り込める候補1つ。値は返さない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpImportCandidate {
    /// 取り込むときに指す鍵（読んだ場所と名前から作る）。
    pub key: String,
    pub name: String,
    /// 読んだ場所（「全部の企画」「/home/…/repo の企画」など）。
    pub origin: String,
    /// 扱えるつなぎ方なら書く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpTransport>,
    /// コマンドと引数か、URL。
    pub target: String,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub headers: Vec<String>,
    /// 同じ名前のサーバーがもう置いてある（取り込むと置き換える）。
    pub exists: bool,
    /// 取り込めないわけ。あれば選べない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// 取り込みの候補（`POST /v2/mcp-servers/import/preview` の応答）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpImportPreview {
    pub candidates: Vec<McpImportCandidate>,
}
