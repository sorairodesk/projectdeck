//! Deck の MCP 窓口（`/mcp-cloud` の窓口のトークン）。

use crate::common::*;

async fn gateway_request(
    app: &Router,
    token: &str,
    method: &str,
    params: serde_json::Value,
) -> Response {
    let body = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let request = Request::post(CLOUD_MCP_PATH)
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    app.clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

async fn gateway_tool(
    app: &Router,
    token: &str,
    name: &str,
    arguments: serde_json::Value,
) -> (bool, serde_json::Value) {
    let params = serde_json::json!({ "name": name, "arguments": arguments });
    let reply: serde_json::Value =
        read(gateway_request(app, token, "tools/call", params).await).await;
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap();
    (
        result["isError"].as_bool().unwrap(),
        serde_json::from_str(text).unwrap_or_else(|_| serde_json::json!(text)),
    )
}

fn enable_cloud(h: &Harness) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    dir
}

async fn agent_token(h: &Harness, agent: &str) -> String {
    let made: serde_json::Value = read(
        h.post(
            &format!("/v2/cloud/agents/{agent}/token"),
            &serde_json::json!({}),
        )
        .await,
    )
    .await;
    made["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn agents_talk_to_the_bot_under_their_own_names() {
    let h = harness();
    let dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let muse = agent_token(&h, "muse").await;
    let duet = agent_token(&h, "duet").await;
    assert!(muse.starts_with("pda_"));
    // 値は残さない。設定の API には名前だけが出る。
    let saved = std::fs::read_to_string(dir.path().join("gateway.json")).unwrap();
    assert!(!saved.contains(&muse));
    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    let names: Vec<_> = status["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["agent"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["muse", "duet"]);

    // 窓口の道具は、手元の窓口の道具に、作業セッションと便りを足したもの。Track の道具はない。
    let listed: serde_json::Value =
        read(gateway_request(&app, &muse, "tools/list", serde_json::json!({})).await).await;
    let tools: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        tools,
        [
            "deck_state",
            "deck_work",
            "list_dots",
            "read_dot",
            "send_to_dot",
            "read_session",
            "send_to_session",
            "read_mailbox"
        ]
    );
    let (is_error, _) = gateway_tool(&app, &muse, "report_progress", serde_json::json!({})).await;
    assert!(is_error, "Track の道具は使えない");

    // bot への発言には、窓口の印と送り手の名前が付く。
    let (is_error, sent) = gateway_tool(
        &app,
        &muse,
        "send_to_dot",
        serde_json::json!({ "project": "p", "text": "#85 を進めて" }),
    )
    .await;
    assert!(!is_error, "{sent}");
    let (_, said) = h.sent().pop().unwrap();
    assert!(
        said.starts_with("【ほかのエージェントの窓口から】Deck の MCP 窓口から、送り手「muse」"),
        "{said}"
    );
    assert!(said.ends_with("#85 を進めて"));

    // bot が窓口に残した質問を、送り手ごとに読む。
    let mcp = mcp_router(h.service.clone());
    let (is_error, text) = tool(
        &mcp,
        "project-p",
        "post_to_gateway",
        serde_json::json!({ "kind": "question", "text": "A と B のどちらにする？ 返事がなければ A", "issue": "o/r#85" }),
    )
    .await;
    assert!(!is_error, "{text}");
    let (is_error, text) = tool(
        &mcp,
        "project-p",
        "post_to_gateway",
        serde_json::json!({ "kind": "order", "text": "x" }),
    )
    .await;
    assert!(is_error, "{text}");
    let (_, mail) = gateway_tool(&app, &muse, "read_mailbox", serde_json::json!({})).await;
    assert_eq!(mail["items"][0]["kind"], "question");
    assert_eq!(mail["items"][0]["dot"], "project-p");
    assert_eq!(mail["items"][0]["issue"], "o/r#85");
    let (_, again) = gateway_tool(&app, &muse, "read_mailbox", serde_json::json!({})).await;
    assert_eq!(
        again["items"],
        serde_json::json!([]),
        "読んだものは返さない"
    );
    let (_, other) = gateway_tool(&app, &duet, "read_mailbox", serde_json::json!({})).await;
    assert_eq!(
        other["items"].as_array().unwrap().len(),
        1,
        "送り手ごとに数える"
    );

    // 取り消すと通らない。
    let revoked: serde_json::Value = read(h.delete("/v2/cloud/agents/muse/token").await).await;
    assert_eq!(revoked["revoked"], true);
    let reply = gateway_request(&app, &muse, "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    // 名前の形が違えば作らない。
    error(
        h.post("/v2/cloud/agents/BAD/token", &serde_json::json!({}))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
}

#[tokio::test]
async fn the_bot_is_told_when_there_is_no_gateway() {
    let h = harness();
    let mcp = mcp_router(h.service.clone());
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let (is_error, text) = tool(
        &mcp,
        "project-p",
        "post_to_gateway",
        serde_json::json!({ "kind": "report", "text": "終わった" }),
    )
    .await;
    assert!(is_error && text.contains("自分で決めて進める"), "{text}");
}

async fn bind_work(h: &Harness, session: &SessionId, issue: u32, k: &str) {
    let request = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Work(work_ref(issue)),
            session: session.clone(),
        },
        idempotency_key: key(k),
    };
    let _: WorkBinding = read(h.post("/v2/bindings", &request).await).await;
}

#[tokio::test]
async fn agents_reach_only_the_work_sessions_of_adopted_issues() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let muse = agent_token(&h, "muse").await;
    // 「採用」の Issue（#1）の作業セッションと、ラベルのない Issue（#2）の作業セッション。
    h.works.lock().unwrap().works.push(WorkSummary {
        tags: Vec::new(),
        ..work_summary(2, Column::Todo)
    });
    let adopted = h.start(SessionRole::Work, "w1").await.session.id;
    bind_work(&h, &adopted, 1, "b1").await;
    let plain = h.start(SessionRole::Work, "w2").await.session.id;
    bind_work(&h, &plain, 2, "b2").await;
    h.service.poll_works().unwrap();

    let send =
        |session: &SessionId, text: &str| serde_json::json!({ "session": session.0, "text": text });
    let (is_error, sent) = gateway_tool(
        &app,
        &muse,
        "send_to_session",
        send(&adopted, "テストも足して"),
    )
    .await;
    assert!(!is_error, "{sent}");
    let (_, said) = h.sent().pop().unwrap();
    assert!(said.starts_with("［Deck の窓口から：muse］"), "{said}");
    // 版の切り替えの前のドレインの間は、渡さずに順番待ちにためる。
    h.service.start_drain(600).unwrap();
    let before = h.sent().len();
    let (is_error, held) =
        gateway_tool(&app, &muse, "send_to_session", send(&adopted, "あとで")).await;
    assert!(!is_error && held.to_string().contains("queued"), "{held}");
    assert_eq!(h.sent().len(), before);
    assert_eq!(h.session_queue(&adopted).await.len(), 1);
    h.service.stop_drain().unwrap();
    let (is_error, refused) =
        gateway_tool(&app, &muse, "send_to_session", send(&plain, "#9 もやって")).await;
    assert!(
        is_error && refused.to_string().contains("採用"),
        "{refused}"
    );
    let long = "あ".repeat(16_001);
    let (is_error, _) = gateway_tool(&app, &muse, "send_to_session", send(&adopted, &long)).await;
    assert!(is_error, "長すぎる文は送らない");
    let (is_error, _) = gateway_tool(
        &app,
        &muse,
        "send_to_dot",
        serde_json::json!({ "project": "p", "text": long }),
    )
    .await;
    assert!(is_error, "bot へも長すぎる文は送らない");

    // 読めるのは Deck が起こした作業セッション。手で開いたセッションは読ませない。
    let read_args = |session: &str| serde_json::json!({ "session": session });
    let (is_error, page) = gateway_tool(&app, &muse, "read_session", read_args(&plain.0)).await;
    assert!(!is_error, "{page}");
    h.observe_external(vec![session("outside", SessionState::Idle)]);
    let (is_error, _) = gateway_tool(&app, &muse, "read_session", read_args("outside")).await;
    assert!(is_error, "Deck が起こしていないセッションは読めない");
}

#[tokio::test]
async fn rereading_the_mailbox_does_not_skip_unread_mail() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let duet = agent_token(&h, "duet").await;
    let mcp = mcp_router(h.service.clone());
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    for text in ["一つめ", "二つめ", "三つめ"] {
        let (is_error, out) = tool(
            &mcp,
            "project-p",
            "post_to_gateway",
            serde_json::json!({ "kind": "report", "text": text }),
        )
        .await;
        assert!(!is_error, "{out}");
    }
    // 位置を指定した読み直しでは、読んだ位置を進めない。
    let (_, tail) = gateway_tool(
        &app,
        &duet,
        "read_mailbox",
        serde_json::json!({ "after": 2 }),
    )
    .await;
    assert_eq!(tail["items"][0]["text"], "三つめ");
    let (_, unread) = gateway_tool(
        &app,
        &duet,
        "read_mailbox",
        serde_json::json!({ "limit": 1 }),
    )
    .await;
    assert_eq!(unread["items"][0]["text"], "一つめ");
    assert_eq!(unread["has_more"], true);
    assert_eq!(unread["missed"], false);
    let (_, rest) = gateway_tool(&app, &duet, "read_mailbox", serde_json::json!({})).await;
    let texts: Vec<_> = rest["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["二つめ", "三つめ"]);
}

#[tokio::test]
async fn a_broken_gateway_file_does_not_stop_the_deck() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gateway.json"), "{ 壊れた").unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs"));
    assert!(access.is_ok(), "読めない窓口のファイルで起動を止めない");
    assert!(dir.path().join("gateway.json.bad").exists());
}
