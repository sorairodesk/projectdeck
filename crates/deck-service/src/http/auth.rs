//! API のトークン認証（[`deck_api::AUTH_SESSION_PATH`] の周りの取り決め）の HTTP の部分。

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method as HttpMethod, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use deck_api::{
    API_PREFIX, AUTH_SESSION_PATH, ApiError, ApiErrorKind, LOGIN_PATH, TOKEN_COOKIE,
    token_well_formed,
};
use serde::Deserialize;

use super::{body, body_error_response, error_response, pick_context_allowed, pick_write_allowed};
use crate::limits::{LOGIN_BODY_MAX, read_limited, shown_limit};
use crate::{ClientAddr, Service};

/// Cookie を持たせておく秒数（400日。ブラウザが受け付ける上限）。
const COOKIE_MAX_AGE: u32 = 400 * 24 * 60 * 60;

/// トークンなしで、mod のオリジンだからと [`check_token`] が通した要求に付ける印（#108）。
/// 応答では、取得元と内部の失敗の文（パス、設定、`gh` の標準エラーなど）を決まった文にする
/// （[`super::shown_error`]、[`crate::service::hide_delivery_error`]）。要求の外からは付けられない。
#[derive(Clone, Copy, Debug)]
pub(super) struct ModOriginOnly;

/// トークン（または Tailscale の利用者の見出し）で認証できた要求に付ける印（#773）。bot 一時停止の
/// 変更操作は、この印のある要求だけを所有者として受ける。トークンを設定していない構成や、mod のオリジンだけで
/// 通した要求には付かない。要求の外からは付けられない。
///
/// 認証した主体も運ぶ。トークンは Deck の所有者。Tailscale の利用者の見出しで通した要求は、Deck の画面を開いて
/// いる人なら停止・再開・取り消しに限って所有者、ほかはその login の運用管理者（所有者が発行した grant の範囲
/// だけ）。分けるのは `http/bot_control.rs`。
#[derive(Clone, Debug)]
pub(super) enum Authenticated {
    Token,
    Tailscale(String),
}

/// トークンを設定したときに、トークンのない要求を断る。
///
/// `tailscale_identity` を設定したときは、Tailscale Serve から届いたと確かめられる要求で、利用者の見出し
/// （`Tailscale-User-Login`）が一覧の利用者のものも、トークンのある要求と同じに通す（[`tailscale_allows`]）。
///
/// トークンなしで通すのは、`/v2` の外の GET と HEAD（Web の配信物と [`LOGIN_PATH`]）、
/// [`AUTH_SESSION_PATH`]、CORS の事前の確認（OPTIONS。資格情報を付けずに来る）と、
/// 企画の mod の画面からの UI pick の4つの POST（[`pick_write_allowed`] で決める）と、
/// mod の画面が自分のページの文脈を読む `GET /v2/ui-pick/context`（[`pick_context_allowed`] で
/// 決める）だけ（#108）。知らないパスも断る側に倒す。
///
/// mod の画面は別のオリジンにあり、SameSite=Strict の Cookie は送られない。画面にトークンを
/// 持たせたくないので、`Origin` がそのルートの企画の mod にあるオリジンと完全に一致するときだけ、
/// トークンなしで通す。文脈の GET は、`Origin` がどれかの企画の有効な mod にあり、問い合わせの
/// `url` のオリジンがその `Origin` と同じときだけ通す。`Origin` はブラウザでないクライアントなら
/// 偽れるので、この5つはサービスに届く相手ならだれでも呼べる（docs/security.md に書いた）。決めるのは本文を読む前で、本文の上限と
/// `Content-Type` の検査はこれまでどおり内側で動く。通した応答には版番号（`X-Deck-Rev`）を付けない
/// （[`super::add_rev`] はトークンのある要求にだけ付ける）。こうして通した要求には [`ModOriginOnly`]
/// を付け、応答で内部の文を見せない。
pub(super) async fn check_token(
    State(service): State<Arc<Service>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(token) = service.api_token() else {
        return next.run(request).await;
    };
    let path = request.uri().path();
    let method = request.method();
    let api = path == API_PREFIX || path.starts_with(&format!("{API_PREFIX}/"));
    let open = (!api && (method == HttpMethod::GET || method == HttpMethod::HEAD))
        || path == AUTH_SESSION_PATH
        || method == HttpMethod::OPTIONS;
    let principal = if token.allows(request.headers()) {
        Some(Authenticated::Token)
    } else if tailscale_allows(&service, &request) {
        // `tailscale_allows` が通した要求は、見出しが1つだけで読める文字（`allows` の条件）。
        request
            .headers()
            .get(crate::auth::TAILSCALE_USER_LOGIN)
            .and_then(|v| v.to_str().ok())
            .map(|login| Authenticated::Tailscale(login.trim().to_string()))
    } else {
        None
    };
    if let Some(principal) = principal {
        let mut request = request;
        request.extensions_mut().insert(principal);
        return next.run(request).await;
    }
    if open {
        return next.run(request).await;
    }
    // `%` で書いたパスは、トークンなしでは通さない。mod の画面が使う ID（企画の ID と指示メモの
    // ID）は書き換えずに送れるので、同じ ID の別の書き方を例外にしない（#108）。
    if path.contains('%') {
        return unauthorized();
    }
    let (mut parts, body) = request.into_parts();
    let allowed = match pick_write_allowed(service.clone(), &mut parts).await {
        Ok(false) => pick_context_allowed(service, &parts).await,
        other => other,
    };
    match allowed {
        Ok(true) => {
            parts.extensions.insert(ModOriginOnly);
            next.run(Request::from_parts(parts, body)).await
        }
        // 調べられなかったときも、トークンのない相手には理由を見せずに断る。
        Ok(false) | Err(_) => unauthorized(),
    }
}

/// Tailscale Serve の利用者の見出しで通すか（#148）。設定していなければ見出しは見ない。
///
/// 相手のアドレスは待ち受けが付ける `ConnectInfo<ClientAddr>`（deck-entry の後ろでは入口が伝えた本当の
/// 相手）で、信じてよいかは [`crate::TailscaleIdentity::allows`] が決める。付いていない要求は通さない。
///
/// 見出しは Serve が tailnet の相手のすべての要求に付けるので、ブラウザから見れば Cookie と同じ、勝手に
/// 付く資格情報になる。別のサイトのページがその利用者のブラウザから送らせた要求を通さないように、
/// `Sec-Fetch-Site` が `same-origin`・`none`（アドレス欄や栞から開いた）以外のものと、`Origin` が `Host`
/// と違うもの（企画の mod の画面のオリジンも含む）は、見出しでは通さない（トークンか、mod の決まりで
/// 確かめる）。
pub(super) fn tailscale_allows(service: &Service, request: &Request) -> bool {
    let Some(identity) = service.tailscale_identity() else {
        return false;
    };
    let headers = request.headers();
    if !same_site_request(headers) {
        return false;
    }
    let client = request
        .extensions()
        .get::<ConnectInfo<ClientAddr>>()
        .map(|ConnectInfo(client)| client);
    identity.allows(headers, client)
}

/// ブラウザが同じオリジンのページか、利用者自身の操作で送った要求か。`Sec-Fetch-Site` と `Origin` の
/// どちらもない要求（古いブラウザの同じオリジンの GET や、ブラウザでないクライアント）は通す。
fn same_site_request(headers: &HeaderMap) -> bool {
    let mut sites = headers.get_all("sec-fetch-site").iter();
    let site_ok = match (sites.next(), sites.next()) {
        (None, _) => true,
        (Some(site), None) => matches!(site.to_str(), Ok("same-origin" | "none")),
        (Some(_), Some(_)) => false,
    };
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let origin_ok = match (origins.next(), origins.next()) {
        (None, _) => true,
        (Some(_), None) => super::origin_allowed(headers),
        (Some(_), Some(_)) => false,
    };
    site_ok && origin_ok
}

/// 401。古いアプリが読めるように、本文の `kind` は `forbidden` にする（`ApiErrorKind` に値を足さない）。
fn unauthorized() -> Response {
    let error = ApiError {
        hint: None,
        kind: ApiErrorKind::Forbidden,
        message: format!("トークンが要る（ブラウザは {LOGIN_PATH} で入れる）"),
        approval_kind: None,
    };
    let mut response = (StatusCode::UNAUTHORIZED, axum::Json(error)).into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"project-deck\""),
    );
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    token: String,
}

/// [`AUTH_SESSION_PATH`] と [`LOGIN_PATH`]。
pub(super) fn routes() -> Router<Arc<Service>> {
    async fn login(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let Some(token) = service.api_token() else {
            return error_response(ApiError {
                hint: None,
                kind: ApiErrorKind::NotFound,
                message: "トークン認証は設定していない".into(),
                approval_kind: None,
            });
        };
        // トークンなしで呼べるので、本文は小さな上限までしか読まない。
        let payload = match read_limited(payload, &headers, LOGIN_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(LOGIN_BODY_MAX))
                });
            }
        };
        let request: LoginRequest = match body(&headers, &payload) {
            Ok(request) => request,
            Err(error) => return error_response(error),
        };
        // Cookie にそのまま書くので、形の合わない値はハッシュを比べる前に断る。
        if !token_well_formed(&request.token) || !token.matches(&request.token) {
            return unauthorized();
        }
        let cookie = format!(
            "{TOKEN_COOKIE}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={COOKIE_MAX_AGE}{}",
            request.token,
            secure_suffix(&headers)
        );
        cookie_response(&cookie)
    }

    async fn logout(State(service): State<Arc<Service>>, request: Request) -> Response {
        let headers = request.headers();
        // トークンなしでも呼べるので、プレビューの入口まで閉じるのは、確かめられた利用者のときだけ。
        if service
            .api_token()
            .is_some_and(|token| token.allows(headers))
            || tailscale_allows(&service, &request)
        {
            service.preview_gate().clear();
        }
        let cookie = format!(
            "{TOKEN_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}",
            secure_suffix(headers)
        );
        cookie_response(&cookie)
    }

    async fn login_page() -> Response {
        let mut response = (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            LOGIN_HTML,
        )
            .into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
                 connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            ),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        response
    }

    Router::new()
        .route(AUTH_SESSION_PATH, post(login).delete(logout))
        .route(LOGIN_PATH, get(login_page))
}

/// HTTPS のページから来たときだけ `Secure` を付ける（tailnet の HTTP では付けると Cookie が保存されない）。
fn secure_suffix(headers: &HeaderMap) -> &'static str {
    let https = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin.starts_with("https://"));
    if https { "; Secure" } else { "" }
}

fn cookie_response(cookie: &str) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// トークンを入れる画面。外の資源は読まず、同じオリジンの [`AUTH_SESSION_PATH`] だけを呼ぶ。
const LOGIN_HTML: &str = r#"<!doctype html>
<html lang="ja">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Project Deck</title>
<style>
  body { font-family: system-ui, sans-serif; max-width: 26rem; margin: 15vh auto; padding: 0 1rem; }
  input, button { font-size: 1rem; padding: .5rem; width: 100%; box-sizing: border-box; margin-top: .5rem; }
  #message { color: #b00020; min-height: 1.5rem; }
</style>
</head>
<body>
<h1>Project Deck</h1>
<p>サービスのトークンを入れてください。このブラウザに保存され、次からは聞きません。</p>
<input id="token" type="password" autocomplete="current-password" aria-label="トークン">
<button id="send" type="button">入る</button>
<p id="message" role="alert"></p>
<script>
(function () {
  var input = document.getElementById("token");
  var message = document.getElementById("message");
  function send() {
    message.textContent = "";
    fetch("/v2/auth/session", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ token: input.value.trim() }),
      credentials: "same-origin"
    }).then(function (response) {
      if (response.ok) {
        location.replace("/web/");
      } else {
        message.textContent = "トークンが違います。";
      }
    }, function () {
      message.textContent = "サービスにつながりません。";
    });
  }
  document.getElementById("send").addEventListener("click", send);
  input.addEventListener("keydown", function (event) {
    if (event.key === "Enter") { send(); }
  });
})();
</script>
</body>
</html>
"#;
