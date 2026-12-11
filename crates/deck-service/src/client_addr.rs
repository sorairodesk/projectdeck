//! 要求を送ってきた本当の相手のアドレス（#148）。
//!
//! Tailscale Serve の利用者の見出し（[`crate::TailscaleIdentity`]）を信じてよいかは、相手のアドレスと、
//! そのアドレスをどこから知ったかで決める。deck-entry は TCP のまま中継するので、入口の後ろの
//! deck-service からは、どの接続も `127.0.0.1` から来たように見える。そこで入口は、この形を読める版
//! （`deck-service --features` に [`PROXY_V1_FEATURE`] を出す版）へ中継するとき、中継の初めに PROXY
//! protocol（v1）の1行（`PROXY TCP4 <相手> <入口> <相手のポート> <入口のポート>\r\n`）を送る
//! （どの版へ送るかは deckctl が `active.json` に書く）。[`ClientAddressListener`] はその行を読んで除き、
//! 行が伝えた相手を [`ClientAddr::relayed_from`] に残す。
//!
//! 行を読むのは、TCP の相手が loopback の接続だけ（入口はこのPCの中から中継する）。見出しを使うかに
//! かかわらず、この版はいつでも行を読んで除くので、入口はこの形を読める版へはいつでも行を送ってよい。
//! loopback の外から直接届いた接続の `PROXY` の行は読まず、HTTP として読ませる（壊れた要求として 400 で
//! 断られる）。形の違う行と、[`LINE_TIMEOUT`] のうちに届ききらない行は、その接続を切る。行のない接続は
//! そのまま HTTP として読み、相手は TCP の相手のまま。
//!
//! 行は、hyper が要求の頭を読むときに読む（接続を受ける処理を待たせない）。要求を処理するときには、
//! もう読み終わっている。

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Sleep, sleep};

/// この版が PROXY protocol v1 の行を読めることを示す名前。`deck-service --features` が1行で出し、
/// deckctl はこれを見て、入口に行を送らせるか（`active.json`）を決める。
pub const PROXY_V1_FEATURE: &str = "proxy-v1";

/// PROXY protocol v1 の行の頭。
const PROXY_PREFIX: &[u8] = b"PROXY ";
/// PROXY protocol v1 の行の長さの上限（`\r\n` を含む）。
const PROXY_LINE_MAX: usize = 107;
/// 行の初めのバイトが届いてから、行の終わりまでを待つ長さ。入口は行を1回で書くので、ふつうはすぐ届く。
pub const LINE_TIMEOUT: Duration = Duration::from_secs(5);

/// 要求を送ってきた相手。`ConnectInfo<ClientAddr>` として要求に付く。
#[derive(Debug, Clone)]
pub struct ClientAddr {
    peer: SocketAddr,
    /// 入口が PROXY の行で伝えた相手。TCP の相手が loopback のときだけ読む。
    relayed: Arc<OnceLock<SocketAddr>>,
}

impl ClientAddr {
    /// TCP の相手のアドレスから作る（試験でも使う）。行は届いていない。
    pub fn new(peer: SocketAddr) -> Self {
        Self {
            peer,
            relayed: Arc::new(OnceLock::new()),
        }
    }

    /// TCP の相手が `peer` で、その接続の初めの PROXY の行が `source` を伝えたもの（試験で使う）。
    pub fn relayed(peer: SocketAddr, source: SocketAddr) -> Self {
        let addr = Self::new(peer);
        let _ = addr.relayed.set(source);
        addr
    }

    /// TCP の相手（入口の後ろでは入口）。
    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// 接続の初めの PROXY の行が伝えた相手。行がなければ `None`。
    pub fn relayed_from(&self) -> Option<SocketAddr> {
        self.relayed.get().copied()
    }

    /// 本当の相手。入口が伝えたものがあればそれ、なければ TCP の相手。
    pub fn get(&self) -> SocketAddr {
        self.relayed_from().unwrap_or(self.peer)
    }
}

impl Connected<IncomingStream<'_, ClientAddressListener>> for ClientAddr {
    fn connect_info(stream: IncomingStream<'_, ClientAddressListener>) -> Self {
        stream.remote_addr().clone()
    }
}

/// 待ち受け。loopback の相手からの接続の初めにある PROXY の行を読む。
/// `Router::into_make_service_with_connect_info::<ClientAddr>()` と組み合わせる。
pub struct ClientAddressListener {
    inner: TcpListener,
    /// 試験で、loopback の相手を loopback の外の相手として扱う（行を読まない）。
    #[cfg(test)]
    all_remote: bool,
}

impl ClientAddressListener {
    pub fn new(inner: TcpListener) -> Self {
        Self {
            inner,
            #[cfg(test)]
            all_remote: false,
        }
    }

    fn reads_line_from(&self, peer: SocketAddr) -> bool {
        #[cfg(test)]
        if self.all_remote {
            return false;
        }
        peer.ip().to_canonical().is_loopback()
    }
}

impl Listener for ClientAddressListener {
    type Io = ProxyHeaderStream<TcpStream>;
    type Addr = ClientAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, peer) = Listener::accept(&mut self.inner).await;
        let addr = ClientAddr::new(peer);
        let read_header = self.reads_line_from(peer);
        let io = ProxyHeaderStream::new(stream, read_header, addr.relayed.clone());
        (io, addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr().map(ClientAddr::new)
    }
}

enum State {
    /// 初めの数バイトを見て、PROXY の行かを決めているところ。
    Detecting(Vec<u8>),
    /// 見るために読んだバイトを、そのまま返しているところ。
    Replaying(Vec<u8>, usize),
    /// あとは中身をそのまま渡す。
    Passing,
}

/// 初めに PROXY の行があれば読み取って除き、残りをそのまま渡す接続。
pub struct ProxyHeaderStream<S> {
    inner: S,
    state: State,
    relayed: Arc<OnceLock<SocketAddr>>,
    /// 行の途中まで届いたときの、残りを待つ期限（[`LINE_TIMEOUT`]）。
    deadline: Option<Pin<Box<Sleep>>>,
}

impl<S> ProxyHeaderStream<S> {
    fn new(inner: S, read_header: bool, relayed: Arc<OnceLock<SocketAddr>>) -> Self {
        let state = if read_header {
            State::Detecting(Vec::new())
        } else {
            State::Passing
        };
        Self {
            inner,
            state,
            relayed,
            deadline: None,
        }
    }
}

/// 読んだ分（`seen`）で決まること。
enum Detected {
    /// まだ決まらない。もっと読む。
    NeedMore,
    /// PROXY の行ではない。読んだ分をそのまま返す。
    NotProxy,
    /// PROXY の行だった。相手と、行のあとに読んでいた分の始まり。
    Proxy(SocketAddr, usize),
}

fn detect(seen: &[u8]) -> io::Result<Detected> {
    let head = seen.len().min(PROXY_PREFIX.len());
    if seen[..head] != PROXY_PREFIX[..head] {
        return Ok(Detected::NotProxy);
    }
    let window = &seen[..seen.len().min(PROXY_LINE_MAX)];
    match window.windows(2).position(|pair| pair == b"\r\n") {
        Some(end) => {
            let addr = parse_proxy_line(&seen[..end]).ok_or_else(|| bad_header("形が違う"))?;
            Ok(Detected::Proxy(addr, end + 2))
        }
        None if seen.len() >= PROXY_LINE_MAX => Err(bad_header("長すぎる")),
        None => Ok(Detected::NeedMore),
    }
}

fn bad_header(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("PROXY protocol の行が{reason}"),
    )
}

/// `PROXY TCP4 <相手> <自分> <相手のポート> <自分のポート>`（`\r\n` を除いたもの）の相手。
/// `UNKNOWN` は受けない（入口は送らない）。
pub(crate) fn parse_proxy_line(line: &[u8]) -> Option<SocketAddr> {
    let line = std::str::from_utf8(line).ok()?;
    let parts: Vec<&str> = line.split(' ').collect();
    let [
        "PROXY",
        family,
        source,
        destination,
        source_port,
        destination_port,
    ] = parts[..]
    else {
        return None;
    };
    // 入口側（自分）のアドレスとポートは使わないが、形は確かめる。
    let source: IpAddr = match family {
        "TCP4" => {
            destination.parse::<Ipv4Addr>().ok()?;
            source.parse::<Ipv4Addr>().ok()?.into()
        }
        "TCP6" => {
            destination.parse::<Ipv6Addr>().ok()?;
            source.parse::<Ipv6Addr>().ok()?.into()
        }
        _ => return None,
    };
    destination_port.parse::<u16>().ok()?;
    Some(SocketAddr::new(source, source_port.parse().ok()?))
}

impl<S: AsyncRead + Unpin> AsyncRead for ProxyHeaderStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                State::Passing => return Pin::new(&mut this.inner).poll_read(cx, out),
                State::Replaying(bytes, at) => {
                    let n = (bytes.len() - *at).min(out.remaining());
                    out.put_slice(&bytes[*at..*at + n]);
                    *at += n;
                    if *at == bytes.len() {
                        this.state = State::Passing;
                    }
                    return Poll::Ready(Ok(()));
                }
                State::Detecting(seen) => {
                    let mut chunk = [0u8; 128];
                    let mut read = ReadBuf::new(&mut chunk);
                    match Pin::new(&mut this.inner).poll_read(cx, &mut read) {
                        Poll::Ready(Ok(())) => {}
                        Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                        Poll::Pending => {
                            // 行の途中で止まった相手を、いつまでも待たない。
                            if let Some(deadline) = this.deadline.as_mut()
                                && deadline.as_mut().poll(cx).is_ready()
                            {
                                return Poll::Ready(Err(bad_header("時間内に届かない")));
                            }
                            return Poll::Pending;
                        }
                    }
                    let filled = read.filled();
                    if filled.is_empty() {
                        // 途中で閉じた。PROXY の行の途中なら壊れた接続、そうでなければ読んだ分を返す。
                        if seen.is_empty() {
                            this.state = State::Passing;
                            return Poll::Ready(Ok(()));
                        }
                        if seen.starts_with(PROXY_PREFIX) {
                            return Poll::Ready(Err(bad_header("途中で切れた")));
                        }
                        let seen = std::mem::take(seen);
                        this.state = State::Replaying(seen, 0);
                        continue;
                    }
                    seen.extend_from_slice(filled);
                    match detect(seen)? {
                        Detected::NeedMore => {
                            if this.deadline.is_none() {
                                this.deadline = Some(Box::pin(sleep(LINE_TIMEOUT)));
                            }
                        }
                        Detected::NotProxy => {
                            let seen = std::mem::take(seen);
                            this.deadline = None;
                            this.state = State::Replaying(seen, 0);
                        }
                        Detected::Proxy(addr, rest) => {
                            let _ = this.relayed.set(addr);
                            let rest = seen.split_off(rest);
                            this.deadline = None;
                            this.state = if rest.is_empty() {
                                State::Passing
                            } else {
                                State::Replaying(rest, 0)
                            };
                        }
                    }
                }
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ProxyHeaderStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::extract::ConnectInfo;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[test]
    fn proxy_lines_are_read_strictly() {
        let v4 = parse_proxy_line(b"PROXY TCP4 100.64.1.2 100.64.0.1 51234 18765").unwrap();
        assert_eq!(v4, "100.64.1.2:51234".parse().unwrap());
        let v6 = parse_proxy_line(b"PROXY TCP6 ::1 ::1 40000 18765").unwrap();
        assert_eq!(v6, "[::1]:40000".parse().unwrap());
        for bad in [
            &b"PROXY UNKNOWN"[..],
            b"PROXY TCP4 100.64.1.2 100.64.0.1 51234",
            b"PROXY TCP4 ::1 ::1 1 2",
            b"PROXY TCP6 127.0.0.1 127.0.0.1 1 2",
            b"PROXY TCP4 100.64.1.2 100.64.0.1 70000 1",
            b"PROXY TCP4  100.64.1.2 100.64.0.1 1 2",
            b"PROXY TCP4 100.64.1.2 100.64.0.1 1 2 3",
        ] {
            assert!(parse_proxy_line(bad).is_none(), "{bad:?}");
        }
    }

    /// `PROXY` の行を読んだあとの中身と、伝えられた相手。
    async fn read_through(
        input: &[u8],
        read_header: bool,
    ) -> (io::Result<Vec<u8>>, Option<SocketAddr>) {
        let (mut client, server) = tokio::io::duplex(1024);
        client.write_all(input).await.unwrap();
        drop(client);
        let relayed = Arc::new(OnceLock::new());
        let mut stream = ProxyHeaderStream::new(server, read_header, relayed.clone());
        let mut out = Vec::new();
        let result = stream.read_to_end(&mut out).await.map(|_| out);
        (result, relayed.get().copied())
    }

    #[tokio::test]
    async fn the_header_is_removed_and_the_rest_passes_unchanged() {
        let request = b"GET /v2/state HTTP/1.1\r\nHost: x\r\n\r\n";
        let mut input = b"PROXY TCP4 100.64.1.2 127.0.0.1 51234 18765\r\n".to_vec();
        input.extend_from_slice(request);
        let (out, forwarded) = read_through(&input, true).await;
        assert_eq!(out.unwrap(), request);
        assert_eq!(forwarded, Some("100.64.1.2:51234".parse().unwrap()));
        // 行のない接続はそのまま（`POST` も `P` で始まる）。
        for plain in [
            &request[..],
            b"POST /v2/ideas HTTP/1.1\r\n\r\n",
            b"PROX",
            b"",
        ] {
            let (out, forwarded) = read_through(plain, true).await;
            assert_eq!(out.unwrap(), plain);
            assert_eq!(forwarded, None);
        }
        // loopback の外からの接続では行を読まない。
        let (out, forwarded) = read_through(&input, false).await;
        assert_eq!(out.unwrap(), input);
        assert_eq!(forwarded, None);
        // 形の違う行、長すぎる行、途中で切れた行は、接続ごと断る。
        let long = format!("PROXY TCP4 {}\r\n", "1".repeat(120));
        for bad in [
            &b"PROXY UNKNOWN\r\nGET / HTTP/1.1\r\n\r\n"[..],
            long.as_bytes(),
            b"PROXY TCP4 100.64.1.2",
        ] {
            let (out, forwarded) = read_through(bad, true).await;
            assert_eq!(out.unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert_eq!(forwarded, None);
        }
    }

    #[tokio::test]
    async fn the_listener_reports_the_forwarded_client() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app =
            Router::new().route(
                "/",
                get(|ConnectInfo(client): ConnectInfo<ClientAddr>| async move {
                    client.get().to_string()
                }),
            );
        tokio::spawn(async move {
            axum::serve(
                ClientAddressListener::new(listener),
                app.into_make_service_with_connect_info::<ClientAddr>(),
            )
            .await
        });
        let ask = |prefix: &'static str| async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let local = stream.local_addr().unwrap();
            stream
                .write_all(
                    format!("{prefix}GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            (local, response)
        };
        let (_, response) = ask("PROXY TCP4 100.64.1.2 127.0.0.1 51234 18765\r\n").await;
        assert!(response.ends_with("100.64.1.2:51234"), "{response}");
        let (local, response) = ask("").await;
        assert!(response.ends_with(&local.to_string()), "{response}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_that_stops_halfway_times_out() {
        let (mut client, server) = tokio::io::duplex(1024);
        // 相手は閉じずに、行の途中で止まる。
        client.write_all(b"PROXY TCP4 100.64.1.2").await.unwrap();
        let relayed = Arc::new(OnceLock::new());
        let mut stream = ProxyHeaderStream::new(server, true, relayed.clone());
        let started = tokio::time::Instant::now();
        let mut out = Vec::new();
        let error = stream.read_to_end(&mut out).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(started.elapsed() >= LINE_TIMEOUT);
        assert_eq!(relayed.get(), None);
        drop(client);
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_connection_without_a_line_is_not_timed_out_here() {
        // 何も送らない接続や、行でない要求の途中は、この層では時間を切らない（HTTP の層に任せる）。
        let (mut client, server) = tokio::io::duplex(1024);
        client.write_all(b"GET / HT").await.unwrap();
        let mut stream = ProxyHeaderStream::new(server, true, Arc::new(OnceLock::new()));
        let mut buf = [0u8; 64];
        let n = stream.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"GET / HT");
        let waited = tokio::time::timeout(LINE_TIMEOUT * 3, stream.read(&mut buf)).await;
        assert!(waited.is_err(), "まだ待っているはず");
        drop(client);
    }

    /// `listener` で `ConnectInfo<ClientAddr>` の中身を返す。
    fn serve_client_addr(listener: ClientAddressListener) {
        let app = Router::new().route(
            "/",
            get(|ConnectInfo(client): ConnectInfo<ClientAddr>| async move {
                format!("{} {:?}", client.peer(), client.relayed_from())
            }),
        );
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<ClientAddr>(),
            )
            .await
        });
    }

    async fn send(addr: SocketAddr, bytes: &[u8]) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        let mut response = Vec::new();
        // 断られた接続も、待たずに閉じられること。
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let _ = stream.read_to_end(&mut response).await;
        })
        .await
        .expect("応答か切断が来ない");
        String::from_utf8_lossy(&response).into_owned()
    }

    #[tokio::test]
    async fn a_proxy_line_from_outside_loopback_is_a_bad_request() {
        // loopback の外の相手（を装った待ち受け）では、行を読まずに HTTP として読ませる。
        let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = inner.local_addr().unwrap();
        let mut listener = ClientAddressListener::new(inner);
        listener.all_remote = true;
        serve_client_addr(listener);
        let response = send(
            addr,
            b"PROXY TCP4 127.0.0.1 127.0.0.1 1 2\r\nGET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        // 行のない要求はそのまま通り、伝えられた相手はない。
        let response = send(
            addr,
            b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with(" None"), "{response}");
    }

    #[tokio::test]
    async fn a_broken_line_from_loopback_closes_the_connection() {
        let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = inner.local_addr().unwrap();
        serve_client_addr(ClientAddressListener::new(inner));
        let response = send(
            addr,
            b"PROXY UNKNOWN\r\nGET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(!response.contains(" 200 "), "{response}");
        // 行のある要求は、行の相手と TCP の相手の両方が分かる。
        let response = send(
            addr,
            b"PROXY TCP4 100.64.1.2 127.0.0.1 51234 18765\r\nGET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(response.ends_with(" Some(100.64.1.2:51234)"), "{response}");
        assert!(response.contains("127.0.0.1:"), "{response}");
    }
}
