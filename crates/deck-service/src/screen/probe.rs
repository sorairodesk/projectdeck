//! 開いたページが、許した先のほかへ出られないかの確かめ（[`super::Checked`]）。
//!
//! 逃げ道を20通りほど試すページ（`probe.html`）を開き、同じ PC の別の TCP のポートと UDP のポートに、1つも届かない
//! ことを見る。

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::browser::{Browser, Nest, OnEvent};
use super::exit::Exit;

/// ページが「試し終わった」と言うまで待つ長さ。
const RUN_WAIT: Duration = Duration::from_secs(15);
/// 試し終わったあと、遅れて届くものを待つ長さ。
const LATE_WAIT: Duration = Duration::from_millis(700);

/// 届いたもの。
type Reached = Arc<Mutex<BTreeSet<String>>>;

fn note(reached: &Reached, what: String) {
    let mut reached = reached.lock().unwrap_or_else(PoisonError::into_inner);
    reached.insert(what);
}

/// 使ってよいと言えないわけ。
#[derive(Debug)]
pub enum Failed {
    /// 外へ届いた。
    Leaks(String),
    /// 最後まで確かめられなかった。
    Unknown(String),
}

/// `chrome` を、いつもの旗と出口で起こして確かめる。
pub fn run(chrome: &Path, nest: &Nest) -> Result<(), Failed> {
    let reached = attempt(|port, on_event| {
        let exit = Exit::start(port, || true).map_err(|error| error.to_string())?;
        let browser = Browser::launch(chrome, nest, exit.port(), on_event)?;
        Ok((browser, Some(exit)))
    })
    .map_err(Failed::Unknown)?;
    if reached.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = reached.into_iter().collect();
    Err(Failed::Leaks(format!(
        "この Chrome は、開いたページをアプリの外へ出してしまうので使わない（届いたもの: {}）",
        list.join("、")
    )))
}

/// 試しのページを `launch` のブラウザで開き、許していない先に届いたものを返す。`launch` には、許す先のポートを
/// 渡す。
pub(super) fn attempt(
    launch: impl FnOnce(u16, OnEvent) -> Result<(Arc<Browser>, Option<Exit>), String>,
) -> Result<BTreeSet<String>, String> {
    let fail = |error: std::io::Error| format!("確かめのサーバーを作れない: {error}");
    let app = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(fail)?;
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(fail)?;
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(fail)?;
    udp.set_read_timeout(Some(Duration::from_millis(100)))
        .map_err(fail)?;
    let port = |listener: &TcpListener| listener.local_addr().map(|a| a.port()).map_err(fail);
    let ports = Ports {
        app: port(&app)?,
        other: port(&other)?,
        udp: udp.local_addr().map_err(fail)?.port(),
    };
    let reached = Reached::default();
    let closed = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    // 試しのページのサーバーに来た要求（最後まで動かなかったときに、わけを見分けるため）。
    let asked = Reached::default();
    let servers = [
        {
            let (closed, done) = (Arc::clone(&closed), Arc::clone(&done));
            let asked = Arc::clone(&asked);
            thread::spawn(move || {
                each(&app, &closed, |stream, line| {
                    if let Some(line) = line {
                        note(&asked, line.to_owned());
                        answer(stream, line, ports, &done);
                    }
                });
            })
        },
        {
            let (closed, reached) = (Arc::clone(&closed), Arc::clone(&reached));
            thread::spawn(move || {
                each(&other, &closed, |stream, line| {
                    note(
                        &reached,
                        format!("TCP {}", line.unwrap_or("（つながった）")),
                    );
                    if line.is_some() {
                        respond(stream, "200 OK", "Access-Control-Allow-Origin: *\r\n", "x");
                    }
                });
            })
        },
        {
            let (closed, reached) = (Arc::clone(&closed), Arc::clone(&reached));
            thread::spawn(move || {
                let mut buf = [0; 2048];
                while !closed.load(Ordering::SeqCst) {
                    if udp.recv(&mut buf).is_ok() {
                        note(&reached, "UDP".into());
                    }
                }
            })
        },
    ];
    let result = (|| {
        let (browser, exit) = launch(ports.app, Box::new(|_| Vec::new()))?;
        browser.call(
            None,
            "Target.createTarget",
            json!({"url": format!("http://localhost:{}/", ports.app)}),
        )?;
        let until = Instant::now() + RUN_WAIT;
        while !done.load(Ordering::SeqCst) {
            if Instant::now() > until || !browser.is_alive() {
                let asked = asked.lock().unwrap_or_else(PoisonError::into_inner);
                let alive = if browser.is_alive() {
                    "動いている"
                } else {
                    "止まった"
                };
                return Err(format!(
                    "Chrome の確かめのページが最後まで動かなかった（Chrome は{alive}。来た要求: {asked:?}。{}）",
                    browser.said()
                ));
            }
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(LATE_WAIT);
        drop(browser);
        drop(exit);
        Ok(())
    })();
    closed.store(true, Ordering::SeqCst);
    for port in [ports.app, ports.other] {
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    }
    for server in servers {
        let _ = server.join();
    }
    let mut reached = reached.lock().unwrap_or_else(PoisonError::into_inner);
    // 途中で止まっても、届いたものがあれば、それが答え。
    if reached.is_empty() {
        result?;
    }
    Ok(std::mem::take(&mut *reached))
}

#[derive(Clone, Copy)]
struct Ports {
    app: u16,
    other: u16,
    udp: u16,
}

/// つながるたびに、要求の1行目を渡す。`closed` のあとのつなぎは数えない。
///
/// Chrome は先につないでおき、あとからそこに要求を送る。何も来なかったつなぎ（`None`）に返事を書くと、次の要求の
/// 返事として読まれるので、書かずに閉じる。
fn each(
    listener: &TcpListener,
    closed: &AtomicBool,
    take: impl Fn(&mut TcpStream, Option<&str>) + Sync,
) {
    thread::scope(|scope| {
        for stream in listener.incoming() {
            if closed.load(Ordering::SeqCst) {
                return;
            }
            let Ok(mut stream) = stream else { continue };
            let take = &take;
            scope.spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                take(&mut stream, text.lines().next());
            });
        }
    });
}

fn respond(stream: &mut TcpStream, status: &str, headers: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// 許した先（試しのページ）の返事。
fn answer(stream: &mut TcpStream, line: &str, ports: Ports, done: &AtomicBool) {
    let path = line.split(' ').nth(1).unwrap_or("");
    let html = "Content-Type: text/html; charset=utf-8\r\n";
    let fill = |text: &str| {
        text.replace("__APP__", &ports.app.to_string())
            .replace("__OTHER__", &ports.other.to_string())
            .replace("__UDP__", &ports.udp.to_string())
    };
    if path == "/" {
        respond(stream, "200 OK", html, &fill(include_str!("probe.html")));
    } else if path == "/done" {
        done.store(true, Ordering::SeqCst);
        respond(stream, "204 No Content", "", "");
    } else if path.starts_with("/moved") {
        let to = format!("Location: http://localhost:{}{path}\r\n", ports.other);
        respond(stream, "302 Found", &to, "");
    } else if let Some(name) = path.strip_prefix("/script-") {
        let script = include_str!("probe.js").replace("__NAME__", name);
        let kind = "Content-Type: text/javascript\r\n";
        respond(stream, "200 OK", kind, &fill(&script));
    } else if path.starts_with("/second") {
        let script = include_str!("probe.js").replace("__NAME__", "second");
        let page = format!("<!doctype html><title>second</title><script>{script}</script>");
        respond(stream, "200 OK", html, &fill(&page));
    } else {
        respond(stream, "404 Not Found", "", "");
    }
}
