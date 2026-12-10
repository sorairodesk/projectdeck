//! Deck の入口。決まった場所（画面と API、クラウドの MCP）で待ち受け、今動いている版の
//! deck-service へ TCP のまま中継する。
//!
//! 中継先は「今の版」のファイル（`active_file`）に書き、接続ごとに読み直す。版の切り替えは、新しい版を
//! 別のポートで立てて確かめてから、このファイルを書き換えるだけで済む。切り替えの間（前の版を止めて
//! 新しい版が待ち受けるまで）に来た接続は、`hold_secs` の間つなぎ直しを続けて待たせるので、
//! 利用者からは少し遅い応答に見えるだけで、失敗にはならない。
//!
//! HTTP は解かないので、`Host` などのヘッダーも SSE もそのまま deck-service に届く。

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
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

/// 今の版の中継先（`active_file` の中身）。切り替えの道具が書き、入口は接続ごとに読む。
/// 道具が書くほかの欄（切り替えた時刻など）は読まずに無視する。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Active {
    /// 版の名前。ログに出すだけ。
    pub version: String,
    /// 中継先の名前と場所。このPCの中（loopback）だけを許す。
    pub targets: BTreeMap<String, SocketAddr>,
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
pub fn read_target(active_file: &Path, name: &str) -> Result<(String, SocketAddr), String> {
    let text = std::fs::read_to_string(active_file)
        .map_err(|error| format!("{}: {error}", active_file.display()))?;
    let active: Active = serde_json::from_str(&text)
        .map_err(|error| format!("{}: {error}", active_file.display()))?;
    let target = *active
        .targets
        .get(name)
        .ok_or_else(|| format!("{}: 中継先 {name} がない", active_file.display()))?;
    if !target.ip().is_loopback() {
        return Err(format!(
            "{}: 中継先 {name} = {target} はこのPCの外なので使わない",
            active_file.display()
        ));
    }
    Ok((active.version, target))
}

/// 今の版の `name` へつなぐ。つながらなければ、ファイルを読み直しながら `hold` の間つなぎ直す。
pub async fn connect_target(
    active_file: &Path,
    name: &str,
    hold: Duration,
) -> Result<TcpStream, String> {
    let deadline = Instant::now() + hold;
    loop {
        let last = match read_target(active_file, name) {
            Ok((version, target)) => {
                match timeout(CONNECT_TIMEOUT, TcpStream::connect(target)).await {
                    Ok(Ok(stream)) => return Ok(stream),
                    Ok(Err(error)) => format!("{version} の {name}（{target}）: {error}"),
                    Err(_) => format!("{version} の {name}（{target}）: 時間切れ"),
                }
            }
            Err(error) => error,
        };
        if Instant::now() + RETRY_EVERY >= deadline {
            return Err(last);
        }
        sleep(RETRY_EVERY).await;
    }
}

/// 1つの待ち受けで接続を受け、今の版へ中継し続ける。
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
            let mut upstream = match connect_target(&active_file, &target, hold).await {
                Ok(stream) => stream,
                Err(error) => {
                    eprintln!("deck-entry: {peer} を中継できない: {error}");
                    return;
                }
            };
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
            ("v1".into(), "127.0.0.1:18781".parse().unwrap())
        );
        assert!(read_target(&file, "cloud").is_err());
        assert!(read_target(&file, "missing").is_err());
        assert!(read_target(&dir.path().join("none.json"), "api").is_err());
    }
}
