//! Deck の側が使う MCP サーバー（`mcp-servers`、#88 をターミナルから使う）。
//!
//! - `mcp-servers`（`list`）：`GET /v2/mcp-servers`。環境変数とヘッダーは名前だけで、値は出ない。
//! - `mcp-servers test`：`POST /v2/mcp-servers/test`。`initialize` と `tools/list` でつながるか試す。
//! - `mcp-servers remove`：`POST /v2/mcp-servers/delete`。鍵の値も消えて戻せないので、送る前に確かめの
//!   1行を出して `y` を待つ（`--yes` で省く）。確かめと読み込みは `main.rs` が行う。
//! - `mcp-servers import --preview`：`POST /v2/mcp-servers/import/preview`。サービスの PC の Claude Code の
//!   設定か、ファイル（`-` で標準入力）から読んだ候補を見る。`--pick`・`--all` で選ぶと
//!   `POST /v2/mcp-servers/import` で取り込む（同じ名前を置き換えるときは確かめる）。
//!
//! 足す・直す（値を書く）操作は、値がシェルの履歴に残らないよう画面に任せる。どれも利用者の操作なので、
//! bot の道具には出さない。

use std::path::PathBuf;

use deck_api::{
    McpImportCandidate, McpImportPreview, McpImportRequest, McpImportSource, McpServer,
    McpServerList, McpServerNameRequest, McpServerTest, McpTransport, SettingsRoute,
};

use crate::board::endpoint;
use crate::http::{get_json, post_json};
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

pub const MCP_SERVERS_USAGE: &str = "deck-cli mcp-servers [list] [--json] [--server <URL>]
    Deck の側が使う MCP サーバーの一覧と、最後に試した結果を出す。環境変数とヘッダーは名前だけ。

deck-cli mcp-servers test --name <名前> [--json] [--server <URL>]
    サーバーにつながるか試す（initialize と tools/list）。名乗った名前・版と道具の一覧を出す。

deck-cli mcp-servers remove --name <名前> [--yes] [--json] [--server <URL>]
    サーバーを消す。環境変数とヘッダーの値も消えて戻せないので、送る前に確かめの1行を出して y を待つ
    （--yes で省く）。

deck-cli mcp-servers import [--from claude-code | --file <ファイル|->] --preview [--json] [--server <URL>]
    取り込みの候補を見る。既定はサービスの PC の Claude Code の設定（~/.claude.json）。--file は
    Claude Desktop・Claude Code・Cursor・VS Code の MCP の設定のファイル（- で標準入力）。値は出ない。

deck-cli mcp-servers import [--from claude-code | --file <ファイル|->] (--pick <候補の鍵>... | --all)
                            [--yes] [--json] [--server <URL>]
    選んだ候補を取り込む（--pick は何度でも書ける。--all は取り込めるものすべて）。同じ名前のサーバーを
    置き換えるときは確かめの1行を出して y を待つ（--yes で省く）。

足す・直すは、値がシェルの履歴に残らないよう画面（MCP サーバーの設定）で行う。";

/// どこから取り込むか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpImportFrom {
    /// サービスの PC の Claude Code の設定。
    ClaudeCode,
    /// 手元のファイル。
    File(PathBuf),
    /// 標準入力。
    Stdin,
}

/// 取り込む候補の選び方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpImportPick {
    /// 見るだけ。
    Preview,
    /// 鍵で選ぶ。
    Keys(Vec<String>),
    /// 取り込めるものすべて。
    All,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServersAction {
    List,
    Test {
        name: String,
    },
    Remove {
        name: String,
    },
    Import {
        from: McpImportFrom,
        pick: McpImportPick,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServersCommand {
    pub server: Endpoint,
    pub action: McpServersAction,
    /// 確かめを省くか（`remove`・`import` だけ）。
    pub yes: bool,
    pub json: bool,
}

pub fn parse_mcp_servers(
    args: &[String],
    server: Option<String>,
) -> Result<McpServersCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{MCP_SERVERS_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "mcp-servers" {
        return Err(usage("知らないコマンド"));
    }
    let (action, rest) = match rest.first().map(String::as_str) {
        Some(name) if !name.starts_with("--") => (name, &rest[1..]),
        _ => ("list", rest),
    };
    let import = action == "import";
    let (rest, [json, yes, preview, all]) =
        args::take_flags(rest, ["--json", "--yes", "--preview", "--all"]);
    if yes && !matches!(action, "remove" | "import") {
        return Err(usage("--yes は remove と import だけに使う"));
    }
    if (preview || all) && !import {
        return Err(usage("--preview と --all は import だけに使う"));
    }
    let mut server = server;
    let (mut name, mut keys, mut from) = (None, Vec::new(), None);
    let mut bad = None;
    args::split(&rest, false, &usage, |option, value| {
        match option {
            "--server" => server = Some(value),
            "--name" if matches!(action, "test" | "remove") => name = Some(value),
            "--pick" if import => keys.push(value),
            "--from" if import => match value.as_str() {
                "claude-code" => from = Some(McpImportFrom::ClaudeCode),
                _ => bad = Some(format!("--from は claude-code にする: {value}")),
            },
            "--file" if import => {
                from = Some(if value == "-" {
                    McpImportFrom::Stdin
                } else {
                    McpImportFrom::File(PathBuf::from(value))
                });
            }
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    let named = |name: Option<String>| name.ok_or_else(|| usage("--name でサーバーを選ぶ"));
    let action = match action {
        "list" => McpServersAction::List,
        "test" => McpServersAction::Test { name: named(name)? },
        "remove" => McpServersAction::Remove { name: named(name)? },
        "import" => {
            let pick = match (preview, all, keys.is_empty()) {
                (true, false, true) => McpImportPick::Preview,
                (false, true, true) => McpImportPick::All,
                (false, false, false) => McpImportPick::Keys(keys),
                (false, false, true) => {
                    return Err(usage("--preview で候補を見るか、--pick か --all で選ぶ"));
                }
                _ => return Err(usage("--preview・--pick・--all はどれか1つにする")),
            };
            if yes && pick == McpImportPick::Preview {
                return Err(usage("--yes は取り込むときだけに使う"));
            }
            McpServersAction::Import {
                from: from.unwrap_or(McpImportFrom::ClaudeCode),
                pick,
            }
        }
        _ => return Err(usage("知らない操作")),
    };
    Ok(McpServersCommand {
        server: endpoint(server),
        action,
        yes,
        json,
    })
}

pub fn fetch_mcp_servers(server: &Endpoint) -> Result<McpServerList, CliError> {
    get_json(server, SettingsRoute::ListMcpServers.path())
}

pub fn test_mcp_server(server: &Endpoint, name: &str) -> Result<McpServerTest, CliError> {
    post_json(
        server,
        SettingsRoute::TestMcpServer.path(),
        &McpServerNameRequest { name: name.into() },
    )
}

pub fn remove_mcp_server(server: &Endpoint, name: &str) -> Result<McpServerList, CliError> {
    post_json(
        server,
        SettingsRoute::DeleteMcpServer.path(),
        &McpServerNameRequest { name: name.into() },
    )
}

/// 取り込みの本文。`text` は読んだファイルの中身（Claude Code の設定を読むときは省く）。
pub fn mcp_import_request(text: Option<String>, keys: Vec<String>) -> McpImportRequest {
    McpImportRequest {
        source: if text.is_some() {
            McpImportSource::Pasted
        } else {
            McpImportSource::ClaudeCode
        },
        text,
        keys,
    }
}

pub fn preview_mcp_import(
    server: &Endpoint,
    request: &McpImportRequest,
) -> Result<McpImportPreview, CliError> {
    post_json(server, SettingsRoute::PreviewMcpImport.path(), request)
}

pub fn import_mcp_servers(
    server: &Endpoint,
    request: &McpImportRequest,
) -> Result<McpServerList, CliError> {
    post_json(server, SettingsRoute::ImportMcpServers.path(), request)
}

/// 名前でサーバーを探す。なければ断る。
pub fn find_mcp_server<'a>(list: &'a McpServerList, name: &str) -> Result<&'a McpServer, CliError> {
    list.servers
        .iter()
        .find(|server| server.name == name)
        .ok_or_else(|| CliError::Rejected(format!("MCP サーバー {name} は置いていない")))
}

/// 選び方に合う候補。知らない鍵や取り込めない候補を選んだら断る。
pub fn picked_candidates<'a>(
    preview: &'a McpImportPreview,
    pick: &McpImportPick,
) -> Result<Vec<&'a McpImportCandidate>, CliError> {
    let picked: Vec<&McpImportCandidate> = match pick {
        McpImportPick::Preview => Vec::new(),
        McpImportPick::All => preview
            .candidates
            .iter()
            .filter(|c| c.problem.is_none())
            .collect(),
        McpImportPick::Keys(keys) => {
            let mut picked = Vec::new();
            for key in keys {
                let candidate = preview
                    .candidates
                    .iter()
                    .find(|c| &c.key == key)
                    .ok_or_else(|| {
                        CliError::Rejected(format!("候補の鍵 {key} はない（--preview で鍵を見る）"))
                    })?;
                if let Some(problem) = &candidate.problem {
                    return Err(CliError::Rejected(format!(
                        "{} は取り込めない：{problem}",
                        candidate.name
                    )));
                }
                if !picked.iter().any(|c: &&McpImportCandidate| c.key == *key) {
                    picked.push(candidate);
                }
            }
            picked
        }
    };
    if picked.is_empty() && *pick != McpImportPick::Preview {
        return Err(CliError::Rejected("取り込める候補がない".into()));
    }
    Ok(picked)
}

fn transport(kind: McpTransport) -> &'static str {
    match kind {
        McpTransport::Stdio => "stdio",
        McpTransport::Http => "http",
    }
}

/// サーバーのつなぎ先（コマンドと引数か、URL）。
fn target(server: &McpServer) -> String {
    match server.transport {
        McpTransport::Stdio => {
            let mut parts = vec![server.command.clone().unwrap_or_default()];
            parts.extend(server.args.iter().cloned());
            parts.join(" ")
        }
        McpTransport::Http => server.url.clone().unwrap_or_default(),
    }
}

fn test_summary(test: &McpServerTest) -> String {
    if test.ok {
        format!("つながった（道具 {} 個）", test.tool_count)
    } else {
        match &test.error {
            Some(error) => format!("つながらなかった：{error}"),
            None => "つながらなかった".into(),
        }
    }
}

/// 一覧の行。
pub fn mcp_server_lines(list: &McpServerList, offset_secs: i32) -> Vec<String> {
    if list.servers.is_empty() {
        return vec![
            "置いてある MCP サーバーはない（deck-cli mcp-servers import --preview で取り込みの候補を見る）"
                .into(),
        ];
    }
    let mut lines = Vec::new();
    for server in &list.servers {
        lines.push(format!(
            "{}  {}  {}",
            server.name,
            transport(server.transport),
            target(server)
        ));
        if !server.env.is_empty() {
            lines.push(format!("  環境変数：{}", server.env.join("、")));
        }
        if !server.headers.is_empty() {
            lines.push(format!("  ヘッダー：{}", server.headers.join("、")));
        }
        if let Some(test) = &server.last_test {
            lines.push(format!(
                "  {} に試した：{}",
                short(test.at, offset_secs),
                test_summary(test)
            ));
        }
    }
    lines
}

/// 試した結果の行。
pub fn mcp_test_lines(name: &str, test: &McpServerTest) -> Vec<String> {
    let mut lines = vec![if test.ok {
        format!(
            "{name}：つながった（{} ms、道具 {} 個）",
            test.duration_ms, test.tool_count
        )
    } else {
        format!("{name}：つながらなかった（{} ms）", test.duration_ms)
    }];
    if let Some(error) = test.error.as_ref().filter(|_| !test.ok) {
        lines.push(format!("  わけ：{error}"));
    }
    if let Some(server_name) = &test.server_name {
        let mut text = format!("  名乗った名前：{server_name}");
        if let Some(version) = &test.server_version {
            text.push_str(&format!(" {version}"));
        }
        if let Some(protocol) = &test.protocol_version {
            text.push_str(&format!("（MCP {protocol}）"));
        }
        lines.push(text);
    }
    if !test.tools.is_empty() {
        let mut text = format!("  道具：{}", test.tools.join("、"));
        let rest = (test.tool_count as usize).saturating_sub(test.tools.len());
        if rest > 0 {
            text.push_str(&format!(" ほか {rest} 個"));
        }
        lines.push(text);
    }
    lines
}

/// 消す前の確かめの1行。
pub fn remove_mcp_prompt(server: &McpServer) -> String {
    format!(
        "MCP サーバー {}（{} {}）を消す。環境変数とヘッダーの値も消え、戻すには足し直しが要る。消す？ [y/N] ",
        server.name,
        transport(server.transport),
        target(server)
    )
}

/// 取り込みで置き換えるときの確かめの1行。置き換えるものがなければ `None`。
pub fn replace_prompt(picked: &[&McpImportCandidate]) -> Option<String> {
    let names: Vec<&str> = picked
        .iter()
        .filter(|c| c.exists)
        .map(|c| c.name.as_str())
        .collect();
    (!names.is_empty()).then(|| {
        format!(
            "同じ名前の {} を置き換える（今の環境変数とヘッダーの値は取り込む側のものになる）。置き換える？ [y/N] ",
            names.join("、")
        )
    })
}

/// 取り込みの候補の行。
pub fn mcp_import_lines(preview: &McpImportPreview) -> Vec<String> {
    if preview.candidates.is_empty() {
        return vec!["取り込みの候補はない".into()];
    }
    let mut lines = Vec::new();
    for candidate in &preview.candidates {
        let kind = candidate.transport.map_or("?", transport);
        lines.push(format!(
            "{}  {kind}  {}（{}）",
            candidate.name, candidate.target, candidate.origin
        ));
        lines.push(format!("  鍵：{}", candidate.key));
        if !candidate.env.is_empty() {
            lines.push(format!("  環境変数：{}", candidate.env.join("、")));
        }
        if !candidate.headers.is_empty() {
            lines.push(format!("  ヘッダー：{}", candidate.headers.join("、")));
        }
        if candidate.exists {
            lines.push("  同じ名前を置いている（取り込むと置き換える）".into());
        }
        if let Some(problem) = &candidate.problem {
            lines.push(format!("  取り込めない：{problem}"));
        }
    }
    if preview.candidates.iter().any(|c| c.problem.is_none()) {
        lines.push(
            "取り込むには --preview の代わりに --pick <鍵>（取り込めるものすべては --all）".into(),
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    const JST: i32 = 9 * 3600;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    fn at() -> Timestamp {
        // 2026-12-14 14:00 JST。
        Timestamp::from_unix_secs(1_797_174_000 + 14 * 3600).unwrap()
    }

    fn server(name: &str) -> McpServer {
        McpServer {
            name: name.into(),
            transport: McpTransport::Stdio,
            command: Some("npx".into()),
            args: vec!["-y".into(), "server-x".into()],
            url: None,
            env: vec!["API_KEY".into()],
            headers: Vec::new(),
            last_test: None,
        }
    }

    fn candidate(key: &str, exists: bool, problem: Option<&str>) -> McpImportCandidate {
        McpImportCandidate {
            key: key.into(),
            name: format!("{key}-name"),
            origin: "全部の企画".into(),
            transport: Some(McpTransport::Http),
            target: "https://mcp.example/mcp".into(),
            env: Vec::new(),
            headers: vec!["Authorization".into()],
            exists,
            problem: problem.map(String::from),
        }
    }

    #[test]
    fn parse_reads_each_action() {
        let parse = |line: &str| parse_mcp_servers(&words(line), None);
        assert_eq!(parse("mcp-servers").unwrap().action, McpServersAction::List);
        assert!(parse("mcp-servers list --json").unwrap().json);
        assert_eq!(
            parse("mcp-servers test --name gh").unwrap().action,
            McpServersAction::Test { name: "gh".into() }
        );
        let remove = parse("mcp-servers remove --name gh --yes").unwrap();
        assert_eq!(
            remove.action,
            McpServersAction::Remove { name: "gh".into() }
        );
        assert!(remove.yes);
        assert_eq!(
            parse("mcp-servers import --preview").unwrap().action,
            McpServersAction::Import {
                from: McpImportFrom::ClaudeCode,
                pick: McpImportPick::Preview
            }
        );
        assert_eq!(
            parse("mcp-servers import --file - --pick a --pick b")
                .unwrap()
                .action,
            McpServersAction::Import {
                from: McpImportFrom::Stdin,
                pick: McpImportPick::Keys(vec!["a".into(), "b".into()])
            }
        );
        assert_eq!(
            parse("mcp-servers import --file x.json --all --yes")
                .unwrap()
                .action,
            McpServersAction::Import {
                from: McpImportFrom::File("x.json".into()),
                pick: McpImportPick::All
            }
        );
        let err = |line: &str| match parse(line) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err("mcp-servers test").contains("--name で"));
        assert!(err("mcp-servers list --yes").contains("--yes は remove と import"));
        assert!(err("mcp-servers list --preview").contains("import だけ"));
        assert!(err("mcp-servers import").contains("--preview で候補を見るか"));
        assert!(err("mcp-servers import --preview --all").contains("どれか1つ"));
        assert!(err("mcp-servers import --preview --yes").contains("取り込むときだけ"));
        assert!(err("mcp-servers import --from cursor --preview").contains("claude-code"));
        assert!(err("mcp-servers add").contains("知らない操作"));
    }

    #[test]
    fn import_request_uses_the_file_text() {
        let request = mcp_import_request(Some("{}".into()), vec!["k".into()]);
        assert_eq!(request.source, McpImportSource::Pasted);
        assert_eq!(request.keys, ["k"]);
        let request = mcp_import_request(None, Vec::new());
        assert_eq!(request.source, McpImportSource::ClaudeCode);
        assert!(request.text.is_none());
    }

    #[test]
    fn picks_candidates_and_refuses_bad_ones() {
        let preview = McpImportPreview {
            candidates: vec![
                candidate("a", true, None),
                candidate("b", false, None),
                candidate("c", false, Some("sse は扱えない")),
            ],
        };
        let keys = |list: Vec<&McpImportCandidate>| -> Vec<String> {
            list.into_iter().map(|c| c.key.clone()).collect()
        };
        assert_eq!(
            keys(picked_candidates(&preview, &McpImportPick::All).unwrap()),
            ["a", "b"]
        );
        let picked = picked_candidates(
            &preview,
            &McpImportPick::Keys(vec!["b".into(), "a".into(), "b".into()]),
        )
        .unwrap();
        assert_eq!(keys(picked.clone()), ["b", "a"]);
        assert_eq!(
            replace_prompt(&picked).unwrap(),
            "同じ名前の a-name を置き換える（今の環境変数とヘッダーの値は取り込む側のものになる）。置き換える？ [y/N] "
        );
        assert!(replace_prompt(&picked[..1]).is_none());
        let rejected = |pick: McpImportPick| match picked_candidates(&preview, &pick) {
            Err(CliError::Rejected(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(rejected(McpImportPick::Keys(vec!["z".into()])).contains("鍵 z はない"));
        assert!(rejected(McpImportPick::Keys(vec!["c".into()])).contains("sse は扱えない"));
        let empty = McpImportPreview {
            candidates: vec![candidate("c", false, Some("x"))],
        };
        assert!(matches!(
            picked_candidates(&empty, &McpImportPick::All),
            Err(CliError::Rejected(_))
        ));
    }

    #[test]
    fn list_test_and_import_lines() {
        let mut tested = server("gh");
        tested.last_test = Some(McpServerTest {
            at: at(),
            ok: false,
            duration_ms: 120,
            server_name: None,
            server_version: None,
            protocol_version: None,
            tools: Vec::new(),
            tool_count: 0,
            error: Some("起こせない".into()),
        });
        let list = McpServerList {
            servers: vec![tested],
        };
        assert_eq!(
            mcp_server_lines(&list, JST),
            [
                "gh  stdio  npx -y server-x",
                "  環境変数：API_KEY",
                "  12/14 14:00 に試した：つながらなかった：起こせない",
            ]
        );
        assert!(
            mcp_server_lines(&McpServerList { servers: vec![] }, JST)[0]
                .contains("import --preview")
        );
        assert!(find_mcp_server(&list, "gh").is_ok());
        assert!(matches!(
            find_mcp_server(&list, "none"),
            Err(CliError::Rejected(_))
        ));
        assert_eq!(
            remove_mcp_prompt(&list.servers[0]),
            "MCP サーバー gh（stdio npx -y server-x）を消す。環境変数とヘッダーの値も消え、戻すには足し直しが要る。消す？ [y/N] "
        );

        let test = McpServerTest {
            at: at(),
            ok: true,
            duration_ms: 85,
            server_name: Some("github".into()),
            server_version: Some("1.2.0".into()),
            protocol_version: Some("2025-06-18".into()),
            tools: vec!["get_issue".into(), "list_prs".into()],
            tool_count: 5,
            error: None,
        };
        assert_eq!(
            mcp_test_lines("gh", &test),
            [
                "gh：つながった（85 ms、道具 5 個）",
                "  名乗った名前：github 1.2.0（MCP 2025-06-18）",
                "  道具：get_issue、list_prs ほか 3 個",
            ]
        );

        let preview = McpImportPreview {
            candidates: vec![candidate("a", true, None), candidate("c", false, Some("x"))],
        };
        assert_eq!(
            mcp_import_lines(&preview),
            [
                "a-name  http  https://mcp.example/mcp（全部の企画）",
                "  鍵：a",
                "  ヘッダー：Authorization",
                "  同じ名前を置いている（取り込むと置き換える）",
                "c-name  http  https://mcp.example/mcp（全部の企画）",
                "  鍵：c",
                "  ヘッダー：Authorization",
                "  取り込めない：x",
                "取り込むには --preview の代わりに --pick <鍵>（取り込めるものすべては --all）",
            ]
        );
        let failed = McpServerTest {
            ok: false,
            error: Some("起こせない".into()),
            tools: Vec::new(),
            ..test
        };
        assert_eq!(
            mcp_test_lines("gh", &failed)[..2],
            ["gh：つながらなかった（85 ms）", "  わけ：起こせない"]
        );
        assert_eq!(
            mcp_import_lines(&McpImportPreview { candidates: vec![] }),
            ["取り込みの候補はない"]
        );
    }
}
