//! 作っているアプリのプレビュー（dev server）を、Deck を通して見る入口（#102 の3段目）。
//!
//! 画面の API とは別のポート（config.json の `preview.bind`）で待ち受け、中継だけをする。オリジンを分けて、
//! アプリのページの JS が Deck の API を呼んだり読んだりできないようにするため。Cookie はポートで分かれない
//! ので、中継の所で外す（[`headers`]）。
//!
//! - 入る：画面が [`deck_api::PREVIEW_OPEN_PATH`] で1回だけの切符を取り、[`ENTER_PATH`] で開く。切符は
//!   この入口だけの Cookie に替わる（[`gate`]）。Deck のトークンは、この入口では受けない。
//! - 先：Cookie が指す worktree の、今動いているプレビューの loopback のポートだけ。要求からは選べない。
//! - 通し方：[`upstream`]。HTTP（SSE も）と WebSocket（HMR）。
//! - 足すもの：枠の中の HTML のページに、要素を選ぶスクリプトを1つだけ（[`inject`]）。
//!
//! 守れることと限りは docs/security.md。

mod gate;
mod headers;
mod inject;
mod upstream;

pub(crate) use gate::{Gate, Grant, TICKET_SECS};

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncWriteExt, copy_bidirectional};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{sleep, timeout};

use self::gate::{SESSION_SECS, SessionKey};
use self::headers::{COOKIE_PREFIX, Rewrite};
use self::upstream::{Sent, Upgraded};
use crate::auth::cookies;
use crate::service::PreviewTarget;
use crate::{PreviewConfig, Service};

/// `deck-service --features` に出す名前。deckctl が、設定の `preview` を版の設定に残してよいかを決める
/// （知らない欄があると起動しないので、出さない版の設定からは外す）。
pub const PREVIEW_FEATURE: &str = "preview-v1";

/// 入口が自分で答える場所。ここから下は中継しない。
const OWN_PATH: &str = "/.deck-preview";
/// 切符で入る場所。
pub(crate) const ENTER_PATH: &str = "/.deck-preview/enter";
/// 待ち受けを取れなかったとき、取り直すまでの間隔（1秒から倍にして、ここまで）。
const RETRY_MAX: Duration = Duration::from_secs(10);
/// 同時に中継する要求の数。
const MAX_REQUESTS: usize = 128;
/// 要求の数がいっぱいのとき、空くのを待つ長さ。
const QUEUE_WAIT: Duration = Duration::from_secs(10);

struct Proxy {
    service: Arc<Service>,
    config: PreviewConfig,
    cookie: String,
    requests: Arc<Semaphore>,
}

/// 入口の router。設定（[`Service::enable_preview_proxy`]）がなければ `None`。
pub fn preview_router(service: Arc<Service>) -> Option<Router> {
    let config = service.preview_proxy()?.clone();
    let proxy = Arc::new(Proxy {
        cookie: format!("{COOKIE_PREFIX}{}", config.bind.port()),
        service,
        config,
        requests: Arc::new(Semaphore::new(MAX_REQUESTS)),
    });
    Some(Router::new().fallback(handle).with_state(proxy))
}

/// 入口を待ち受ける。取れなくても Deck は動き続け、取れるまで取り直す（そのあいだ、切符は出さない）。
pub fn spawn_preview_proxy(service: Arc<Service>) -> Option<JoinHandle<()>> {
    let router = preview_router(service.clone())?;
    let bind = service.preview_proxy()?.bind;
    Some(tokio::spawn(async move {
        let mut wait = Duration::from_secs(1);
        let mut warned = false;
        loop {
            match TcpListener::bind(bind).await {
                Ok(listener) => {
                    println!("deck-service: プレビューの入口: http://{bind}/");
                    warned = false;
                    wait = Duration::from_secs(1);
                    service.set_preview_listening(true);
                    let ended = axum::serve(listener, router.clone()).await;
                    service.set_preview_listening(false);
                    eprintln!("deck-service: プレビューの入口が止まった: {ended:?}");
                }
                Err(error) if !warned => {
                    warned = true;
                    eprintln!(
                        "deck-service: 注意: プレビューの入口 {bind} で待ち受けられない: {error}（取れるまで取り直す）"
                    );
                }
                Err(_) => {}
            }
            sleep(wait).await;
            wait = (wait * 2).min(RETRY_MAX);
        }
    }))
}

async fn handle(State(proxy): State<Arc<Proxy>>, request: Request) -> Response {
    if let Err(refused) = check(&proxy, &request) {
        return refused;
    }
    let path = request.uri().path();
    if path == ENTER_PATH && request.method() == Method::GET {
        return enter(&proxy, &request);
    }
    if request.method() == Method::GET
        && let Some(script) = inject::script(path)
    {
        return script;
    }
    if path == OWN_PATH || path.starts_with(&format!("{OWN_PATH}/")) {
        return page(StatusCode::NOT_FOUND, "そのパスはない", None);
    }
    let Some((key, grant)) = sessions(&proxy, request.headers()).into_iter().next() else {
        return page(
            StatusCode::UNAUTHORIZED,
            "このプレビューは、Deck の画面から開き直してください",
            None,
        );
    };
    let service = proxy.service.clone();
    let worktree = grant.worktree.clone();
    let target = spawn_blocking(move || service.visit_preview(&worktree)).await;
    match target {
        Ok(PreviewTarget::Ready(port)) => relay(&proxy, request, key, &grant, port).await,
        Ok(PreviewTarget::Starting) => page(
            StatusCode::SERVICE_UNAVAILABLE,
            "プレビューを始めています",
            Some(2),
        ),
        Ok(PreviewTarget::Stopped) => page(
            StatusCode::SERVICE_UNAVAILABLE,
            "プレビューは止まっています。Deck の画面から始めてください",
            None,
        ),
        Err(_) => page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Deck の中で失敗しました",
            None,
        ),
    }
}

/// 入口が受けてよい要求か。
fn check(proxy: &Proxy, request: &Request) -> Result<(), Response> {
    let refuse = |status, text| Err(page(status, text, None));
    let headers = request.headers();
    let method = request.method();
    if method == Method::CONNECT
        || method == Method::TRACE
        || !request.uri().path().starts_with('/')
    {
        return refuse(StatusCode::METHOD_NOT_ALLOWED, "そのメソッドは使えない");
    }
    // DNS rebinding。名前の決まりは画面の API と同じ。
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return refuse(StatusCode::BAD_REQUEST, "Host が1つでない");
    };
    let own = proxy
        .config
        .public_authority()
        .is_some_and(|own| host.as_bytes().eq_ignore_ascii_case(own.as_bytes()));
    if !own && !crate::http::host_allowed(host, proxy.service.host_names()) {
        return refuse(StatusCode::FORBIDDEN, "この Host では受けない");
    }
    // 同じ host のほかのポートのページは、SameSite の Cookie が届く。`Origin` で止める。
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let first = origins.next();
    if origins.next().is_some() || !crate::http::origin_allowed(headers) {
        return refuse(StatusCode::FORBIDDEN, "ほかのオリジンからの要求は受けない");
    }
    let reading = method == Method::GET || method == Method::HEAD;
    if first.is_none() && (!reading || is_websocket(request)) {
        return refuse(StatusCode::FORBIDDEN, "Origin のない書き込みは受けない");
    }
    // 1つの Track のページが残した worker が、次の Track の表示に割り込まないようにする。
    if headers.contains_key("service-worker") {
        return refuse(StatusCode::FORBIDDEN, "Service Worker は使えない");
    }
    Ok(())
}

fn has_word(headers: &HeaderMap, name: header::HeaderName, word: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .flat_map(|value| value.as_bytes().split(|b| *b == b','))
        .any(|one| one.trim_ascii().eq_ignore_ascii_case(word.as_bytes()))
}

fn is_websocket(request: &Request) -> bool {
    request.method() == Method::GET
        && has_word(request.headers(), header::CONNECTION, "upgrade")
        && has_word(request.headers(), header::UPGRADE, "websocket")
}

/// 要求の Cookie のうち、使えるもの。
fn sessions(proxy: &Proxy, headers: &HeaderMap) -> Vec<(SessionKey, Grant)> {
    cookies(headers, &proxy.cookie)
        .filter_map(|value| proxy.service.preview_gate().session(value))
        .collect()
}

/// 切符を Cookie に替えて、アプリの `/` へ移す。
fn enter(proxy: &Proxy, request: &Request) -> Response {
    let ticket = request
        .uri()
        .query()
        .and_then(|query| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("ticket="))
        })
        .unwrap_or_default();
    let previous: Vec<SessionKey> = sessions(proxy, request.headers())
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let (value, grant) = match proxy.service.preview_gate().enter(ticket, &previous) {
        Ok(Some(entered)) => entered,
        Ok(None) => {
            return page(
                StatusCode::UNAUTHORIZED,
                "この入口の切符は使えません（1回だけ、60秒まで）。Deck の画面から開き直してください",
                None,
            );
        }
        Err(error) => {
            eprintln!("deck-service: プレビューの Cookie を作れない: {error}");
            return page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Deck の中で失敗しました",
                None,
            );
        }
    };
    let html = ENTER_HTML.replace("{MARK}", &gate::place_mark(&grant.worktree));
    let mut response = html_response(StatusCode::OK, html);
    let secure = if grant.https { "; Secure" } else { "" };
    let cookie = format!(
        "{}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_SECS}{secure}",
        proxy.cookie
    );
    let headers = response.headers_mut();
    if let Ok(cookie) = HeaderValue::from_str(&cookie) {
        headers.insert(header::SET_COOKIE, cookie);
    }
    headers.append(
        header::CONTENT_SECURITY_POLICY,
        headers::frame_policy(&grant.deck_origin),
    );
    response
}

async fn relay(
    proxy: &Proxy,
    mut request: Request,
    key: SessionKey,
    grant: &Grant,
    port: u16,
) -> Response {
    let Ok(Ok(permit)) = timeout(QUEUE_WAIT, proxy.requests.clone().acquire_owned()).await else {
        return page(
            StatusCode::SERVICE_UNAVAILABLE,
            "同時の要求が多すぎます",
            Some(2),
        );
    };
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or_default();
    let scheme = if grant.https { "https" } else { "http" };
    let rewrite = Rewrite {
        port,
        own_origin: format!("{scheme}://{host}"),
        deck_origin: grant.deck_origin.clone(),
        https: grant.https,
    };
    // 絶対 URL の要求でも、パスと問い合わせだけを使う。
    let target = request
        .uri()
        .path_and_query()
        .map_or("/", |target| target.as_str())
        .to_owned();
    let mut headers = headers::to_upstream(request.headers(), &rewrite, proxy.service.api_token());

    if is_websocket(&request) {
        let browser = hyper::upgrade::on(&mut request);
        let upgraded = match upstream::upgrade(port, &target, &headers, permit).await {
            Ok(upgraded) => upgraded,
            Err(_) => return unreachable_page(),
        };
        let (head, mut stream, buf) = match upgraded {
            Upgraded::Refused { head, body } => return answer(&head, body, &rewrite),
            Upgraded::Open { head, stream, buf } => (head, stream, buf),
        };
        let mut response = answer(&head, Body::empty(), &rewrite);
        let headers = response.headers_mut();
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        let gate = proxy.service.preview_gate();
        // Cookie が切れたら、つながっているものも切る。
        let socket = tokio::spawn(timeout(gate.left(key), async move {
            let Ok(browser) = browser.await else {
                return;
            };
            let mut browser = TokioIo::new(browser);
            if browser.write_all(&buf).await.is_ok() {
                let _ = copy_bidirectional(&mut browser, &mut stream).await;
            }
        }));
        gate.attach(key, socket.abort_handle());
        return response;
    }

    let method = request.method().clone();
    let visit = inject::is_page_visit(&method, request.headers());
    if visit {
        inject::ask_plain(&mut headers);
    }
    let Ok(sent) = Sent::of(request.headers()) else {
        return page(StatusCode::BAD_REQUEST, "本文の長さが読めない", None);
    };
    let body = request.into_body();
    match upstream::send(port, &method, &target, &headers, sent, body, permit).await {
        Ok((mut head, mut body)) => {
            let element = visit
                .then(|| inject::element_for(head.status, &head.headers, rewrite.https))
                .flatten();
            if let Some(element) = element {
                body = inject::insert(&mut head.headers, body, &element).await;
            }
            answer(&head, body, &rewrite)
        }
        Err(_) => unreachable_page(),
    }
}

fn answer(head: &upstream::Head, body: Body, rewrite: &Rewrite) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = head.status;
    *response.headers_mut() = headers::to_browser(&head.headers, rewrite);
    response
}

fn unreachable_page() -> Response {
    page(
        StatusCode::BAD_GATEWAY,
        "dev server から読める応答が返りませんでした。Deck の画面で出力を見てください",
        None,
    )
}

/// 入口が自分で返す短いページ。`text` は決まった文だけ。操作できるものは置かない（Deck の枠の中でも
/// 出せるように、枠の決まりは付けない）。
fn page(status: StatusCode, text: &str, refresh: Option<u32>) -> Response {
    let refresh = refresh.map_or(String::new(), |secs| {
        format!("<meta http-equiv=\"refresh\" content=\"{secs}\">")
    });
    html_response(
        status,
        format!(
            "<!doctype html><html lang=\"ja\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">{refresh}\
             <title>プレビュー</title><style>body{{font-family:system-ui,sans-serif;\
             max-width:26rem;margin:15vh auto;padding:0 1rem}}</style></head>\
             <body><p>{text}</p></body></html>"
        ),
    )
}

fn html_response(status: StatusCode, html: String) -> Response {
    let mut response = (status, html).into_response();
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
             base-uri 'none'; form-action 'none'",
        ),
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// 切符を使ったあとのページ。前と違う worktree なら、前のアプリが残したものを消してから移る（ポートを
/// Track で共有するため）。
const ENTER_HTML: &str = r#"<!doctype html>
<html lang="ja"><head><meta charset="utf-8"><title>プレビュー</title></head>
<body><noscript><a href="/">プレビューを開く</a></noscript>
<script>
(() => {
  const key = "deck-preview-place", mark = "{MARK}";
  const go = () => location.replace("/");
  try { if (localStorage.getItem(key) === mark) return go(); } catch {}
  try { localStorage.clear(); } catch {}
  try { sessionStorage.clear(); } catch {}
  const wipe = async () => {
    const found = await indexedDB.databases();
    await Promise.all(found.map((db) => new Promise((done) => {
      const request = indexedDB.deleteDatabase(db.name);
      request.onsuccess = request.onerror = request.onblocked = done;
    })));
    if (window.caches) for (const name of await caches.keys()) await caches.delete(name);
  };
  const wait = new Promise((done) => setTimeout(done, 1000));
  Promise.race([wipe().catch(() => {}), wait]).then(() => {
    try { localStorage.setItem(key, mark); } catch {}
    go();
  });
})();
</script></body></html>
"#;
