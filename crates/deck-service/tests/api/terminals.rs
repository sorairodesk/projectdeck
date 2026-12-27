//! 作業場所で開くターミナル（#170）の口。だれが開けて、だれには開けないかを、本物の要求で確かめる。
//!
//! 端末は `setpriv` と `/proc` のある Linux でだけ開く。
#![cfg(target_os = "linux")]

use std::net::SocketAddr;
use std::path::Path;

use axum::extract::ConnectInfo;
use deck_service::{ApiToken, ClientAddr, ClientAddressListener, TailscaleIdentity};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::common::*;

const LONG: Duration = Duration::from_secs(20);
const ALICE: &str = "alice@example.com";
const HOST: &str = "127.0.0.1:18765";
const SAME: &str = "http://127.0.0.1:18765";

fn api_token() -> String {
    "0123456789abcdef".repeat(4)
}

struct Deck {
    h: Harness,
    session: SessionId,
    worktree: tempfile::TempDir,
    data: tempfile::TempDir,
}

/// 作業セッションが1つある Deck。端末のスイッチは切れている。
async fn deck_off() -> Deck {
    deck_in(harness()).await
}

async fn deck_in(h: Harness) -> Deck {
    deck_at(h, tempfile::tempdir().unwrap()).await
}

async fn deck_at(h: Harness, worktree: tempfile::TempDir) -> Deck {
    let data = tempfile::tempdir().unwrap();
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![worktree.path().to_path_buf()],
            bases: Default::default(),
        })
        .unwrap();
    h.service
        .enable_terminals(data.path(), Exclusions::for_home(h.home.path()))
        .unwrap();
    git_init(worktree.path());
    let session = h.start(SessionRole::Work, "work").await.session.id;
    place(&h, &session, SessionRole::Work, worktree.path());
    Deck {
        h,
        session,
        worktree,
        data,
    }
}

fn git_init(dir: &Path) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap();
    assert!(status.success());
}

/// セッションの作業フォルダを決める。
fn place(h: &Harness, id: &SessionId, role: SessionRole, dir: &Path) {
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(role);
    idle.cwd = Some(dir.display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);
}

/// トークンがあり、端末のスイッチも入っている Deck。
async fn deck() -> Deck {
    turned_on(deck_off().await).await
}

async fn turned_on(deck: Deck) -> Deck {
    deck.h
        .service
        .enable_api_token(ApiToken::new(&api_token()).unwrap())
        .unwrap();
    deck.switch(true, true).await;
    deck
}

/// 要求してくる相手の形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    Nobody,
    Bearer,
    Cookie,
    Tailscale,
}

/// `by` の資格だけを付けた要求。
fn ask(by: By, method: &str, path: &str, body: Option<serde_json::Value>) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST);
    request = match by {
        By::Nobody => request,
        By::Bearer => request.header(header::AUTHORIZATION, format!("Bearer {}", api_token())),
        By::Cookie => request.header(header::COOKIE, format!("deck_token={}", api_token())),
        By::Tailscale => request.header("tailscale-user-login", ALICE),
    };
    let mut request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    // 入口の後ろの、Tailscale Serve からの接続。
    let peer = ClientAddr::relayed(
        "127.0.0.1:40000".parse().unwrap(),
        "127.0.0.1:50000".parse().unwrap(),
    );
    request.extensions_mut().insert(ConnectInfo(peer));
    request
}

fn with(mut request: Request<Body>, name: &'static str, value: &str) -> Request<Body> {
    request.headers_mut().append(name, value.parse().unwrap());
    request
}

/// Deck の画面が送る形。
fn from_screen(by: By, method: &str, path: &str, body: Option<serde_json::Value>) -> Request<Body> {
    let request = with(ask(by, method, path, body), "x-deck-screen", "terminal");
    if method == "GET" {
        request
    } else {
        with(request, "origin", SAME)
    }
}

async fn text(response: Response) -> (StatusCode, String) {
    let status = response.status();
    (status, String::from_utf8(bytes(response).await).unwrap())
}

impl Deck {
    fn open_body(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "session": self.session.0, "cols": 80, "rows": 24 }))
    }

    async fn switch(&self, enabled: bool, agents: bool) -> TerminalList {
        let to = serde_json::json!({ "enabled": enabled, "agents": agents });
        let request = from_screen(By::Cookie, "PUT", terminal_paths::SETTINGS, Some(to));
        read(self.h.raw(request).await).await
    }

    /// 人かトークンとして開く。
    async fn open(&self, by: By) -> Response {
        let request = match by {
            By::Bearer => ask(by, "POST", terminal_paths::TERMINALS, self.open_body()),
            _ => from_screen(by, "POST", terminal_paths::TERMINALS, self.open_body()),
        };
        self.h.raw(request).await
    }

    async fn opened(&self, by: By) -> TerminalSummary {
        let response = self.open(by).await;
        let (status, body) = text(response).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        serde_json::from_str::<OpenedTerminal>(&body)
            .unwrap()
            .terminal
    }

    async fn list(&self, by: By) -> TerminalList {
        let request = match by {
            By::Bearer => ask(by, "GET", terminal_paths::TERMINALS, None),
            _ => from_screen(by, "GET", terminal_paths::TERMINALS, None),
        };
        read(self.h.raw(request).await).await
    }

    async fn close(&self, by: By, id: &str) -> (StatusCode, String) {
        let path = terminal_paths::CLOSE.replace("{id}", id);
        let request = match by {
            By::Bearer => ask(by, "POST", &path, None),
            _ => from_screen(by, "POST", &path, None),
        };
        text(self.h.raw(request).await).await
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.data.path().join("terminal-log.jsonl")).unwrap_or_default()
    }

    /// 本物の TCP で待ち受ける。
    async fn listen(&self) -> SocketAddr {
        self.serve(TcpListener::bind("127.0.0.1:0").await.unwrap())
    }

    /// 送る口を小さくして待ち受ける。画面が受け取らなければ、すぐに送る途中で止まる。
    async fn listen_narrow(&self) -> SocketAddr {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_send_buffer_size(4096).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        self.serve(socket.listen(16).unwrap())
    }

    fn serve(&self, listener: TcpListener) -> SocketAddr {
        let addr = listener.local_addr().unwrap();
        let app = self.h.app.clone();
        tokio::spawn(async move {
            axum::serve(
                ClientAddressListener::new(listener),
                app.into_make_service_with_connect_info::<ClientAddr>(),
            )
            .await
        });
        addr
    }
}

impl Drop for Deck {
    /// 開いたままの端末を、試験のあとに残さない。
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.data.path().join("terminal.json"));
    }
}

async fn refused(response: Response) -> String {
    error(response, ApiErrorKind::Forbidden).await.message
}

// ---- WebSocket につなぐ側 ----

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Screen {
    socket: Socket,
    /// 受け取った出力と、その次の位置。
    seen: Vec<u8>,
    position: u64,
    /// 文字の文。
    said: Vec<TerminalServerMessage>,
}

fn socket_request(
    addr: SocketAddr,
    id: &str,
    by: By,
    origins: &[&str],
) -> tokio_tungstenite::tungstenite::http::Request<()> {
    let path = terminal_paths::IO.replace("{id}", id);
    let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
    let headers = request.headers_mut();
    match by {
        By::Bearer => {
            let value = format!("Bearer {}", api_token());
            headers.insert("authorization", value.parse().unwrap());
        }
        By::Cookie => {
            let value = format!("deck_token={}", api_token());
            headers.insert("cookie", value.parse().unwrap());
        }
        By::Tailscale => {
            headers.insert("tailscale-user-login", ALICE.parse().unwrap());
        }
        By::Nobody => {}
    }
    for origin in origins {
        headers.append("origin", origin.parse().unwrap());
    }
    request
}

impl Screen {
    /// 人（Cookie）かトークンとしてつなぎ、`attach` を送る。
    async fn attach(
        addr: SocketAddr,
        id: &str,
        by: By,
        after: Option<u64>,
        max_bytes: Option<u32>,
    ) -> Self {
        let mut screen = Self::connect(addr, id, by).await;
        screen
            .tell(&TerminalClientMessage::Attach { after, max_bytes })
            .await;
        screen
    }

    /// 初めてつないで、打てるようにする。
    async fn fresh(addr: SocketAddr, id: &str, by: By) -> Self {
        let mut screen = Self::attach(addr, id, by, None, None).await;
        screen.until_replayed().await;
        screen.no_history().await;
        screen
    }

    /// 試験で打ったものを、動かした人のシェルの履歴に残さない。
    async fn no_history(&mut self) {
        self.type_in("unset HISTFILE; echo no-his''tory\n").await;
        self.until("no-history").await;
    }

    async fn connect(addr: SocketAddr, id: &str, by: By) -> Self {
        let origin = format!("http://{addr}");
        let origins: &[&str] = if by == By::Bearer { &[] } else { &[&origin] };
        let (socket, _) = connect_async(socket_request(addr, id, by, origins))
            .await
            .unwrap();
        Self::over(socket)
    }

    /// 受け取る口を小さくして、早く詰まるようにつなぐ。
    async fn connect_narrow(addr: SocketAddr, id: &str) -> Self {
        let tcp = tokio::net::TcpSocket::new_v4().unwrap();
        tcp.set_recv_buffer_size(4096).unwrap();
        let tcp = tcp.connect(addr).await.unwrap();
        // 打ったものを手元に溜めない。溜まったまま切ると、サービスに届く前に消える。
        tcp.set_nodelay(true).unwrap();
        let origin = format!("http://{addr}");
        let request = socket_request(addr, id, By::Cookie, &[&origin]);
        let tcp = MaybeTlsStream::Plain(tcp);
        let (socket, _) = tokio_tungstenite::client_async(request, tcp).await.unwrap();
        Self::over(socket)
    }

    /// 打ったものがサービスの機械に届くまで待つ。手元に残ったまま切ると、届く前に消える。
    async fn arrived(&self) {
        let MaybeTlsStream::Plain(tcp) = self.socket.get_ref() else {
            panic!("TLS ではつながない");
        };
        let port = format!(":{:04X}", tcp.local_addr().unwrap().port());
        let started = std::time::Instant::now();
        loop {
            // 列は、番号・手元の口・相手の口・状態・`送り残し:受け残し`（16進）…。
            let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
            let row = table
                .lines()
                .map(|row| row.split_whitespace().collect::<Vec<_>>())
                .find(|row| row[1].ends_with(&port))
                .unwrap();
            if row[4].starts_with("00000000:") {
                return;
            }
            assert!(started.elapsed() < LONG, "打ったものが届かない: {row:?}");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn over(socket: Socket) -> Self {
        Self {
            socket,
            seen: Vec::new(),
            position: 0,
            said: Vec::new(),
        }
    }

    async fn tell(&mut self, message: &TerminalClientMessage) {
        let text = serde_json::to_string(message).unwrap();
        self.socket.send(Message::Text(text.into())).await.unwrap();
    }

    async fn type_in(&mut self, typed: &str) {
        let typed = typed.as_bytes().to_vec();
        self.socket
            .send(Message::Binary(typed.into()))
            .await
            .unwrap();
    }

    /// 1つ受け取る。切れたら `false`。
    async fn step(&mut self) -> bool {
        let next = tokio::time::timeout(LONG, self.socket.next())
            .await
            .expect("何も届かない");
        match next {
            Some(Ok(Message::Binary(frame))) => {
                let (at, output) = frame.split_at(8);
                let at = u64::from_be_bytes(at.try_into().unwrap());
                if !self.seen.is_empty() {
                    assert_eq!(at, self.position, "途中が抜けた");
                }
                self.position = at + output.len() as u64;
                self.seen.extend(output);
                let position = self.position;
                self.tell(&TerminalClientMessage::Ack { position }).await;
                true
            }
            Some(Ok(Message::Text(text))) => {
                self.said.push(serde_json::from_str(&text).unwrap());
                true
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => true,
            Some(Ok(Message::Close(_) | Message::Frame(_)) | Err(_)) | None => false,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.seen).into_owned()
    }

    async fn until(&mut self, shown: &str) {
        while !self.text().contains(shown) {
            assert!(self.step().await, "{shown} の前に切れた: {}", self.text());
        }
    }

    async fn until_replayed(&mut self) {
        while !self.said.contains(&TerminalServerMessage::ReplayEnd) {
            assert!(self.step().await);
        }
    }

    /// 切れるまで受け取り、最後の文を返す。
    async fn last_words(&mut self) -> TerminalServerMessage {
        while self.step().await {}
        self.said.last().cloned().unwrap()
    }
}

fn closed_by(reason: TerminalCloseReason) -> impl Fn(&TerminalServerMessage) -> bool {
    move |message| matches!(message, TerminalServerMessage::Closed { reason: r, .. } if *r == reason)
}

// ---- だれが開けるか ----

#[tokio::test]
async fn nothing_opens_until_a_person_turns_it_on() {
    let deck = deck_off().await;
    // トークンのない Deck では、だれが何を付けても使えない。一覧はわけだけ。
    for by in [By::Nobody, By::Bearer, By::Cookie] {
        let list = deck.list(by).await;
        assert!(!list.available);
        assert!(list.reason.unwrap().contains("トークン"));
        assert_eq!(list.settings, None);
        refused(deck.open(by).await).await;
        let on = serde_json::json!({ "enabled": true, "agents": true });
        let request = from_screen(by, "PUT", terminal_paths::SETTINGS, Some(on));
        refused(deck.h.raw(request).await).await;
    }
    assert_eq!(deck.log(), "", "使えない Deck の要求で記録を埋めない");

    deck.h
        .service
        .enable_api_token(ApiToken::new(&api_token()).unwrap())
        .unwrap();
    for by in [By::Cookie, By::Bearer] {
        let list = deck.list(by).await;
        assert!(!list.available);
        assert!(list.reason.unwrap().contains("使わない設定"));
        refused(deck.open(by).await).await;
    }
    // トークンではスイッチを変えられない。画面の印を付けても同じ。
    let on = || Some(serde_json::json!({ "enabled": true, "agents": true }));
    for request in [
        ask(By::Bearer, "PUT", terminal_paths::SETTINGS, on()),
        from_screen(By::Bearer, "PUT", terminal_paths::SETTINGS, on()),
    ] {
        refused(deck.h.raw(request).await).await;
    }
    assert!(!deck.data.path().join("terminal.json").exists());

    let list = deck.switch(true, false).await;
    assert!(list.available);
    let settings = TerminalSettings {
        enabled: true,
        agents: false,
    };
    assert_eq!(list.settings, Some(settings));
    assert!(
        refused(deck.open(By::Bearer).await)
            .await
            .contains("エージェント")
    );
    let list = deck.list(By::Bearer).await;
    assert!(!list.available && list.settings.is_none());
    assert!(!deck.log().contains(r#""event":"opened""#));
    deck.opened(By::Cookie).await;
}

/// 待機の起動（`enable_terminals` を呼ばない）では、スイッチも変えられない。
#[tokio::test]
async fn a_standby_deck_has_no_terminals() {
    let h = harness();
    h.service
        .enable_api_token(ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let list = from_screen(By::Cookie, "GET", terminal_paths::TERMINALS, None);
    let list: TerminalList = read(h.raw(list).await).await;
    assert!(!list.available);
    assert!(list.reason.unwrap().contains("待機"));
    let on = serde_json::json!({ "enabled": true, "agents": true });
    let request = from_screen(By::Cookie, "PUT", terminal_paths::SETTINGS, Some(on));
    refused(h.raw(request).await).await;
    let body = serde_json::json!({ "session": "s", "cols": 1, "rows": 1 });
    let request = ask(By::Bearer, "POST", terminal_paths::TERMINALS, Some(body));
    refused(h.raw(request).await).await;
}

/// 人として通るのは、画面からの要求だけ。Tailscale の見出しは、本人の login で tailnet にいるすべての PC の
/// 要求に付くので、それだけでは人にしない。
#[tokio::test]
async fn a_person_is_someone_at_the_deck_screen() {
    let deck = deck().await;
    deck.h
        .service
        .enable_tailscale_identity(TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
    let addr = deck.listen().await;
    let kept = deck.opened(By::Tailscale).await;
    assert_eq!(kept.owner, TerminalOwner::Person);
    assert!(deck.log().contains(ALICE));

    let paths = [
        ("GET", terminal_paths::TERMINALS.to_string(), None),
        (
            "POST",
            terminal_paths::TERMINALS.to_string(),
            deck.open_body(),
        ),
        (
            "PUT",
            terminal_paths::SETTINGS.to_string(),
            Some(serde_json::json!({ "enabled": false, "agents": false })),
        ),
        ("POST", terminal_paths::CLOSE_ALL.to_string(), None),
        (
            "POST",
            terminal_paths::CLOSE.replace("{id}", &kept.id),
            None,
        ),
    ];
    for by in [By::Cookie, By::Tailscale] {
        for (method, path, body) in &paths {
            let bare = || ask(by, method, path, body.clone());
            let marked = || with(bare(), "x-deck-screen", "terminal");
            let mut wrong = vec![
                bare(),
                with(bare(), "origin", SAME),
                with(with(bare(), "x-deck-screen", "other"), "origin", SAME),
                with(marked(), "x-deck-screen", "terminal"),
                with(marked(), "origin", "http://127.0.0.1:3000"),
                with(marked(), "origin", "null"),
                with(with(marked(), "origin", SAME), "origin", SAME),
            ];
            if *method != "GET" {
                wrong.push(marked());
            }
            for request in wrong {
                let shown = format!("{by:?} {method} {path} {:?}", request.headers());
                let status = deck.h.raw(request).await.status();
                // 別のオリジンの Tailscale の見出しは、その前の認証で落ちる（401）。
                assert!(
                    status == StatusCode::FORBIDDEN
                        || by == By::Tailscale && status == StatusCode::UNAUTHORIZED,
                    "{shown}: {status}"
                );
            }
        }
    }
    // どれも効いていない。
    let list = deck.list(By::Cookie).await;
    assert!(list.available);
    assert_eq!(list.terminals.len(), 1);

    // WebSocket。画面は見出しを足せないので、`Origin` だけで見る。
    let same = format!("http://{addr}");
    let status = |by, origins: Vec<String>| {
        let id = kept.id.clone();
        async move {
            let origins: Vec<&str> = origins.iter().map(String::as_str).collect();
            match connect_async(socket_request(addr, &id, by, &origins)).await {
                Ok((_, response)) => response.status(),
                Err(SocketError::Http(response)) => response.status(),
                Err(error) => panic!("{error}"),
            }
        }
    };
    for origins in [
        vec![],
        vec!["http://127.0.0.1:3000".to_string()],
        vec!["null".to_string()],
        vec![same.clone(), same.clone()],
    ] {
        let got = status(By::Cookie, origins.clone()).await;
        assert_eq!(got.as_u16(), 403, "{origins:?}");
    }
    assert_eq!(status(By::Cookie, vec![same.clone()]).await.as_u16(), 101);
    assert_eq!(status(By::Nobody, vec![same.clone()]).await.as_u16(), 401);
    // トークンには、人の端末がないのと同じに見える。別のオリジンのページからなら断る。
    assert_eq!(status(By::Bearer, vec![]).await.as_u16(), 404);
    let other = vec!["http://127.0.0.1:3000".to_string()];
    assert_eq!(status(By::Bearer, other).await.as_u16(), 403);
}

/// トークンがあれば、ほかの印があってもトークンとして扱う。別のオリジンのページからは使えない。
#[tokio::test]
async fn a_token_is_a_token_whatever_else_comes_with_it() {
    let deck = deck().await;
    let bearer = format!("Bearer {}", api_token());
    let request = from_screen(
        By::Cookie,
        "POST",
        terminal_paths::TERMINALS,
        deck.open_body(),
    );
    let request = with(request, "authorization", &bearer);
    let opened: OpenedTerminal = {
        let (status, body) = text(deck.h.raw(request).await).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    assert_eq!(opened.terminal.owner, TerminalOwner::Token);
    for method in ["GET", "POST"] {
        let body = (method == "POST").then(|| deck.open_body()).flatten();
        let request = ask(By::Bearer, method, terminal_paths::TERMINALS, body);
        let request = with(request, "origin", "http://127.0.0.1:3000");
        refused(deck.h.raw(request).await).await;
    }
    assert_eq!(deck.list(By::Bearer).await.terminals.len(), 1);
}

/// 企画の mod の画面は、いくつかの書き込みをトークンなしで通せる。端末は通さない。
#[tokio::test]
async fn a_mod_page_cannot_reach_the_terminals() {
    let deck = deck().await;
    let pages = vec![PageMatch::Url(UrlPageMatch {
        origin: "http://127.0.0.1:3000".into(),
        path_prefix: "/".into(),
    })];
    let mods = SetProjectModRequest {
        enabled: true,
        config: ModConfig::UiPick(UiPickConfig { pages }),
    };
    let mods = serde_json::to_value(&mods).unwrap();
    let request = ask(By::Bearer, "POST", "/v2/projects/p/mods", Some(mods));
    let _: ProjectMod = read(deck.h.raw(request).await).await;
    let from_mod = |method, path, body| {
        let request = ask(By::Nobody, method, path, body);
        with(request, "origin", "http://127.0.0.1:3000")
    };
    // 自分の画面の文脈は、トークンなしで読める（mod は効いている）。
    let context = "/v2/ui-pick/context?url=http://127.0.0.1:3000/x";
    let _: PickContext = read(deck.h.raw(from_mod("GET", context, None)).await).await;
    for (method, path, body) in [
        ("GET", terminal_paths::TERMINALS, None),
        ("POST", terminal_paths::TERMINALS, deck.open_body()),
        ("POST", terminal_paths::CLOSE_ALL, None),
    ] {
        let request = with(from_mod(method, path, body), "x-deck-screen", "terminal");
        let status = deck.h.raw(request).await.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    assert!(deck.list(By::Cookie).await.terminals.is_empty());
}

/// トークンの要求からは、人の端末が見えない。ID を当てても、ないものと同じ答えになる。
#[tokio::test]
async fn a_token_cannot_tell_that_a_persons_terminal_exists() {
    let deck = deck().await;
    let mine = deck.opened(By::Cookie).await;
    let theirs = deck.opened(By::Bearer).await;
    let seen = deck.list(By::Bearer).await.terminals;
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].id, theirs.id);
    assert_eq!(deck.list(By::Cookie).await.terminals.len(), 2);

    let hidden = deck.close(By::Bearer, &mine.id).await;
    assert_eq!(hidden.0, StatusCode::NOT_FOUND);
    assert_eq!(hidden, deck.close(By::Bearer, "t-0").await);
    let request = ask(By::Bearer, "POST", terminal_paths::CLOSE_ALL, None);
    refused(deck.h.raw(request).await).await;
    assert_eq!(deck.list(By::Cookie).await.terminals.len(), 2);

    // 人は、トークンの端末も閉じられる。
    let closed = deck.close(By::Cookie, &theirs.id).await;
    assert_eq!(closed.0, StatusCode::NO_CONTENT, "{}", closed.1);
    let left = deck.list(By::Cookie).await.terminals;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, mine.id);
}

/// bot・Duet・クラウドのエージェントの窓口には、端末の道具も口もない。
#[tokio::test]
async fn no_agent_gateway_offers_a_terminal() {
    let deck = deck().await;
    // すべての窓口の道具（`GET /v2/mcp-scopes` は、窓口ごとに全部を並べる）。
    let request = ask(By::Bearer, "GET", mcp_scope_paths::MCP_SCOPES, None);
    let view: McpScopesView = read(deck.h.raw(request).await).await;
    let servers: HashSet<_> = view.tools.iter().map(|tool| tool.server).collect();
    for server in [
        McpCallServer::Dot,
        McpCallServer::Duet,
        McpCallServer::CloudTrack,
        McpCallServer::CloudBoard,
        McpCallServer::CloudAgent,
    ] {
        assert!(servers.contains(&server), "{server:?} の道具が並んでいない");
    }
    let about = |name: &str| {
        let name = name.to_lowercase();
        ["terminal", "shell", "pty", "tty"]
            .iter()
            .any(|word| name.contains(word))
    };
    for tool in &view.tools {
        assert!(!about(&tool.tool), "{:?} {}", tool.server, tool.tool);
    }
    // 統括 bot に実際に出る一覧でも同じ。
    let mcp_app = mcp_router(deck.h.service.clone());
    let reply = mcp(&mcp_app, "global", "tools/list", serde_json::json!({})).await;
    let tools = reply["result"]["tools"].as_array().unwrap();
    assert!(!tools.is_empty());
    for tool in tools {
        assert!(!about(tool["name"].as_str().unwrap()), "{tool}");
    }
    // 名前で呼んでも、ない。
    for name in ["open_terminal", "terminal"] {
        let params =
            serde_json::json!({ "name": name, "arguments": { "session": deck.session.0 } });
        let reply = mcp(&mcp_app, "global", "tools/call", params).await;
        assert!(
            reply["error"].is_object() || reply["result"]["isError"] == true,
            "{reply}"
        );
    }
    // 型の一覧（`Route`）にも入れない。
    assert!(Route::all().all(|route| !about(route.path())));

    // MCP の待ち受け（手元と、トンネルの先）に、画面の API の口はない。
    let cloud_app = cloud_router(deck.h.service.clone());
    for app in [&mcp_app, &cloud_app] {
        for (method, path, body) in [
            ("GET", terminal_paths::TERMINALS.to_string(), None),
            (
                "POST",
                terminal_paths::TERMINALS.to_string(),
                deck.open_body(),
            ),
            ("GET", terminal_paths::IO.replace("{id}", "t-0"), None),
        ] {
            let request = ask(By::Bearer, method, &path, body);
            let status = app.clone().oneshot(request).await.unwrap().status();
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
        }
    }
    assert!(deck.list(By::Cookie).await.terminals.is_empty());
}

// ---- どこで、いくつまで ----

#[tokio::test]
async fn it_opens_only_in_the_worktree_of_a_work_session() {
    let deck = deck_off().await;
    let elsewhere = deck.h.start(SessionRole::Work, "outside").await.session.id;
    let chat = deck.h.start(SessionRole::Chat, "chat").await.session.id;
    let deck = turned_on(deck).await;
    let h = &deck.h;
    let open = |session: &SessionId| {
        let body = serde_json::json!({ "session": session.0, "cols": 80, "rows": 24 });
        ask(By::Bearer, "POST", terminal_paths::TERMINALS, Some(body))
    };
    let outside = tempfile::tempdir().unwrap();
    place(h, &elsewhere, SessionRole::Work, outside.path());
    error(h.raw(open(&elsewhere)).await, ApiErrorKind::Forbidden).await;
    // 中に置いた、外を指すリンクも外。
    let link = deck.worktree.path().join("link");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    place(h, &elsewhere, SessionRole::Work, &link);
    error(h.raw(open(&elsewhere)).await, ApiErrorKind::Forbidden).await;
    // 片付いた worktree。
    let removed = deck.worktree.path().join("removed");
    place(h, &elsewhere, SessionRole::Work, &removed);
    error(h.raw(open(&elsewhere)).await, ApiErrorKind::NotFound).await;
    // 会話用のセッションと、見ているだけのセッションと、ないセッション。
    place(h, &chat, SessionRole::Chat, deck.worktree.path());
    error(h.raw(open(&chat)).await, ApiErrorKind::Forbidden).await;
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let external = SessionId("ext".into());
    error(h.raw(open(&external)).await, ApiErrorKind::Forbidden).await;
    let nowhere = SessionId("made-up-by-the-caller".into());
    error(h.raw(open(&nowhere)).await, ApiErrorKind::NotFound).await;
    // 相手の好きな文字列は、記録に入れない。
    assert!(!deck.log().contains("made-up-by-the-caller"));
    // 動かすコマンドは選べない。
    let mut body = deck.open_body().unwrap();
    body["command"] = "id".into();
    let request = ask(By::Bearer, "POST", terminal_paths::TERMINALS, Some(body));
    error(h.raw(request).await, ApiErrorKind::Invalid).await;
    // 版の切り替えの準備中。
    h.service.start_drain(60, false).unwrap();
    error(deck.open(By::Cookie).await, ApiErrorKind::Conflict).await;
    h.service.stop_drain().unwrap();

    assert!(deck.list(By::Cookie).await.terminals.is_empty());
    assert!(!deck.log().contains(r#""event":"opened""#));
    let opened = deck.opened(By::Bearer).await;
    assert_eq!(opened.session, deck.session);
}

/// 同時に来ても、上限を超えない。トークンの分が埋まっても、人の分は残る。
#[tokio::test]
async fn asking_all_at_once_does_not_get_past_the_limit() {
    let deck = Arc::new(deck().await);
    let many = |by: By| {
        let deck = deck.clone();
        async move {
            let asked: Vec<_> = (0..10)
                .map(|_| {
                    let deck = deck.clone();
                    tokio::spawn(async move { deck.open(by).await.status() })
                })
                .collect();
            let mut opened = 0;
            for asked in asked {
                match asked.await.unwrap() {
                    StatusCode::CREATED => opened += 1,
                    status => assert_eq!(status, StatusCode::CONFLICT),
                }
            }
            opened
        }
    };
    // トークンには、どちらの上限に当たったのかを言わない（人の端末の数が分かるため）。
    let full = |response| async { error(response, ApiErrorKind::Conflict).await.message };
    let limits = deck.list(By::Cookie).await.limits;
    assert_eq!((limits.per_host, limits.tokens_per_host), (4, 2));
    assert_eq!(many(By::Bearer).await, 2);
    let own = full(deck.open(By::Bearer).await).await;
    assert_eq!(many(By::Cookie).await, 2);
    assert_eq!(deck.list(By::Cookie).await.terminals.len(), 4);
    let theirs = deck.list(By::Bearer).await.terminals;
    let closed = deck.close(By::Bearer, &theirs[0].id).await;
    assert_eq!(closed.0, StatusCode::NO_CONTENT);
    deck.opened(By::Cookie).await;
    assert_eq!(full(deck.open(By::Bearer).await).await, own);

    let request = from_screen(By::Cookie, "POST", terminal_paths::CLOSE_ALL, None);
    assert_eq!(deck.h.raw(request).await.status(), StatusCode::NO_CONTENT);
    assert!(deck.list(By::Cookie).await.terminals.is_empty());
    assert_eq!(deck.log().matches(r#""closed":"asked_all""#).count(), 4);
}

// ---- つなぐ ----

#[tokio::test]
async fn a_screen_types_resizes_and_comes_back_to_where_it_was() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut screen = Screen::fresh(addr, &id, By::Cookie).await;
    assert!(matches!(
        &screen.said[0],
        TerminalServerMessage::Ready { terminal } if terminal.id == id && terminal.connected
    ));
    assert!(matches!(
        screen.said[1],
        TerminalServerMessage::ReplayStart { restart: true, .. }
    ));
    screen
        .tell(&TerminalClientMessage::Resize { cols: 91, rows: 37 })
        .await;
    screen
        .type_in("stty size; pwd -P; echo $DECK_TERMINAL-fir''st\n")
        .await;
    screen.until("1-first").await;
    let real = deck.worktree.path().canonicalize().unwrap();
    assert!(screen.text().contains("37 91"), "{}", screen.text());
    assert!(screen.text().contains(&real.display().to_string()));
    let position = screen.position;
    // 切れても動き続け、戻ると続きから届く。
    drop(screen);
    while deck.list(By::Cookie).await.terminals[0].connected {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut screen = Screen::attach(addr, &id, By::Cookie, Some(position), None).await;
    screen.until_replayed().await;
    assert_eq!(
        screen.said[1],
        TerminalServerMessage::ReplayStart {
            position,
            restart: false
        }
    );
    assert!(!screen.text().contains("1-first"));
    screen.type_in("echo sec''ond\n").await;
    screen.until("second").await;

    // 後からつないだ画面が取り、前の画面は切れる。
    let mut other = Screen::attach(addr, &id, By::Cookie, None, Some(1024)).await;
    assert_eq!(screen.last_words().await, TerminalServerMessage::Taken);
    other.until("second").await;
    assert!(deck.list(By::Cookie).await.terminals[0].connected);
    other.type_in("exit 7\n").await;
    assert_eq!(
        other.last_words().await,
        TerminalServerMessage::Closed {
            reason: TerminalCloseReason::Shell,
            code: Some(7),
        }
    );
    let log = deck.log();
    assert_eq!(log.matches(r#""event":"connected""#).count(), 3);
    assert!(log.contains(r#""closed":"shell""#) && log.contains(r#""code":7"#));
}

/// 流し直しが途中から始まるときは、全画面のプログラムに描き直させる（窓の大きさが変わった合図が届く）。
#[tokio::test]
async fn a_cut_replay_makes_full_screen_programs_draw_again() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut screen = Screen::fresh(addr, &id, By::Cookie).await;
    screen
        .type_in("trap 'echo dra''wn $(stty size)' WINCH; seq 2000; echo rea''dy\n")
        .await;
    screen.until("ready").await;
    drop(screen);
    let mut screen = Screen::attach(addr, &id, By::Cookie, None, Some(512)).await;
    screen.until_replayed().await;
    assert!(screen.seen.len() <= 512);
    screen.type_in("\n").await;
    // 最後の大きさは元のまま。
    screen.until("drawn 24 80").await;
}

/// 出力を受け取らずに返事だけをして、サービスを送る途中で止める。
async fn stuck_screen(addr: SocketAddr, id: &str) -> Screen {
    let mut stuck = Screen::connect_narrow(addr, id).await;
    stuck
        .tell(&TerminalClientMessage::Attach {
            after: None,
            max_bytes: None,
        })
        .await;
    stuck.no_history().await;
    stuck.type_in("yes\n").await;
    // 実際に送られた量より先の位置は、返事として数えられない。どこまで送られたかはこちらから見えないので、
    // 少しずつ進めるのをくり返す。
    for _ in 0..10 {
        for step in 1..=60 {
            let position = stuck.position + step * 100_000;
            stuck.tell(&TerminalClientMessage::Ack { position }).await;
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    }
    stuck
}

/// `stuck` が返事を続けている間に、切れたと記録される。
async fn is_cut(deck: &Deck, stuck: &mut Screen) {
    let started = std::time::Instant::now();
    while !deck.log().contains(r#""event":"disconnected""#) {
        assert!(started.elapsed() < LONG, "詰まった画面が切れない");
        let resize = TerminalClientMessage::Resize { cols: 80, rows: 24 };
        let text = serde_json::to_string(&resize).unwrap();
        let _ = stuck.socket.send(Message::Text(text.into())).await;
        // 同じ位置の返事は、受け取りが進んだことにならない。
        let position = stuck.position;
        let text = serde_json::to_string(&TerminalClientMessage::Ack { position }).unwrap();
        let _ = stuck.socket.send(Message::Text(text.into())).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 詰まっている画面も、取られたら打てなくなり、切れる。
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_screen_loses_the_terminal_too() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut stuck = stuck_screen(addr, &id).await;
    let mut screen = Screen::attach(addr, &id, By::Cookie, None, Some(0)).await;
    screen.until_replayed().await;
    screen.type_in("\u{3}").await;
    stuck.type_in("\ntouch stuck\n").await;
    screen.type_in("\necho no''w\n").await;
    screen.until("now").await;
    is_cut(&deck, &mut stuck).await;
    assert!(!deck.worktree.path().join("stuck").exists());
    assert!(deck.list(By::Cookie).await.terminals[0].connected);
}

/// 詰まっている画面のつながりは、端末が閉じたら残らない。
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_screen_is_cut_when_the_terminal_closes() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut stuck = stuck_screen(addr, &id).await;
    let closed = deck.close(By::Cookie, &id).await;
    assert_eq!(closed.0, StatusCode::NO_CONTENT);
    is_cut(&deck, &mut stuck).await;
}

/// 前の画面の打ち込みがシェルに読まれずに待っていても、次の画面はすぐ打てる。
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_paste_does_not_hold_the_next_screen() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let round = async || {
        let id = deck.opened(By::Cookie).await.id;
        let mut old = Screen::fresh(addr, &id, By::Cookie).await;
        old.type_in("stty raw -echo; echo rea''dy; sleep 2; cat\n")
            .await;
        old.until("ready").await;
        for _ in 0..3 {
            old.type_in(&"x".repeat(60_000)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut new = Screen::attach(addr, &id, By::Cookie, None, Some(0)).await;
        new.until_replayed().await;
        new.type_in("hello").await;
        // 前の画面は、切らずに、少しずつ受け取っているように見せる。
        let lingering = async {
            let mut position = old.position;
            loop {
                position += 1;
                let ack = serde_json::to_string(&TerminalClientMessage::Ack { position }).unwrap();
                let _ = old.socket.send(Message::Text(ack.into())).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        let typed = tokio::time::timeout(LONG, new.until("hello"));
        tokio::select! {
            typed = typed => typed.expect("次の画面が打てない"),
            () = lingering => {}
        }
    };
    // 起きるかどうかは順番の偶然で決まるので、いくつか並べる。
    tokio::join!(round(), round(), round(), round());
}

/// 下りだけを遅くする中継。
async fn slow_line(api: SocketAddr, bytes_per_second: usize) -> SocketAddr {
    let line = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = line.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((client, _)) = line.accept().await {
            let upstream = TcpStream::connect(api).await.unwrap();
            let (mut from_api, mut to_api) = upstream.into_split();
            let (mut from_client, mut to_client) = client.into_split();
            tokio::spawn(async move { tokio::io::copy(&mut from_client, &mut to_api).await });
            tokio::spawn(async move {
                let mut piece = vec![0; bytes_per_second / 50];
                while let Ok(read @ 1..) = from_api.read(&mut piece).await {
                    if to_client.write_all(&piece[..read]).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
        }
    });
    addr
}

/// 回線が遅いだけの画面には、残りの出力も、終わったわけも届く。
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_screen_hears_everything_to_the_end() {
    let deck = deck().await;
    let api = deck.listen().await;
    let line = slow_line(api, 125_000).await;

    let closing = async {
        let id = deck.opened(By::Cookie).await.id;
        let mut screen = Screen::fresh(line, &id, By::Cookie).await;
        screen
            .type_in("head -c 700000 /dev/zero | tr '\\0' a; echo; echo la''st; exit 3\n")
            .await;
        let last = screen.last_words().await;
        assert!(screen.text().contains("last"), "最後の行が届かない");
        let closed = TerminalServerMessage::Closed {
            reason: TerminalCloseReason::Shell,
            code: Some(3),
        };
        assert_eq!(last, closed);
    };
    let taking = async {
        let id = deck.opened(By::Cookie).await.id;
        let mut screen = Screen::fresh(line, &id, By::Cookie).await;
        screen.type_in("yes\n").await;
        while screen.seen.len() < 200_000 {
            assert!(screen.step().await);
        }
        let mut other = Screen::attach(api, &id, By::Cookie, None, Some(0)).await;
        other.until_replayed().await;
        assert_eq!(screen.last_words().await, TerminalServerMessage::Taken);
    };
    tokio::join!(closing, taking);
}

/// つなぐ前に閉じた端末は、出力を渡さずに、わけだけを返す。
#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_closed_before_attach_only_says_why() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut screen = Screen::connect(addr, &id, By::Cookie).await;
    deck.close(By::Cookie, &id).await;
    let attach = TerminalClientMessage::Attach {
        after: None,
        max_bytes: None,
    };
    screen.tell(&attach).await;
    let last = screen.last_words().await;
    assert!(closed_by(TerminalCloseReason::Asked)(&last), "{last:?}");
    assert_eq!(screen.said.len(), 1);
    assert!(screen.seen.is_empty());
}

/// 決まりに合わない相手は切る。
#[tokio::test]
async fn a_socket_that_breaks_the_rules_is_cut() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Bearer).await.id;
    // `attach` の前に打つ。
    let mut early = Screen::connect(addr, &id, By::Bearer).await;
    early.type_in("touch early\n").await;
    assert!(!early.step().await);
    // 何も送らない。
    let started = std::time::Instant::now();
    let mut quiet = Screen::connect(addr, &id, By::Bearer).await;
    assert!(!quiet.step().await);
    let waited = started.elapsed();
    assert!((4..15).contains(&waited.as_secs()), "{waited:?}");
    // 1回に送りすぎる。ちょうどなら届く。
    let mut large = Screen::fresh(addr, &id, By::Bearer).await;
    large
        .type_in(&format!("\n{}\n", ":".repeat(TERMINAL_INPUT_MAX_BYTES - 2)))
        .await;
    large
        .type_in(&"z".repeat(TERMINAL_INPUT_MAX_BYTES + 1))
        .await;
    while large.step().await {}
    // 知らない文。
    let mut odd = Screen::attach(addr, &id, By::Bearer, None, None).await;
    let message = Message::Text(r#"{"type":"run","command":"id"}"#.into());
    odd.socket.send(message).await.unwrap();
    while odd.step().await {}
    // 端末は残っている。
    let left = deck.list(By::Bearer).await.terminals;
    assert_eq!(left.len(), 1);
    assert!(!deck.worktree.path().join("early").exists());
}

/// シェルが読まない間に、空の文を送り続ける相手も切る（溜めるものが増え続けないように）。
#[tokio::test(flavor = "multi_thread")]
async fn empty_messages_do_not_pile_up() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Bearer).await.id;
    let mut screen = Screen::fresh(addr, &id, By::Bearer).await;
    screen
        .type_in("stty raw -echo; echo ra''w; sleep 60\n")
        .await;
    screen.until("raw").await;
    screen.type_in(&"z".repeat(TERMINAL_INPUT_MAX_BYTES)).await;
    let empty = || Message::Binary(Vec::new().into());
    // 切るまでに、打ち終わりと別れの文を待つ時間（あわせて3秒）がある。
    let started = std::time::Instant::now();
    while screen.socket.send(empty()).await.is_ok() {
        assert!(started.elapsed() < Duration::from_secs(10), "切られない");
    }
}

/// 送れなくなった WebSocket からも、先に届いていた文は全部読める。[`output_does_not_lose_what_was_typed`] の
/// 直しは、部品のこの動きに頼る。
///
/// 例外が1つある。相手が Ping を送った直後に切れると、部品は返す Pong を先に送ろうとして失敗し、そこで読むのを
/// やめる。ブラウザーは自分から Ping を送らない。
#[tokio::test]
async fn a_socket_that_cannot_send_can_still_be_read() {
    use axum::extract::ws::{Message as Said, WebSocketUpgrade};

    const SAID: usize = 100;
    let (cut, was_cut) = tokio::sync::oneshot::channel::<()>();
    let (count, counted) = tokio::sync::oneshot::channel();
    let hands = Arc::new(Mutex::new(Some((was_cut, count))));
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(async move |upgrade: WebSocketUpgrade| {
            let (was_cut, count) = hands.lock().unwrap().take().unwrap();
            upgrade.on_upgrade(async move |mut socket| {
                // 相手が読まないまま切るものを、先に送っておく（切れ方が、出力の途中と同じになる）。
                socket.send(Said::Text("x".into())).await.unwrap();
                was_cut.await.unwrap();
                while socket.send(Said::Text("x".into())).await.is_ok() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                let mut read = 0;
                while let Some(Ok(Said::Binary(_))) = socket.recv().await {
                    read += 1;
                }
                count.send(read).unwrap();
            })
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (mut socket, _) = connect_async(format!("ws://{addr}/")).await.unwrap();
    // 1回にまとめて書く。小さく分けると、カーネルが後ろの分を手元に残し、切ったときに捨てる。
    for _ in 0..SAID {
        let said = Message::Binary(b"typed".to_vec().into());
        socket.feed(said).await.unwrap();
    }
    socket.flush().await.unwrap();
    drop(socket);
    cut.send(()).unwrap();
    let read = tokio::time::timeout(LONG, counted).await.unwrap().unwrap();
    assert_eq!(read, SAID);
}

/// 端末の画面の切れ方。
#[derive(Clone, Copy, Debug)]
enum Cut {
    /// 回線ごと切れる。
    Drop,
    /// 切ると言ったまま、溜まった出力は受け取らない（遅い回線で画面を閉じたとき）。
    Close,
}

/// 出力が流れ続ける端末に何度もつなぎ、サービスが送っている途中に `typed` を打ってすぐ切る。返すのは、切れた
/// と片付くまでの時間。
///
/// 切れたことに、送る側と受ける側のどちらが先に気づくかは、選ぶ順の偶然で決まる。送る側をいつも書き込みの
/// 途中で止めておき、打つのと切るのをサービスに一度に見せて（試験と同じスレッドで動く）、ほとんどの回を送る側
/// からにする。
///
/// `how` が [`Cut::Close`] なら、受ける側だけが切れたと分かり、送る側は止まったままになる。
///
/// 打つまで出力のない端末にも使う（[`output_does_not_hold_back_a_long_paste`]）。そのときは、打ったものへの返事で
/// 送る側が止まる。
async fn cut_while_flowing(
    deck: &Deck,
    addr: SocketAddr,
    id: &str,
    how: Cut,
    typed: impl IntoIterator<Item = Vec<String>>,
) -> Vec<Duration> {
    let mut waits = Vec::new();
    for typed in typed {
        let mut screen = Screen::connect_narrow(addr, id).await;
        let attach = TerminalClientMessage::Attach {
            after: None,
            max_bytes: Some(0),
        };
        screen.tell(&attach).await;
        screen.until_replayed().await;
        // 受け取らずに待ち、送る側を止める。端末の出力も溜まりきるまで待つ。
        tokio::time::sleep(Duration::from_millis(50)).await;
        for typed in typed {
            screen.type_in(&typed).await;
        }
        screen.arrived().await;
        let _closing = match how {
            Cut::Drop => {
                drop(screen);
                None
            }
            Cut::Close => {
                screen.socket.send(Message::Close(None)).await.unwrap();
                Some(screen)
            }
        };
        let cut = std::time::Instant::now();
        while deck.list(By::Cookie).await.terminals[0].connected {
            assert!(cut.elapsed() < LONG, "切れた画面が片付かない");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        waits.push(cut.elapsed());
    }
    waits
}

/// 打ったものを `typed` に書く端末に、最後の行を打ち、届いたところで `typed` の中身を返す。
async fn all_typed(deck: &Deck, addr: SocketAddr, id: &str) -> String {
    let mut screen = Screen::attach(addr, id, By::Cookie, None, Some(0)).await;
    screen.until_replayed().await;
    screen.type_in("last\n").await;
    let file = deck.worktree.path().join("typed");
    let started = std::time::Instant::now();
    loop {
        let got = std::fs::read_to_string(&file).unwrap();
        if got.ends_with("last\n") {
            return got;
        }
        assert!(started.elapsed() < LONG, "最後の行が届かない");
        // 受け取り続けて、端末を止めない。
        assert!(screen.step().await);
    }
}

/// 出力が流れている最中に、打ってすぐ切れても、届いていた分は全部シェルに渡る（#1725）。
#[tokio::test]
async fn output_does_not_lose_what_was_typed() {
    const ROUNDS: usize = 40;
    let deck = deck().await;
    let addr = deck.listen_narrow().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut screen = Screen::fresh(addr, &id, By::Cookie).await;
    // 打ったものをそのまま書くだけにして、シェルの行の編集の都合を入れない。
    screen
        .type_in("stty -echo; yes & echo rea''dy; exec cat > typed\n")
        .await;
    screen.until("ready").await;
    drop(screen);
    // 1行を2つの文に分けて打つ。
    let rounds = (0..ROUNDS).map(|round| vec![format!("{round}"), " end\n".to_owned()]);
    cut_while_flowing(&deck, addr, &id, Cut::Drop, rounds).await;
    let got = all_typed(&deck, addr, &id).await;
    let lines: Vec<_> = (0..ROUNDS).map(|round| format!("{round} end")).collect();
    let lost = lines
        .iter()
        .filter(|line| !got.lines().any(|at| at == *line));
    let lost = lost.count();
    let all = lines.join("\n") + "\nlast\n";
    assert_eq!(got, all, "{ROUNDS}回のうち、{lost}回分が失われた");
}

/// 読みながら画面にも書くものに長く打って切れても、届いていた分は全部渡る（#1725）。出力がはけないと、
/// 相手は書く途中で止まり、打ち込みも読めない。だから渡し終えるまで、切れた画面のために出力を止めない。1回の出力は
/// 1.2MBで、見せ先に溜まる分（256KB）より多い。
#[tokio::test]
async fn output_does_not_hold_back_a_long_paste() {
    const ROUNDS: usize = 10;
    const LINES: usize = 300;
    for how in [Cut::Close, Cut::Drop] {
        let deck = deck().await;
        let addr = deck.listen_narrow().await;
        let id = deck.opened(By::Cookie).await.id;
        let mut screen = Screen::fresh(addr, &id, By::Cookie).await;
        // 1行読むごとに4KB書く。裏で流し続けると、重い機械では行を読む番が回らず、渡し終える前に1秒が過ぎる。
        screen
            .type_in(
                "stty -echo; p=$(printf %4096s); echo rea''dy; \
                 while IFS= read -r l; do echo \"$l\" >&3; printf %s \"$p\"; done 3>typed\n",
            )
            .await;
        screen.until("ready").await;
        drop(screen);
        // 1回に24KB。短いと、切れる前にカーネルが全部受け取ることが多く、止まっても失われない。
        let paste = |round| -> String {
            (0..LINES)
                .map(|line| format!("{round:03} {line:03} {}\n", "x".repeat(71)))
                .collect()
        };
        let rounds = (0..ROUNDS).map(|round| vec![paste(round)]);
        cut_while_flowing(&deck, addr, &id, how, rounds).await;
        let got = all_typed(&deck, addr, &id).await;
        let all: String = (0..ROUNDS).map(paste).collect();
        let (got, sent) = (got.trim_end_matches("last\n"), all.len());
        assert!(
            got == all,
            "{how:?}：{sent}バイトのうち{}だけ届いた",
            got.len()
        );
    }
}

/// 出力の最中に切れたあと、シェルが打ち込みを読まなくても、端末に打つ口を持ち続けない。待つのは1秒まで。
#[tokio::test]
async fn unread_input_does_not_hold_the_terminal_after_a_cut() {
    const ROUNDS: usize = 12;
    let deck = deck().await;
    let addr = deck.listen_narrow().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut screen = Screen::fresh(addr, &id, By::Cookie).await;
    screen
        .type_in("stty raw -echo; yes & echo rea''dy; exec sleep 60\n")
        .await;
    screen.until("ready").await;
    drop(screen);
    let rounds = (0..ROUNDS).map(|_| vec!["x".repeat(30_000)]);
    let waits = cut_while_flowing(&deck, addr, &id, Cut::Drop, rounds).await;
    println!("切れてから片付くまで: {waits:?}");
    // 決めた時間は1秒。重い機械のための余裕を足す。
    let longest = waits.iter().max().unwrap();
    assert!(*longest < Duration::from_secs(3), "{waits:?}");
}

/// 返事をしなくなった相手は、45秒で切れたことにする。
#[tokio::test]
async fn a_silent_screen_counts_as_gone() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut screen = Screen::attach(addr, &id, By::Cookie, None, None).await;
    screen.until_replayed().await;
    let connected = || async { deck.list(By::Cookie).await.terminals[0].connected };
    assert!(connected().await);
    // ここから先は受け取らないので、ping にも返事をしない。時計だけを進める。
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(40)).await;
    assert!(connected().await);
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(!connected().await);
    drop(screen);
}

/// 裏で返事だけしていれば、何も打たなくてもつながったまま。
#[tokio::test]
async fn a_screen_that_answers_stays_connected() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let id = deck.opened(By::Cookie).await.id;
    let mut screen = Screen::attach(addr, &id, By::Cookie, None, None).await;
    screen.until_replayed().await;
    let answering = tokio::spawn(async move { while screen.step().await {} });
    tokio::time::pause();
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        // 実際の通信が届く間をあける。
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(30)))
            .await
            .unwrap();
    }
    assert!(deck.list(By::Cookie).await.terminals[0].connected);
    answering.abort();
}

/// 入口（deck-entry）と同じ中継を通してもつながる：初めに PROXY の行を送り、あとは中を見ずに流す。端末の
/// 出力に圧縮は掛けない。
///
/// deck-entry の crate は使わない。使うと、入口だけを変えたときにも、この crate の試験が全部動く
/// （`.github/scripts/ci_scope.py`）。
#[tokio::test]
async fn it_works_behind_the_entry_without_compression() {
    let deck = deck().await;
    let api = deck.listen().await;
    let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = entry.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut client, peer) = entry.accept().await.unwrap();
        let mut upstream = TcpStream::connect(api).await.unwrap();
        let line = format!(
            "PROXY TCP4 {} {} {} {}\r\n",
            peer.ip(),
            addr.ip(),
            peer.port(),
            addr.port()
        );
        upstream.write_all(line.as_bytes()).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    });

    let id = deck.opened(By::Cookie).await.id;
    let origin = format!("http://{addr}");
    let mut request = socket_request(addr, &id, By::Cookie, &[&origin]);
    let headers = request.headers_mut();
    headers.insert("accept-encoding", "gzip, br".parse().unwrap());
    headers.insert(
        "sec-websocket-extensions",
        "permessage-deflate".parse().unwrap(),
    );
    let (socket, response) = connect_async(request).await.unwrap();
    for name in ["sec-websocket-extensions", "content-encoding"] {
        assert!(!response.headers().contains_key(name), "{name}");
    }
    let mut screen = Screen::over(socket);
    screen
        .tell(&TerminalClientMessage::Attach {
            after: None,
            max_bytes: None,
        })
        .await;
    screen.no_history().await;
    screen.type_in("echo thr''ough\n").await;
    screen.until("through").await;
}

// ---- スイッチと知らせ ----

#[tokio::test]
async fn turning_it_off_closes_what_is_open() {
    let deck = deck().await;
    let addr = deck.listen().await;
    let mine = deck.opened(By::Cookie).await.id;
    let theirs = deck.opened(By::Bearer).await.id;
    let mut my_screen = Screen::fresh(addr, &mine, By::Cookie).await;
    let mut their_screen = Screen::attach(addr, &theirs, By::Bearer, None, None).await;
    their_screen.until_replayed().await;
    // エージェントの分だけを切る。答えが返ったときには、もう閉じている。
    let list = deck.switch(true, false).await;
    assert_eq!(list.terminals.len(), 1);
    assert_eq!(list.terminals[0].id, mine);
    let off = closed_by(TerminalCloseReason::SwitchedOff);
    assert!(off(&their_screen.last_words().await));
    my_screen.type_in("echo sti''ll\n").await;
    my_screen.until("still").await;
    // 全部を切る。
    let list = deck.switch(false, true).await;
    assert!(!list.available && list.terminals.is_empty());
    assert!(off(&my_screen.last_words().await));
    refused(deck.open(By::Cookie).await).await;
}

/// ntfy へ送った本文。
#[derive(Default)]
struct Sent(Mutex<Vec<String>>);

impl CommandRunner for Sent {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        panic!("本文は標準入力で渡す");
    }

    fn run_input(&self, _: &str, _: &[&str], input: &[u8]) -> Result<CommandOutput, SourceError> {
        let body = String::from_utf8(input.to_vec()).unwrap();
        self.0.lock().unwrap().push(body);
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

#[tokio::test]
async fn only_what_an_agent_opens_is_announced() {
    use deck_service::{Notifications, NtfySettings};

    for detail in [false, true] {
        let deck = deck().await;
        let sent = Arc::new(Sent::default());
        let settings = NtfySettings {
            server: "https://ntfy.sh".into(),
            topic: "deck-test".into(),
            token_file: None,
            detail,
            click: None,
            delay: Duration::ZERO,
        };
        let notifications = Notifications::in_memory(Some(settings), sent.clone());
        deck.h
            .service
            .enable_notifications(Arc::new(notifications))
            .unwrap();
        deck.opened(By::Cookie).await;
        let opened = deck.opened(By::Bearer).await;
        let started = std::time::Instant::now();
        while sent.0.lock().unwrap().is_empty() {
            assert!(started.elapsed() < LONG);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let bodies = sent.0.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1, "{bodies:?}");
        assert!(bodies[0].contains("エージェントが端末を開きました"));
        assert_eq!(bodies[0].contains(&format!("PC：{}", opened.host)), detail);
        assert!(!bodies[0].contains(&opened.id));
    }
}

/// Deck の画面は、別のサイトの枠に入れられない（枠の中で「開く」を押させられないように）。
#[tokio::test]
async fn every_page_refuses_to_be_framed_by_another_site() {
    let deck = deck().await;
    let web = tempfile::tempdir().unwrap();
    std::fs::create_dir(web.path().join("web")).unwrap();
    for name in ["index.html", "web/index.html"] {
        std::fs::write(web.path().join(name), "<!doctype html>").unwrap();
    }
    let app = router_with_web(deck.h.service.clone(), Some(web.path().to_path_buf()));
    for path in ["/", "/web/", "/web/index.html", "/login", "/none"] {
        let request = ask(By::Nobody, "GET", path, None);
        let response = app.clone().oneshot(request).await.unwrap();
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(
            policy.contains("frame-ancestors 'self'") || policy.contains("frame-ancestors 'none'")
        );
    }
}

// ---- 中身を外へ出さない ----

/// 目印は、打った文字と出力の両方に出る。
const TYPED: &str = "terminal-secret";

fn files_with_marker(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_with_marker(&path));
        } else if std::fs::read(&path)
            .is_ok_and(|text| text.windows(TYPED.len()).any(|at| at == TYPED.as_bytes()))
        {
            found.push(path);
        }
    }
    found
}

/// 打った文字も出力も、つないだ画面のほかには出ない。標準エラーまで見るので、下の試験を別のプロセスで動かす。
#[test]
fn what_happens_in_a_terminal_stays_there() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "terminals::typing_a_secret", "--ignored"])
        .args(["--nocapture", "--test-threads=1"])
        .output()
        .unwrap();
    for text in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(text);
        assert!(!text.contains(TYPED), "{text}");
    }
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1 passed"), "{stdout}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "what_happens_in_a_terminal_stays_there が、別のプロセスで動かす"]
async fn typing_a_secret() {
    let kept = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(StoreLocation {
        database: kept.path().join("deck.sqlite3"),
        backup_dir: kept.path().join("backups"),
    })
    .unwrap();
    let h = harness_with(store);
    h.service.poll_works().unwrap();
    let deck = turned_on(deck_in(h).await).await;

    let addr = deck.listen().await;
    let events = ask(By::Bearer, "GET", "/v2/events", None);
    let mut events = deck.h.raw(events).await.into_body();
    let id = deck.opened(By::Bearer).await.id;
    let mut screen = Screen::fresh(addr, &id, By::Bearer).await;
    screen
        .type_in(&format!("echo {TYPED} | tr a-z A-Z\n"))
        .await;
    screen.until(&TYPED.to_uppercase()).await;
    screen.type_in(&format!("{TYPED}\n")).await;
    screen.until("not found").await;
    screen.type_in("exit\n").await;
    screen.last_words().await;

    let request = ask(By::Bearer, "GET", "/v2/state", None);
    let (_, state) = text(deck.h.raw(request).await).await;
    assert!(!state.contains(TYPED));
    while let Ok(Some(Ok(frame))) =
        tokio::time::timeout(Duration::from_millis(500), events.frame()).await
    {
        let data = frame.into_data().unwrap_or_default();
        assert!(!String::from_utf8_lossy(&data).contains(TYPED));
    }
    assert!(deck.log().contains(r#""event":"closed""#));
    for dir in [kept.path(), deck.data.path(), deck.h.home.path()] {
        assert_eq!(files_with_marker(dir), Vec::<PathBuf>::new());
    }
}

/// 正しくないトークンの付いた要求は、画面の印があっても人とみなさない。トークンの要求にもならない。
/// 画面からの要求は、Cookie でも Tailscale の利用者でも今までどおり開ける（#1711）。
#[tokio::test]
async fn a_request_with_a_wrong_token_is_nobody() {
    let deck = deck().await;
    deck.h
        .service
        .enable_tailscale_identity(TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
    for by in [By::Cookie, By::Tailscale] {
        let open = || from_screen(by, "POST", terminal_paths::TERMINALS, deck.open_body());
        for wrong in ["Bearer wrong", "Basic d3Jvbmc6d3Jvbmc="] {
            let sent = deck.h.raw(with(open(), "authorization", wrong)).await;
            error(sent, ApiErrorKind::Forbidden).await;
        }
        assert_eq!(deck.h.raw(open()).await.status(), StatusCode::CREATED);
    }
}

/// bot を止めても、開いているターミナルは残る。bot の実行には数えないので、停止済みを妨げもしない
/// （docs/github.md の「停止済みが言えること」と、止める前の確かめの文に書いてある。#1712）。
#[tokio::test]
async fn stopping_the_bot_leaves_the_terminals_open() {
    let deck = deck().await;
    let terminal = deck.opened(By::Bearer).await;
    let addr = deck.listen().await;
    let mut screen = Screen::fresh(addr, &terminal.id, By::Bearer).await;
    screen.type_in("kept=before; echo re''ady\n").await;
    screen.until("ready").await;
    let status = || deck.h.service.bot_status().unwrap();
    let pause = status().command(deck_api::BotOperation::Pause, "p1".into(), None);
    let body = serde_json::to_value(&pause).unwrap();
    let sent = deck
        .h
        .raw(ask(By::Bearer, "POST", "/v2/bot-control", Some(body)))
        .await;
    assert_eq!(sent.status(), StatusCode::OK);
    let end = std::time::Instant::now() + LONG;
    while status().phase != deck_api::BotPhase::Paused {
        assert!(std::time::Instant::now() < end, "停止済みにならない");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(status().unresolved.is_empty());
    // 閉じ始めた端末は、一覧に残っていてもつなげない。つないで、前と同じシェルが返事をするのを見る。
    let mut again = Screen::attach(addr, &terminal.id, By::Bearer, None, None).await;
    again.type_in("echo sa''me-$kept\n").await;
    again.until("same-before").await;
}

/// 前の Codex が残っているかもしれないフォルダでは、終わったと確かめるまで開けない（#90）。
#[tokio::test]
async fn a_guarded_folder_opens_no_terminal() {
    use crate::executor_guards::{Guarded, assert_guarded};
    let worktree = tempfile::tempdir().unwrap();
    let (guard, h) = Guarded::on(&worktree.path().to_string_lossy());
    let deck = turned_on(deck_at(h, worktree).await).await;
    assert_guarded(deck.open(By::Bearer).await).await;
    guard.lift(&deck.h);
    let id = deck.opened(By::Bearer).await.id;
    deck.close(By::Bearer, &id).await;
}
