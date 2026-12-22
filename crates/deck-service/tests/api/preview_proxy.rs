//! 作っているアプリを Deck を通して見る入口（#102、`src/preview_proxy.rs`）。dev server のポートでは、この
//! 試験の中の偽のサーバーが待ち受ける（コマンドは `sleep`）。

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{Request, StatusCode, header};
use deck_service::{ApiToken, PreviewConfig, preview_router, spawn_preview_proxy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::common::*;
use crate::preview::Place;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// 偽の dev server。`/echo` は届いた要求をそのまま返す。
async fn dev_server(port: u16, release: Arc<Notify>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        tokio::spawn(serve_one(stream, release.clone()));
    }
}

async fn serve_one(mut stream: TcpStream, release: Arc<Notify>) -> Option<()> {
    let mut got = Vec::new();
    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
        if stream.read_buf(&mut got).await.ok()? == 0 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&got).into_owned();
    let path = text.split(' ').nth(1)?.to_owned();
    let send = |body: String| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    match path.as_str() {
        "/page" | "/part" => {
            let html = match path.as_str() {
                "/page" => "<!doctype html><html><head><title>x</title></head></html>",
                _ => "<li>x</li>",
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nETag: \"a\"\r\nX-Asked: {}\r\n\
                 Content-Length: {}\r\n\r\n{html}",
                text.to_ascii_lowercase()
                    .lines()
                    .filter(|line| line.starts_with("if-") || line.starts_with("accept-enc"))
                    .collect::<Vec<_>>()
                    .join("; "),
                html.len()
            );
            stream.write_all(head.as_bytes()).await.ok()?;
        }
        "/danger" => {
            let head = "HTTP/1.1 302 Found\r\n\
                Location: http://localhost:PORT/next\r\n\
                Strict-Transport-Security: max-age=9\r\n\
                Clear-Site-Data: \"*\"\r\n\
                X-Frame-Options: DENY\r\n\
                Content-Security-Policy: default-src 'self'; frame-ancestors 'none'\r\n\
                Set-Cookie: deck_token=evil; Path=/\r\n\
                Set-Cookie: app=1; Domain=127.0.0.1; Path=/\r\n\
                Content-Length: 0\r\n\r\n"
                .replace("PORT", &stream.local_addr().unwrap().port().to_string());
            stream.write_all(head.as_bytes()).await.ok()?;
        }
        "/sse" => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                Transfer-Encoding: chunked\r\n\r\n8\r\ndata: 1\n\r\n";
            stream.write_all(head.as_bytes()).await.ok()?;
            release.notified().await;
            stream
                .write_all(b"8\r\ndata: 2\n\r\n0\r\n\r\n")
                .await
                .ok()?;
        }
        "/body" => {
            while !got.ends_with(b"\r\n0\r\n\r\n") {
                if stream.read_buf(&mut got).await.ok()? == 0 {
                    return None;
                }
            }
            let text = String::from_utf8_lossy(&got).into_owned();
            stream.write_all(send(text).as_bytes()).await.ok()?;
        }
        // ブラウザがやめたら、こちらの接続も閉じる。
        "/gone" => {
            while stream.read_buf(&mut got).await.ok()? != 0 {}
            release.notify_one();
        }
        // 更新時刻だけで「変わっていない」と答える。
        "/dated" => {
            let same = text.to_ascii_lowercase().contains("if-modified-since:");
            let head = if same {
                "HTTP/1.1 304 Not Modified\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\nLast-Modified: Tue, 22 Dec 2026 08:00:00 GMT\r\n\
                 Content-Length: 3\r\n\r\nnew"
            };
            stream.write_all(head.as_bytes()).await.ok()?;
        }
        "/broken" => {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab")
                .await
                .ok()?;
        }
        "/ws" => {
            // 頭のすぐあとに届いた分も、なくさずに渡る。
            stream
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                      Connection: Upgrade\r\nSec-WebSocket-Accept: x\r\n\r\nhello",
                )
                .await
                .ok()?;
            let mut buf = [0; 64];
            loop {
                let n = stream.read(&mut buf).await.ok()?;
                if n == 0 {
                    return None;
                }
                stream.write_all(&buf[..n]).await.ok()?;
            }
        }
        _ => stream.write_all(send(text).as_bytes()).await.ok()?,
    }
    stream.shutdown().await.ok()
}

struct Answer {
    status: u16,
    head: String,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Vec<&str> {
        self.head
            .lines()
            .filter_map(|line| line.split_once(": "))
            .filter(|(found, _)| found.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
            .collect()
    }
}

/// 入口のある Deck。
struct Entry {
    place: Place,
    addr: SocketAddr,
    release: Arc<Notify>,
}

impl Entry {
    async fn new() -> Self {
        let place = Place::new().await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        place
            .h
            .service
            .enable_preview_proxy(PreviewConfig {
                bind: addr,
                public_port: None,
                public_origin: None,
            })
            .unwrap();
        let router = preview_router(place.h.service.clone()).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        place.h.service.set_preview_listening(true);
        Entry {
            place,
            addr,
            release: Arc::default(),
        }
    }

    /// 偽の dev server を動かして、`Running` になるまで待つ。
    async fn running() -> Self {
        let entry = Self::new().await;
        entry.place.declare(&entry.place.dir, "exec sleep 1000");
        entry.place.approve(&entry.place.dir);
        entry.place.write(PREVIEW_START_PATH).await;
        tokio::spawn(dev_server(entry.place.port, entry.release.clone()));
        let now = entry.place.until(PreviewState::Running).await;
        assert!(now.viewable);
        entry
    }

    /// Deck の画面と同じ見出しで `open` を呼ぶ。
    async fn open(&self) -> axum::response::Response {
        let request = Request::post(PREVIEW_OPEN_PATH)
            .header(header::HOST, "127.0.0.1:18765")
            .header(header::ORIGIN, "http://127.0.0.1:18765")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&self.place.request()).unwrap(),
            ))
            .unwrap();
        self.place.h.raw(request).await
    }

    /// 切符で入る場所（パスと問い合わせ）。
    async fn ticket(&self) -> String {
        let opened: PreviewOpening = read(self.open().await).await;
        let own = format!("http://{}", self.addr);
        opened.url.strip_prefix(&own).unwrap().to_owned()
    }

    /// 入って、Cookie（`名前=値`）を取る。
    async fn enter(&self) -> String {
        let page = self.get(&self.ticket().await, "").await;
        assert_eq!(page.status, 200, "{}", page.body);
        let cookie = page.header("set-cookie")[0].to_owned();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        assert!(!cookie.contains("Secure"), "http では保存されない");
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn raw(&self, request: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }

    async fn ask(&self, line: &str, headers: &str, body: &str) -> Answer {
        let request = format!(
            "{line} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            self.addr
        );
        answer(self.raw(&request).await).await
    }

    async fn get(&self, path: &str, headers: &str) -> Answer {
        self.ask(&format!("GET {path}"), headers, "").await
    }

    /// WebSocket を頼む。
    async fn socket(&self, headers: &str) -> TcpStream {
        self.raw(&format!(
            "GET /ws HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Key: x\r\nSec-WebSocket-Version: 13\r\n{headers}\r\n",
            self.addr
        ))
        .await
    }

    fn origin(&self) -> String {
        format!("Origin: http://{}\r\n", self.addr)
    }
}

async fn answer(mut stream: TcpStream) -> Answer {
    let mut all = Vec::new();
    timeout(Duration::from_secs(10), stream.read_to_end(&mut all))
        .await
        .expect("応答が終わらない")
        .unwrap();
    let text = String::from_utf8_lossy(&all).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("応答の頭がない");
    Answer {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

/// `until` で終わるまで読む。
async fn read_until(stream: &mut TcpStream, until: &str) -> String {
    let mut got = Vec::new();
    timeout(Duration::from_secs(10), async {
        while !got.ends_with(until.as_bytes()) {
            assert_ne!(stream.read_buf(&mut got).await.unwrap(), 0, "切れた");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{until:?} が届かない: {}", String::from_utf8_lossy(&got)));
    String::from_utf8(got).unwrap()
}

/// 切符がなければ入れない。切符は1回だけ。入ったあとは、Deck の資格を外した要求が dev server に届く。
#[tokio::test]
async fn the_app_is_shown_without_deck_credentials() {
    let entry = Entry::running().await;
    entry
        .place
        .h
        .service
        .enable_api_token(ApiToken::new(TOKEN).unwrap())
        .unwrap();
    // Deck のトークンは、この入口では効かない。
    let deck = format!("Cookie: {TOKEN_COOKIE}={TOKEN}\r\nAuthorization: Bearer {TOKEN}\r\n");
    assert_eq!(entry.get("/echo", &deck).await.status, 401);

    let ticket = entry.ticket().await;
    let page = entry.get(&ticket, "").await;
    assert_eq!(page.status, 200);
    assert_eq!(page.header("referrer-policy"), ["no-referrer"]);
    assert_eq!(page.header("cache-control"), ["no-store"]);
    assert!(
        page.header("content-security-policy")
            .contains(&"frame-ancestors 'self' http://127.0.0.1:18765")
    );
    assert_eq!(entry.get(&ticket, "").await.status, 401, "使い回し");
    assert_eq!(
        entry.get("/.deck-preview/enter?ticket=x", "").await.status,
        401
    );

    let cookie = entry.enter().await;
    let headers = format!(
        "Cookie: 名=日本; {TOKEN_COOKIE}={TOKEN}; {cookie}; app=1\r\nAuthorization: Bearer {TOKEN}\r\n\
         Tailscale-User-Login: a@example.com\r\nX-Forwarded-For: 100.64.0.1\r\n\
         Referer: http://{}/before\r\n",
        entry.addr
    );
    let echo = entry.get("/echo?a=1", &headers).await;
    assert_eq!(echo.status, 200);
    let port = entry.place.port;
    assert!(
        echo.body.starts_with(&format!(
            "GET /echo?a=1 HTTP/1.1\r\nHost: localhost:{port}\r\n"
        )),
        "{}",
        echo.body
    );
    let lower = echo.body.to_ascii_lowercase();
    assert!(lower.contains("cookie: 名=日本; app=1\r\n"), "{lower}");
    assert!(lower.contains(&format!("referer: http://localhost:{port}/before\r\n")));
    for secret in [TOKEN, "deck_preview_", "tailscale", "x-forwarded", "bearer"] {
        assert!(!lower.contains(secret), "{secret}: {lower}");
    }
    // 自分の場所は中継しない。
    assert_eq!(
        entry.get("/.deck-preview/other", &headers).await.status,
        404
    );
    // 絶対 URL の要求でも、先は変わらない。
    let absolute = entry.get("http://example.com/echo", &headers).await;
    assert!(
        absolute
            .body
            .starts_with("GET /echo HTTP/1.1\r\nHost: localhost:")
    );
}

/// 要素を選ぶスクリプトは、ページの移動の HTML にだけ入る。ほかの要求と応答は、そのまま通る。
#[tokio::test]
async fn only_pages_get_the_script() {
    let entry = Entry::running().await;
    let cookie = format!("Cookie: {}\r\n", entry.enter().await);
    let fresh = "If-None-Match: \"a\"\r\nAccept-Encoding: gzip\r\n";
    let visit = format!("{cookie}{fresh}Accept: text/html,application/xml;q=0.9,*/*;q=0.8\r\n");
    let page = entry.get("/page", &visit).await;
    assert_eq!(page.header("x-asked"), ["accept-encoding: identity"]);
    assert!(page.header("etag").is_empty() && page.header("content-length").is_empty());
    let src = page
        .body
        .split_once("<head><script src=\"")
        .and_then(|(_, rest)| rest.split_once("\"></script><title>x</title></head></html>"))
        .unwrap_or_else(|| panic!("{}", page.body))
        .0
        .to_owned();
    // 中身は秘密でないので、Cookie なしで取れる。
    let script = entry.get(&src, "").await;
    assert_eq!(script.status, 200);
    assert_eq!(
        script.header("content-type"),
        ["text/javascript; charset=utf-8"]
    );
    assert!(script.body.contains("deck_inspect"));

    // 画面の部品を取る要求（fetch など）と、部品だけの HTML。
    let fetched = entry
        .get("/page", &format!("{cookie}{fresh}Accept: */*\r\n"))
        .await;
    assert!(!fetched.body.contains("<script"));
    assert_eq!(fetched.header("etag"), ["\"a\""]);
    assert!(fetched.header("x-asked")[0].contains("gzip"));
    let part = entry.get("/part", &visit).await;
    assert_eq!(part.body, "<li>x</li>");
    assert_eq!(part.header("content-length"), ["10"]);
}

/// host 全体に効く見出しと、Deck の Cookie の上書きは、ブラウザに届かない。
#[tokio::test]
async fn dangerous_answers_are_cleaned() {
    let entry = Entry::running().await;
    let cookie = format!("Cookie: {}\r\n", entry.enter().await);
    let got = entry.get("/danger", &cookie).await;
    assert_eq!(got.status, 302);
    for gone in [
        "strict-transport-security",
        "clear-site-data",
        "x-frame-options",
    ] {
        assert!(got.header(gone).is_empty(), "{gone}");
    }
    assert_eq!(got.header("set-cookie"), ["app=1; Path=/"]);
    assert_eq!(
        got.header("location"),
        [format!("http://{}/next", entry.addr)]
    );
    assert_eq!(
        got.header("content-security-policy"),
        [
            "default-src 'self'",
            "frame-ancestors 'self' http://127.0.0.1:18765"
        ]
    );
    // 長さの食い違う応答は渡さない。
    assert_eq!(entry.get("/broken", &cookie).await.status, 502);
}

/// ほかのオリジンのページからは、Cookie があっても書けず、つなげない。
#[tokio::test]
async fn other_origins_are_refused() {
    let entry = Entry::running().await;
    let cookie = format!("Cookie: {}\r\n", entry.enter().await);
    let own = format!("{cookie}{}", entry.origin());
    let deck = format!("{cookie}Origin: http://127.0.0.1:18765\r\n");
    let null = format!("{cookie}Origin: null\r\n");

    let chunked = "Transfer-Encoding: chunked\r\n";
    let sent = entry
        .ask(
            "POST /body",
            &format!("{own}{chunked}"),
            "3\r\nabc\r\n0\r\n\r\n",
        )
        .await;
    assert_eq!(sent.status, 200);
    assert!(
        sent.body.ends_with("\r\n\r\n3\r\nabc\r\n0\r\n\r\n"),
        "{}",
        sent.body
    );
    assert!(sent.body.contains(&format!(
        "origin: http://localhost:{}\r\n",
        entry.place.port
    )));
    for bad in [&cookie, &deck, &null] {
        assert_eq!(entry.ask("POST /echo", bad, "").await.status, 403, "{bad}");
        // 断っても接続は続くので、ページの終わりまでを読む。
        let refused = read_until(&mut entry.socket(bad).await, "</html>").await;
        assert!(refused.starts_with("HTTP/1.1 403 "), "{bad}: {refused}");
    }
    assert_eq!(entry.get("/echo", &deck).await.status, 403);
    assert_eq!(
        entry
            .get("/sw.js", &format!("{cookie}Service-Worker: script\r\n"))
            .await
            .status,
        403
    );
    // 知らない名前の Host（DNS rebinding）と、2つの Host。
    for hosts in [
        "Host: evil.example\r\n".to_owned(),
        format!("Host: {}\r\nHost: evil.example\r\n", entry.addr),
        String::new(),
    ] {
        let request = format!("GET /echo HTTP/1.1\r\n{hosts}Connection: close\r\n{cookie}\r\n");
        let got = answer(entry.raw(&request).await).await;
        assert!([400, 403].contains(&got.status), "{hosts}: {}", got.status);
    }
}

/// 流れてくるものは、終わりを待たずに届く。
#[tokio::test]
async fn events_and_sockets_flow() {
    let entry = Entry::running().await;
    let cookie = format!("Cookie: {}\r\n", entry.enter().await);
    let mut events = entry
        .raw(&format!(
            "GET /sse HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{cookie}\r\n",
            entry.addr
        ))
        .await;
    read_until(&mut events, "data: 1\n\r\n").await;
    entry.release.notify_one();
    read_until(&mut events, "data: 2\n\r\n0\r\n\r\n").await;

    let mut socket = entry.socket(&format!("{cookie}{}", entry.origin())).await;
    let head = read_until(&mut socket, "\r\n\r\nhello").await;
    assert!(head.starts_with("HTTP/1.1 101 "), "{head}");
    assert!(head.to_ascii_lowercase().contains("upgrade: websocket\r\n"));
    socket.write_all(b"ping").await.unwrap();
    read_until(&mut socket, "ping").await;

    // 同じブラウザで開き直すと、前の Cookie は使えず、つながっていたものも切れる。
    let again = entry.get(&entry.ticket().await, &cookie).await;
    assert_eq!(again.status, 200);
    assert_eq!(entry.get("/echo", &cookie).await.status, 401);
    let mut rest = Vec::new();
    timeout(Duration::from_secs(10), socket.read_to_end(&mut rest))
        .await
        .expect("切れない")
        .ok();
}

/// Deck からログアウトすると、入口の Cookie も使えない。トークンのない要求では閉じない。
#[tokio::test]
async fn logging_out_of_deck_closes_the_entry() {
    let entry = Entry::running().await;
    let service = &entry.place.h.service;
    service
        .enable_api_token(ApiToken::new(TOKEN).unwrap())
        .unwrap();
    let cookie = format!("Cookie: {}\r\n", entry.enter().await);
    let logout = |token: &str| {
        Request::delete(AUTH_SESSION_PATH)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    entry.place.h.raw(logout(&"f".repeat(64))).await;
    assert_eq!(entry.get("/echo", &cookie).await.status, 200);
    entry.place.h.raw(logout(TOKEN)).await;
    assert_eq!(entry.get("/echo", &cookie).await.status, 401);
}

/// 止まっているときと始めている途中は、Deck がページを返す。切符も、動いていなければ取れない。
#[tokio::test]
async fn stopped_and_starting_previews_have_their_own_pages() {
    let entry = Entry::new().await;
    entry.place.declare(&entry.place.dir, "exec sleep 1000");
    entry.place.approve(&entry.place.dir);
    error(entry.open().await, ApiErrorKind::Conflict).await;
    entry.place.write(PREVIEW_START_PATH).await;
    let cookie = format!("Cookie: {}\r\n", entry.enter().await);
    let starting = entry.get("/", &cookie).await;
    assert_eq!(starting.status, 503);
    assert!(starting.body.contains("http-equiv=\"refresh\""));
    entry.place.write(PREVIEW_STOP_PATH).await;
    let stopped = entry.get("/", &cookie).await;
    assert_eq!(stopped.status, 503);
    assert!(!stopped.body.contains("http-equiv=\"refresh\""));
}

/// 設定がないか、待ち受けていないあいだは、入口も切符もない。
#[tokio::test]
async fn without_the_setting_there_is_no_entry() {
    let place = Place::new().await;
    assert!(preview_router(place.h.service.clone()).is_none());
    place.declare(&place.dir, "exec sleep 1000");
    place.approve(&place.dir);
    assert!(!place.write(PREVIEW_START_PATH).await.viewable);
    let entry = Entry {
        place,
        addr: (Ipv4Addr::LOCALHOST, 1).into(),
        release: Arc::default(),
    };
    error(entry.open().await, ApiErrorKind::Conflict).await;
    let service = &entry.place.h.service;
    service
        .enable_preview_proxy(PreviewConfig {
            bind: entry.addr,
            public_port: None,
            public_origin: None,
        })
        .unwrap();
    error(entry.open().await, ApiErrorKind::Conflict).await;
    service.set_preview_listening(true);
    assert_eq!(entry.open().await.status(), StatusCode::OK);
    entry.place.write(PREVIEW_STOP_PATH).await;
}

/// 同じ host のほかのポートのページが、Deck を枠に入れたり、応答を読み込んだりできない。
#[tokio::test]
async fn deck_itself_is_not_framed_by_the_app() {
    let h = harness();
    let page = h.get("/web/").await;
    assert_eq!(
        page.headers()["content-security-policy"],
        "frame-ancestors 'self'"
    );
    let state = h.get("/v2/state").await;
    assert_eq!(
        state.headers()["cross-origin-resource-policy"],
        "same-origin"
    );
    let login = h.get(LOGIN_PATH).await;
    let policy = login.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("frame-ancestors 'none'"));
}

/// 別の Track の写しを、更新時刻だけで使い続けない（オリジンを Track で共有するため）。
#[tokio::test]
async fn a_copy_is_not_kept_by_its_date() {
    let entry = Entry::running().await;
    let headers = format!(
        "Cookie: {}\r\nIf-Modified-Since: Tue, 22 Dec 2026 09:00:00 GMT\r\n",
        entry.enter().await
    );
    let got = entry.get("/dated", &headers).await;
    assert_eq!((got.status, got.body.as_str()), (200, "new"));
    assert!(got.header("last-modified").is_empty());
}

/// 本文を送る途中でブラウザがやめたら、dev server との接続も残さない。
#[tokio::test]
async fn an_abandoned_upload_is_dropped() {
    let entry = Entry::running().await;
    let mut stream = entry
        .raw(&format!(
            "POST /gone HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\n{}Content-Length: 5\r\n\r\nabc",
            entry.addr,
            entry.enter().await,
            entry.origin()
        ))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    stream.shutdown().await.unwrap();
    drop(stream);
    timeout(Duration::from_secs(10), entry.release.notified())
        .await
        .expect("dev server との接続が残っている");
}

/// Cookie は worktree 1つのもの。ほかの worktree のプレビューが動いていても、そちらへは行かない。
#[tokio::test]
async fn a_cookie_reaches_only_its_own_worktree() {
    let entry = Entry::running().await;
    let first = format!("Cookie: {}\r\n", entry.enter().await);
    entry.place.write(PREVIEW_STOP_PATH).await;
    let (dir, port) = entry.place.add_worktree("two", T0 + 60).await;
    entry.place.declare(&dir, "exec sleep 1000");
    entry.place.approve(&dir);
    entry.place.write(PREVIEW_START_PATH).await;
    tokio::spawn(dev_server(port, entry.release.clone()));
    entry.place.until(PreviewState::Running).await;
    assert_eq!(entry.get("/echo", &first).await.status, 503);
    let second = format!("Cookie: {}\r\n", entry.enter().await);
    let echo = entry.get("/echo", &second).await;
    assert!(echo.body.contains(&format!("Host: localhost:{port}\r\n")));
    entry.place.write(PREVIEW_STOP_PATH).await;
}

/// ポートがふさがっていても Deck は動き、空いたら待ち受ける。それまで切符は出さない。
#[tokio::test]
async fn the_entry_waits_for_its_port() {
    let place = Place::new().await;
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = taken.local_addr().unwrap();
    place
        .h
        .service
        .enable_preview_proxy(PreviewConfig {
            bind: addr,
            public_port: None,
            public_origin: None,
        })
        .unwrap();
    let entry = Entry {
        place,
        addr,
        release: Arc::default(),
    };
    let task = spawn_preview_proxy(entry.place.h.service.clone()).unwrap();
    entry.place.declare(&entry.place.dir, "exec sleep 1000");
    entry.place.approve(&entry.place.dir);
    assert!(!entry.place.write(PREVIEW_START_PATH).await.viewable);
    error(entry.open().await, ApiErrorKind::Conflict).await;
    drop(taken);
    timeout(Duration::from_secs(15), async {
        while entry.open().await.status() != StatusCode::OK {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("空いても待ち受けない");
    entry.enter().await;
    task.abort();
    entry.place.write(PREVIEW_STOP_PATH).await;
}
