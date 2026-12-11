//! API のトークン認証（`api_token_file`）。

use deck_service::ApiToken;

use crate::common::*;

fn token() -> String {
    "0123456789abcdef".repeat(4)
}

fn guarded() -> Harness {
    let h = harness();
    h.service
        .enable_api_token(ApiToken::new(&token()).unwrap())
        .unwrap();
    h
}

fn idea_request(k: &str) -> CreateIdeaRequest {
    CreateIdeaRequest {
        text: "メモ".into(),
        project: None,
        repo: None,
        idempotency_key: key(k),
    }
}

fn post_idea(k: &str, credential: Option<(header::HeaderName, String)>) -> Request<Body> {
    let mut request = Request::post("/v2/ideas").header(header::CONTENT_TYPE, "application/json");
    if let Some((name, value)) = credential {
        request = request.header(name, value);
    }
    request
        .body(Body::from(serde_json::to_vec(&idea_request(k)).unwrap()))
        .unwrap()
}

async fn assert_unauthorized(response: Response) {
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
    let error: ApiError = read_any(response).await;
    assert_eq!(error.kind, ApiErrorKind::Forbidden);
}

async fn read_any<T: serde::de::DeserializeOwned>(response: Response) -> T {
    serde_json::from_slice(&bytes(response).await).unwrap()
}

#[tokio::test]
async fn without_a_token_setting_nothing_changes() {
    let h = harness();
    assert_eq!(h.create_idea("メモ", "a").await.status(), StatusCode::OK);
    assert_eq!(h.get("/v2/state").await.status(), StatusCode::OK);
    // ログインは使えない。
    let login = h
        .post(
            deck_api::AUTH_SESSION_PATH,
            &serde_json::json!({ "token": token() }),
        )
        .await;
    error(login, ApiErrorKind::NotFound).await;
}

#[tokio::test]
async fn writes_and_reads_without_a_token_are_refused() {
    let h = guarded();
    assert_unauthorized(h.raw(post_idea("a", None)).await).await;
    assert_unauthorized(h.get("/v2/state").await).await;
    assert_unauthorized(h.get("/v2/host-status").await).await;
    // 知らないパスも断る側に倒す。
    assert_unauthorized(h.get("/v2/no-such-route").await).await;
    let wrong = Some((header::AUTHORIZATION, format!("Bearer {}", "f".repeat(64))));
    assert_unauthorized(h.raw(post_idea("b", wrong)).await).await;
    let other_cookie = Some((header::COOKIE, format!("other={}", token())));
    assert_unauthorized(h.raw(post_idea("c", other_cookie)).await).await;
    assert!(h.service.ideas().unwrap().ideas.is_empty());
    // 別のオリジンに書き込みを許す一覧（企画の mod）も、トークンなしでは書き換えられない。
    let mods = Request::post("/v2/projects/p/mods")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"enabled":true,"config":{}}"#))
        .unwrap();
    assert_unauthorized(h.raw(mods).await).await;
}

#[tokio::test]
async fn bearer_and_cookie_are_accepted() {
    let h = guarded();
    let bearer = Some((header::AUTHORIZATION, format!("Bearer {}", token())));
    assert_eq!(h.raw(post_idea("a", bearer)).await.status(), StatusCode::OK);
    let cookie = Some((header::COOKIE, format!("deck_token={}", token())));
    assert_eq!(h.raw(post_idea("b", cookie)).await.status(), StatusCode::OK);
    let state = Request::get("/v2/state")
        .header(header::AUTHORIZATION, format!("Bearer {}", token()))
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(state).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn login_sets_a_strict_http_only_cookie() {
    let h = guarded();
    let wrong = h
        .post(
            deck_api::AUTH_SESSION_PATH,
            &serde_json::json!({ "token": "x".repeat(64) }),
        )
        .await;
    assert_unauthorized(wrong).await;
    let ok = h
        .post(
            deck_api::AUTH_SESSION_PATH,
            &serde_json::json!({ "token": token() }),
        )
        .await;
    assert_eq!(ok.status(), StatusCode::NO_CONTENT);
    let cookie = ok.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        cookie.starts_with(&format!("deck_token={};", token())),
        "{cookie}"
    );
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));
    assert!(!cookie.contains("Secure"), "HTTP のページでは付けない");

    // JSON でない本文は受けない。
    let form = Request::post(deck_api::AUTH_SESSION_PATH)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("token={}", token())))
        .unwrap();
    assert_eq!(
        h.raw(form).await.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    let logout = Request::delete(deck_api::AUTH_SESSION_PATH)
        .body(Body::empty())
        .unwrap();
    let logout = h.raw(logout).await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert!(
        logout.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
}

#[tokio::test]
async fn login_from_another_site_is_refused() {
    let h = guarded();
    let request = Request::post(deck_api::AUTH_SESSION_PATH)
        .header(header::HOST, "127.0.0.1:18765")
        .header(header::ORIGIN, "http://evil.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::to_vec(&serde_json::json!({ "token": token() })).unwrap(),
        ))
        .unwrap();
    let response = h.raw(request).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
}

#[tokio::test]
async fn the_login_page_opens_without_a_token() {
    let h = guarded();
    let page = h.get(deck_api::LOGIN_PATH).await;
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(csp.contains("connect-src 'self'"), "{csp}");
    let html = String::from_utf8(bytes(page).await).unwrap();
    assert!(html.contains(deck_api::AUTH_SESSION_PATH));
}

#[test]
fn the_token_is_set_once() {
    let h = guarded();
    assert!(
        h.service
            .enable_api_token(ApiToken::new(&token()).unwrap())
            .is_err()
    );
}

// ---- Tailscale Serve の利用者の見出し（#148） ----

/// 見出しで通す利用者。
const ALICE: &str = "alice@example.com";

/// `serve_direct` は Serve が deck-service へ直接つなぐ形。`false` は deck-entry の後ろ（本番）。
fn with_tailscale(guard: bool, serve_direct: bool) -> Harness {
    let h = if guard { guarded() } else { harness() };
    h.service
        .enable_tailscale_identity(deck_service::TailscaleIdentity::new(
            &[ALICE.into()],
            serve_direct,
        ))
        .unwrap();
    h
}

/// 要求の相手。`Direct` は PROXY の行のない接続の TCP の相手、`Relayed` は TCP の相手と、行が伝えた相手。
#[derive(Clone, Copy)]
enum Peer {
    Unknown,
    Direct(&'static str),
    Relayed(&'static str, &'static str),
}

fn attach(request: &mut Request<Body>, peer: Peer) {
    let client = match peer {
        Peer::Unknown => return,
        Peer::Direct(peer) => deck_service::ClientAddr::new(peer.parse().unwrap()),
        Peer::Relayed(peer, source) => {
            deck_service::ClientAddr::relayed(peer.parse().unwrap(), source.parse().unwrap())
        }
    };
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(client));
}

/// `peer` から来た、`login` の見出しを付けた要求。
fn from_tailscale(path: &str, login: &str, peer: Peer) -> Request<Body> {
    let mut request = Request::get(path)
        .header("Tailscale-User-Login", login)
        .header("Tailscale-User-Name", "Alice")
        .body(Body::empty())
        .unwrap();
    attach(&mut request, peer);
    request
}

/// Serve → 入口の loopback の待ち受け → deck-service。
const VIA_ENTRY: Peer = Peer::Relayed("127.0.0.1:40000", "127.0.0.1:50000");

#[tokio::test]
async fn tailscale_login_via_the_entry_is_let_in() {
    let h = with_tailscale(true, false);
    for peer in [
        VIA_ENTRY,
        Peer::Relayed("[::1]:40000", "[::1]:50000"),
        Peer::Relayed("127.0.0.1:40000", "[::ffff:127.0.0.1]:50000"),
    ] {
        let response = h.raw(from_tailscale("/v2/state", ALICE, peer)).await;
        assert_eq!(response.status(), StatusCode::OK);
        // トークンのある要求と同じに、版番号も付ける。
        assert!(response.headers().contains_key("x-deck-rev"));
    }
    // 書き込みも通る。
    let mut post = post_idea("ts", None);
    post.headers_mut()
        .insert("tailscale-user-login", ALICE.parse().unwrap());
    attach(&mut post, VIA_ENTRY);
    assert_eq!(h.raw(post).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn behind_the_entry_the_header_fails_closed() {
    let h = with_tailscale(true, false);
    for peer in [
        // 入口が行を送らない（古い入口、印のない版、ほかの TCP の中継）。tailnet の相手かもしれない。
        Peer::Direct("127.0.0.1:40000"),
        Peer::Direct("[::1]:40000"),
        // 入口が loopback の外の待ち受け（tailnet）で受けた相手。
        Peer::Relayed("127.0.0.1:40000", "100.64.1.2:50000"),
        // loopback を名乗る行でも、loopback の外から届いたもの。
        Peer::Relayed("100.64.1.2:40000", "127.0.0.1:50000"),
        // tailnet や LAN から直接。
        Peer::Direct("100.64.1.2:50000"),
        Peer::Unknown,
    ] {
        let response = h.raw(from_tailscale("/v2/state", ALICE, peer)).await;
        assert_unauthorized(response).await;
    }
}

#[tokio::test]
async fn serve_direct_trusts_only_loopback_peers() {
    let h = with_tailscale(true, true);
    for peer in [Peer::Direct("127.0.0.1:50000"), Peer::Direct("[::1]:50000")] {
        let response = h.raw(from_tailscale("/v2/state", ALICE, peer)).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    for peer in [
        Peer::Direct("100.64.1.2:50000"),
        Peer::Direct("192.168.1.2:50000"),
        Peer::Relayed("127.0.0.1:40000", "100.64.1.2:50000"),
        Peer::Unknown,
    ] {
        let response = h.raw(from_tailscale("/v2/state", ALICE, peer)).await;
        assert_unauthorized(response).await;
    }
}

#[tokio::test]
async fn the_header_is_not_a_credential_for_other_sites() {
    let h = with_tailscale(true, false);
    // 同じオリジンのページと、利用者自身が開いたものは通す。
    for (name, value) in [
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-site", "none"),
        ("origin", "https://127.0.0.1:18765"),
    ] {
        let mut request = from_tailscale("/v2/state", ALICE, VIA_ENTRY);
        request
            .headers_mut()
            .insert(header::HOST, "127.0.0.1:18765".parse().unwrap());
        request.headers_mut().insert(name, value.parse().unwrap());
        assert_eq!(
            h.raw(request).await.status(),
            StatusCode::OK,
            "{name}: {value}"
        );
    }
    // 別のサイトのページがブラウザに送らせた要求は、見出しでは通さない。
    for (name, value) in [
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-site"),
        ("origin", "https://evil.example"),
        ("origin", "null"),
    ] {
        let mut request = from_tailscale("/v2/state", ALICE, VIA_ENTRY);
        request
            .headers_mut()
            .insert(header::HOST, "127.0.0.1:18765".parse().unwrap());
        request.headers_mut().insert(name, value.parse().unwrap());
        assert_unauthorized(h.raw(request).await).await;
    }
    // 書き込みも同じ（Origin の検査より先に、認証で断る）。
    let mut post = post_idea("x", None);
    post.headers_mut()
        .insert("tailscale-user-login", ALICE.parse().unwrap());
    post.headers_mut()
        .insert("sec-fetch-site", "cross-site".parse().unwrap());
    attach(&mut post, VIA_ENTRY);
    assert_unauthorized(h.raw(post).await).await;
}

#[tokio::test]
async fn unknown_tailscale_login_falls_back_to_the_token() {
    let h = with_tailscale(true, false);
    assert_unauthorized(
        h.raw(from_tailscale("/v2/state", "bob@example.com", VIA_ENTRY))
            .await,
    )
    .await;
    // 一覧にない利用者でも、トークンがあれば今までどおり通る（CLI・MCP の経路）。
    let mut request = from_tailscale("/v2/state", "bob@example.com", VIA_ENTRY);
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {}", token()).parse().unwrap(),
    );
    assert_eq!(h.raw(request).await.status(), StatusCode::OK);
    // 見出しのない要求も同じ。
    let bearer = Some((header::AUTHORIZATION, format!("Bearer {}", token())));
    assert_eq!(h.raw(post_idea("b", bearer)).await.status(), StatusCode::OK);
    assert_unauthorized(h.get("/v2/state").await).await;
}

#[tokio::test]
async fn tailscale_header_is_ignored_unless_configured() {
    let h = guarded();
    let response = h.raw(from_tailscale("/v2/state", ALICE, VIA_ENTRY)).await;
    assert_unauthorized(response).await;
    // トークンを設定していなければ、今までどおり認証はない。
    let open = with_tailscale(false, false);
    let response = open
        .raw(from_tailscale(
            "/v2/state",
            "bob@example.com",
            Peer::Direct("100.64.1.2:1"),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}
