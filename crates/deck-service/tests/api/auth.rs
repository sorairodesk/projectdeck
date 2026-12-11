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
