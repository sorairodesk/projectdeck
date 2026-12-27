use crate::common::*;

/// 窓口の MCP の1件の要求。
pub(crate) async fn duet_mcp(
    app: &Router,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let body = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let request = Request::post(DUET_MCP_PATH)
        .header(header::HOST, "127.0.0.1:5000")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    read(app.clone().oneshot(request).await.unwrap()).await
}

pub(crate) async fn duet_tool(
    app: &Router,
    name: &str,
    arguments: serde_json::Value,
) -> (bool, String) {
    let params = serde_json::json!({ "name": name, "arguments": arguments });
    let reply = duet_mcp(app, "tools/call", params).await;
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap(),
        result["content"][0]["text"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn duet_gateway_reads_the_deck_and_talks_to_dots() {
    let h = harness();
    let app = mcp_router(h.service.clone());

    let listed = duet_mcp(&app, "tools/list", serde_json::json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "deck_state",
            "deck_work",
            "list_dots",
            "read_dot",
            "bot_control_status",
            "send_to_dot"
        ]
    );
    let read_only: Vec<_> = tools
        .iter()
        .filter(|t| t["annotations"]["readOnlyHint"] == true)
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        read_only,
        [
            "deck_state",
            "deck_work",
            "list_dots",
            "read_dot",
            "bot_control_status"
        ]
    );

    // 全企画を読める。Track を直接動かすツールはない。
    let before = h.state().await.rev;
    let (is_error, text) = duet_tool(&app, "deck_state", serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(state["projects"][0]["id"], "p");
    let work = serde_json::json!({ "project": "p", "repo": "o/r", "issue": 1 });
    let (is_error, _) = duet_tool(&app, "deck_work", work).await;
    assert!(!is_error);
    let (is_error, _) = duet_tool(&app, "create_track", serde_json::json!({ "title": "x" })).await;
    assert!(is_error, "窓口は Deck を直接は書き換えない");
    assert_eq!(h.state().await.rev, before);

    // dot の一覧。企画 p にはまだ dot がない。
    let (is_error, text) = duet_tool(&app, "list_dots", serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    let dots: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(dots["dots"][0]["id"], GLOBAL_COORDINATOR);
    assert_eq!(dots["projects_without_dot"][0]["id"], "p");

    // 企画を指定して送ると、dot を作って送る。発言には窓口からの印を付ける。
    let (is_error, text) = duet_tool(
        &app,
        "send_to_dot",
        serde_json::json!({ "project": "p", "text": "今の状況は？" }),
    )
    .await;
    assert!(!is_error, "{text}");
    let sent: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(sent["dot"], "project-p");
    let session = SessionId(sent["session"].as_str().unwrap().into());
    let (to, said) = h.sent().pop().unwrap();
    assert_eq!(to, session);
    assert!(
        said.starts_with("【ほかのエージェントの窓口から】"),
        "{said}"
    );
    assert!(said.ends_with("今の状況は？"));
    let (_, text) = duet_tool(&app, "list_dots", serde_json::json!({})).await;
    let dots: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(dots["projects_without_dot"], serde_json::json!([]));

    // dot の返事を読む。
    let outcome = CoordinatorSendOutcome {
        session: session.clone(),
        outcome: serde_json::from_value(sent["outcome"].clone()).unwrap(),
    };
    h.dot_turn(&outcome, 10, "Track は2件、判断待ちはなし", 2);
    let (is_error, text) =
        duet_tool(&app, "read_dot", serde_json::json!({ "dot": "project-p" })).await;
    assert!(!is_error, "{text}");
    let page: serde_json::Value = serde_json::from_str(&text).unwrap();
    let last = page["lines"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["from"], "dot");
    assert_eq!(last["text"], "Track は2件、判断待ちはなし");

    // ツールの結果など会話に出さない記録が後ろに続いても、頼んだ数の発言を返す。
    let tool_results: Vec<_> = (3..6)
        .map(|seq| {
            let mut result = message(&session.0, seq, vec![text_block("ツールの結果")]);
            result.role = MessageRole::System;
            DeckEvent::MessageAppended(result)
        })
        .collect();
    h.emit(tool_results);
    let (is_error, text) = duet_tool(
        &app,
        "read_dot",
        serde_json::json!({ "dot": "project-p", "limit": 1 }),
    )
    .await;
    assert!(!is_error, "{text}");
    let page: serde_json::Value = serde_json::from_str(&text).unwrap();
    let lines = page["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "{text}");
    assert_eq!(lines[0]["text"], "Track は2件、判断待ちはなし");
    assert_eq!(page["has_more"], true);

    // 送り先の指定の誤り。
    for arguments in [
        serde_json::json!({ "text": "x" }),
        serde_json::json!({ "dot": "global", "project": "p", "text": "x" }),
        serde_json::json!({ "dot": "global", "text": "  " }),
        serde_json::json!({ "dot": "none", "text": "x" }),
        serde_json::json!({ "project": "other", "text": "x" }),
    ] {
        let (is_error, _) = duet_tool(&app, "send_to_dot", arguments).await;
        assert!(is_error);
    }
    let (is_error, _) = duet_tool(&app, "read_dot", serde_json::json!({ "dot": "none" })).await;
    assert!(is_error);

    // ブラウザのページと、別の名前での要求は断る。
    for (name, value) in [
        (header::ORIGIN, "http://127.0.0.1:5000"),
        (header::HOST, "evil.example:5000"),
    ] {
        let mut request = Request::post(DUET_MCP_PATH)
            .header(header::HOST, "127.0.0.1:5000")
            .body(Body::from("{}"))
            .unwrap();
        request.headers_mut().insert(name, value.parse().unwrap());
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}
