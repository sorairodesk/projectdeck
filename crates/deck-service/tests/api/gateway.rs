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
            "adopt_track",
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
    // 利用者が採用した（Todo に上げた）Track の Issue（#1）の作業セッションと、Idea の Track の Issue
    // （#2）の作業セッション。拾う条件は Track の列で、GitHub のラベルは見ない（#1 にはなく、#2 にはある）。
    h.works.lock().unwrap().works[0].tags.clear();
    h.works
        .lock()
        .unwrap()
        .works
        .push(work_summary(2, Column::Todo));
    let adopted = h.start(SessionRole::Work, "w1").await.session.id;
    bind_work(&h, &adopted, 1, "b1").await;
    let plain = h.start(SessionRole::Work, "w2").await.session.id;
    bind_work(&h, &plain, 2, "b2").await;
    h.service.poll_works().unwrap();
    let track = card_of(&h.state().await, 1).track.id.0;
    adopt(&h, &track, "adopt").await;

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

/// 利用者がチャットで指示した Track を、窓口から Idea から Todo に上げる。ほかの列への動きはない。
#[tokio::test]
async fn an_agent_adopts_an_idea_only_with_the_approval_written_down() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let duet = agent_token(&h, "duet").await;
    let track = card_of(&h.state().await, 1).track;
    assert_eq!(track.column, Column::Idea);
    let adopt_args =
        |track: &str, approval: &str| serde_json::json!({ "track": track, "approval": approval });

    // 承認の1行がなければ断り、何も動かさない。
    let (is_error, text) =
        gateway_tool(&app, &duet, "adopt_track", adopt_args(&track.id.0, "  \n ")).await;
    assert!(is_error && text.to_string().contains("approval"), "{text}");
    let (is_error, _) = gateway_tool(
        &app,
        &duet,
        "adopt_track",
        adopt_args(&track.id.0, &"あ".repeat(201)),
    )
    .await;
    assert!(is_error, "長すぎる承認は断る");
    let (is_error, _) = gateway_tool(
        &app,
        &duet,
        "adopt_track",
        serde_json::json!({ "track": track.id.0, "approval": "a", "column": "done" }),
    )
    .await;
    assert!(is_error, "列は選べない");
    let (is_error, _) = gateway_tool(
        &app,
        &duet,
        "adopt_track",
        adopt_args(&track.id.0, "\u{200b}\u{202e} \u{feff}"),
    )
    .await;
    assert!(is_error, "見えない文字だけの承認は断る");
    // Track のトークンには採用の道具はない。
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let track_token = made["token"].as_str().unwrap().to_owned();
    let (is_error, _) = gateway_tool(
        &app,
        &track_token,
        "adopt_track",
        adopt_args(&track.id.0, "Duet のチャット"),
    )
    .await;
    assert!(is_error, "Track のトークンでは上げられない");
    assert_eq!(card_of(&h.state().await, 1).track.column, Column::Idea);
    assert!(h.github.state().comments.is_empty());

    let (is_error, adopted) = gateway_tool(
        &app,
        &duet,
        "adopt_track",
        adopt_args(
            &track.id.0,
            "Duet のチャット\n 2026-12-14 11:38 JST、@someone の指示 <!-- #2 [x](u) -->",
        ),
    )
    .await;
    assert!(!is_error, "{adopted}");
    assert_eq!(adopted["status"], "adopted");
    assert_eq!(adopted["thread"], "written");
    assert_eq!(card_of(&h.state().await, 1).track.column, Column::Todo);
    // 採用の記録に、窓口の名前と承認の1行が残る（#319）。取り込んだ Track なので作った人は取り込み。
    let made: TrackProvenance = read(
        h.get(&format!("{TRACK_PROVENANCE_PATH}?track={}", track.id.0))
            .await,
    )
    .await;
    assert_eq!(made.created_by, TrackActor::Imported);
    assert_eq!(
        made.adoptions,
        [TrackAdoption {
            at: made.adoptions[0].at,
            by: TrackActor::Gateway("duet".into()),
            approval: Some(
                "Duet のチャット 2026-12-14 11:38 JST、@someone の指示 <!-- #2 [x](u) -->".into()
            ),
        }]
    );

    // Track のスレッドに、送り手と承認の1行が残る。
    let threads: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    let thread = threads
        .threads
        .iter()
        .find(|t| t.anchor.channel == ChannelRef::Track(track.id.clone()))
        .expect("Track のスレッドができる");
    let page: ThreadPage = read(h.get(&format!("/v2/threads/{}", thread.id.0)).await).await;
    let [post] = page.posts.as_slice() else {
        panic!("記録は1件: {:?}", page.posts);
    };
    assert_eq!(
        post.body,
        "窓口（duet）が、利用者の承認を受けて列を「Idea」から「Todo」に上げた。承認：Duet のチャット 2026-12-14 11:38 JST、@someone の指示 <!-- #2 [x](u) -->"
    );

    // つないだ Issue にも同じことを書く。公開の Issue で人を呼ばない。
    let comments = h.github.state().comments.clone();
    let [(path, body)] = comments.as_slice() else {
        panic!("コメントは1件: {comments:?}");
    };
    assert_eq!(path, "repos/o/r/issues/1/comments");
    assert!(body.contains("Idea から Todo に上げました"), "{body}");
    assert!(body.contains("- 送り手：duet"), "{body}");
    assert!(body.contains("＠someone") && !body.contains('@'), "{body}");
    assert!(
        body.ends_with("＜！-- ＃2 ［x］（u） --＞") && !body.contains('#') && !body.contains('<'),
        "{body}"
    );

    // Idea にない Track は動かさない（2度目も、Todo より先へも）。
    let (is_error, text) = gateway_tool(
        &app,
        &duet,
        "adopt_track",
        adopt_args(&track.id.0, "もう一度"),
    )
    .await;
    assert!(is_error && text.to_string().contains("採用済み"), "{text}");
    // Done の Track も上げない（この道具は Idea からだけ）。
    let other = card_of(&h.state().await, 2).track;
    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("done-2")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{}", other.id.0), &done).await).await;
    let (is_error, text) =
        gateway_tool(&app, &duet, "adopt_track", adopt_args(&other.id.0, "a")).await;
    assert!(
        is_error && text.to_string().contains("Idea ではなく"),
        "{text}"
    );
    assert_eq!(h.github.state().comments.len(), 1);
    let (is_error, _) = gateway_tool(&app, &duet, "adopt_track", adopt_args("nope", "a")).await;
    assert!(is_error, "ない Track は断る");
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

async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.unwrap()
}

fn get_on(path: &str) -> Request<Body> {
    Request::get(path)
        .header(header::HOST, "deck-server.example.ts.net")
        .body(Body::empty())
        .unwrap()
}

/// Connect を押したブラウザ（Cookie つき）からの GET。
fn get_from(path: &str, cookie: &str) -> Request<Body> {
    Request::get(path)
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::COOKIE, format!("other=1; {cookie}"))
        .body(Body::empty())
        .unwrap()
}

fn form_post(path: &str, form: &str) -> Request<Body> {
    Request::post(path)
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.to_owned()))
        .unwrap()
}

fn location(response: &Response) -> String {
    response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned()
}

async fn text_of(response: Response) -> String {
    String::from_utf8(bytes(response).await).unwrap()
}

/// RFC 7636 の付録 B の例。
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";

async fn register_client(app: &Router) -> String {
    let body = serde_json::json!({ "client_name": "Claude", "redirect_uris": [CALLBACK] });
    let request = Request::post("/mcp-cloud/oauth/register")
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = send(app, request).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let client: serde_json::Value = read(response).await;
    client["client_id"].as_str().unwrap().to_owned()
}

/// Connect を押してから、Deck の判断待ちが開くまで。待たせるページの場所、ブラウザに渡した
/// Cookie（`名前=値`）、判断待ちを返す。
async fn start_connect(h: &Harness, app: &Router, client: &str) -> (String, String, AttentionItem) {
    let authorize = format!(
        "/mcp-cloud/oauth/authorize?response_type=code&client_id={client}&redirect_uri=https%3A%2F%2Fclaude.ai%2Fapi%2Fmcp%2Fauth_callback&code_challenge={CHALLENGE}&code_challenge_method=S256&state=xyz"
    );
    let response = send(app, get_on(&authorize)).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let waiting = location(&response);
    let set_cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        set_cookie.contains("HttpOnly")
            && set_cookie.contains("Secure")
            && set_cookie.contains("Path=/mcp-cloud/oauth"),
        "{set_cookie}"
    );
    let cookie = set_cookie.split(';').next().unwrap().to_owned();
    let item = h
        .state()
        .await
        .attention
        .into_iter()
        .rfind(|a| a.id.0.starts_with("gateway-connect:") && a.status == AttentionStatus::Open)
        .expect("判断待ちを出す");
    (waiting, cookie, item)
}

#[tokio::test]
async fn a_connector_connects_after_the_owner_allows_it_in_the_deck() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());

    // 401 は OAuth の案内の場所を添え、案内はパスの頭が /mcp-cloud の形でも読める。
    let reply = gateway_request(&app, "wrong", "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    let challenge = reply.headers()[header::WWW_AUTHENTICATE].to_str().unwrap();
    assert_eq!(
        challenge,
        "Bearer resource_metadata=\"https://deck-server.example.ts.net/mcp-cloud/.well-known/oauth-protected-resource\""
    );
    let resource: serde_json::Value = read(
        send(
            &app,
            get_on("/mcp-cloud/.well-known/oauth-protected-resource"),
        )
        .await,
    )
    .await;
    assert_eq!(
        resource["resource"],
        "https://deck-server.example.ts.net/mcp-cloud"
    );
    for path in [
        "/.well-known/oauth-authorization-server/mcp-cloud",
        "/mcp-cloud/.well-known/openid-configuration",
    ] {
        let server: serde_json::Value = read(send(&app, get_on(path)).await).await;
        assert_eq!(
            server["token_endpoint"],
            "https://deck-server.example.ts.net/mcp-cloud/oauth/token"
        );
        assert_eq!(server["code_challenge_methods_supported"][0], "S256");
    }

    // 戻り先が Claude でなければ登録しない。
    let bad = serde_json::json!({ "redirect_uris": ["https://evil.example/cb"] });
    let request = Request::post("/mcp-cloud/oauth/register")
        .header(header::HOST, "deck-server.example.ts.net")
        .body(Body::from(bad.to_string()))
        .unwrap();
    assert_eq!(send(&app, request).await.status(), StatusCode::BAD_REQUEST);

    let client = register_client(&app).await;
    let (waiting, cookie, item) = start_connect(&h, &app, &client).await;
    assert_eq!(item.options, ["Duet として許可", "Muse として許可", "断る"]);
    // 待たせるページと判断待ちに、同じ照合の番号が出る。判断待ちは番号から始まる。
    let page = text_of(send(&app, get_from(&waiting, &cookie)).await).await;
    let pairing: String = item
        .ask
        .strip_prefix("照合の番号 ")
        .unwrap()
        .chars()
        .take(6)
        .collect();
    assert!(pairing.bytes().all(|b| b.is_ascii_digit()), "{}", item.ask);
    assert!(page.contains(&pairing), "{page}");

    let choice = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
    });
    let answered = answer(&h, &item.id, choice, "allow-muse").await;
    assert!(answered.status().is_success(), "{}", answered.status());
    // 許可したあと、ブラウザが取りに来る前にほかの authorize が来ても、許可したものは消えない。
    let _ = start_connect(&h, &app, &client).await;
    // Connect を押したのと別のブラウザ（届いたリンクを開いた人）には code を渡さない。
    let stranger = send(&app, get_on(&waiting)).await;
    assert_eq!(stranger.status(), StatusCode::NOT_FOUND);
    assert!(!stranger.headers().contains_key(header::LOCATION));
    let back = send(&app, get_from(&waiting, &cookie)).await;
    assert_eq!(back.status(), StatusCode::FOUND);
    let back = location(&back);
    assert!(back.starts_with(&format!("{CALLBACK}?code=pdo_")), "{back}");
    assert!(back.ends_with("&state=xyz"));
    let code = back
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    // 戻したあとは、同じページで2回目の code を出さない。
    assert_eq!(
        send(&app, get_from(&waiting, &cookie)).await.status(),
        StatusCode::NOT_FOUND
    );

    let redirect = "https%3A%2F%2Fclaude.ai%2Fapi%2Fmcp%2Fauth_callback";
    let wrong = format!(
        "grant_type=authorization_code&client_id={client}&code={code}&redirect_uri={redirect}&code_verifier=wrong-verifier-wrong-verifier-wrong-verifier-x"
    );
    let refused = send(&app, form_post("/mcp-cloud/oauth/token", &wrong)).await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    // 間違えた code はもう使えない。もう一度つなぐ。
    let (waiting, cookie, item) = start_connect(&h, &app, &client).await;
    let choice = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
    });
    let _ = answer(&h, &item.id, choice, "allow-muse-2").await;
    let back = location(&send(&app, get_from(&waiting, &cookie)).await);
    let code = back
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let exchange = format!(
        "grant_type=authorization_code&client_id={client}&code={code}&redirect_uri={redirect}&code_verifier={VERIFIER}"
    );
    let tokens: serde_json::Value =
        read(send(&app, form_post("/mcp-cloud/oauth/token", &exchange)).await).await;
    let access = tokens["access_token"].as_str().unwrap().to_owned();
    let refresh = tokens["refresh_token"].as_str().unwrap().to_owned();
    assert!(access.starts_with("pda_"));

    // 窓口のトークンとして使え、送り手は許可で選んだ名前。
    let (is_error, sent) = gateway_tool(
        &app,
        &access,
        "send_to_dot",
        serde_json::json!({ "project": "p", "text": "こんにちは" }),
    )
    .await;
    assert!(!is_error, "{sent}");
    let (_, said) = h.sent().pop().unwrap();
    assert!(said.contains("送り手「muse」"), "{said}");

    // 更新のトークンは使うたびに換わり、前のものは使えない。
    let renew = format!("grant_type=refresh_token&client_id={client}&refresh_token={refresh}");
    let renewed: serde_json::Value =
        read(send(&app, form_post("/mcp-cloud/oauth/token", &renew)).await).await;
    assert_ne!(renewed["refresh_token"], tokens["refresh_token"]);
    let again = send(&app, form_post("/mcp-cloud/oauth/token", &renew)).await;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);

    // 設定の API に、OAuth でつないだものが出る（値は出さない）。取り消すと使えない。
    let status = text_of(h.get("/v2/cloud").await).await;
    assert!(
        status.contains("\"via\":\"oauth\"") && !status.contains(&access),
        "{status}"
    );
    let new_access = renewed["access_token"].as_str().unwrap();
    let _ = h.delete("/v2/cloud/agents/muse/token").await;
    let reply = gateway_request(&app, new_access, "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    // 窓口の形の古いトークンは invalid_token と答える（コネクタが更新を始める）。
    let challenge = reply.headers()[header::WWW_AUTHENTICATE].to_str().unwrap();
    assert!(challenge.contains("error=\"invalid_token\""), "{challenge}");
}

#[tokio::test]
async fn a_refused_or_expired_connect_returns_no_code() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let client = register_client(&app).await;

    let (waiting, cookie, item) = start_connect(&h, &app, &client).await;
    let refuse = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![2],
        edits: None,
    });
    let _ = answer(&h, &item.id, refuse, "refuse").await;
    let back = location(&send(&app, get_from(&waiting, &cookie)).await);
    assert_eq!(back, format!("{CALLBACK}?error=access_denied&state=xyz"));

    // 10分たつと、待たせるページは終わる。
    let (waiting, cookie, _) = start_connect(&h, &app, &client).await;
    h.advance(11 * 60);
    assert_eq!(
        send(&app, get_from(&waiting, &cookie)).await.status(),
        StatusCode::NOT_FOUND
    );

    // 断った・期限で閉じた判断待ちは、同時に待てる数に数えない。
    for _ in 0..3 {
        let (_, _, item) = start_connect(&h, &app, &client).await;
        let refuse = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![2],
            edits: None,
        });
        let _ = answer(&h, &item.id, refuse, &format!("refuse-{}", item.id.0)).await;
    }
    let (_, _, _) = start_connect(&h, &app, &client).await;

    // 登録のない戻り先へは戻さず、ページで断る。
    let other = format!(
        "/mcp-cloud/oauth/authorize?response_type=code&client_id={client}&redirect_uri=https%3A%2F%2Fclaude.ai%2Fother&code_challenge={CHALLENGE}&code_challenge_method=S256"
    );
    let response = send(&app, get_on(&other)).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(!response.headers().contains_key(header::LOCATION));
}

/// ログインを確かめず、いつも使えると答える（窓口の守りは確かめの結果を見ない）。
struct AlwaysReady;

impl deck_agent::LoginCheck for AlwaysReady {
    fn check(
        &self,
        _remote: Option<&RemoteHost>,
        _account: &deck_agent::ClaudeAccount,
    ) -> deck_agent::LoginState {
        deck_agent::LoginState::Ready
    }
}

/// 企画 `p` の作業セッションを1つ起こし、claude-accounts.json の企画の欄が `projects` の Deck で
/// read_session を呼ぶ。
async fn read_with_accounts(projects: &str) -> (bool, serde_json::Value) {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let muse = agent_token(&h, "muse").await;
    let work = h.start(SessionRole::Work, "w1").await.session.id;
    bind_work(&h, &work, 1, "b1").await;
    let text = format!(
        r#"{{"accounts": {{"lab": {{"config_dir": "~/.claude-lab"}}}}, "projects": {projects}}}"#
    );
    let accounts = deck_service::ClaudeAccounts::read(&text, &["server"], &["p", "q"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, std::sync::Arc::new(AlwaysReady))
        .unwrap();
    let arguments = serde_json::json!({ "session": work.0 });
    gateway_tool(&app, &muse, "read_session", arguments).await
}

/// 既定でない Claude のアカウントを使う企画のセッションは、窓口から読ませない（#646）。
#[tokio::test]
async fn read_session_refuses_projects_on_another_claude_account() {
    // ほかの企画だけがアカウントを使うなら、今までどおり読める。
    let (is_error, page) = read_with_accounts(r#"{"q": "lab"}"#).await;
    assert!(!is_error, "{page}");
    // この企画がアカウントを使うなら、理由を返して断る。
    let (is_error, refused) = read_with_accounts(r#"{"p": "lab"}"#).await;
    let text = refused.to_string();
    assert!(is_error && text.contains("アカウント lab"), "{text}");
}
