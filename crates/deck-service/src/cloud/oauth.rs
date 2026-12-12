//! 窓口の OAuth の HTTP の層。中身は `service/cloud/oauth.rs`。
//!
//! クラウドの MCP の待ち受け（トンネルの先）に足す。案内（metadata）は、トンネルがパスの頭
//! `/mcp-cloud` だけを通す形でも届くよう、`/.well-known/...` と `/mcp-cloud/.well-known/...` の両方で
//! 返す。発行者（issuer）は `<公開の URL>/mcp-cloud`。
//!
//! 公開の URL は環境変数 `DECK_CLOUD_PUBLIC_URL`（https だけ。例 `https://deck.example.ts.net`）、
//! なければ要求の `Host` に https を付けたもの。
//!
//! `authorize` は、Connect を押したブラウザに Cookie（[`BROWSER_COOKIE`]）を渡す。待たせるページは
//! その Cookie のあるブラウザにだけ code を渡す（人に届いたリンクを開いた別のブラウザには渡さない）。

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::task::spawn_blocking;

use super::{CLOUD_MCP_PATH, DENY_DELAY};
use crate::Service;
use crate::service::{OAuthError, OAuthWait};

/// 公開の URL を変える環境変数。
const PUBLIC_URL_ENV: &str = "DECK_CLOUD_PUBLIC_URL";
/// Connect を押したブラウザに渡す Cookie の名前。
const BROWSER_COOKIE: &str = "deck_connect";

/// 要求の Cookie から [`BROWSER_COOKIE`] の値を取り出す。
fn browser_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == BROWSER_COOKIE)
        .map(|(_, value)| value.to_owned())
}

/// OAuth の道の router。
pub(super) fn routes() -> Router<Arc<Service>> {
    let mut router = Router::new();
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp-cloud",
        "/mcp-cloud/.well-known/oauth-protected-resource",
    ] {
        router = router.route(path, get(protected_resource));
    }
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-authorization-server/mcp-cloud",
        "/.well-known/openid-configuration/mcp-cloud",
        "/mcp-cloud/.well-known/oauth-authorization-server",
        "/mcp-cloud/.well-known/openid-configuration",
    ] {
        router = router.route(path, get(server_metadata));
    }
    router
        .route("/mcp-cloud/oauth/register", post(register))
        .route("/mcp-cloud/oauth/authorize", get(authorize))
        .route("/mcp-cloud/oauth/wait", get(wait))
        .route("/mcp-cloud/oauth/token", post(token))
}

/// 公開の URL（末尾の `/` なし）。`Host` は名前に使える文字だけのときに使う。
pub(super) fn base_url(headers: &HeaderMap) -> Option<String> {
    if let Ok(url) = std::env::var(PUBLIC_URL_ENV) {
        let url = url.trim().trim_end_matches('/');
        if url.starts_with("https://") {
            return Some(url.to_owned());
        }
    }
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
    valid.then(|| format!("https://{host}"))
}

/// 401 の `WWW-Authenticate` に書く、保護するものの案内の場所。
pub(super) fn resource_metadata(headers: &HeaderMap) -> Option<String> {
    base_url(headers)
        .map(|base| format!("{base}{CLOUD_MCP_PATH}/.well-known/oauth-protected-resource"))
}

fn enabled(service: &Service) -> bool {
    service.cloud_access().is_ok()
}

async fn protected_resource(State(service): State<Arc<Service>>, headers: HeaderMap) -> Response {
    let (true, Some(base)) = (enabled(&service), base_url(&headers)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let issuer = format!("{base}{CLOUD_MCP_PATH}");
    axum::Json(json!({
        "resource": issuer,
        "authorization_servers": [issuer],
        "bearer_methods_supported": ["header"],
        "resource_name": "Project Deck の窓口",
    }))
    .into_response()
}

async fn server_metadata(State(service): State<Arc<Service>>, headers: HeaderMap) -> Response {
    let (true, Some(base)) = (enabled(&service), base_url(&headers)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let issuer = format!("{base}{CLOUD_MCP_PATH}");
    axum::Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/oauth/authorize"),
        "token_endpoint": format!("{issuer}/oauth/token"),
        "registration_endpoint": format!("{issuer}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": [],
    }))
    .into_response()
}

fn error_json(error: OAuthError) -> Response {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_REQUEST);
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({ "error": error.error, "error_description": error.description })),
    )
        .into_response()
}

async fn register(State(service): State<Arc<Service>>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return error_json(OAuthError {
            status: 400,
            error: "invalid_client_metadata",
            description: "本文が JSON でない".into(),
        });
    };
    match spawn_blocking(move || service.oauth_register(&body)).await {
        Ok(Ok(client)) => (StatusCode::CREATED, axum::Json(client)).into_response(),
        Ok(Err(error)) => error_json(error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `application/x-www-form-urlencoded` を読む（同じ名前が2つあれば断る）。
fn read_form(body: &[u8]) -> Option<BTreeMap<String, String>> {
    let text = std::str::from_utf8(body).ok()?;
    let mut form = BTreeMap::new();
    for pair in text.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key)?;
        if form.insert(key, decode(value)?).is_some() {
            return None;
        }
    }
    Some(form)
}

fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = text.get(i + 1..i + 3)?;
                if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

async fn token(State(service): State<Arc<Service>>, body: Bytes) -> Response {
    let Some(form) = read_form(&body) else {
        return error_json(OAuthError {
            status: 400,
            error: "invalid_request",
            description: "本文が読めない".into(),
        });
    };
    match spawn_blocking(move || service.oauth_token(&form)).await {
        Ok(Ok(tokens)) => (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::PRAGMA, "no-cache"),
            ],
            axum::Json(tokens),
        )
            .into_response(),
        Ok(Err(error)) => {
            eprintln!(
                "deck-service: 窓口の OAuth: トークンを断った: {}",
                error.error
            );
            tokio::time::sleep(DENY_DELAY).await;
            error_json(error)
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// 自分で作るページ。外の読み込み・枠への埋め込み・スクリプトを許さない。
fn page(status: StatusCode, title: &str, body: &str, refresh: bool) -> Response {
    let refresh = if refresh {
        r#"<meta http-equiv="refresh" content="3">"#
    } else {
        ""
    };
    let html = format!(
        r#"<!doctype html><html lang="ja"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">{refresh}<title>{title}</title><style>body{{font-family:system-ui,sans-serif;max-width:32rem;margin:3rem auto;padding:0 1rem;line-height:1.7}}.code{{font-size:2.5rem;letter-spacing:.3rem;font-weight:700}}</style></head><body><h1>{title}</h1>{body}</body></html>"#
    );
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        html,
    )
        .into_response()
}

fn escape(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_owned(),
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '"' => "&quot;".to_owned(),
            '\'' => "&#39;".to_owned(),
            c => c.to_string(),
        })
        .collect()
}

async fn authorize(
    State(service): State<Arc<Service>>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if !enabled(&service) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match spawn_blocking(move || service.oauth_authorize(&params)).await {
        Ok(Ok((request, browser))) => (
            StatusCode::SEE_OTHER,
            [
                (
                    header::LOCATION,
                    format!("{CLOUD_MCP_PATH}/oauth/wait?request={request}"),
                ),
                (header::CACHE_CONTROL, "no-store".to_owned()),
                (
                    header::SET_COOKIE,
                    format!(
                        "{BROWSER_COOKIE}={browser}; Path={CLOUD_MCP_PATH}/oauth; Max-Age=600; HttpOnly; Secure; SameSite=Lax"
                    ),
                ),
            ],
        )
            .into_response(),
        // 戻り先がまだ確かめられていないこともあるので、戻さずにここで見せる。
        Ok(Err(error)) => page(
            StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_REQUEST),
            "つなげません",
            &format!("<p>{}</p>", escape(&error.description)),
            false,
        ),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn wait(
    State(service): State<Arc<Service>>,
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    let Some(request) = params.get("request").cloned() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let browser = browser_cookie(&headers);
    match spawn_blocking(move || service.oauth_wait(&request, browser.as_deref())).await {
        Ok(Ok(OAuthWait::Waiting { pairing, client })) => page(
            StatusCode::OK,
            "Deck で許可してください",
            &format!(
                "<p class=\"code\">{}</p><p>Deck の判断待ちに出した問いの番号がこれと同じなら、Deck で許可してください。許可すると、このページは自動で戻ります。10分たつと無効になります。</p><p>このページを自分で Connect を押して開いたのでなければ、Deck で断ってください。</p><p>（相手が名乗った名前：{}）</p>",
                escape(&pairing),
                escape(&client)
            ),
            true,
        ),
        Ok(Ok(OAuthWait::Redirect(location))) => (
            StatusCode::FOUND,
            [
                (header::LOCATION, location),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
        )
            .into_response(),
        Ok(Ok(OAuthWait::Gone)) => page(
            StatusCode::NOT_FOUND,
            "この要求は終わっています",
            "<p>期限を過ぎたか、もう使われたか、Connect を押したのとは別のブラウザで開いています。コネクタの Connect をもう一度押してください。</p>",
            false,
        ),
        Ok(Err(error)) => page(
            StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_REQUEST),
            "つなげません",
            &format!("<p>{}</p>", escape(&error.description)),
            false,
        ),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_are_decoded_and_duplicates_refused() {
        let form = read_form(b"grant_type=authorization_code&code=a%2Bb&redirect_uri=https%3A%2F%2Fclaude.ai%2Fcb&x=a+b").unwrap();
        assert_eq!(form["code"], "a+b");
        assert_eq!(form["redirect_uri"], "https://claude.ai/cb");
        assert_eq!(form["x"], "a b");
        assert!(read_form(b"code=1&code=2").is_none());
        assert!(read_form(b"code=%zz").is_none());
        assert!(read_form(b"code=%+1").is_none());
    }

    #[test]
    fn the_host_becomes_the_public_url() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "deck.example.ts.net".parse().unwrap());
        assert_eq!(
            base_url(&headers).as_deref(),
            Some("https://deck.example.ts.net")
        );
        headers.insert(header::HOST, "evil.example/\"x".parse().unwrap());
        assert_eq!(base_url(&headers), None);
    }
}
