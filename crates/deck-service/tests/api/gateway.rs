//! Deck の MCP 窓口（`/mcp-cloud` の窓口のトークン）。

use crate::common::*;

pub(crate) async fn gateway_request(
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

pub(crate) async fn gateway_tool(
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

pub(crate) fn enable_cloud(h: &Harness) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    dir
}

pub(crate) async fn agent_token(h: &Harness, agent: &str) -> String {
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
            "read_attention",
            "answer_attention",
            "read_idea_judgments",
            "list_sessions",
            "read_events",
            "read_mailbox"
        ]
    );
    let (is_error, _) = gateway_tool(&app, &muse, "report_progress", serde_json::json!({})).await;
    assert!(is_error, "Track の道具は使えない");
    let (is_error, _) =
        gateway_tool(&app, &muse, "bot_control_status", serde_json::json!({})).await;
    assert!(
        is_error,
        "bot の状態読取は手元の窓口だけの道具（Gateway では一覧にも呼出しにも出ない）"
    );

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

pub(crate) async fn bind_work(h: &Harness, session: &SessionId, issue: u32, k: &str) {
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
    h.service.start_drain(600, false).unwrap();
    let before = h.sent().len();
    let (is_error, held) =
        gateway_tool(&app, &muse, "send_to_session", send(&adopted, "あとで")).await;
    assert!(!is_error && held.to_string().contains("queued"), "{held}");
    assert_eq!(h.sent().len(), before);
    assert_eq!(h.session_queue(&adopted).await.len(), 1);
    h.service.stop_drain().unwrap();
    // Codex の会話では、いつも順番待ちに入る（#90）。
    h.emit(vec![crate::codex_messages::as_codex(
        &adopted,
        SessionState::Idle,
    )]);
    let (is_error, held) =
        gateway_tool(&app, &muse, "send_to_session", send(&adopted, "Codex へ")).await;
    assert!(
        !is_error && held.to_string().contains("手が空いていればすぐ"),
        "{held}"
    );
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
        reason: None,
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
        reason: None,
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
        reason: None,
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
            reason: None,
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
pub(crate) struct AlwaysReady;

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

/// 窓口の `list_sessions` を呼び、セッションの ID の一覧を返す。
async fn listed(app: &Router, token: &str, arguments: serde_json::Value) -> Vec<String> {
    let (is_error, list) = gateway_tool(app, token, "list_sessions", arguments).await;
    assert!(!is_error, "{list}");
    list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["session"].as_str().unwrap().to_owned())
        .collect()
}

/// 窓口の `read_events` を呼ぶ。
async fn events(app: &Router, token: &str, arguments: serde_json::Value) -> serde_json::Value {
    let (is_error, page) = gateway_tool(app, token, "read_events", arguments).await;
    assert!(!is_error, "{page}");
    page
}

fn event_ids(page: &serde_json::Value) -> Vec<String> {
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["eventId"].as_str().unwrap().to_owned())
        .collect()
}

/// Deck が持つセッションの状態を変える（deck-agent からの出来事として）。
async fn set_owned_state(h: &Harness, id: &SessionId, state: SessionState) {
    let mut session = h
        .state()
        .await
        .sessions
        .into_iter()
        .find(|s| &s.id == id)
        .unwrap();
    session.state = state;
    h.emit(vec![DeckEvent::SessionUpdated(session)]);
}

/// 端末と Claude のアカウントをまたいだ一覧と、1本のカーソルで読む出来事（#646）。研究室の
/// アカウント（lab）の企画の会話と便りの本文は、窓口に出さない。
#[tokio::test]
async fn agents_follow_sessions_across_hosts_and_accounts() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let duet = agent_token(&h, "duet").await;
    let text =
        r#"{"accounts": {"lab": {"config_dir": "~/.claude-lab"}}, "projects": {"p": "lab"}}"#;
    let accounts = deck_service::ClaudeAccounts::read(text, &["server"], &["p", "q"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, std::sync::Arc::new(AlwaysReady))
        .unwrap();
    // lab：企画 p の作業セッション（サービスの PC）。既定のログイン：手で開いた2台のセッション。
    let lab = h.start(SessionRole::Work, "w1").await.session.id;
    let mut on_mac = session("ext-mac", SessionState::WaitingInput);
    on_mac.host = HostId("macbook".into());
    on_mac.name = Some("mac の題".into());
    let on_server = session("ext-server", SessionState::Idle);
    let ended = session("ext-done", SessionState::Done);
    h.observe_external(vec![on_mac.clone(), on_server.clone(), ended.clone()]);

    // 一覧：アカウントと端末が混ざらない。終わったものは頼んだときだけ。
    let mut all = listed(&app, &duet, serde_json::json!({})).await;
    all.sort();
    let mut expected = vec![lab.0.clone(), "ext-mac".into(), "ext-server".into()];
    expected.sort();
    assert_eq!(all, expected);
    assert_eq!(
        listed(&app, &duet, serde_json::json!({ "host": "macbook" })).await,
        ["ext-mac"]
    );
    assert_eq!(
        listed(&app, &duet, serde_json::json!({ "account": "lab" })).await,
        [lab.0.as_str()]
    );
    let mut plain = listed(&app, &duet, serde_json::json!({ "default_login": true })).await;
    plain.sort();
    assert_eq!(plain, ["ext-mac", "ext-server"]);
    assert_eq!(
        listed(&app, &duet, serde_json::json!({ "include_finished": true }))
            .await
            .len(),
        4
    );
    let (_, list) = gateway_tool(&app, &duet, "list_sessions", serde_json::json!({})).await;
    let row = |id: &str| {
        list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["session"] == id)
            .unwrap()
            .clone()
    };
    let lab_row = row(&lab.0);
    assert_eq!(lab_row["account"], "lab");
    assert_eq!(lab_row["projects"], serde_json::json!(["p"]));
    assert_eq!(lab_row["content_withheld"], true);
    assert_eq!(lab_row["name"], serde_json::Value::Null);
    let mac_row = row("ext-mac");
    assert_eq!(mac_row["account"], serde_json::Value::Null);
    assert_eq!(mac_row["host"], "macbook");
    assert_eq!(mac_row["waiting_question"], true);
    assert_eq!(mac_row["name"], "mac の題");
    // 会話の中身は、どのセッションでも返さない。
    assert!(!list.to_string().contains("last_message_preview"), "{list}");
    // 研究室の企画の会話は read_session でも読めない。
    let (is_error, refused) = gateway_tool(
        &app,
        &duet,
        "read_session",
        serde_json::json!({ "session": lab.0 }),
    )
    .await;
    assert!(is_error && refused.to_string().contains("lab"), "{refused}");

    // 出来事：null で今の位置だけ。
    let first = events(&app, &duet, serde_json::json!({ "cursor": null })).await;
    assert_eq!(event_ids(&first), Vec::<String>::new());
    assert_eq!(first["truncated"], false);
    let start = first["cursor"].clone();

    // 状態の変化2つと、企画 p の bot の便り1つ。
    set_owned_state(&h, &lab, SessionState::WaitingPermission).await;
    h.advance(10);
    let mut failed = on_mac.clone();
    failed.state = SessionState::Failed;
    h.observe_external(vec![failed, on_server.clone(), ended.clone()]);
    h.advance(10);
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let mcp = mcp_router(h.service.clone());
    let (is_error, posted) = tool(
        &mcp,
        "project-p",
        "post_to_gateway",
        serde_json::json!({ "kind": "report", "text": "研究室の資料の話" }),
    )
    .await;
    assert!(!is_error, "{posted}");
    // 同じ状態の書き直しは出来事にしない。
    set_owned_state(&h, &lab, SessionState::WaitingPermission).await;

    // 2件ずつ読んでも、取りこぼしも二重取りもない。
    let page = events(
        &app,
        &duet,
        serde_json::json!({ "cursor": start, "maxEvents": 2 }),
    )
    .await;
    assert_eq!(page["hasMore"], true);
    let mut seen = event_ids(&page);
    let rest = events(&app, &duet, serde_json::json!({ "cursor": page["cursor"] })).await;
    assert_eq!(rest["hasMore"], false);
    seen.extend(event_ids(&rest));
    let names: Vec<String> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .chain(rest["events"].as_array().unwrap())
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "session.waiting_permission",
            "session.failed",
            "mail.report"
        ]
    );
    let mut unique = seen.clone();
    unique.dedup();
    assert_eq!(unique.len(), 3, "{seen:?}");
    let empty = events(&app, &duet, serde_json::json!({ "cursor": rest["cursor"] })).await;
    assert_eq!(event_ids(&empty), Vec::<String>::new());
    // 最初から読み直しても同じ3件。
    let again = events(&app, &duet, serde_json::json!({ "cursor": start })).await;
    assert_eq!(event_ids(&again), seen);

    // 研究室のものは、アカウントだけで中身を出さない。既定のログインのものは端末も分かる。
    let all_events: Vec<serde_json::Value> = again["events"].as_array().unwrap().clone();
    assert_eq!(all_events[0]["data"]["session"], lab.0.as_str());
    assert_eq!(all_events[0]["data"]["account"], "lab");
    assert_eq!(all_events[0]["data"]["content_withheld"], true);
    assert_eq!(all_events[1]["data"]["host"], "macbook");
    assert_eq!(all_events[1]["data"]["previous"], "waiting_input");
    assert_eq!(all_events[1]["data"]["content_withheld"], false);
    assert_eq!(all_events[2]["data"]["content_withheld"], true);
    assert_eq!(all_events[2]["data"]["text"], serde_json::Value::Null);
    assert!(!again.to_string().contains("研究室の資料"), "{again}");

    // cursor を省くと、この送り手が省いて読んだ続きから（初めは今から）。
    let saved = events(&app, &duet, serde_json::json!({})).await;
    assert_eq!(event_ids(&saved), Vec::<String>::new());
    set_owned_state(&h, &lab, SessionState::Done).await;
    let next = events(&app, &duet, serde_json::json!({})).await;
    let done: Vec<&str> = next["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(done, ["session.done"]);
    assert_eq!(
        event_ids(&events(&app, &duet, serde_json::json!({})).await),
        Vec::<String>::new()
    );

    // 控えより前の位置は、続きを返して取りこぼしを知らせる。違う形の cursor は断る。
    let old = events(&app, &duet, serde_json::json!({ "cursor": "v1-0-0" })).await;
    assert_eq!(old["truncated"], true);
    let (is_error, _) = gateway_tool(
        &app,
        &duet,
        "read_events",
        serde_json::json!({ "cursor": "abc" }),
    )
    .await;
    assert!(is_error);
}

/// claude-accounts.json がない Deck でも、一覧と出来事は今までどおりの既定のログインで返る。
#[tokio::test]
async fn sessions_and_events_work_without_accounts() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let duet = agent_token(&h, "duet").await;
    let work = h.start(SessionRole::Work, "w1").await.session.id;
    let (_, list) = gateway_tool(&app, &duet, "list_sessions", serde_json::json!({})).await;
    assert_eq!(list["sessions"][0]["session"], work.0.as_str());
    assert_eq!(list["sessions"][0]["account"], serde_json::Value::Null);
    assert_eq!(list["sessions"][0]["content_withheld"], false);
    let start = events(&app, &duet, serde_json::json!({ "cursor": null })).await;
    set_owned_state(&h, &work, SessionState::WaitingInput).await;
    let page = events(
        &app,
        &duet,
        serde_json::json!({ "cursor": start["cursor"] }),
    )
    .await;
    assert_eq!(page["events"][0]["name"], "session.waiting_input");
    assert_eq!(page["events"][0]["data"]["content_withheld"], false);
}

/// 窓口から読んでよい企画の設定を、利用者の API で変える。
async fn set_reads(h: &Harness, project: &str, readable: bool) -> serde_json::Value {
    read(
        h.put(
            &format!("/v2/cloud/project-reads/{project}"),
            &serde_json::json!({ "readable": readable }),
        )
        .await,
    )
    .await
}

/// 研究室のアカウント（lab）の企画は、既定では窓口に中身を出さず、利用者が企画ごとに「窓口から読んで
/// よい」にしたときだけ read_session・read_mailbox・read_events・list_sessions が中身を返す（#646）。
/// 窓口の道具からは変えられず、戻すと再び伏せる。既定のアカウントの企画は今までどおり。
#[tokio::test]
async fn lab_projects_open_to_the_gateway_only_when_the_user_says_so() {
    let h = harness();
    let mut other = project();
    other.id = ProjectId("q".into());
    other.name = "Q".into();
    h.emit(vec![DeckEvent::ProjectUpdated(other)]);
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let duet = agent_token(&h, "duet").await;
    let work = h.start(SessionRole::Work, "w1").await.session.id;
    bind_work(&h, &work, 1, "b1").await;
    let text =
        r#"{"accounts": {"lab": {"config_dir": "~/.claude-lab"}}, "projects": {"p": "lab"}}"#;
    let accounts = deck_service::ClaudeAccounts::read(text, &["server"], &["p", "q"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, std::sync::Arc::new(AlwaysReady))
        .unwrap();
    // 企画 p（lab）と企画 q（既定のアカウント）の bot が、それぞれ便りを残す。
    let dot_mcp = mcp_router(h.service.clone());
    for project in ["p", "q"] {
        let create = CreateCoordinatorRequest {
            project: ProjectId(project.into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        let (is_error, posted) = tool(
            &dot_mcp,
            &format!("project-{project}"),
            "post_to_gateway",
            serde_json::json!({ "kind": "report", "text": format!("{project} の報告の本文") }),
        )
        .await;
        assert!(!is_error, "{posted}");
    }
    let start = events(&app, &duet, serde_json::json!({ "cursor": "v1-0-0" })).await;

    // 既定：p の中身は出さない。何の企画から何の種類の便りかは残す。q は今までどおり。
    let read_session = serde_json::json!({ "session": work.0 });
    let (refused, _) = gateway_tool(&app, &duet, "read_session", read_session.clone()).await;
    assert!(refused);
    let (_, mailbox) = gateway_tool(
        &app,
        &duet,
        "read_mailbox",
        serde_json::json!({ "after": 0 }),
    )
    .await;
    let mail = mailbox["items"].as_array().unwrap().clone();
    assert_eq!(mail.len(), 2, "{mailbox}");
    assert_eq!(mail[0]["projects"], serde_json::json!(["p"]));
    assert_eq!(mail[0]["kind"], "report");
    assert_eq!(mail[0]["content_withheld"], true);
    assert_eq!(mail[0]["text"], serde_json::Value::Null);
    assert_eq!(mail[1]["content_withheld"], false);
    assert_eq!(mail[1]["text"], "q の報告の本文");
    assert!(!mailbox.to_string().contains("p の報告の本文"), "{mailbox}");
    assert!(!start.to_string().contains("p の報告の本文"), "{start}");
    let (_, list) = gateway_tool(&app, &duet, "list_sessions", serde_json::json!({})).await;
    assert_eq!(list["sessions"][0]["content_withheld"], true);
    let listed_reads: serde_json::Value = read(h.get("/v2/cloud/project-reads").await).await;
    assert_eq!(listed_reads["projects"][0]["project"], "p");
    assert_eq!(listed_reads["projects"][0]["account"], "lab");
    assert_eq!(listed_reads["projects"][0]["readable"], false);
    assert_eq!(listed_reads["projects"][0]["withheld"], true);

    // 窓口の道具にも bot の道具にも、この設定を変えるものはない。窓口の口には設定の API もない。
    let tools: serde_json::Value =
        read(gateway_request(&app, &duet, "tools/list", serde_json::json!({})).await).await;
    let names = tools["result"]["tools"].to_string();
    assert!(
        !names.contains("reads") && !names.contains("readable"),
        "{names}"
    );
    let dot_tools = mcp(&dot_mcp, "project-p", "tools/list", serde_json::json!({})).await;
    let dot_names = dot_tools["result"]["tools"].to_string();
    assert!(dot_tools["result"]["tools"].is_array(), "{dot_tools}");
    assert!(!dot_names.contains("reads") && !dot_names.contains("readable"));
    let request = Request::put("/v2/cloud/project-reads/p")
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {duet}"))
        .body(Body::from(r#"{"readable": true}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let still: serde_json::Value = read(h.get("/v2/cloud/project-reads").await).await;
    assert_eq!(still["projects"][0]["readable"], false);

    // 利用者が p を読んでよいにすると、どの道具でも中身が出る。
    let opened = set_reads(&h, "p", true).await;
    assert_eq!(opened["changed"], true);
    assert_eq!(opened["projects"][0]["readable"], true);
    assert_eq!(opened["projects"][0]["changed_by"], "api");
    assert_eq!(opened["history"][0]["project"], "p");
    assert_eq!(opened["history"][0]["readable"], true);
    let (is_error, page) = gateway_tool(&app, &duet, "read_session", read_session.clone()).await;
    assert!(!is_error, "{page}");
    let (_, mailbox) = gateway_tool(
        &app,
        &duet,
        "read_mailbox",
        serde_json::json!({ "after": 0 }),
    )
    .await;
    assert_eq!(mailbox["items"][0]["text"], "p の報告の本文");
    assert_eq!(mailbox["items"][0]["content_withheld"], false);
    let again = events(&app, &duet, serde_json::json!({ "cursor": "v1-0-0" })).await;
    assert!(again.to_string().contains("p の報告の本文"), "{again}");
    let (_, list) = gateway_tool(&app, &duet, "list_sessions", serde_json::json!({})).await;
    assert_eq!(list["sessions"][0]["content_withheld"], false);
    // 同じ値をもう一度送っても、記録は足さない。
    assert_eq!(set_reads(&h, "p", true).await["changed"], false);

    // 戻すと再び伏せる。変更の記録は新しい順に2件。
    let closed = set_reads(&h, "p", false).await;
    assert_eq!(closed["projects"][0]["withheld"], true);
    assert_eq!(closed["history"].as_array().unwrap().len(), 2);
    assert_eq!(closed["history"][0]["readable"], false);
    let (refused, _) = gateway_tool(&app, &duet, "read_session", read_session).await;
    assert!(refused);
    let (_, mailbox) = gateway_tool(
        &app,
        &duet,
        "read_mailbox",
        serde_json::json!({ "after": 0 }),
    )
    .await;
    assert_eq!(mailbox["items"][0]["text"], serde_json::Value::Null);
    assert_eq!(mailbox["items"][1]["text"], "q の報告の本文");

    // 知らない企画と、形の違う本文は断る。
    assert!(
        !h.put(
            "/v2/cloud/project-reads/nope",
            &serde_json::json!({ "readable": true }),
        )
        .await
        .status()
        .is_success()
    );
    assert!(
        !h.put(
            "/v2/cloud/project-reads/p",
            &serde_json::json!({ "open": true })
        )
        .await
        .status()
        .is_success()
    );
    assert!(
        !h.put(
            "/v2/cloud/project-reads/p",
            &serde_json::json!({ "readable": true, "by": "bot" }),
        )
        .await
        .status()
        .is_success()
    );
}
