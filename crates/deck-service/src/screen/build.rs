//! dev server が `/.deck-build` で返す、いま配っている画面の組み立ての様子（docs/worktree-hooks.md）。

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// 返事の本文の上限。知らない道のりに HTML を返すサーバー（Vite など）と見分けるため、小さくしてある。
const BODY_MAX: usize = 1024;
/// 頭も含めて読む上限。
const READ_MAX: u64 = 9 * 1024;
/// 聞くのにかけてよい時間。
const ASK_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Build {
    /// 約束の版。今は 1 だけ。
    deck_build: u32,
    /// いま配っている画面の組み立ての名前。
    #[serde(default)]
    pub id: String,
    pub state: BuildState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    /// 今のソースの画面。
    Ready,
    /// ソースが変わったのに、まだ組み立てが始まっていない。
    Stale,
    Building,
    Failed,
}

/// つながらないか、返事が終わらなかった。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Silent;

/// `port` の dev server に聞く。この道のりを持たないアプリでは `None`。
pub fn ask(port: u16) -> Result<Option<Build>, Silent> {
    let until = Instant::now() + ASK_WAIT;
    let mut stream = [
        IpAddr::from(Ipv4Addr::LOCALHOST),
        IpAddr::from(Ipv6Addr::LOCALHOST),
    ]
    .into_iter()
    .find_map(|ip| {
        TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(500)).ok()
    })
    .ok_or(Silent)?;
    stream
        .set_write_timeout(Some(ASK_WAIT))
        .map_err(|_| Silent)?;
    // 1.0 で聞くと、本文が区切り（chunked）なしで届き、終わるとつなぎが切れる。
    write!(
        stream,
        "GET /.deck-build HTTP/1.0\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|_| Silent)?;
    let mut answer = Vec::new();
    let mut piece = [0; 1024];
    while (answer.len() as u64) < READ_MAX && !is_whole(&answer) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return Err(Silent);
        }
        match stream.read(&mut piece) {
            Ok(0) => break,
            Ok(n) => answer.extend_from_slice(&piece[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Silent),
        }
    }
    if answer.is_empty() {
        return Err(Silent);
    }
    Ok(read(&answer))
}

/// 終わりまで届いたか（返したあとも、つなぎを切らないサーバーがある）。
fn is_whole(answer: &[u8]) -> bool {
    let Some((head, body)) = split(answer) else {
        return false;
    };
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok());
    length.is_some_and(|length: usize| body.len() >= length)
}

fn split(answer: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = answer.windows(4).position(|at| at == b"\r\n\r\n")?;
    Some((&answer[..end], &answer[end + 4..]))
}

fn read(answer: &[u8]) -> Option<Build> {
    let (head, body) = split(answer)?;
    let status = std::str::from_utf8(head).ok()?.split(' ').nth(1)?;
    if status != "200" || body.len() > BODY_MAX {
        return None;
    }
    let build: Build = serde_json::from_slice(body).ok()?;
    (build.deck_build == 1).then_some(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_agreed_answer_is_read() {
        let answer = |status: &str, body: &str| {
            read(format!("HTTP/1.1 {status}\r\nX: y\r\n\r\n{body}").as_bytes())
        };
        let ready = r#"{"deck_build":1,"id":"7-1","state":"ready"}"#;
        assert_eq!(answer("200 OK", ready).unwrap().state, BuildState::Ready);
        assert_eq!(answer("404 Not Found", ready), None);
        // 知らない道のりにも画面を返すサーバー、知らない版、知らない様子。
        for body in [
            "<!doctype html><title>アプリ</title>",
            r#"{"deck_build":2,"id":"7-1","state":"ready"}"#,
            r#"{"deck_build":1,"id":"7-1","state":"asleep"}"#,
            r#"{"id":"7-1","state":"ready"}"#,
        ] {
            assert_eq!(answer("200 OK", body), None, "{body}");
        }
        let long = format!("{ready}{}", " ".repeat(BODY_MAX));
        assert_eq!(answer("200 OK", &long), None);
        assert_eq!(read(b"HTTP/1.1 200 OK\r\n"), None);
    }

    /// 返事の途中で待たせるサーバー・つながらないポートは、「この道のりを持たない」とは分ける。
    #[test]
    fn a_silent_server_does_not_hold_us() {
        let asked = |answer: &'static str| {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = server.local_addr().unwrap().port();
            let serving = std::thread::spawn(move || {
                let (mut stream, _) = server.accept().unwrap();
                stream.write_all(answer.as_bytes()).unwrap();
                // 聞いた側が切るまで、つないだままにする。
                let _ = stream.read_to_end(&mut Vec::new());
            });
            let began = Instant::now();
            let got = ask(port);
            assert!(began.elapsed() < ASK_WAIT + Duration::from_secs(1));
            serving.join().unwrap();
            got
        };
        assert_eq!(asked(""), Err(Silent));
        assert_eq!(asked("HTTP/1.1 200 OK\r\n\r\n{"), Err(Silent));
        assert_eq!(
            asked("HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\nno"),
            Ok(None)
        );
        let ready = "HTTP/1.1 200 OK\r\ncontent-length: 43\r\n\r\n\
                     {\"deck_build\":1,\"id\":\"7-1\",\"state\":\"ready\"}";
        assert_eq!(asked(ready).unwrap().unwrap().id, "7-1");
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        assert_eq!(ask(port), Err(Silent));
    }
}
