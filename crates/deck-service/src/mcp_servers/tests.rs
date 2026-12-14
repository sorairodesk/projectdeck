use std::sync::{Arc, Mutex};
use std::time::Duration;

use deck_api::{McpSecretEntry, McpTransport, SetMcpServerRequest, Timestamp};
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
