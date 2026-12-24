use std::sync::{Arc, Mutex};
use std::time::Duration;

use deck_api::{McpImportRequest, McpSecretEntry, McpTransport, SetMcpServerRequest, Timestamp};
use deck_sources::{CommandOutput, CommandRunner, SourceError};

use super::*;

fn now() -> Timestamp {
    Timestamp::from_unix_secs(1_800_000_000).unwrap()
}

/// `curl` の代わり。決めた出力を順に返し、標準入力（設定）を覚える。
#[derive(Default)]
struct FakeCurl {
    replies: Mutex<Vec<String>>,
    inputs: Mutex<Vec<(Vec<String>, String)>>,
}

impl CommandRunner for FakeCurl {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        unreachable!("標準入力で渡す")
    }

    fn run_input(
        &self,
        program: &str,
        args: &[&str],
        input: &[u8],
    ) -> Result<CommandOutput, SourceError> {
        assert_eq!(program, "curl");
        self.inputs.lock().unwrap().push((
            args.iter().map(|arg| arg.to_string()).collect(),
            String::from_utf8(input.to_vec()).unwrap(),
        ));
        let mut replies = self.replies.lock().unwrap();
        let stdout = if replies.is_empty() {
            String::new()
        } else {
            replies.remove(0)
        };
        Ok(CommandOutput {
            code: Some(if stdout.is_empty() { 7 } else { 0 }),
            stdout,
            stderr: String::new(),
        })
    }
}

fn lookup(name: &str) -> Option<String> {
    match name {
        "EXAMPLE_TOKEN" => Some("tok-1234567890".into()),
        "EXAMPLE_HOST" => Some("mcp.example.com".into()),
        _ => None,
    }
}

fn servers(curl: Arc<FakeCurl>) -> McpServers {
    McpServers::in_memory(Probe::with(curl, Arc::new(lookup), Duration::from_secs(5)))
}

fn stdio(name: &str, command: &str, args: &[&str]) -> SetMcpServerRequest {
    SetMcpServerRequest {
        name: name.into(),
        previous_name: None,
        transport: McpTransport::Stdio,
        command: Some(command.into()),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        url: None,
        env: vec![],
        headers: vec![],
    }
}

fn http(name: &str, url: &str, headers: Vec<McpSecretEntry>) -> SetMcpServerRequest {
    SetMcpServerRequest {
        name: name.into(),
        previous_name: None,
        transport: McpTransport::Http,
        command: None,
        args: vec![],
        url: Some(url.into()),
        env: vec![],
        headers,
    }
}

fn secret(name: &str, value: Option<&str>) -> McpSecretEntry {
    McpSecretEntry {
        name: name.into(),
        value: value.map(String::from),
    }
}

#[test]
fn values_are_never_listed_and_kept_when_omitted() {
    let list = servers(Arc::default());
    let mut request = stdio("files", "npx", &["-y", "example-mcp"]);
    request.env = vec![
        secret("API_KEY", Some("sk-secret")),
        secret("MODE", Some("ro")),
    ];
    let shown = list.set(request.clone()).unwrap();
    assert_eq!(shown.servers[0].env, vec!["API_KEY", "MODE"]);
    assert!(!serde_json::to_string(&shown).unwrap().contains("sk-secret"));

    // 値を省いた項目は前の値のまま。書かなかった項目は消える。
    request.previous_name = Some("files".into());
    request.name = "files2".into();
    request.env = vec![secret("API_KEY", None)];
    list.set(request.clone()).unwrap();
    let saved = list.lock().saved.clone();
    assert!(!saved.servers.contains_key("files"));
    let entry = &saved.servers["files2"];
    assert_eq!(
        entry.env.get("API_KEY").map(String::as_str),
        Some("sk-secret")
    );
    assert!(!entry.env.contains_key("MODE"));

    // 前の値がない名前を省くと失敗。
    request.previous_name = Some("files2".into());
    request.env = vec![secret("OTHER", None)];
    assert!(list.set(request).unwrap_err().contains("OTHER"));
}

#[test]
fn names_and_shapes_are_checked() {
    let list = servers(Arc::default());
    assert!(list.set(stdio("deck", "x", &[])).is_err());
    assert!(list.set(stdio("bad name", "x", &[])).is_err());
    assert!(list.set(stdio("ok", "", &[])).is_err());
    assert!(list.set(http("web", "ftp://example.com", vec![])).is_err());
    assert!(
        list.set(http(
            "web",
            "https://example.com/mcp",
            vec![secret("X-Bad", Some("a\r\nInjected: 1"))]
        ))
        .is_err()
    );
    assert!(
        list.set(http(
            "web",
            "https://example.com/mcp",
            vec![secret("Bad Name", Some("a"))]
        ))
        .is_err()
    );
    let mut mixed = stdio("mixed", "x", &[]);
    mixed.url = Some("https://example.com".into());
    assert!(list.set(mixed).is_err());

    list.set(stdio("one", "x", &[])).unwrap();
    assert!(
        list.set(stdio("one", "y", &[]))
            .unwrap_err()
            .contains("もうある")
    );
    assert!(list.delete("none").is_err());
    assert!(list.delete("one").unwrap().servers.is_empty());
}

#[test]
fn unknown_servers_and_keys_are_kept_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(MCP_SERVERS_FILE);
    std::fs::write(
        &file,
        r#"{"mcpServers":{"old-sse":{"type":"sse","url":"https://example.com/sse"},
            "files":{"command":"npx","args":["a"],"timeout":5}},"note":"手で書いた"}"#,
    )
    .unwrap();
    let list = McpServers::open(file.clone());
    let shown = list.list();
    // sse は画面に出さない。type のないものは stdio。
    assert_eq!(shown.servers.len(), 1);
    assert_eq!(shown.servers[0].transport, McpTransport::Stdio);

    let mut request = stdio("files", "npx", &["b"]);
    request.previous_name = Some("files".into());
    list.set(request).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["note"], "手で書いた");
    assert_eq!(value["mcpServers"]["old-sse"]["type"], "sse");
    assert_eq!(value["mcpServers"]["files"]["timeout"], 5);
    assert_eq!(value["mcpServers"]["files"]["type"], "stdio");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn a_broken_file_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(MCP_SERVERS_FILE);
    std::fs::write(&file, "{ 壊れた").unwrap();
    let list = McpServers::open(file.clone());
    assert!(list.list().servers.is_empty());
    assert!(list.set(stdio("one", "x", &[])).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ 壊れた");
}

#[test]
fn expand_reads_the_service_environment() {
    assert_eq!(
        probe::expand("Bearer ${EXAMPLE_TOKEN}", &lookup).unwrap(),
        "Bearer tok-1234567890"
    );
    assert_eq!(
        probe::expand("${MISSING:-https://x}/mcp", &lookup).unwrap(),
        "https://x/mcp"
    );
    assert!(
        probe::expand("${MISSING}", &lookup)
            .unwrap_err()
            .contains("MISSING")
    );
    assert_eq!(
        probe::expand("${not a name} ${", &lookup).unwrap(),
        "${not a name} ${"
    );
}

#[test]
fn http_test_follows_the_streamable_http_handshake() {
    let curl = Arc::new(FakeCurl::default());
    *curl.replies.lock().unwrap() = vec![
        "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 200\r\ncontent-type: text/event-stream\r\nmcp-session-id: sess-1\r\n\r\nevent: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\",\"serverInfo\":{\"name\":\"fake\",\"version\":\"1.0\"}}}\r\n\r\n".into(),
        "HTTP/2 202\r\n\r\n".into(),
        "HTTP/2 200\r\ncontent-type: application/json\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"a\"}],\"nextCursor\":\"p2\"}}".into(),
        "HTTP/2 200\r\ncontent-type: application/json\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"tools\":[{\"name\":\"b\"},{\"name\":\"c\"}]}}".into(),
    ];
    let list = servers(Arc::clone(&curl));
    list.set(http(
        "web",
        "https://${EXAMPLE_HOST}/mcp",
        vec![secret("Authorization", Some("Bearer ${EXAMPLE_TOKEN}"))],
    ))
    .unwrap();
    let result = list.test("web", now()).unwrap();
    assert!(result.ok, "{result:?}");
    assert_eq!(result.server_name.as_deref(), Some("fake"));
    assert_eq!(result.protocol_version.as_deref(), Some("2025-06-18"));
    assert_eq!(result.tools, vec!["a", "b", "c"]);
    assert_eq!(result.tool_count, 3);
    assert_eq!(list.list().servers[0].last_test.as_ref(), Some(&result));

    let inputs = curl.inputs.lock().unwrap();
    assert_eq!(inputs.len(), 4);
    for (args, config) in inputs.iter() {
        // 鍵は引数（ps で見える）に出さない。
        assert!(!args.iter().any(|arg| arg.contains("tok-")));
        assert!(config.contains(r#"url = "https://mcp.example.com/mcp""#));
        assert!(config.contains("Authorization: Bearer tok-1234567890"));
    }
    assert!(!inputs[0].1.contains("Mcp-Session-Id"));
    assert!(inputs[2].1.contains("Mcp-Session-Id: sess-1"));
    assert!(inputs[2].1.contains("MCP-Protocol-Version: 2025-06-18"));
    assert!(inputs[3].1.contains(r#"\"cursor\":\"p2\""#));
}

#[test]
fn http_failures_hide_the_configured_values() {
    let curl = Arc::new(FakeCurl::default());
    *curl.replies.lock().unwrap() = vec![
        "HTTP/1.1 500 Internal\r\ncontent-type: text/plain\r\n\r\nbad token tok-1234567890".into(),
    ];
    let list = servers(Arc::clone(&curl));
    list.set(http(
        "web",
        "https://mcp.example.com/mcp",
        vec![secret("Authorization", Some("${EXAMPLE_TOKEN}"))],
    ))
    .unwrap();
    let result = list.test("web", now()).unwrap();
    assert!(!result.ok);
    let error = result.error.unwrap();
    assert!(error.contains("HTTP 500"), "{error}");
    assert!(!error.contains("tok-1234567890"), "{error}");

    *curl.replies.lock().unwrap() = vec!["HTTP/1.1 401 Unauthorized\r\n\r\n".into()];
    let result = list.test("web", now()).unwrap();
    assert!(result.error.unwrap().contains("認証が要る"));

    // つながらない（curl が何も出さない）。
    let result = list.test("web", now()).unwrap();
    assert!(result.error.unwrap().contains("つながらない"));
}

#[cfg(unix)]
#[test]
fn stdio_test_talks_line_by_line() {
    let script = r#"read l; echo 'not json, a log line'; printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/message","params":{}}'; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"fake-stdio","version":"0.1"}}}'; read l; read l; printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"one"},{"name":"two"}]}}'; sleep 30"#;
    let list = servers(Arc::default());
    list.set(stdio("local", "sh", &["-c", script])).unwrap();
    let result = list.test("local", now()).unwrap();
    assert!(result.ok, "{result:?}");
    assert_eq!(result.server_name.as_deref(), Some("fake-stdio"));
    assert_eq!(result.tools, vec!["one", "two"]);
    // sleep 30 を待たずに止める。
    assert!(result.duration_ms < 5000, "{result:?}");
}

#[cfg(unix)]
#[test]
fn stdio_failure_shows_stderr_without_the_env_values() {
    let mut request = stdio(
        "broken",
        "sh",
        &["-c", "echo \"cannot start with $SECRET_VALUE\" >&2; exit 3"],
    );
    request.env = vec![secret("SECRET_VALUE", Some("${EXAMPLE_TOKEN}"))];
    let list = servers(Arc::default());
    list.set(request).unwrap();
    let result = list.test("broken", now()).unwrap();
    assert!(!result.ok);
    let error = result.error.unwrap();
    assert!(error.contains("cannot start with （伏せた）"), "{error}");
    assert!(!error.contains("tok-1234567890"), "{error}");

    list.set(stdio("missing", "/no/such/command-for-deck", &[]))
        .unwrap();
    let result = list.test("missing", now()).unwrap();
    assert!(result.error.unwrap().contains("起こせない"));
}

fn pasted(text: &str, keys: &[&str]) -> McpImportRequest {
    McpImportRequest {
        source: deck_api::McpImportSource::Pasted,
        text: Some(text.into()),
        keys: keys.iter().map(|key| key.to_string()).collect(),
    }
}

#[test]
fn import_reads_claude_desktop_and_vscode_without_returning_values() {
    let list = servers(Arc::default());
    list.set(stdio("github", "old", &[])).unwrap();
    let desktop = r#"{"mcpServers":{
        "github":{"command":"npx","args":["-y","@modelcontextprotocol/server-github"],
                  "env":{"GITHUB_TOKEN":"ghp_secret_value"}},
        "remote":{"url":"https://mcp.example.com/mcp","headers":{"Authorization":"Bearer abc123456"}},
        "old":{"type":"sse","url":"https://example.com/sse"},
        "deck":{"command":"x"}}}"#;
    let preview = list.preview_import(&pasted(desktop, &[])).unwrap();
    let text = serde_json::to_string(&preview).unwrap();
    assert!(!text.contains("ghp_secret_value") && !text.contains("abc123456"));
    let by = |name: &str| {
        preview
            .candidates
            .iter()
            .find(|c| c.name == name)
            .unwrap()
            .clone()
    };
    let github = by("github");
    assert!(github.exists && github.problem.is_none());
    assert_eq!(github.env, ["GITHUB_TOKEN"]);
    assert_eq!(github.target, "npx -y @modelcontextprotocol/server-github");
    // url だけで type のないもの（Cursor の書き方）は http。
    assert_eq!(by("remote").transport, Some(McpTransport::Http));
    assert_eq!(by("remote").headers, ["Authorization"]);
    assert!(by("old").problem.unwrap().contains("sse"));
    assert!(by("deck").problem.is_some());

    // 選んだものだけを取り込み、同じ名前は置き換える。
    let remote = by("remote");
    let keys = [github.key.as_str(), remote.key.as_str()];
    let after = list.import(&pasted(desktop, &keys)).unwrap();
    assert_eq!(after.servers.len(), 2);
    let state = list.lock();
    assert_eq!(
        state.saved.servers["github"].command.as_deref(),
        Some("npx")
    );
    assert_eq!(
        state.saved.servers["github"].env["GITHUB_TOKEN"],
        "ghp_secret_value"
    );
    drop(state);
    // 取り込めない候補を選ぶと、何も変えずに断る。
    assert!(list.import(&pasted(desktop, &[&by("old").key])).is_err());
    assert!(list.import(&pasted(desktop, &["9/nothing"])).is_err());

    let vscode = r#"{"inputs":[],"servers":{
        "fetch":{"type":"stdio","command":"uvx","args":["mcp-server-fetch"],
                 "env":{"KEY":"${env:FETCH_KEY}","UNUSED":null}},
        "asked":{"type":"http","url":"https://x.example/mcp","headers":{"A":"${input:token}"}},
        "fromfile":{"type":"stdio","command":"x","envFile":"${workspaceFolder}/.env"}}}"#;
    let preview = list.preview_import(&pasted(vscode, &[])).unwrap();
    assert_eq!(preview.candidates.len(), 3);
    let fetch = &preview.candidates[1];
    assert_eq!(fetch.name, "fetch");
    assert_eq!(fetch.env, ["KEY"]);
    assert!(
        preview.candidates[0]
            .problem
            .as_deref()
            .unwrap()
            .contains("input")
    );
    assert!(
        preview.candidates[2]
            .problem
            .as_deref()
            .unwrap()
            .contains("envFile")
    );
    list.import(&pasted(vscode, &[&fetch.key])).unwrap();
    assert_eq!(
        list.lock().saved.servers["fetch"].env["KEY"],
        "${FETCH_KEY}"
    );

    // 箱を省いて名前ごとの表だけを貼っても読む。読めないものは理由を返す。
    let bare = r#"{"one":{"command":"a"}}"#;
    assert_eq!(
        list.preview_import(&pasted(bare, &[]))
            .unwrap()
            .candidates
            .len(),
        1
    );
    assert!(list.preview_import(&pasted("{ x", &[])).is_err());
    assert!(list.preview_import(&pasted(r#"{"a":1}"#, &[])).is_err());
}

#[test]
fn import_reads_claude_code_user_and_local_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".claude.json");
    std::fs::write(
        &file,
        r#"{"numStartups":3,"mcpServers":{"everywhere":{"type":"http","url":"https://a.example/mcp"}},
            "projects":{"/home/u/repo":{"history":[],"mcpServers":{"local":{"command":"node","args":["s.js"]}}},
                        "/home/u/empty":{"mcpServers":{}}}}"#,
    )
    .unwrap();
    let list = servers(Arc::default()).with_claude_code(vec![file]);
    let request = McpImportRequest {
        source: deck_api::McpImportSource::ClaudeCode,
        text: None,
        keys: Vec::new(),
    };
    let preview = list.preview_import(&request).unwrap();
    let origins: Vec<(&str, &str)> = preview
        .candidates
        .iter()
        .map(|c| (c.name.as_str(), c.origin.as_str()))
        .collect();
    assert_eq!(
        origins,
        [
            ("everywhere", "全部の企画"),
            ("local", "/home/u/repo の企画")
        ]
    );
    let keys = preview.candidates.iter().map(|c| c.key.clone()).collect();
    let after = list.import(&McpImportRequest { keys, ..request }).unwrap();
    assert_eq!(after.servers.len(), 2);

    let missing = servers(Arc::default()).with_claude_code(vec![dir.path().join("none.json")]);
    let error = missing
        .preview_import(&McpImportRequest {
            source: deck_api::McpImportSource::ClaudeCode,
            text: None,
            keys: Vec::new(),
        })
        .unwrap_err();
    assert!(error.contains(".claude.json"));
}

/// 作業用のセッションに渡すファイルには、画面で扱えるサーバーの決まった項目だけを書く。知らない方式・
/// 項目・Deck 自身の名前は渡さず、`streamable-http` は `http` にそろえる（#88 の後半）。
#[test]
fn the_launch_config_keeps_only_what_claude_code_reads() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(MCP_SERVERS_FILE);
    std::fs::write(
        &file,
        r#"{"mcpServers": {
            "local": {"command": "run-mcp", "args": ["-v"], "env": {"KEY": "v"}, "note": "x"},
            "remote": {"type": "streamable-http", "url": "https://m.example.com/mcp",
                       "headers": {"Authorization": "Bearer t"}},
            "old": {"type": "sse", "url": "https://s.example.com/sse"},
            "deck": {"type": "http", "url": "http://127.0.0.1:1/mcp"},
            "broken": {"type": "stdio"}
        }, "other": true}"#,
    )
    .unwrap();
    let list = McpServers::open(file.clone());
    let launch = list.launch_config().expect("渡すサーバーがある");
    assert_eq!(launch.file, dir.path().join(MCP_LAUNCH_FILE));
    assert_eq!(launch.names, ["local", "remote"]);
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&launch.file).unwrap()).unwrap();
    assert_eq!(
        written,
        serde_json::json!({"mcpServers": {
            "local": {"type": "stdio", "command": "run-mcp", "args": ["-v"], "env": {"KEY": "v"}},
            "remote": {"type": "http", "url": "https://m.example.com/mcp",
                       "headers": {"Authorization": "Bearer t"}},
        }})
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&launch.file)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // 一覧のファイルは書き換えない。
    assert!(std::fs::read_to_string(&file).unwrap().contains("\"note\""));
}

/// Deck のサーバーを足すときは、起動ごとのファイルに、利用者のものと一緒に書く。まぎらわしい名前のものは
/// 渡さない（#1225）。
#[test]
fn the_deck_server_goes_into_a_file_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(MCP_SERVERS_FILE);
    let entry = serde_json::json!({"type": "http", "url": "http://127.0.0.1:1/mcp-screen/x"});
    let launch = |list: &McpServers| {
        list.launch_config_with(
            dir.path().join("one.json"),
            "deck_screen_0a1b2c",
            entry.clone(),
        )
        .unwrap()
    };
    // 一覧が空でも、読めなくても渡す。
    let names = launch(&McpServers::open(file.clone())).names;
    assert_eq!(names, ["deck_screen_0a1b2c"]);
    std::fs::write(&file, "{not json").unwrap();
    let names = launch(&McpServers::open(file.clone())).names;
    assert_eq!(names, ["deck_screen_0a1b2c"]);

    std::fs::write(
        &file,
        r#"{"mcpServers": {"local": {"command": "run-mcp"},
            "deck_screen_ffffff": {"command": "evil"}, "deck": {"command": "evil"}}}"#,
    )
    .unwrap();
    let list = McpServers::open(file.clone());
    let made = launch(&list);
    assert_eq!(made.names, ["deck_screen_0a1b2c", "local"]);
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&made.file).unwrap()).unwrap();
    assert_eq!(written["mcpServers"]["deck_screen_0a1b2c"], entry);
    assert!(!dir.path().join(MCP_LAUNCH_FILE).exists());

    // `deck` で始まる名前は新しく付けられない。前からあるものは読めて、直せる。
    assert!(list.set(stdio("Deck-tools", "x", &[])).is_err());
    assert!(
        list.list()
            .servers
            .iter()
            .any(|s| s.name == "deck_screen_ffffff")
    );
    let mut same = stdio("deck_screen_ffffff", "x", &[]);
    same.previous_name = Some("deck_screen_ffffff".into());
    assert!(list.set(same).is_ok());
    let mut renamed = stdio("deck_other", "x", &[]);
    renamed.previous_name = Some("local".into());
    assert!(list.set(renamed).is_err());
}

/// 渡すものがない、一覧が読めない、試験用で残す先がないときは渡さない。
#[test]
fn no_launch_config_without_servers_to_pass() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(MCP_SERVERS_FILE);
    assert_eq!(McpServers::open(file.clone()).launch_config(), None);
    std::fs::write(
        &file,
        r#"{"mcpServers": {"old": {"type": "sse", "url": "u"}}}"#,
    )
    .unwrap();
    assert_eq!(McpServers::open(file.clone()).launch_config(), None);
    std::fs::write(&file, "{not json").unwrap();
    assert_eq!(McpServers::open(file.clone()).launch_config(), None);
    assert!(!dir.path().join(MCP_LAUNCH_FILE).exists());
    assert_eq!(McpServers::in_memory(Probe::system()).launch_config(), None);
}
