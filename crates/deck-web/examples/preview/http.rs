//! 待ち受け：`/web/` は組み立てた物、[`BUILD_PATH`] は組み立ての状態、ほかは見本のサーバーへ中継する。
//! 1つの接続で1つの要求だけを受ける（`Connection: close`）。

use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::build::{Builder, View};

/// いま配っている画面が、どの組み立てのものか。
///
/// `{"deck_build":1,"id":"…","state":"ready|building|stale|failed"}`。`id` はいま配っている画面のもので、
/// 組み立てごとに変わる（組み立て中と失敗のあとは前のもの、まだ1度も済んでいなければ空）。`stale` は、
/// ソースが変わったのにまだ組み立てが始まっていないこと。
pub const BUILD_PATH: &str = "/.deck-build";

/// 要求の頭の長さの上限。
const HEAD_MAX: usize = 64 * 1024;
/// 要求の頭を待つ長さ。
const HEAD_WAIT: Duration = Duration::from_secs(10);
/// 返事のあと、読み捨てる本文を待つ長さと、大きさの上限。
const LEFT_WAIT: Duration = Duration::from_secs(1);
const LEFT_MAX: u64 = 8 * 1024 * 1024;

pub fn serve(listener: &TcpListener, builder: &Arc<Builder>) {
    for stream in listener.incoming().flatten() {
        let builder = Arc::clone(builder);
        thread::spawn(move || {
            let _ = answer(stream, &builder);
        });
    }
}

/// 要求の頭と、一緒に届いた本文の頭。
struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    rest: Vec<u8>,
}

impl Request {
    fn read(stream: &mut TcpStream) -> io::Result<Option<Self>> {
        stream.set_read_timeout(Some(HEAD_WAIT))?;
        let mut head = Vec::new();
        let mut buf = [0; 4096];
        let end = loop {
            if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                break at;
            }
            let n = stream.read(&mut buf)?;
            if n == 0 || head.len() > HEAD_MAX {
                return Ok(None);
            }
            head.extend_from_slice(&buf[..n]);
        };
        stream.set_read_timeout(None)?;
        let text = String::from_utf8_lossy(&head[..end]);
        let mut lines = text.split("\r\n");
        let mut first = lines.next().unwrap_or("").split(' ');
        let (Some(method), Some(target)) = (first.next(), first.next()) else {
            return Ok(None);
        };
        if !target.starts_with('/') {
            return Ok(None);
        }
        Ok(Some(Self {
            method: method.into(),
            target: target.into(),
            headers: lines
                .filter_map(|line| line.split_once(':'))
                .map(|(name, value)| (name.trim().to_lowercase(), value.trim().into()))
                .collect(),
            rest: head[end + 4..].to_vec(),
        }))
    }

    fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(found, _)| found == name)
            .map_or("", |(_, value)| value)
    }
}

fn answer(mut stream: TcpStream, builder: &Builder) -> io::Result<()> {
    let Some(request) = Request::read(&mut stream)? else {
        return reply(&mut stream, "400 Bad Request", &[], b"", false);
    };
    let (path, query) = match request.target.split_once('?') {
        Some((path, query)) => (path, format!("?{query}")),
        None => (request.target.as_str(), String::new()),
    };
    let head = request.method == "HEAD";
    match path {
        BUILD_PATH => {
            let (id, state) = builder.state();
            let body = serde_json::json!({"deck_build": 1, "id": id, "state": state}).to_string();
            let kind = [("Content-Type", "application/json")];
            reply(&mut stream, "200 OK", &kind, body.as_bytes(), head)
        }
        "/" | "/web" => {
            let to = format!("/web/{query}");
            reply(&mut stream, "302 Found", &[("Location", &to)], b"", head)
        }
        _ if path.starts_with("/web/") => web(&mut stream, builder, &request, path),
        _ => match builder.served() {
            Some(served) => relay(stream, &request, served.api),
            None => building(&mut stream, "見本のサーバーはまだ動いていない", head),
        },
    }
}

/// 組み立てた物。画面そのもの（`index.html`）を開いたときは、失敗していればそのわけを見せる。
fn web(stream: &mut TcpStream, builder: &Builder, request: &Request, path: &str) -> io::Result<()> {
    let head = request.method == "HEAD";
    let Some(rel) = file_in_web(path) else {
        return reply(stream, "404 Not Found", &[], b"", head);
    };
    let page = rel == Path::new("index.html");
    let served = match builder.view() {
        View::Page(served) => served,
        View::Building(what) => return building(stream, what, head),
        View::Failed(why) if page => {
            let body = shell("組み立てに失敗した", &why);
            return html(stream, "500 Internal Server Error", &body, head);
        }
        View::Failed(_) => match builder.served() {
            Some(served) => served,
            None => return reply(stream, "404 Not Found", &[], b"", head),
        },
    };
    let file = served.web.join(&rel);
    // 同じ組み立ての物なら、ブラウザが持っている分を使わせる。
    let tag = format!("\"{}\"", served.id);
    if !page && request.header("if-none-match") == tag && file.is_file() {
        return reply(stream, "304 Not Modified", &[("ETag", &tag)], b"", head);
    }
    let zipped = request.header("accept-encoding").contains("gzip");
    let zipped = zipped.then(|| fs::read(file.with_added_extension("gz")).ok());
    let zipped = zipped.flatten();
    let encoding = zipped.is_some();
    let Some(body) = zipped.or_else(|| fs::read(&file).ok()) else {
        return reply(stream, "404 Not Found", &[], b"", head);
    };
    let kind = match rel.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "json" | "webmanifest" => "application/json",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    };
    let mut headers = vec![("Content-Type", kind), ("Vary", "Accept-Encoding")];
    if !page {
        headers.push(("ETag", &tag));
    }
    if encoding {
        headers.push(("Content-Encoding", "gzip"));
    }
    reply(stream, "200 OK", &headers, &body, head)
}

/// `/web/` の下の道のりを、置き場所からの相対の道のりにする。外へ出るものは `None`。
fn file_in_web(path: &str) -> Option<PathBuf> {
    let rel = path.strip_prefix("/web/")?;
    // 配る物の名前は英数字と `.`・`-`・`_` だけなので、`%` の付いた道のりは読み替えずに断る。
    if rel.contains(['%', '\\', '\0']) {
        return None;
    }
    let mut out = PathBuf::from(rel);
    if rel.is_empty() || rel.ends_with('/') {
        out.push("index.html");
    }
    out.components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then_some(out)
}

fn building(stream: &mut TcpStream, what: &str, head: bool) -> io::Result<()> {
    let body = shell("組み立て中", what);
    html(stream, "503 Service Unavailable", &body, head)
}

/// 知らせの画面。済んだら出し直すように、見えているあいだだけ自分で読み直す（隠れたタブが読み直し続けると、
/// だれも見ていないプレビューが止まらない）。
fn shell(title: &str, text: &str) -> String {
    let text = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<!doctype html><html lang=\"ja\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\">\
         <title>{title}</title>\
         <script>setInterval(()=>document.hidden||location.reload(),3000)</script>\
         <style>:root{{color-scheme:light dark}}body{{font:16px/1.6 system-ui;margin:24px}}\
         pre{{white-space:pre-wrap;overflow-wrap:anywhere;font-size:13px}}</style>\
         <h1>{title}</h1><pre>{text}</pre></html>"
    )
}

fn html(stream: &mut TcpStream, status: &str, body: &str, head: bool) -> io::Result<()> {
    let kind = [("Content-Type", "text/html; charset=utf-8")];
    reply(stream, status, &kind, body.as_bytes(), head)
}

fn reply(
    stream: &mut TcpStream,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    head: bool,
) -> io::Result<()> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes())?;
    if !head {
        stream.write_all(body)?;
    }
    // 読んでいない本文を残して閉じると、相手が返事を読む前に接続が切れる。
    stream.shutdown(Shutdown::Write)?;
    stream.set_read_timeout(Some(LEFT_WAIT))?;
    io::copy(&mut stream.take(LEFT_MAX), &mut io::sink()).map(drop)
}

/// 見本のサーバーへ中継する。画面と API はここでは同じオリジンだが、サービスは `Origin` と `Host` の合わない
/// 書き込みを断るので、このオリジンから来たものは、サービスのオリジンから来たものとして渡す。
fn relay(mut client: TcpStream, request: &Request, port: u16) -> io::Result<()> {
    let Ok(mut upstream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else {
        return reply(&mut client, "502 Bad Gateway", &[], b"", false);
    };
    let own = format!("http://{}", request.header("host"));
    let mut out = format!(
        "{} {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n",
        request.method, request.target
    );
    for (name, value) in &request.headers {
        match name.as_str() {
            "host" | "connection" | "keep-alive" => {}
            "origin" if *value == own => {
                out.push_str(&format!("origin: http://127.0.0.1:{port}\r\n"))
            }
            _ => out.push_str(&format!("{name}: {value}\r\n")),
        }
    }
    out.push_str("\r\n");
    upstream.write_all(out.as_bytes())?;
    upstream.write_all(&request.rest)?;
    let (mut from, mut to) = (client.try_clone()?, upstream.try_clone()?);
    let sending = thread::spawn(move || {
        let _ = io::copy(&mut from, &mut to);
        // 相手が閉じたら、流し続ける応答（SSE）も終わらせる。
        let _ = to.shutdown(Shutdown::Both);
    });
    let _ = io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(Shutdown::Both);
    let _ = sending.join();
    Ok(())
}
