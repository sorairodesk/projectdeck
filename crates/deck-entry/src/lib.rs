//! Deck の入口。決まった場所（画面と API、クラウドの MCP）で待ち受け、今動いている版の
//! deck-service へ TCP のまま中継する。
//!
//! 中継先は「今の版」のファイル（`active_file`）に書き、接続ごとに読み直す。版の切り替えは、新しい版を
//! 別のポートで立てて確かめてから、このファイルを書き換えるだけで済む。切り替えの間（前の版を止めて
//! 新しい版が待ち受けるまで）に来た接続は、`hold_secs` の間つなぎ直しを続けて待たせるので、
//! 利用者からは少し遅い応答に見えるだけで、失敗にはならない。
//!
//! HTTP は解かないので、`Host` などのヘッダーも SSE もそのまま deck-service に届く。そのため、中継先の
//! deck-service からは、どの接続も `127.0.0.1` から来たように見える。相手のアドレスで決めること
//! （Tailscale Serve の利用者の見出しを信じるか。#148）のために、今の版のファイルが `proxy_targets` に
//! 書いた中継先（その版が PROXY protocol v1 の行を読めると deckctl が確かめた `api`）へは、中継の初めに
//! 本当の相手を1行で伝える（[`proxy_header`]）。`targets` に書いた中継先へは送らない（古い版は行を
//! 読めない）。`api` 以外（`cloud` など）へは送らない。
//!
//! `proxy_targets` に書く版は、行のない接続の見出しを信じない。この欄を知らない古い入口は、その版の
//! `api` の中継先を見つけられずに接続を断るので、行を送らずに中継することはない（見出しを偽れる形に
//! ならない）。

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, sleep, timeout};

/// 切り替えの間に接続を待たせる長さの既定（秒）。前の版の停止（子プロセスの終了を待って最長60秒）と
/// 新しい版の起動確認（最長60秒）を合わせても切れない長さにする。
pub const DEFAULT_HOLD_SECS: u64 = 120;
/// 中継先へつなぐ1回の待ち時間。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// つなぎ直しの間隔。
const RETRY_EVERY: Duration = Duration::from_millis(200);

/// 入口の設定（`entry.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryConfig {
    /// 待ち受ける場所と、そこへ来た接続をどの中継先へ流すか。
    pub listen: Vec<Listen>,
    /// 今の版の中継先を書いたファイル（[`Active`]）。
    pub active_file: PathBuf,
    /// 中継先につながらないときに待たせる長さ（秒）。省くと [`DEFAULT_HOLD_SECS`]。
    #[serde(default)]
    pub hold_secs: Option<u64>,
}

/// 待ち受けの1つ。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listen {
    pub bind: SocketAddr,
    /// [`Active::targets`] の名前（例: `api`、`cloud`）。
    pub target: String,
}

/// この入口が読める形の名前。`deck-entry --features` が1行で出す。deckctl はこれを見て、`active.json` の
/// `proxy_targets` を書いてよいかを決める（#148）。
pub const PROXY_V1_FEATURE: &str = "proxy-v1";

/// PROXY の行を送ってよい中継先の名前。API だけ（クラウドの MCP などは行を読まない）。
pub const PROXY_TARGET: &str = "api";

/// 今の版の中継先（`active_file` の中身）。切り替えの道具が書き、入口は接続ごとに読む。
/// 道具が書くほかの欄（切り替えた時刻など）は読まずに無視する。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Active {
    /// 版の名前。ログに出すだけ。
    pub version: String,
    /// 中継先の名前と場所。このPCの中（loopback）だけを許す。
    #[serde(default)]
    pub targets: BTreeMap<String, SocketAddr>,
    /// 中継の初めに PROXY protocol v1 の行を送る中継先（#148）。`targets` と同じ形で、同じ名前を両方に
    /// 書かない。名前は [`PROXY_TARGET`] だけを許す。省くと、どこにも送らない（今までどおり）。
    #[serde(default)]
    pub proxy_targets: BTreeMap<String, SocketAddr>,
}

/// 今の版の中継先の1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// 版の名前。ログに出すだけ。
    pub version: String,
    pub addr: SocketAddr,
    /// 中継の初めに PROXY の行を送る（[`Active::proxy_targets`] にあった）。
    pub send_proxy_line: bool,
}

impl EntryConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let config: Self =
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
        config.check()?;
        Ok(config)
    }

    /// 待ち受けの場所と名前を確かめる。
    pub fn check(&self) -> Result<(), String> {
        if self.listen.is_empty() {
            return Err("listen が空".into());
        }
        for listen in &self.listen {
            check_bind(listen.bind)?;
            if listen.target.is_empty() {
                return Err(format!("{}: target が空", listen.bind));
            }
        }
        Ok(())
    }

    pub fn hold(&self) -> Duration {
        Duration::from_secs(self.hold_secs.unwrap_or(DEFAULT_HOLD_SECS))
    }
}

/// 待ち受けてよい場所かを確かめる。deck-service と同じく、入口自体に認証はないので、このPCの中
/// （loopback）と 100.64.0.0/10 のアドレスだけを許す。100.64.0.0/10 は Tailscale が使う範囲だが、
/// CGNAT（RFC 6598）と共用で、そのアドレスが Tailscale のものかは確かめない（tailnet だけに限るのでは
/// ない）。
pub fn check_bind(bind: SocketAddr) -> Result<(), String> {
    let allowed = match bind.ip() {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            ip.is_loopback() || (first == 100 && (64..128).contains(&second))
        }
        IpAddr::V6(ip) => ip.is_loopback(),
    };
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "{bind} では待ち受けない（127.0.0.1 か Tailscale のアドレスにする）"
        ))
    }
}

/// 今の版のファイルを読み、`name` の中継先を返す。
pub fn read_target(active_file: &Path, name: &str) -> Result<Target, String> {
    let text = std::fs::read_to_string(active_file)
        .map_err(|error| format!("{}: {error}", active_file.display()))?;
    let active: Active = serde_json::from_str(&text)
        .map_err(|error| format!("{}: {error}", active_file.display()))?;
    let (addr, send_proxy_line) = match (active.targets.get(name), active.proxy_targets.get(name)) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "{}: 中継先 {name} が targets と proxy_targets の両方にある",
                active_file.display()
            ));
        }
        (Some(addr), None) => (*addr, false),
        (None, Some(_)) if name != PROXY_TARGET => {
            return Err(format!(
                "{}: 中継先 {name} へは PROXY の行を送らない（proxy_targets は {PROXY_TARGET} だけ）",
                active_file.display()
            ));
        }
        (None, Some(addr)) => (*addr, true),
        (None, None) => {
            return Err(format!("{}: 中継先 {name} がない", active_file.display()));
        }
    };
    if !addr.ip().is_loopback() {
        return Err(format!(
            "{}: 中継先 {name} = {addr} はこのPCの外なので使わない",
            active_file.display()
        ));
    }
    Ok(Target {
        version: active.version,
        addr,
        send_proxy_line,
    })
}

/// 今の版の `name` へつなぐ。つながらなければ、ファイルを読み直しながら `hold` の間つなぎ直す。
/// つないだ中継先へ PROXY の行を送るかも返す。
pub async fn connect_target(
    active_file: &Path,
    name: &str,
    hold: Duration,
) -> Result<(TcpStream, bool), String> {
    let deadline = Instant::now() + hold;
    loop {
        let last = match read_target(active_file, name) {
            Ok(Target {
                version,
                addr,
                send_proxy_line,
            }) => match timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
                Ok(Ok(stream)) => return Ok((stream, send_proxy_line)),
                Ok(Err(error)) => format!("{version} の {name}（{addr}）: {error}"),
                Err(_) => format!("{version} の {name}（{addr}）: 時間切れ"),
            },
            Err(error) => error,
        };
        if Instant::now() + RETRY_EVERY >= deadline {
            return Err(last);
        }
        sleep(RETRY_EVERY).await;
    }
}

/// PROXY protocol v1 の1行。`client` は接続してきた相手、`local` はそれを受けた入口の場所。
pub fn proxy_header(client: SocketAddr, local: SocketAddr) -> String {
    let (family, client_ip, local_ip) = match (client.ip(), local.ip()) {
        (IpAddr::V4(c), IpAddr::V4(l)) => ("TCP4", IpAddr::V4(c), IpAddr::V4(l)),
        (c, l) => ("TCP6", IpAddr::V6(v6(c)), IpAddr::V6(v6(l))),
    };
    format!(
        "PROXY {family} {client_ip} {local_ip} {} {}\r\n",
        client.port(),
        local.port()
    )
}

fn v6(ip: IpAddr) -> std::net::Ipv6Addr {
    match ip {
        IpAddr::V4(ip) => ip.to_ipv6_mapped(),
        IpAddr::V6(ip) => ip,
    }
}

/// 1つの待ち受けで接続を受け、今の版へ中継し続ける。今の版のファイルが中継先を `proxy_targets` に
/// 書いていれば、中継の初めに本当の相手を [`proxy_header`] で送る（接続ごとに決める）。
pub async fn serve(listener: TcpListener, target: String, active_file: PathBuf, hold: Duration) {
    loop {
        let (client, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                eprintln!("deck-entry: 受けられない: {error}");
                sleep(RETRY_EVERY).await;
                continue;
            }
        };
        let target = target.clone();
        let active_file = active_file.clone();
        tokio::spawn(async move {
            let mut client = client;
            let (mut upstream, send_proxy_line) =
                match connect_target(&active_file, &target, hold).await {
                    Ok(connected) => connected,
                    Err(error) => {
                        eprintln!("deck-entry: {peer} を中継できない: {error}");
                        return;
                    }
                };
            if send_proxy_line {
                let header = match client.local_addr() {
                    Ok(local) => proxy_header(peer, local),
                    Err(error) => {
                        eprintln!("deck-entry: {peer} の受けた場所が分からない: {error}");
                        return;
                    }
                };
                if let Err(error) = upstream.write_all(header.as_bytes()).await {
                    eprintln!("deck-entry: {peer} の相手を中継先へ伝えられない: {error}");
                    return;
                }
            }
            let _ = client.set_nodelay(true);
            let _ = upstream.set_nodelay(true);
            // 片方が閉じたら終わる。途中で切れるのは利用者側の都合もあるので、ログには出さない。
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        });
    }
}

/// 全部の場所で待ち受けを始める。1つでも取れなければ、何も始めずに失敗する。
pub async fn bind_all(config: &EntryConfig) -> io::Result<Vec<(Listen, TcpListener)>> {
    let mut listeners = Vec::new();
    for listen in &config.listen {
        let listener = TcpListener::bind(listen.bind)
            .await
            .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", listen.bind)))?;
        listeners.push((listen.clone(), listener));
    }
    Ok(listeners)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen(bind: &str) -> Listen {
        Listen {
            bind: bind.parse().unwrap(),
            target: "api".into(),
        }
    }

    #[test]
    fn only_loopback_and_tailnet_addresses_are_listened_on() {
        for ok in [
            "127.0.0.1:18765",
            "100.64.0.1:18765",
            "100.127.255.1:1",
            "[::1]:18765",
        ] {
            assert!(check_bind(ok.parse().unwrap()).is_ok(), "{ok}");
        }
        for no in [
            "0.0.0.0:18765",
            "192.168.1.2:18765",
            "100.128.0.1:1",
            "[::]:18765",
        ] {
            assert!(check_bind(no.parse().unwrap()).is_err(), "{no}");
        }
    }

    #[test]
    fn config_rejects_unknown_fields_and_empty_listens() {
        let ok: EntryConfig = serde_json::from_str(
            r#"{"listen": [{"bind": "127.0.0.1:1", "target": "api"}], "active_file": "/a"}"#,
        )
        .unwrap();
        assert!(ok.check().is_ok());
        assert_eq!(ok.hold(), Duration::from_secs(DEFAULT_HOLD_SECS));
        assert!(
            serde_json::from_str::<EntryConfig>(
                r#"{"listen": [], "active_file": "/a", "extra": 1}"#
            )
            .is_err()
        );
        let empty = EntryConfig {
            listen: vec![],
            active_file: "/a".into(),
            hold_secs: None,
        };
        assert!(empty.check().is_err());
        let open = EntryConfig {
            listen: vec![listen("0.0.0.0:1")],
            ..empty
        };
        assert!(open.check().is_err());
    }

    #[test]
    fn the_listen_entries_do_not_choose_the_proxy_line() {
        // 行を送るかは版ごとに active.json で決める。待ち受けの欄では選ばない（前の案の欄は断る）。
        let config: Result<EntryConfig, _> = serde_json::from_str(
            r#"{"listen": [{"bind": "100.64.0.1:1", "target": "api", "send_client_address": true}],
                "active_file": "/a"}"#,
        );
        assert!(config.is_err());
    }

    #[test]
    fn proxy_header_names_the_real_client() {
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert_eq!(
            proxy_header(at("100.64.1.2:51234"), at("100.64.0.1:18765")),
            "PROXY TCP4 100.64.1.2 100.64.0.1 51234 18765\r\n"
        );
        assert_eq!(
            proxy_header(at("[::1]:40000"), at("[::1]:18765")),
            "PROXY TCP6 ::1 ::1 40000 18765\r\n"
        );
        assert_eq!(
            proxy_header(at("127.0.0.1:40000"), at("[::1]:18765")),
            "PROXY TCP6 ::ffff:127.0.0.1 ::1 40000 18765\r\n"
        );
    }

    #[tokio::test]
    async fn the_header_goes_first_only_to_marked_versions() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let file = dir.path().join("active.json");
        let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let entry_addr = entry.local_addr().unwrap();
        let task = tokio::spawn(serve(
            entry,
            "api".into(),
            file.clone(),
            Duration::from_secs(5),
        ));
        // 入口は接続ごとに今の版のファイルを読むので、印のある版とない版を行き来しても、それぞれの
        // 版が読める形で届く（切り替えと戻しで要求が壊れない）。
        for marked in [true, false, true] {
            let field = if marked { "proxy_targets" } else { "targets" };
            std::fs::write(
                &file,
                format!(r#"{{"version": "v1", "{field}": {{"api": "{upstream_addr}"}}}}"#),
            )
            .unwrap();
            let mut client = TcpStream::connect(entry_addr).await.unwrap();
            let client_addr = client.local_addr().unwrap();
            client.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
            client.shutdown().await.unwrap();
            let (mut relayed, _) = upstream.accept().await.unwrap();
            let mut got = String::new();
            relayed.read_to_string(&mut got).await.unwrap();
            let expected = if marked {
                format!(
                    "{}GET / HTTP/1.1\r\n",
                    proxy_header(client_addr, entry_addr)
                )
            } else {
                "GET / HTTP/1.1\r\n".to_string()
            };
            assert_eq!(got, expected);
        }
        task.abort();
    }

    #[test]
    fn proxy_targets_are_only_for_the_api() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("active.json");
        let write = |text: &str| std::fs::write(&file, text).unwrap();
        write(
            r#"{"version": "v2", "targets": {"cloud": "127.0.0.1:18782"},
                "proxy_targets": {"api": "127.0.0.1:18781"}}"#,
        );
        let api = read_target(&file, "api").unwrap();
        assert_eq!(api.addr, "127.0.0.1:18781".parse().unwrap());
        assert!(api.send_proxy_line);
        assert!(!read_target(&file, "cloud").unwrap().send_proxy_line);
        // api 以外へは送らない。
        write(r#"{"version": "v2", "proxy_targets": {"cloud": "127.0.0.1:18782"}}"#);
        assert!(read_target(&file, "cloud").is_err());
        // 両方に書いたものは、どちらか分からないので使わない。
        write(
            r#"{"version": "v2", "targets": {"api": "127.0.0.1:18781"},
                "proxy_targets": {"api": "127.0.0.1:18781"}}"#,
        );
        assert!(read_target(&file, "api").is_err());
        // このPCの外は、proxy_targets でも使わない。
        write(r#"{"version": "v2", "proxy_targets": {"api": "192.168.0.2:18781"}}"#);
        assert!(read_target(&file, "api").is_err());
    }

    #[test]
    fn an_old_entry_cannot_reach_a_marked_version_without_the_line() {
        // proxy_targets を知らない入口（targets だけを読む）は、印のある版の api を見つけられない。
        // 行を送らずに中継して、見出しを偽れる形にはならない。
        #[derive(Deserialize)]
        struct OldActive {
            targets: BTreeMap<String, SocketAddr>,
        }
        let old: OldActive = serde_json::from_str(
            r#"{"version": "v2", "targets": {"cloud": "127.0.0.1:18782"},
                "proxy_targets": {"api": "127.0.0.1:18781"}}"#,
        )
        .unwrap();
        assert!(!old.targets.contains_key("api"));
    }

    #[test]
    fn targets_outside_this_pc_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("active.json");
        std::fs::write(
            &file,
            r#"{"version": "v1", "slot": "a", "targets": {"api": "127.0.0.1:18781", "cloud": "192.168.0.2:18782"}}"#,
        )
        .unwrap();
        assert_eq!(
            read_target(&file, "api").unwrap(),
            Target {
                version: "v1".into(),
                addr: "127.0.0.1:18781".parse().unwrap(),
                send_proxy_line: false,
            }
        );
        assert!(read_target(&file, "cloud").is_err());
        assert!(read_target(&file, "missing").is_err());
        assert!(read_target(&dir.path().join("none.json"), "api").is_err());
    }
}
