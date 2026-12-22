//! dev server へ1つの要求を送り、応答を流しながら返す。1要求1接続（`Connection: close`）で、頭は毎回
//! 組み直す。

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, mpsc};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;

/// つなぐまで待つ長さ。
const CONNECT: Duration = Duration::from_secs(2);
/// ブラウザから要求の本文が届かないとき、やめるまでの長さ。
const BODY_IDLE: Duration = Duration::from_secs(60);
/// 要求を送り終えてから、応答の頭を待つ長さ。本文を受け取らない dev server を待つ長さも同じ（最初のビルドで長くかかる dev server がある）。
const HEAD_WAIT: Duration = Duration::from_secs(120);
/// 応答の頭の長さの上限。
const HEAD_MAX: usize = 64 * 1024;
/// 応答の見出しの数の上限。
const HEADERS_MAX: usize = 128;
/// chunked の長さの行と、終わりの見出しの上限。
const LINE_MAX: usize = 8 * 1024;
/// 1度に読む長さ。
const READ: usize = 32 * 1024;

fn broken(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// 応答の頭。
pub struct Head {
    pub status: StatusCode,
    pub headers: HeaderMap,
}

/// 要求の本文の形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    None,
    Length(u64),
    Chunked,
}

impl Sent {
    /// 受けた要求の形に合わせる。長さと chunked の食い違いは hyper が先に断っている。
    pub fn of(headers: &HeaderMap) -> io::Result<Self> {
        let mut codings = headers.get_all(header::TRANSFER_ENCODING).iter();
        match (codings.next(), codings.next()) {
            (None, _) => {}
            (Some(one), None) if one.as_bytes().trim_ascii().eq_ignore_ascii_case(b"chunked") => {
                return Ok(Sent::Chunked);
            }
            _ => return Err(broken("読めない Transfer-Encoding")),
        }
        Ok(match length(headers)? {
            None => Sent::None,
            Some(length) => Sent::Length(length),
        })
    }
}

/// `Content-Length`。食い違うものと、数でないものは断る。
fn length(headers: &HeaderMap) -> io::Result<Option<u64>> {
    let mut found = None;
    for value in headers.get_all(header::CONTENT_LENGTH) {
        let text = value.to_str().unwrap_or("");
        let one = (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
            .ok_or_else(|| broken("Content-Length が読めない"))?;
        if found.is_some_and(|before| before != one) {
            return Err(broken("Content-Length が2つある"));
        }
        found = Some(one);
    }
    Ok(found)
}

/// `port` の dev server へつなぐ（IPv4、だめなら IPv6 の loopback）。
pub async fn connect(port: u16) -> io::Result<TcpStream> {
    let mut last = None;
    for addr in [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ] {
        match timeout(CONNECT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(error)) => last = Some(error),
            Err(_) => last = Some(io::ErrorKind::TimedOut.into()),
        }
    }
    Err(last.unwrap_or_else(|| io::ErrorKind::NotFound.into()))
}

/// 要求の頭。`target` はパスと問い合わせだけ。`extra` は `Connection` などの、こちらで決めるもの。
fn request_head(
    method: &Method,
    target: &str,
    port: u16,
    headers: &HeaderMap,
    extra: &[(&str, String)],
) -> Vec<u8> {
    let mut out = format!("{method} {target} HTTP/1.1\r\nHost: localhost:{port}\r\n").into_bytes();
    for (name, value) in extra {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    for (name, value) in headers {
        out.extend_from_slice(name.as_str().as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// 応答の頭を読む。読みすぎた分は `buf` に残す。途中の知らせ（1xx。101 を除く）は読み飛ばす。
async fn read_head(stream: &mut (impl AsyncRead + Unpin), buf: &mut Vec<u8>) -> io::Result<Head> {
    loop {
        if let Some((head, used)) = parse_head(buf)? {
            buf.drain(..used);
            if head.status.is_informational() && head.status != StatusCode::SWITCHING_PROTOCOLS {
                continue;
            }
            return Ok(head);
        }
        if buf.len() >= HEAD_MAX {
            return Err(broken("応答の頭が長すぎる"));
        }
        if stream.read_buf(buf).await? == 0 {
            return Err(broken("応答の頭の途中で切れた"));
        }
    }
}

fn parse_head(buf: &[u8]) -> io::Result<Option<(Head, usize)>> {
    let mut slots = [httparse::EMPTY_HEADER; HEADERS_MAX];
    let mut response = httparse::Response::new(&mut slots);
    let used = match response.parse(buf).map_err(|e| broken(e.to_string()))? {
        httparse::Status::Partial => return Ok(None),
        httparse::Status::Complete(used) => used,
    };
    let status = response
        .code
        .and_then(|code| StatusCode::from_u16(code).ok())
        .ok_or_else(|| broken("応答の番号が読めない"))?;
    let mut headers = HeaderMap::new();
    for one in response.headers.iter() {
        let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(one.name.as_bytes()),
            HeaderValue::from_bytes(one.value),
        ) else {
            return Err(broken("応答の見出しが読めない"));
        };
        headers.append(name, value);
    }
    Ok(Some((Head { status, headers }, used)))
}

/// 応答の本文の終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    None,
    Length(u64),
    Chunked,
    UntilClose,
}

fn framing(method: &Method, head: &Head) -> io::Result<Framing> {
    if method == Method::HEAD
        || matches!(
            head.status,
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
        )
    {
        return Ok(Framing::None);
    }
    let codings: Vec<String> = head
        .headers
        .get_all(header::TRANSFER_ENCODING)
        .iter()
        .flat_map(|value| value.as_bytes().split(|b| *b == b','))
        .map(|coding| String::from_utf8_lossy(coding).trim().to_ascii_lowercase())
        .filter(|coding| !coding.is_empty())
        .collect();
    match codings.as_slice() {
        [] => Ok(length(&head.headers)?.map_or(Framing::UntilClose, Framing::Length)),
        [one] if one == "chunked" => Ok(Framing::Chunked),
        _ => Err(broken("読めない Transfer-Encoding")),
    }
}

/// 本文を1切れずつ読む。
struct BodyReader<R> {
    stream: R,
    buf: Vec<u8>,
    framing: Framing,
    /// 今の chunk の残り。
    chunk: u64,
    /// 最初の chunk をもう読んだ（次の長さの行の前に、chunk の終わりの改行がある）。
    begun: bool,
    done: bool,
}

impl<R: AsyncRead + Unpin> BodyReader<R> {
    fn new(stream: R, buf: Vec<u8>, framing: Framing) -> Self {
        Self {
            stream,
            buf,
            done: matches!(framing, Framing::None | Framing::Length(0)),
            framing,
            chunk: 0,
            begun: false,
        }
    }

    async fn fill(&mut self) -> io::Result<usize> {
        self.buf.reserve(READ);
        self.stream.read_buf(&mut self.buf).await
    }

    /// 溜まっている分から、多くて `max` バイト。なければ読む。
    async fn some(&mut self, max: u64) -> io::Result<Option<Bytes>> {
        if self.buf.is_empty() && self.fill().await? == 0 {
            return Ok(None);
        }
        let take = self
            .buf
            .len()
            .min(usize::try_from(max).unwrap_or(usize::MAX));
        Ok(Some(Bytes::from(
            self.buf.drain(..take).collect::<Vec<_>>(),
        )))
    }

    /// 改行までの1行（改行は除く）。
    async fn line(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(at) = self.buf.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=at).collect();
                line.pop();
                if line.pop_if(|b| *b == b'\r').is_none() {
                    return Err(broken("chunk の行の終わりが違う"));
                }
                return Ok(line);
            }
            if self.buf.len() > LINE_MAX {
                return Err(broken("chunk の行が長すぎる"));
            }
            if self.fill().await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        if self.done {
            return Ok(None);
        }
        match self.framing {
            Framing::None => Ok(None),
            Framing::UntilClose => {
                let some = self.some(u64::MAX).await?;
                self.done = some.is_none();
                Ok(some)
            }
            Framing::Length(left) => {
                let some = self.some(left).await?.ok_or(io::ErrorKind::UnexpectedEof)?;
                let left = left - some.len() as u64;
                self.framing = Framing::Length(left);
                self.done = left == 0;
                Ok(Some(some))
            }
            Framing::Chunked => {
                if self.chunk == 0 {
                    if self.begun && !self.line().await?.is_empty() {
                        return Err(broken("chunk の終わりが違う"));
                    }
                    self.begun = true;
                    self.chunk = chunk_size(&self.line().await?)?;
                    if self.chunk == 0 {
                        // 終わりの見出しは渡さない。
                        while !self.line().await?.is_empty() {}
                        self.done = true;
                        return Ok(None);
                    }
                }
                let some = self
                    .some(self.chunk)
                    .await?
                    .ok_or(io::ErrorKind::UnexpectedEof)?;
                self.chunk -= some.len() as u64;
                Ok(Some(some))
            }
        }
    }
}

/// chunk の長さの行（`;` の後ろの付け足しは見ない）。
fn chunk_size(line: &[u8]) -> io::Result<u64> {
    let digits = line
        .split(|b| *b == b';')
        .next()
        .unwrap_or_default()
        .trim_ascii();
    if digits.is_empty() || digits.len() > 15 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(broken("chunk の長さが読めない"));
    }
    std::str::from_utf8(digits)
        .ok()
        .and_then(|digits| u64::from_str_radix(digits, 16).ok())
        .ok_or_else(|| broken("chunk の長さが読めない"))
}

/// 要求の本文を送れなかったわけ。
#[derive(Debug)]
enum Unsent {
    /// ブラウザから届かない（途中でやめた、止まった）か、dev server が受け取らないまま止まった。もう
    /// 待たない。
    GivenUp(io::Error),
    /// dev server が受け取るのをやめた。断る応答（413 など）を先に返していることがあるので、応答は読む。
    Upstream,
}

async fn write_body(
    stream: &mut (impl AsyncWrite + Unpin),
    body: Body,
    sent: Sent,
) -> Result<(), Unsent> {
    let mut body = body.into_data_stream();
    loop {
        let part = match timeout(BODY_IDLE, body.next()).await {
            Ok(None) => break,
            Ok(Some(Ok(part))) if part.is_empty() => continue,
            Ok(Some(Ok(part))) => part,
            Ok(Some(Err(error))) => return Err(Unsent::GivenUp(io::Error::other(error))),
            Err(_) => return Err(Unsent::GivenUp(io::ErrorKind::TimedOut.into())),
        };
        let write = async {
            if sent == Sent::Chunked {
                let size = format!("{:x}\r\n", part.len());
                stream.write_all(size.as_bytes()).await?;
            }
            stream.write_all(&part).await?;
            if sent == Sent::Chunked {
                stream.write_all(b"\r\n").await?;
            }
            io::Result::Ok(())
        };
        taken(write).await?;
    }
    if sent == Sent::Chunked {
        taken(stream.write_all(b"0\r\n\r\n")).await?;
    }
    Ok(())
}

/// dev server が受け取るまで待つ。
async fn taken(write: impl Future<Output = io::Result<()>>) -> Result<(), Unsent> {
    match timeout(HEAD_WAIT, write).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(Unsent::Upstream),
        Err(_) => Err(Unsent::GivenUp(io::ErrorKind::TimedOut.into())),
    }
}

/// 落とすと止まる task（要求の途中で抜けても、dev server との接続を残さない）。
struct Writing(JoinHandle<Result<(), Unsent>>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 要求の本文をもう送れないと分かるまで待つ。送り終えたら（`writing` を空にして）返らない。
async fn given_up(writing: &mut Option<Writing>) {
    if let Some(task) = writing {
        let result = (&mut task.0).await;
        *writing = None;
        if matches!(result, Ok(Err(Unsent::GivenUp(_)))) {
            return;
        }
    }
    std::future::pending().await
}

/// ふつうの要求を送り、応答の頭と本文を返す。本文は届いた分から流す。`permit` は、本文を流し終わるか、
/// 受け取る側がやめるまで持つ。
pub async fn send(
    port: u16,
    method: &Method,
    target: &str,
    headers: &HeaderMap,
    sent: Sent,
    body: Body,
    permit: OwnedSemaphorePermit,
) -> io::Result<(Head, Body)> {
    let stream = connect(port).await?;
    let mut extra = vec![("Connection", "close".to_string())];
    match sent {
        Sent::None => {}
        Sent::Length(length) => extra.push(("Content-Length", length.to_string())),
        Sent::Chunked => extra.push(("Transfer-Encoding", "chunked".to_string())),
    }
    let head = request_head(method, target, port, headers, &extra);
    let (mut read, mut write) = stream.into_split();
    write.write_all(&head).await?;
    // 本文を送りきる前に応答が来ることがあるので、並べて進める。
    let mut writing = Writing(tokio::spawn(async move {
        let result = match sent {
            Sent::None => Ok(()),
            _ => write_body(&mut write, body, sent).await,
        };
        // 落とすと書く側だけを閉じてしまい、要求をやめたと読む dev server がある。
        write.forget();
        result
    }));
    let mut buf = Vec::new();
    let (head, writing) = {
        let mut reading = pin!(read_head(&mut read, &mut buf));
        // 送っているあいだは、応答を待つ時間に数えない（止まっていないかは `write_body` が見る）。
        let early = tokio::select! {
            head = &mut reading => Some(head?),
            written = &mut writing.0 => match written {
                Ok(Err(Unsent::GivenUp(error))) => return Err(error),
                Err(error) => return Err(io::Error::other(error)),
                Ok(Ok(()) | Err(Unsent::Upstream)) => None,
            },
        };
        match early {
            Some(head) => (head, Some(writing)),
            None => {
                let head = timeout(HEAD_WAIT, reading)
                    .await
                    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
                (head, None)
            }
        }
    };
    if head.status == StatusCode::SWITCHING_PROTOCOLS {
        return Err(broken("頼んでいない 101"));
    }
    let framing = framing(method, &head)?;
    let body = stream_body(BodyReader::new(read, buf, framing), permit, writing);
    Ok((settled(head, framing), body))
}

/// 本文を、受け取る側が読む分だけ流す。`writing`（要求の本文の残り）は、応答が終わったら止める。
fn stream_body<R>(
    mut reader: BodyReader<R>,
    permit: OwnedSemaphorePermit,
    mut writing: Option<Writing>,
) -> Body
where
    R: AsyncRead + Unpin + Send + 'static,
{
    if reader.done {
        return Body::empty();
    }
    let (sender, receiver) = mpsc::channel::<io::Result<Bytes>>(4);
    tokio::spawn(async move {
        let _permit = permit;
        loop {
            // 受け取る側がやめたら（送っている途中の本文が切れたときも）、黙っている相手（SSE）を
            // 待たずに切る。
            let next = tokio::select! {
                next = reader.next() => next,
                () = sender.closed() => break,
                () = given_up(&mut writing) => {
                    // 途中までの応答が、終わりまで届いたように見えないようにする。
                    let _ = sender.send(Err(io::ErrorKind::ConnectionAborted.into())).await;
                    break;
                }
            };
            let Some(part) = next.transpose() else {
                break;
            };
            let failed = part.is_err();
            if sender.send(part).await.is_err() || failed {
                break;
            }
        }
    });
    Body::from_stream(ReceiverStream::new(receiver))
}

/// 返す長さの見出しを、本文の形に合わせて1つにする。
fn settled(mut head: Head, framing: Framing) -> Head {
    let length = match framing {
        Framing::Length(length) => Some(length),
        // HEAD と 304 の長さは、GET で返すはずのもの。
        Framing::None if head.status != StatusCode::NO_CONTENT => {
            length(&head.headers).ok().flatten()
        }
        _ => None,
    };
    head.headers.remove(header::CONTENT_LENGTH);
    if let Some(length) = length {
        head.headers
            .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
    head
}

/// WebSocket を頼んだ結果。
pub enum Upgraded {
    /// つながった。`buf` は、頭のあとにもう届いていた分。
    Open {
        head: Head,
        stream: TcpStream,
        buf: Vec<u8>,
    },
    /// 断られた（ふつうの応答）。
    Refused { head: Head, body: Body },
}

/// WebSocket を頼む。
pub async fn upgrade(
    port: u16,
    target: &str,
    headers: &HeaderMap,
    permit: OwnedSemaphorePermit,
) -> io::Result<Upgraded> {
    let mut stream = connect(port).await?;
    let extra = [
        ("Connection", "Upgrade".to_string()),
        ("Upgrade", "websocket".to_string()),
    ];
    stream
        .write_all(&request_head(&Method::GET, target, port, headers, &extra))
        .await?;
    let mut buf = Vec::new();
    let head = timeout(HEAD_WAIT, read_head(&mut stream, &mut buf))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    if head.status == StatusCode::SWITCHING_PROTOCOLS {
        return Ok(Upgraded::Open { head, stream, buf });
    }
    let framing = framing(&Method::GET, &head)?;
    let body = stream_body(BodyReader::new(stream, buf, framing), permit, None);
    Ok(Upgraded::Refused {
        head: settled(head, framing),
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn all(text: &str, framing: Framing) -> io::Result<String> {
        // 1バイトずつ届いても同じに読む。
        let mut whole = None;
        for step in [1, 7, 4096] {
            let (mut client, server) = tokio::io::duplex(step);
            let text = text.to_string();
            let writing = tokio::spawn(async move {
                let _ = client.write_all(text.as_bytes()).await;
            });
            let mut reader = BodyReader::new(server, Vec::new(), framing);
            let mut out = Vec::new();
            let result = loop {
                match reader.next().await {
                    Ok(Some(part)) => out.extend_from_slice(&part),
                    Ok(None) => break Ok(String::from_utf8(out).unwrap()),
                    Err(error) => break Err(error),
                }
            };
            drop(reader);
            writing.await.unwrap();
            let read = result?;
            assert!(whole.is_none() || whole.as_ref() == Some(&read), "{step}");
            whole = Some(read);
        }
        Ok(whole.unwrap())
    }

    #[tokio::test]
    async fn bodies_end_where_they_say() {
        assert_eq!(all("abc", Framing::UntilClose).await.unwrap(), "abc");
        assert_eq!(all("abcdef", Framing::Length(3)).await.unwrap(), "abc");
        assert!(all("ab", Framing::Length(3)).await.is_err(), "短い");
        assert_eq!(all("x", Framing::None).await.unwrap(), "");
        let chunked = "3\r\nabc\r\nA;x=1\r\n0123456789\r\n0\r\nX: 1\r\n\r\nrest";
        assert_eq!(
            all(chunked, Framing::Chunked).await.unwrap(),
            "abc0123456789"
        );
        for bad in [
            "3\r\nabcd\r\n0\r\n\r\n",
            "zz\r\n",
            "-1\r\n",
            "3\nabc\r\n0\r\n\r\n",
            "ffffffffffffffffff\r\n",
            "3\r\nabc\r\n",
            "\r\n",
        ] {
            assert!(all(bad, Framing::Chunked).await.is_err(), "{bad:?}");
        }
    }

    #[test]
    fn requests_are_sent_as_they_came() {
        let of = |name: header::HeaderName, value: &'static str| {
            Sent::of(&HeaderMap::from_iter([(
                name,
                HeaderValue::from_static(value),
            )]))
        };
        assert_eq!(Sent::of(&HeaderMap::new()).unwrap(), Sent::None);
        assert_eq!(of(header::CONTENT_LENGTH, "3").unwrap(), Sent::Length(3));
        assert_eq!(
            of(header::TRANSFER_ENCODING, "Chunked").unwrap(),
            Sent::Chunked
        );
        assert!(of(header::TRANSFER_ENCODING, "gzip, chunked").is_err());
    }

    /// 応答が始まったあとでも、要求の本文が途中で切れたら、次を待たずにやめる。
    #[tokio::test]
    async fn an_answer_stops_when_the_request_breaks_off() {
        let (_quiet, stream) = tokio::io::duplex(16);
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let permit = permits.clone().acquire_owned().await.unwrap();
        let writing = Writing(tokio::spawn(async {
            Err(Unsent::GivenUp(io::ErrorKind::ConnectionReset.into()))
        }));
        let reader = BodyReader::new(stream, Vec::new(), Framing::UntilClose);
        let mut body = stream_body(reader, permit, Some(writing)).into_data_stream();
        let _free = timeout(Duration::from_secs(10), permits.acquire())
            .await
            .expect("枠が残っている")
            .unwrap();
        assert!(body.next().await.unwrap().is_err(), "途中で切れたと分かる");
    }

    fn head(text: &str) -> io::Result<Head> {
        Ok(parse_head(text.as_bytes())?.expect("途中").0)
    }

    #[test]
    fn heads_that_disagree_about_the_length_are_refused() {
        let of = |text: &str| framing(&Method::GET, &head(text).unwrap());
        assert_eq!(
            of("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n").unwrap(),
            Framing::Length(3)
        );
        assert_eq!(of("HTTP/1.0 200 OK\r\n\r\n").unwrap(), Framing::UntilClose);
        // chunked があれば長さは見ない（長さの見出しは、返すときに外す）。
        assert_eq!(
            of("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: Chunked\r\n\r\n")
                .unwrap(),
            Framing::Chunked
        );
        assert_eq!(
            of("HTTP/1.1 204 No\r\nContent-Length: 3\r\n\r\n").unwrap(),
            Framing::None
        );
        for bad in [
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: +3\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
        ] {
            assert!(of(bad).is_err(), "{bad:?}");
        }
        assert!(parse_head(b"nonsense\r\n\r\n").is_err());
        assert!(
            parse_head(b"HTTP/1.1 200 OK\r\nA: 1\r\n")
                .unwrap()
                .is_none()
        );
    }
}
