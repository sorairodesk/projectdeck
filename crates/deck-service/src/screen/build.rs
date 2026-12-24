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

/// `port` の dev server に聞く。返さないアプリでは `None`。
pub fn ask(port: u16) -> Option<Build> {
    let until = Instant::now() + ASK_WAIT;
    let mut stream = [
        IpAddr::from(Ipv4Addr::LOCALHOST),
        IpAddr::from(Ipv6Addr::LOCALHOST),
    ]
    .into_iter()
    .find_map(|ip| {
        TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(500)).ok()
    })?;
    stream.set_write_timeout(Some(ASK_WAIT)).ok()?;
    // 1.0 で聞くと、本文が区切り（chunked）なしで届き、終わるとつなぎが切れる。
    write!(
        stream,
        "GET /.deck-build HTTP/1.0\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut answer = Vec::new();
    let mut piece = [0; 1024];
    while (answer.len() as u64) < READ_MAX {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match stream.read(&mut piece) {
            Ok(0) | Err(_) => break,
            Ok(n) => answer.extend_from_slice(&piece[..n]),
        }
    }
    read(&answer)
}

fn read(answer: &[u8]) -> Option<Build> {
    let end = answer.windows(4).position(|at| at == b"\r\n\r\n")?;
    let (head, body) = (&answer[..end], &answer[end + 4..]);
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

    #[test]
    fn a_silent_server_does_not_hold_us() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let began = Instant::now();
        assert_eq!(ask(silent.local_addr().unwrap().port()), None);
        assert!(began.elapsed() < ASK_WAIT + Duration::from_secs(1));
    }
}
