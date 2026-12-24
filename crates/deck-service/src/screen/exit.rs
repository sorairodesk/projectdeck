//! ブラウザの出口。許した1つの dev server へだけつなぎ、ほかは全部断る。
//!
//! Chrome には、loopback も含めて全部の通信をここへ通す旗を付ける（[`super::browser`]）。つなぐ先は要求から
//! 決めない：宛先が `localhost:<dev server のポート>` かを確かめるだけで、つなぐのはいつも
//! `127.0.0.1:<そのポート>`（だめなら、人のプレビューと同じく `[::1]` の同じポート）。だから、宛先の読み違いがあっても、ほかのポートには届かない。
//!
//! 転送（リダイレクト）は、ブラウザが新しい要求として送り直すので、同じ所で止まる。

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

/// 要求の頭の長さの上限。
const HEAD_MAX: usize = 64 * 1024;
/// 要求の頭を待つ長さ。
const HEAD_WAIT: Duration = Duration::from_secs(10);
/// 同時につなぐ数の上限。
const CONNECTIONS_MAX: usize = 256;
/// 覚えておく、断った宛先の数と長さ。
const DENIED_MAX: usize = 50;
const DENIED_CHARS: usize = 120;

/// 断った宛先（道のりと問い合わせは除く）と、その回数。
pub type Denied = BTreeMap<String, u32>;

struct Shared {
    /// 許す宛先のポート。
    target: u16,
    running: Box<dyn Fn() -> bool + Send + Sync>,
    denied: Mutex<Denied>,
    connections: AtomicUsize,
    closed: AtomicBool,
}

/// 手放すと、待ち受けをやめる。
pub struct Exit {
    port: u16,
    shared: Arc<Shared>,
}

impl Exit {
    /// `127.0.0.1` の空いたポートで待ち受ける。`running` は、dev server が今も動いているか。
    pub fn start(
        target: u16,
        running: impl Fn() -> bool + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            target,
            running: Box::new(running),
            denied: Mutex::default(),
            connections: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        });
        let accepting = Arc::clone(&shared);
        thread::Builder::new()
            .name("deck-screen-exit".into())
            .spawn(move || accept(&listener, &accepting))?;
        Ok(Self { port, shared })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// 前に聞いたあとに断った宛先。
    pub fn take_denied(&self) -> Denied {
        std::mem::take(&mut *lock(&self.shared.denied))
    }
}

impl Drop for Exit {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        // 待っている `accept` を起こす。
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    for client in listener.incoming() {
        if shared.closed.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut client) = client else {
            // ファイルの番号が足りないなどのとき、空回りしない。
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        if shared.connections.fetch_add(1, Ordering::SeqCst) >= CONNECTIONS_MAX {
            let _ = refuse(&mut client, "503 Service Unavailable");
            shared.connections.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let served = Arc::clone(shared);
        let spawned = thread::Builder::new()
            .name("deck-screen-exit".into())
            .spawn(move || {
                let _ = serve(client, &served);
                served.connections.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn refuse(client: &mut TcpStream, status: &str) -> io::Result<()> {
    write!(
        client,
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

/// 1つの要求。`path` は `CONNECT` なら `None`。
struct Asked<'a> {
    method: &'a str,
    authority: &'a str,
    path: Option<&'a str>,
}

/// 要求の1行目。プロキシへの形（絶対 URL か `CONNECT`）でなければ `None`。
fn parse(line: &str) -> Option<Asked<'_>> {
    let mut parts = line.split(' ');
    let (method, url, version) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !version.starts_with("HTTP/1.") || method.is_empty() {
        return None;
    }
    if method == "CONNECT" {
        return Some(Asked {
            method,
            authority: url,
            path: None,
        });
    }
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    Some(Asked {
        method,
        authority,
        path: Some(path),
    })
}

fn serve(mut client: TcpStream, shared: &Shared) -> io::Result<()> {
    client.set_read_timeout(Some(HEAD_WAIT))?;
    let mut head = Vec::new();
    let mut buf = [0; 4096];
    let end = loop {
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        if head.len() > HEAD_MAX {
            return refuse(&mut client, "431 Request Header Fields Too Large");
        }
        let n = client.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
    };
    client.set_read_timeout(None)?;
    let Ok(text) = std::str::from_utf8(&head[..end]) else {
        return refuse(&mut client, "403 Forbidden");
    };
    let mut lines = text.split("\r\n");
    let Some(asked) = lines.next().and_then(parse) else {
        return refuse(&mut client, "403 Forbidden");
    };
    if !asked
        .authority
        .eq_ignore_ascii_case(&format!("localhost:{}", shared.target))
    {
        note_denied(shared, asked.authority);
        return refuse(&mut client, "403 Forbidden");
    }
    if !(shared.running)() {
        return refuse(&mut client, "503 Service Unavailable");
    }
    let Ok(mut server) = TcpStream::connect((Ipv4Addr::LOCALHOST, shared.target))
        .or_else(|_| TcpStream::connect((Ipv6Addr::LOCALHOST, shared.target)))
    else {
        return refuse(&mut client, "502 Bad Gateway");
    };
    match asked.path {
        None => client.write_all(b"HTTP/1.1 200 OK\r\n\r\n")?,
        Some(path) => {
            let slash = if path.starts_with('/') { "" } else { "/" };
            let mut out = format!("{} {slash}{path} HTTP/1.1\r\n", asked.method);
            for line in lines.filter(|line| !line.is_empty()) {
                let name = line.split(':').next().unwrap_or("").trim();
                // 1つの接続で1つの要求だけにする。
                if ![
                    "connection",
                    "keep-alive",
                    "proxy-connection",
                    "proxy-authorization",
                ]
                .iter()
                .any(|own| name.eq_ignore_ascii_case(own))
                {
                    out.push_str(line);
                    out.push_str("\r\n");
                }
            }
            out.push_str("Connection: close\r\n\r\n");
            server.write_all(out.as_bytes())?;
        }
    }
    server.write_all(&head[end..])?;
    pipe(client, server)
}

/// どちらかが閉じるまで、両方向に流す。
fn pipe(mut client: TcpStream, mut server: TcpStream) -> io::Result<()> {
    let (mut from, mut to) = (client.try_clone()?, server.try_clone()?);
    let sending = thread::Builder::new()
        .name("deck-screen-exit".into())
        .spawn(move || {
            let _ = io::copy(&mut from, &mut to);
            // ブラウザが閉じたら、流し続ける応答（SSE）も終わらせる。
            let _ = to.shutdown(Shutdown::Both);
        })?;
    let _ = io::copy(&mut server, &mut client);
    let _ = client.shutdown(Shutdown::Both);
    let _ = sending.join();
    Ok(())
}

/// 宛先を、エラーの一覧に出す形にする。`user:password@` は残さず、伏せてから切る。
pub fn told(authority: &str) -> String {
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = crate::redact::redacted(host).to_ascii_lowercase();
    super::text::cut(&host, DENIED_CHARS)
}

fn note_denied(shared: &Shared, authority: &str) {
    let host = told(authority);
    let mut denied = lock(&shared.denied);
    if denied.len() < DENIED_MAX || denied.contains_key(&host) {
        let count = denied.entry(host).or_default();
        *count = count.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 受けた要求の頭と本文を覚えて、`answer` を返すサーバー。
    fn server(answer: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
        serving(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(), answer)
    }

    fn serving(listener: TcpListener, answer: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
        let port = listener.local_addr().unwrap().port();
        let got = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&got);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                stream
                    .set_read_timeout(Some(Duration::from_millis(100)))
                    .unwrap();
                let mut bytes = Vec::new();
                let _ = stream.read_to_end(&mut bytes);
                lock(&seen).push(String::from_utf8_lossy(&bytes).into_owned());
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        (port, got)
    }

    fn ask(exit: &Exit, request: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, exit.port())).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi";

    #[test]
    fn passes_requests_to_the_one_server() {
        let (port, got) = server(OK);
        let exit = Exit::start(port, || true).unwrap();
        let answer = ask(
            &exit,
            &format!(
                "POST http://LocalHost:{port}/a?b=1 HTTP/1.1\r\nHost: localhost:{port}\r\n\
                 Proxy-Connection: keep-alive\r\nContent-Length: 3\r\n\r\nxyz"
            ),
        );
        assert_eq!(answer, OK);
        let got = lock(&got).join("");
        assert!(got.starts_with("POST /a?b=1 HTTP/1.1\r\n"), "{got}");
        assert!(got.ends_with("Connection: close\r\n\r\nxyz"), "{got}");
        assert!(!got.contains("Proxy-Connection"), "{got}");
        // 道のりのない URL は `/`。
        ask(
            &exit,
            &format!("GET http://localhost:{port}?q HTTP/1.1\r\n\r\n"),
        );
        // WebSocket は CONNECT で来る。
        let answer = ask(
            &exit,
            &format!("CONNECT localhost:{port} HTTP/1.1\r\n\r\nraw"),
        );
        assert_eq!(answer, format!("HTTP/1.1 200 OK\r\n\r\n{OK}"));
        assert!(exit.take_denied().is_empty());
    }

    /// IPv6 の loopback だけで待つ dev server も開ける。
    #[test]
    fn a_server_on_ipv6_is_reached() {
        let Ok(listener) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else {
            println!("この PC には IPv6 がない");
            return;
        };
        let (port, _) = serving(listener, OK);
        let exit = Exit::start(port, || true).unwrap();
        let request = format!("GET http://localhost:{port}/ HTTP/1.1\r\n\r\n");
        assert_eq!(ask(&exit, &request), OK);
    }

    #[test]
    fn a_long_place_is_hidden_before_the_cut() {
        let key = ["ghp_a1B2", "c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"].concat();
        let place = format!("{}.{key}.example", "a".repeat(DENIED_CHARS - 10));
        assert!(!told(&place).contains("ghp"));
        assert_eq!(told("a:b@Example.com:443"), "example.com:443");
    }

    #[test]
    fn refuses_every_other_place() {
        let (port, got) = server(OK);
        let (other, reached) = server(OK);
        let exit = Exit::start(port, || true).unwrap();
        for authority in [
            format!("localhost:{other}"),
            format!("127.0.0.1:{port}"),
            format!("[::1]:{port}"),
            format!("0.0.0.0:{port}"),
            format!("100.64.0.1:{port}"),
            format!("localhost.:{port}"),
            format!("user@localhost:{port}"),
            format!("localhost:{port}@evil.example"),
            format!("localhost:0{port}"),
            format!("localhost:{port} "),
            "localhost".to_owned(),
            "example.com:443".to_owned(),
            String::new(),
        ] {
            for request in [
                format!("GET http://{authority}/x HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
                format!("CONNECT {authority} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
            ] {
                let answer = ask(&exit, &request);
                assert!(answer.starts_with("HTTP/1.1 403 "), "{request}: {answer}");
            }
        }
        for broken in [
            format!("GET /x HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
            format!("GET https://localhost:{port}/x HTTP/1.1\r\n\r\n"),
            format!("GET ftp://localhost:{port}/x HTTP/1.1\r\n\r\n"),
            format!("GET http:\\\\localhost:{port}/x HTTP/1.1\r\n\r\n"),
            format!("GET http://localhost:{port}/x\r\n\r\n"),
            format!("GET\thttp://localhost:{port}/x HTTP/1.1\r\n\r\n"),
            "\r\n\r\n".to_owned(),
        ] {
            let answer = ask(&exit, &broken);
            assert!(answer.starts_with("HTTP/1.1 403 "), "{broken}: {answer}");
        }
        assert!(lock(&got).is_empty() && lock(&reached).is_empty());
        let denied = exit.take_denied();
        assert_eq!(denied[&format!("localhost:{other}")], 2);
        assert!(
            !denied.keys().any(|host| host.contains("user@")),
            "{denied:?}"
        );
        assert!(exit.take_denied().is_empty());
    }

    /// 1つの接続で、2つ目の要求の宛先を変えても、ほかのポートには届かない。
    #[test]
    fn a_second_request_on_the_same_connection_goes_nowhere_else() {
        let (port, _) = server(OK);
        let (other, reached) = server(OK);
        let exit = Exit::start(port, || true).unwrap();
        ask(
            &exit,
            &format!(
                "GET http://localhost:{port}/ HTTP/1.1\r\n\r\n\
                 GET http://localhost:{other}/secret HTTP/1.1\r\n\r\n"
            ),
        );
        assert!(lock(&reached).is_empty());
    }

    #[test]
    fn a_stopped_server_and_a_huge_head_are_refused() {
        let (port, got) = server(OK);
        let exit = Exit::start(port, || false).unwrap();
        let answer = ask(
            &exit,
            &format!("GET http://localhost:{port}/ HTTP/1.1\r\n\r\n"),
        );
        assert!(answer.starts_with("HTTP/1.1 503 "), "{answer}");
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, exit.port())).unwrap();
        let _ = stream.write_all(&vec![b'a'; HEAD_MAX + 8192]);
        let _ = stream.read_to_end(&mut Vec::new());
        assert!(lock(&got).is_empty());
        let address = (Ipv4Addr::LOCALHOST, exit.port());
        drop(exit);
        let gone = (0..50).any(|_| {
            thread::sleep(Duration::from_millis(20));
            TcpStream::connect(address).is_err()
        });
        assert!(gone, "手放しても待ち受けている");
    }
}
