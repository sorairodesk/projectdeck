//! dev server が `/.deck-build` で返す、いま配っている画面の組み立ての様子（docs/worktree-hooks.md）。

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

/// 返事の本文の上限。
const BODY_MAX: usize = 1024;
/// 返事の頭の上限。
const HEAD_MAX: usize = 16 * 1024;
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
    loop {
        if let Some(judged) = judge(&answer, false) {
            return judged;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return Err(Silent);
        }
        match stream.read(&mut piece) {
            Ok(0) => return judge(&answer, true).unwrap_or(Err(Silent)),
            Ok(n) => answer.extend_from_slice(&piece[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Silent),
        }
    }
}

/// ここまでに届いた返事で決まるなら、その答え。返したあともつなぎを切らないサーバーがあるので、終わりを待たずに
/// 決める。`ended` は、つなぎが切れたか。
fn judge(answer: &[u8], ended: bool) -> Option<Result<Option<Build>, Silent>> {
    let Some(end) = answer.windows(4).position(|at| at == b"\r\n\r\n") else {
        return (answer.len() > HEAD_MAX).then_some(Err(Silent));
    };
    let (head, body) = (String::from_utf8_lossy(&answer[..end]), &answer[end + 4..]);
    let status = head.split(' ').nth(1).unwrap_or_default();
    if status.starts_with('5') {
        return Some(Err(Silent));
    }
    // 知らない道のりに HTML を返すサーバー（Vite など）は、頭の1文字か大きさで分かる。
    let other = body.iter().find(|byte| !byte.is_ascii_whitespace());
    if status != "200" || other.is_some_and(|byte| *byte != b'{') || body.len() > BODY_MAX {
        return Some(Ok(None));
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(value) => {
            let build = serde_json::from_value::<Build>(value).ok();
            Some(Ok(build.filter(|build| build.deck_build == 1)))
        }
        // 途中まで。空のまま終わったものは、持たない。
        Err(_) if ended && body.is_empty() => Some(Ok(None)),
        Err(_) => ended.then_some(Err(Silent)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_agreed_answer_is_read() {
        let answer = |status: &str, body: &str, ended: bool| {
            judge(
                format!("HTTP/1.1 {status}\r\nX: y\r\n\r\n{body}").as_bytes(),
                ended,
            )
        };
        let ready = r#"{"deck_build":1,"id":"7-1","state":"ready"}"#;
        for ended in [false, true] {
            let build = answer("200 OK", ready, ended).unwrap().unwrap().unwrap();
            assert_eq!((&*build.id, build.state), ("7-1", BuildState::Ready));
            // この道のりを持たない：ほかの番号、知らない道のりにも画面を返すサーバー、知らない版、知らない様子。
            assert_eq!(answer("404 Not Found", ready, ended), Some(Ok(None)));
            assert_eq!(answer("302 Found", "", ended), Some(Ok(None)));
            for body in [
                "<!doctype html><title>アプリ</title>",
                "2b\r\n{",
                r#"{"deck_build":2,"id":"7-1","state":"ready"}"#,
                r#"{"deck_build":1,"id":"7-1","state":"asleep"}"#,
                r#"{"id":"7-1","state":"ready"}"#,
            ] {
                assert_eq!(answer("200 OK", body, ended), Some(Ok(None)), "{body}");
            }
            let long = format!("{{{}", " ".repeat(BODY_MAX));
            assert_eq!(answer("200 OK", &long, ended), Some(Ok(None)));
            // 聞けなかった。
            let busy = answer("503 Service Unavailable", ready, ended);
            assert_eq!(busy, Some(Err(Silent)));
        }
        // 途中まで。
        assert_eq!(answer("200 OK", &ready[..20], false), None);
        assert_eq!(answer("200 OK", &ready[..20], true), Some(Err(Silent)));
        assert_eq!(answer("200 OK", "", false), None);
        assert_eq!(answer("200 OK", "", true), Some(Ok(None)));
        assert_eq!(judge(b"HTTP/1.1 200 OK\r\n", false), None);
        assert_eq!(judge(&[b'x'; HEAD_MAX + 1], false), Some(Err(Silent)));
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
        assert_eq!(asked("HTTP/1.1 404 Not Found\r\n\r\nno"), Ok(None));
        let ready = "HTTP/1.1 200 OK\r\n\r\n\
                     {\"deck_build\":1,\"id\":\"7-1\",\"state\":\"ready\"}";
        assert_eq!(asked(ready).unwrap().unwrap().id, "7-1");
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        assert_eq!(ask(port), Err(Silent));
    }
}
