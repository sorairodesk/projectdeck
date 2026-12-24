//! Deck の MCP の窓口で、道具ごとに呼んでよい範囲を守らせる（#244 の次の段）。
//!
//! - 道具の種類は、道具の定義の MCP の注記（`ToolAnnotations`）から決める（[`kind_of`]）。
//!   `readOnlyHint` が真なら読む、そうでなく `openWorldHint` が真なら外へ送る、残りは書く。注記がなければ
//!   仕様の既定（`readOnlyHint` は偽、`openWorldHint` は真）どおり外へ送る（安全な側）。仕様：
//!   <https://modelcontextprotocol.io/specification/2025-06-18/schema#toolannotations>
//! - 範囲は `<data_dir>/mcp-scopes.json`（[`deck_api::McpScopes`]）。ファイルがなければ今までどおり全部
//!   通す。読めない・形が違うときも全部通し、理由を標準エラーに1行出す（同じ理由は1回だけ）。
//! - 範囲の外の呼び出しは実行しない。判断待ちを1つ出して（`crate::service` の `ask_mcp_scope`）、
//!   呼び手には `isError` でその ID を返す。bot の停止中（#773）は、dot の分は判断待ちを出さずに断る。
//!
//! 判定は呼び出しのたびにファイルを読み直すので、画面や判断待ちで書き換えたらすぐ効く。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deck_api::*;
use serde_json::Value;

/// 範囲の設定のファイル（`<data_dir>` の下）。
pub(crate) const MCP_SCOPES_FILE: &str = "mcp-scopes.json";

/// 道具の定義に書く注記（MCP の `ToolAnnotations`）。`read_only` は Deck の外も中も書き換えないか、
/// `open_world` は Deck の外（GitHub・Slack・作業セッション・ほかのエージェント）に触れるか。
pub(crate) fn hints(read_only: bool, open_world: bool) -> Value {
    serde_json::json!({ "readOnlyHint": read_only, "openWorldHint": open_world })
}

/// 道具の定義1つの種類（注記から）。
pub(crate) fn kind_of(tool: &Value) -> McpToolKind {
    let hint = |name: &str, default: bool| tool["annotations"][name].as_bool().unwrap_or(default);
    if hint("readOnlyHint", false) {
        McpToolKind::Read
    } else if hint("openWorldHint", true) {
        McpToolKind::Send
    } else {
        McpToolKind::Write
    }
}

/// 道具の定義の一覧から、名前の道具の種類。一覧にない名前は `None`（呼んでも「ない」で失敗する）。
pub(crate) fn tool_kind(tools: &Value, name: &str) -> Option<McpToolKind> {
    tools
        .as_array()?
        .iter()
        .find(|tool| tool["name"] == name)
        .map(kind_of)
}

/// 道具の定義の一覧を、窓口ごとの名前と種類にする。
pub(crate) fn entries(server: McpCallServer, tools: &Value) -> Vec<McpToolEntry> {
    tools
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|tool| {
                    Some(McpToolEntry {
                        server,
                        tool: tool["name"].as_str()?.to_string(),
                        kind: kind_of(tool),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 窓口ごとの道具の定義の一覧。
pub(crate) fn tools_of(service: &crate::Service, server: McpCallServer) -> Value {
    match server {
        McpCallServer::Dot => super::dot_tools(service),
        McpCallServer::Duet => super::duet_tools(),
        cloud => crate::cloud::tools_for(cloud),
    }
}

/// 全部の窓口の道具と種類（画面の一覧）。
pub(crate) fn all_entries(service: &crate::Service) -> Vec<McpToolEntry> {
    ALL_SERVERS
        .into_iter()
        .flat_map(|server| entries(server, &tools_of(service, server)))
        .collect()
}

/// 窓口の全部。
pub(crate) const ALL_SERVERS: [McpCallServer; 5] = [
    McpCallServer::Dot,
    McpCallServer::Duet,
    McpCallServer::CloudTrack,
    McpCallServer::CloudBoard,
    McpCallServer::CloudAgent,
];

/// 設定を読んだ結果。
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub exists: bool,
    pub scopes: Option<McpScopes>,
    pub error: Option<String>,
}

fn file_in(data_dir: &Path) -> PathBuf {
    data_dir.join(MCP_SCOPES_FILE)
}

/// 前に標準エラーに出した読めない理由（同じ理由を呼び出しのたびに出さない）。
static REPORTED: Mutex<Option<String>> = Mutex::new(None);

/// 設定を読む。なければ `scopes` は `None`。読めないときも `None` で、理由を `error` に入れる。
pub(crate) fn load(data_dir: &Path) -> Loaded {
    let file = file_in(data_dir);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Loaded::default();
        }
        Err(error) => return unreadable(format!("{} を読めない: {error}", file.display())),
    };
    match serde_json::from_str::<McpScopes>(&text) {
        Ok(scopes) => {
            *crate::service::lock(&REPORTED) = None;
            Loaded {
                exists: true,
                scopes: Some(scopes),
                error: None,
            }
        }
        Err(error) => unreadable(format!("{} の形が違う: {error}", file.display())),
    }
}

fn unreadable(reason: String) -> Loaded {
    let mut reported = crate::service::lock(&REPORTED);
    if reported.as_deref() != Some(reason.as_str()) {
        eprintln!("deck-service: MCP の範囲の設定を使わず、全部通す（{reason}）");
        *reported = Some(reason.clone());
    }
    Loaded {
        exists: true,
        scopes: None,
        error: Some(reason),
    }
}

/// 設定を書く（一時のファイルに書いてから名前を替える）。
pub(crate) fn save(data_dir: &Path, scopes: &McpScopes) -> std::io::Result<()> {
    let file = file_in(data_dir);
    std::fs::create_dir_all(data_dir)?;
    let mut text = serde_json::to_string_pretty(scopes).map_err(std::io::Error::other)?;
    text.push('\n');
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &file)
}

/// 呼び出し1回の、範囲を確かめる材料。
pub(crate) struct ScopeCheck<'a> {
    pub server: McpCallServer,
    /// 呼んだもの（履歴と同じ）。
    pub caller: Option<&'a str>,
    pub tool: &'a str,
    /// この窓口の道具の定義の一覧。
    pub tools: &'a Value,
    pub arguments: &'a Value,
    /// 引数から企画が分からないときの、呼び手の企画（企画の dot・Track）。
    pub caller_project: &'a dyn Fn() -> Option<ProjectId>,
}

/// 範囲の外なら、判断待ちを出して呼び手へ返す文を返す。範囲の中（設定がない・読めないときを含む）なら
/// `None`。
pub(crate) fn check(service: &crate::Service, check: &ScopeCheck<'_>) -> Option<String> {
    let data_dir = service.mcp_calls.data_dir()?;
    let scopes = load(data_dir).scopes?;
    let kind = tool_kind(check.tools, check.tool)?;
    let project = if scopes.needs_project(check.server, check.tool) {
        service.mcp_call_project(check.arguments, check.caller_project)
    } else {
        None
    };
    let McpScopeDecision::Outside(reason) =
        scopes.decide(check.server, check.tool, kind, project.as_ref())
    else {
        return None;
    };
    let id = match service.ask_mcp_scope(check, kind, project.as_ref(), &reason) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return Some(format!(
                "範囲の外なので実行しなかった（{reason}）。bot は停止中なので、判断待ちも出していない。再開してから呼び直す。"
            ));
        }
        Err(error) => {
            eprintln!("deck-service: MCP の範囲の外の判断待ちを出せない: {error}");
            return Some(format!(
                "範囲の外なので実行しなかった（{reason}）。判断待ちも出せなかったので、利用者に知らせる。"
            ));
        }
    };
    Some(format!(
        "範囲の外なので実行せず、判断待ちに回した（判断待ち {}、{reason}）。利用者が答えるまで、同じ呼び出しを繰り返さない。",
        id.0
    ))
}

/// 窓口の ID の中の名前（`mcp-calls` の `server` と同じ）。
pub(crate) fn server_key(server: McpCallServer) -> &'static str {
    match server {
        McpCallServer::Dot => "dot",
        McpCallServer::Duet => "duet",
        McpCallServer::CloudTrack => "cloud_track",
        McpCallServer::CloudBoard => "cloud_board",
        McpCallServer::CloudAgent => "cloud_agent",
    }
}

/// 判断待ちに出す窓口の名前。
pub(crate) fn server_label(server: McpCallServer) -> &'static str {
    match server {
        McpCallServer::Dot => "統括 bot",
        McpCallServer::Duet => "Claude Duet の窓口",
        McpCallServer::CloudTrack => "クラウドの Track",
        McpCallServer::CloudBoard => "クラウドの掲示板",
        McpCallServer::CloudAgent => "クラウドの窓口のエージェント",
    }
}

/// [`server_key`] の逆。
pub(crate) fn server_of_key(key: &str) -> Option<McpCallServer> {
    ALL_SERVERS
        .into_iter()
        .find(|server| server_key(*server) == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn annotations_pick_the_kind_and_a_tool_without_them_sends() {
        let tool = |annotations: Value| json!({ "name": "t", "annotations": annotations });
        assert_eq!(
            kind_of(&tool(json!({ "readOnlyHint": true }))),
            McpToolKind::Read
        );
        assert_eq!(
            kind_of(&tool(
                json!({ "readOnlyHint": false, "openWorldHint": false })
            )),
            McpToolKind::Write
        );
        assert_eq!(
            kind_of(&tool(
                json!({ "readOnlyHint": false, "openWorldHint": true })
            )),
            McpToolKind::Send
        );
        assert_eq!(kind_of(&json!({ "name": "t" })), McpToolKind::Send);
        // 読む道具は openWorldHint にかかわらず読む。
        assert_eq!(
            kind_of(&tool(
                json!({ "readOnlyHint": true, "openWorldHint": true })
            )),
            McpToolKind::Read
        );
    }

    #[test]
    fn a_missing_file_passes_and_a_broken_one_passes_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load(dir.path());
        assert!(!loaded.exists && loaded.scopes.is_none() && loaded.error.is_none());
        std::fs::write(dir.path().join(MCP_SCOPES_FILE), "{ broken").unwrap();
        let loaded = load(dir.path());
        assert!(loaded.exists && loaded.scopes.is_none());
        assert!(loaded.error.unwrap().contains("形が違う"));
        let scopes = McpScopes {
            servers: vec![McpServerScope::open(McpCallServer::Duet)],
        };
        save(dir.path(), &scopes).unwrap();
        assert_eq!(load(dir.path()).scopes, Some(scopes));
    }

    /// 全部の窓口の道具（dot は Slack を読む道具も含める）。
    fn every_tool() -> Vec<(McpCallServer, Value)> {
        let mut dot = super::super::tools();
        dot.as_array_mut()
            .unwrap()
            .push(super::super::read_slack_tool());
        let mut out = Vec::new();
        for (server, list) in [
            (McpCallServer::Dot, dot),
            (McpCallServer::Duet, super::super::duet_tools()),
            (
                McpCallServer::CloudTrack,
                crate::cloud::tools_for(McpCallServer::CloudTrack),
            ),
            (
                McpCallServer::CloudBoard,
                crate::cloud::tools_for(McpCallServer::CloudBoard),
            ),
            (
                McpCallServer::CloudAgent,
                crate::cloud::tools_for(McpCallServer::CloudAgent),
            ),
        ] {
            for tool in list.as_array().unwrap() {
                out.push((server, tool.clone()));
            }
        }
        out
    }

    #[test]
    fn every_deck_tool_says_whether_it_reads_and_whether_it_reaches_outside() {
        let missing: Vec<String> = every_tool()
            .iter()
            .filter(|(_, tool)| {
                !tool["annotations"]["readOnlyHint"].is_boolean()
                    || !tool["annotations"]["openWorldHint"].is_boolean()
            })
            .map(|(server, tool)| format!("{}:{}", server_key(*server), tool["name"]))
            .collect();
        assert!(missing.is_empty(), "注記のない道具: {missing:?}");
    }

    #[test]
    fn server_keys_round_trip_and_match_the_history() {
        for server in ALL_SERVERS {
            assert_eq!(server_of_key(server_key(server)), Some(server));
            assert_eq!(
                serde_json::to_value(server).unwrap(),
                json!(server_key(server))
            );
        }
    }
}
