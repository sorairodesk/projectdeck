//! MCP の道具の定義と返却の見積もり（`GET /v2/mcp-usage`、#144）。

use crate::common::*;

/// サービスと同じ見積もりの式（ASCII は4文字で1トークン、ほかは1文字で1トークン）。
fn estimate(text: &str) -> u64 {
    let ascii = text.chars().filter(char::is_ascii).count() as u64;
    let other = text.chars().count() as u64 - ascii;
    ascii.div_ceil(4) + other
}

async fn usage(h: &Harness) -> serde_json::Value {
    read(h.get(MCP_USAGE_PATH).await).await
}

fn server<'a>(report: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    report["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["server"] == name)
        .unwrap_or_else(|| panic!("{name} がない: {report}"))
}

fn tool_usage<'a>(server: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    server["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .unwrap_or_else(|| panic!("{name} がない: {server}"))
}

/// クラウドの MCP の道具を1回呼ぶ。
async fn cloud_tool(app: &Router, token: &str, name: &str) -> String {
    let params = serde_json::json!({ "name": name, "arguments": {} });
    let body =
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    let request = Request::post(CLOUD_MCP_PATH)
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    let reply: serde_json::Value = read(app.clone().oneshot(request).await.unwrap()).await;
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn mcp_usage_counts_definitions_and_results_per_tool() {
    let h = harness();

    // 呼ぶ前から、どのサーバーにも定義の見積もりがある。
    let before = usage(&h).await;
    let names: Vec<_> = before["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["server"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "dot",
            "duet",
            "cloud",
            "cloud_board",
            "cloud_agent",
            "screen"
        ]
    );
    assert_eq!(before["ascii_chars_per_token"], 4);
    for server in before["servers"].as_array().unwrap() {
        assert_eq!(server["calls"], 0, "{server}");
        assert_eq!(server["lists"], 0, "{server}");
        let tools = server["tools"].as_array().unwrap();
        assert!(!tools.is_empty(), "{server}");
        let sum: u64 = tools
            .iter()
            .map(|t| t["definition_tokens"].as_u64().unwrap())
            .inspect(|&n| assert!(n > 0, "{server}"))
            .sum();
        assert_eq!(server["definition_tokens"], sum, "{server}");
        assert_eq!(server["definition"]["total"]["tokens"], sum, "{server}");
        assert_eq!(server["tool_count"], tools.len() as u64, "{server}");
        for part in ["chars", "bytes"] {
            let size = &server["definition"]["total"][part];
            assert!(size.as_u64().unwrap() > 0, "{server}");
        }
    }
    // 定義の見積もりは、tools/list で送る1件の JSON の見積もり。
    let app = mcp_router(h.service.clone());
    let listed = mcp(&app, "global", "tools/list", serde_json::json!({})).await;
    let sent = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "deck_state")
        .unwrap()
        .to_string();
    let dot = server(&before, "dot");
    assert_eq!(
        tool_usage(dot, "deck_state")["definition_tokens"],
        estimate(&sent)
    );

    // dot・Duet・クラウドで道具を呼ぶ。
    let (is_error, state) = tool(&app, "global", "deck_state", serde_json::json!({})).await;
    assert!(!is_error, "{state}");
    let (is_error, small) = tool(
        &app,
        "global",
        "deck_state",
        serde_json::json!({ "sections": ["projects"] }),
    )
    .await;
    assert!(!is_error, "{small}");
    let (is_error, missing) = tool(&app, "global", "no_such_tool", serde_json::json!({})).await;
    assert!(is_error);

    let duet = Request::post(DUET_MCP_PATH)
        .header(header::HOST, "127.0.0.1:5000")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "list_dots", "arguments": {} },
            })
            .to_string(),
        ))
        .unwrap();
    let duet: serde_json::Value = read(app.clone().oneshot(duet).await.unwrap()).await;
    let dots = duet["result"]["content"][0]["text"].as_str().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap();
    let cloud = cloud_router(h.service.clone());
    let cloud_state = cloud_tool(&cloud, token, "deck_state").await;

    let after = usage(&h).await;
    let dot = server(&after, "dot");
    assert_eq!(dot["lists"], 1);
    assert_eq!(dot["calls"], 3);
    assert_eq!(
        dot["definition_tokens_listed"],
        dot["definition_tokens"].as_u64().unwrap()
    );
    let deck_state = tool_usage(dot, "deck_state");
    assert_eq!(deck_state["calls"], 2);
    assert_eq!(deck_state["errors"], 0);
    assert_eq!(
        deck_state["result_tokens_total"],
        estimate(&state) + estimate(&small)
    );
    assert_eq!(
        deck_state["result_tokens_max"],
        estimate(&state).max(estimate(&small))
    );
    assert_eq!(
        deck_state["result_tokens_mean"],
        (estimate(&state) + estimate(&small)) / 2
    );
    // 見積もりを直すための元の文字の数も足す。
    let chars = |text: &str| text.chars().count() as u64;
    assert_eq!(
        deck_state["result_ascii_chars"].as_u64().unwrap()
            + deck_state["result_other_chars"].as_u64().unwrap(),
        chars(&state) + chars(&small)
    );
    // 呼ばれていない道具も、定義の見積もりと 0 の返却で並ぶ。返却の大きい順。
    assert_eq!(dot["tools"][0]["name"], "deck_state");
    assert_eq!(tool_usage(dot, "create_track")["calls"], 0);
    // ない道具は、定義の見積もりを持たずに失敗として数える。
    let unknown = tool_usage(dot, "no_such_tool");
    assert!(unknown.get("definition_tokens").is_none(), "{unknown}");
    assert_eq!(unknown["errors"], 1);
    assert_eq!(unknown["result_tokens_total"], estimate(&missing));

    let duet = server(&after, "duet");
    assert_eq!(duet["calls"], 1);
    assert_eq!(
        tool_usage(duet, "list_dots")["result_tokens_total"],
        estimate(dots)
    );
    let cloud = server(&after, "cloud");
    assert_eq!(cloud["calls"], 1);
    assert_eq!(
        tool_usage(cloud, "deck_state")["result_tokens_total"],
        estimate(&cloud_state)
    );
    assert_eq!(server(&after, "cloud_board")["calls"], 0);
    // 返却の中身は持たない。
    assert!(!after.to_string().contains(&state), "{after}");
}

#[tokio::test]
async fn mcp_usage_refuses_a_foreign_host() {
    let h = harness();
    let foreign = Request::get(MCP_USAGE_PATH)
        .header(header::HOST, "evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(foreign).await.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn mcp_usage_reports_cloud_instructions() {
    let h = harness();
    let report = usage(&h).await;
    // クラウドは initialize で instructions を返すので、定義とは別に見積もる。dot と Duet は返さない。
    for name in ["cloud", "cloud_board", "cloud_agent"] {
        let s = server(&report, name);
        assert!(s["instructions_tokens"].as_u64().unwrap() > 0, "{s}");
    }
    for name in ["dot", "duet", "screen"] {
        assert_eq!(server(&report, name)["instructions_tokens"], 0);
    }
    // instructions の見積もりは、initialize で送る文の見積もり。
    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap();
    let body =
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
    let request = Request::post(CLOUD_MCP_PATH)
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    let reply: serde_json::Value = read(
        cloud_router(h.service.clone())
            .oneshot(request)
            .await
            .unwrap(),
    )
    .await;
    let instructions = reply["result"]["instructions"].as_str().unwrap();
    assert_eq!(
        server(&report, "cloud")["instructions_tokens"],
        estimate(instructions)
    );
}

/// MCP の窓口で呼ばれた道具の履歴（`GET /v2/mcp-calls`、#244）。
#[tokio::test]
async fn mcp_calls_keep_who_called_what_without_the_result() {
    let h = harness();
    let app = mcp_router(h.service.clone());
    let (is_error, state) = tool(
        &app,
        "global",
        "deck_state",
        serde_json::json!({ "sections": ["projects"] }),
    )
    .await;
    assert!(!is_error, "{state}");
    let secret = serde_json::json!({ "api_token": "s3cret-value" });
    let (is_error, _) = tool(&app, "global", "no_such_tool", secret).await;
    assert!(is_error);

    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap();
    let cloud = cloud_router(h.service.clone());
    cloud_tool(&cloud, token, "deck_state").await;

    let page: McpCallPage = read(h.get("/v2/mcp-calls").await).await;
    let seen: Vec<_> = page
        .calls
        .iter()
        .map(|c| (c.server, c.caller.as_deref(), c.tool.as_str(), c.failed))
        .collect();
    assert_eq!(
        seen,
        [
            (McpCallServer::CloudTrack, None, "deck_state", false),
            (McpCallServer::Dot, Some("global"), "no_such_tool", true),
            (McpCallServer::Dot, Some("global"), "deck_state", false),
        ]
    );
    let first = &page.calls[2];
    assert_eq!(first.result_chars as usize, state.chars().count());
    assert!(first.arguments.contains("projects"), "{}", first.arguments);
    let unknown = &page.calls[1].arguments;
    assert!(unknown.contains("api_token"), "{unknown}");
    assert!(!unknown.contains("s3cret"), "{unknown}");
    assert!(page.calls[1].error.is_some());
    // 返却の中身は残さない。
    let text = serde_json::to_string(&page).unwrap();
    assert!(!text.contains(&state));

    // 絞り込み。
    let failed: McpCallPage = read(h.get("/v2/mcp-calls?failed=true").await).await;
    assert_eq!(failed.calls.len(), 1);
    let dots: McpCallPage = read(h.get("/v2/mcp-calls?server=dot&limit=1").await).await;
    assert_eq!(dots.calls.len(), 1);
    assert!(dots.has_more);
    let older: McpCallPage = read(
        h.get(&format!(
            "/v2/mcp-calls?server=dot&before={}",
            dots.next_before.unwrap().0
        ))
        .await,
    )
    .await;
    assert_eq!(older.calls.len(), 1);
    assert_eq!(older.calls[0].tool, "deck_state");
}

/// Deck の側が使う MCP サーバーを足し、値を返さずに並べ、つながるか試し、消せる（#88）。
#[cfg(unix)]
#[tokio::test]
async fn mcp_servers_can_be_added_tested_and_deleted_without_showing_values() {
    let h = harness();
    let empty: McpServerList = read(h.get("/v2/mcp-servers").await).await;
    assert!(empty.servers.is_empty());

    let script = r#"read l; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"stub"}}}'; read l; read l; printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo"}]}}'"#;
    let request = SetMcpServerRequest {
        name: "stub".into(),
        previous_name: None,
        transport: McpTransport::Stdio,
        command: Some("sh".into()),
        args: vec!["-c".into(), script.into()],
        url: None,
        env: vec![McpSecretEntry {
            name: "STUB_KEY".into(),
            value: Some("very-secret-value".into()),
        }],
        headers: vec![],
    };
    let response = h.post("/v2/mcp-servers", &request).await;
    let text = String::from_utf8(bytes(response).await.to_vec()).unwrap();
    assert!(text.contains("STUB_KEY"), "{text}");
    assert!(!text.contains("very-secret-value"), "{text}");
    let listed = h.get("/v2/mcp-servers").await;
    assert!(!String::from_utf8_lossy(&bytes(listed).await).contains("very-secret-value"));

    // 同じ名前は足せない。Deck 自身の名前も使えない。
    error(
        h.post("/v2/mcp-servers", &request).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let reserved = SetMcpServerRequest {
        name: "deck".into(),
        ..request.clone()
    };
    error(
        h.post("/v2/mcp-servers", &reserved).await,
        ApiErrorKind::Invalid,
    )
    .await;

    let name = McpServerNameRequest {
        name: "stub".into(),
    };
    let test: McpServerTest = read(h.post("/v2/mcp-servers/test", &name).await).await;
    assert!(test.ok, "{test:?}");
    assert_eq!(test.server_name.as_deref(), Some("stub"));
    assert_eq!(test.tools, vec!["echo"]);
    let list: McpServerList = read(h.get("/v2/mcp-servers").await).await;
    assert_eq!(list.servers[0].last_test.as_ref(), Some(&test));

    let after: McpServerList = read(h.post("/v2/mcp-servers/delete", &name).await).await;
    assert!(after.servers.is_empty());
    error(
        h.post("/v2/mcp-servers/test", &name).await,
        ApiErrorKind::Invalid,
    )
    .await;
}

#[tokio::test]
async fn mcp_servers_can_be_imported_from_a_pasted_config_without_showing_values() {
    let h = harness();
    let config = r#"{"mcpServers":{"github":{"command":"npx","args":["-y","server-github"],"env":{"GITHUB_TOKEN":"ghp_pasted_secret"}},"old":{"type":"sse","url":"https://example.com/sse"}}}"#;
    let mut request = McpImportRequest {
        source: McpImportSource::Pasted,
        text: Some(config.into()),
        keys: vec![],
    };
    let response = h.post("/v2/mcp-servers/import/preview", &request).await;
    let text = String::from_utf8(bytes(response).await.to_vec()).unwrap();
    assert!(!text.contains("ghp_pasted_secret"), "{text}");
    let preview: McpImportPreview = serde_json::from_str(&text).unwrap();
    assert_eq!(preview.candidates.len(), 2);
    let github = &preview.candidates[0];
    assert_eq!(
        (github.name.as_str(), github.problem.is_none()),
        ("github", true)
    );
    assert_eq!(github.env, vec!["GITHUB_TOKEN"]);
    assert!(preview.candidates[1].problem.is_some());

    // 取り込めない候補は選べない。
    request.keys = vec![preview.candidates[1].key.clone()];
    error(
        h.post("/v2/mcp-servers/import", &request).await,
        ApiErrorKind::Invalid,
    )
    .await;
    request.keys = vec![github.key.clone()];
    let list: McpServerList = read(h.post("/v2/mcp-servers/import", &request).await).await;
    assert_eq!(list.servers.len(), 1);
    assert_eq!(list.servers[0].env, vec!["GITHUB_TOKEN"]);
    let listed = h.get("/v2/mcp-servers").await;
    assert!(!String::from_utf8_lossy(&bytes(listed).await).contains("ghp_pasted_secret"));
}

/// 足した MCP サーバーを、作業用のセッションの起動に `--mcp-config` で渡す（#88 の後半）。値は 0600 の
/// ファイルに書き、コマンドラインにも起動の記録にも載せない。会話用には渡さず、再開でも渡し直す。
/// 偽の claude を起こして、渡したファイルを子が読めることも確かめる。
#[cfg(unix)]
#[tokio::test]
async fn added_mcp_servers_are_passed_to_work_sessions_by_file() {
    use deck_agent::{CliLauncher, ProcessCliLauncher};
    use std::os::unix::fs::PermissionsExt;

    let h = harness();
    // 何も足していなければ、今までどおり付けない。
    h.start(SessionRole::Work, "before").await;
    assert_eq!(last_start(&h).mcp_config, None);

    let request = SetMcpServerRequest {
        name: "stub".into(),
        previous_name: None,
        transport: McpTransport::Stdio,
        command: Some("stub-mcp".into()),
        args: vec!["--serve".into()],
        url: None,
        env: vec![McpSecretEntry {
            name: "STUB_KEY".into(),
            value: Some("very-secret-value".into()),
        }],
        headers: vec![],
    };
    read::<McpServerList>(h.post("/v2/mcp-servers", &request).await).await;
    let remote = SetMcpServerRequest {
        name: "docs".into(),
        transport: McpTransport::Http,
        command: None,
        args: vec![],
        url: Some("https://mcp.example.com/mcp".into()),
        env: vec![],
        headers: vec![McpSecretEntry {
            name: "Authorization".into(),
            value: Some("Bearer header-secret".into()),
        }],
        ..request.clone()
    };
    read::<McpServerList>(h.post("/v2/mcp-servers", &remote).await).await;

    let started = h.start(SessionRole::Work, "work").await;
    let spec = last_start(&h);
    let file = PathBuf::from(spec.mcp_config.clone().expect("作業用には渡す"));
    assert!(file.ends_with("mcp-servers.launch.json"), "{file:?}");
    assert_eq!(spec.mcp_server_names, ["docs", "stub"]);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        config,
        serde_json::json!({"mcpServers": {
            "stub": {"type": "stdio", "command": "stub-mcp", "args": ["--serve"],
                     "env": {"STUB_KEY": "very-secret-value"}},
            "docs": {"type": "http", "url": "https://mcp.example.com/mcp",
                     "headers": {"Authorization": "Bearer header-secret"}},
        }})
    );
    // 値はコマンドラインにも、起動の記録にも出ない。
    let mut probe = spec.clone();
    probe.session_id = Some(SessionId("probe".into()));
    let args = deck_agent::claude_args(&probe).unwrap().join(" ");
    assert!(!args.contains("very-secret-value") && !args.contains("header-secret"));
    let recorded = serde_json::to_string(&started).unwrap();
    assert!(!recorded.contains("very-secret-value"), "{recorded}");

    // 会話用には渡さない。
    h.start(SessionRole::Chat, "chat").await;
    assert_eq!(last_start(&h).mcp_config, None);

    // 偽の claude：渡された `--mcp-config` のファイルを読んで、作業フォルダに写す。
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("claude");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         while [ $# -gt 0 ]; do\n\
           if [ \"$1\" = --mcp-config ]; then\n\
             cat \"$2\" > seen.tmp && mv seen.tmp seen.json\n\
           fi\n\
           shift\n\
         done\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = ProcessCliLauncher::default().with_program(script);
    let mut child_spec = spec.clone();
    child_spec.cwd = dir.path().to_path_buf();
    child_spec.session_id = Some(SessionId("fake".into()));
    let child = launcher.launch(&child_spec).unwrap();
    let written = dir.path().join("seen.json");
    let mut seen = String::new();
    for _ in 0..100 {
        seen = std::fs::read_to_string(&written).unwrap_or_default();
        if !seen.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(child);
    let seen: serde_json::Value = serde_json::from_str(&seen).expect("子が設定を読めた");
    assert_eq!(seen, config);

    // サーバーを消したあとの起動には、消したものを渡さない。
    let name = McpServerNameRequest {
        name: "docs".into(),
    };
    read::<McpServerList>(h.post("/v2/mcp-servers/delete", &name).await).await;

    // 本番の入れ替えで閉じた作業セッションを起こし直すときも、その時点の一覧で渡し直す。
    let id = started.session.id;
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(dir.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);
    h.service.shutdown();
    // 前の実行の作業セッションとして残った記録（本物の実行と同じく、役割と作業フォルダを持つ）。
    let mut kept = session(&id.0, SessionState::Unknown);
    kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    kept.role = Some(SessionRole::Work);
    kept.cwd = Some(dir.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(kept)]);
    let path = format!("/v2/sessions/{id}/messages");
    read::<SendOutcome>(h.post(&path, &say("続きをお願い", "r1")).await).await;
    let resumed = last_start(&h);
    assert_eq!(resumed.start, StartFrom::Resume(id.clone()));
    assert_eq!(resumed.mcp_server_names, ["stub"], "{resumed:?}");
    let config = std::fs::read_to_string(resumed.mcp_config.unwrap()).unwrap();
    assert!(!config.contains("docs"), "{config}");
}

fn last_start(h: &Harness) -> deck_agent::LaunchSpec {
    match h
        .runtime
        .calls()
        .into_iter()
        .rev()
        .find(|call| matches!(call, RuntimeCall::Start(_)))
    {
        Some(RuntimeCall::Start(spec)) => spec,
        other => panic!("起動していない: {other:?}"),
    }
}
