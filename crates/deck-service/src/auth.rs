//! API（`/v2/…`）のトークン認証。取り決めは [`deck_api::AUTH_SESSION_PATH`] の周りの説明を見る。
//!
//! トークンそのものは持たず、SHA-256 だけを持つ。比べるときも、出されたトークンのハッシュを
//! 時間が一定の方法で比べる。

use std::fs;
use std::net::SocketAddr;
use std::path::Path;

use axum::http::{HeaderMap, header};
use deck_api::{TOKEN_COOKIE, token_from_file_text};
use sha2::{Digest, Sha256};

use crate::ClientAddr;

/// 設定したトークン（のハッシュ）。
pub struct ApiToken {
    sha256: [u8; 32],
}

impl std::fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiToken(…)")
    }
}

impl ApiToken {
    /// トークンの文字列から作る。形は [`deck_api::token_well_formed`] で確かめる。
    pub fn new(token: &str) -> Result<Self, String> {
        let token = token_from_file_text(token)?;
        Ok(Self {
            sha256: Sha256::digest(token.as_bytes()).into(),
        })
    }

    /// ファイルから読む。ほかの利用者が読めるファイル（Unix の権限で group か other に何か付いている）は断る。
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let shown = path.display();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(path)
                .map_err(|error| format!("{shown}: {error}"))?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                return Err(format!(
                    "{shown}: ほかの利用者も読める。本人だけにする（chmod 600 {shown}）"
                ));
            }
        }
        let text = fs::read_to_string(path).map_err(|error| format!("{shown}: {error}"))?;
        Self::new(&text).map_err(|error| format!("{shown}: {error}"))
    }

    /// 出されたトークンが合うか。
    pub fn matches(&self, presented: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(presented.as_bytes()).into();
        digest
            .iter()
            .zip(self.sha256.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
    }

    /// 要求のヘッダーにあるトークン（`Authorization: Bearer` か Cookie）のどれかが合うか。
    pub fn allows(&self, headers: &HeaderMap) -> bool {
        self.allows_bearer(headers) || self.allows_cookie(headers)
    }

    /// `Authorization: Bearer` のトークンが合うか。画面でないもの（エージェントなど）が使う。
    pub(crate) fn allows_bearer(&self, headers: &HeaderMap) -> bool {
        bearer_tokens(headers).any(|token| self.matches(token))
    }

    /// Cookie のトークンが合うか。ブラウザが勝手に付けるので、これだけでは画面からの要求とは分からない。
    pub(crate) fn allows_cookie(&self, headers: &HeaderMap) -> bool {
        cookie_tokens(headers).any(|token| self.matches(token))
    }
}

/// Tailscale Serve が付ける、利用者の login の見出し。
pub const TAILSCALE_USER_LOGIN: &str = "tailscale-user-login";

/// Tailscale Serve の利用者の見出しで通す利用者（#148。設定は [`crate::TailscaleIdentityConfig`]）。
///
/// 見出しを信じるのは、相手が loopback で、そのことを確かな出どころから知った要求だけ（[`Self::allows`]）。
/// 設定を間違えても、loopback の外の相手を見出しで通すことはない側に倒す。
#[derive(Debug, Clone)]
pub struct TailscaleIdentity {
    /// `@` の前と、小文字にした `@` の後ろ。
    allowed: Vec<(String, String)>,
    /// Tailscale Serve がこの deck-service の待ち受けへ直接つなぐ（間に deck-entry などの TCP の中継が
    /// ない）。そのときだけ、PROXY の行のない loopback の接続を Serve からのものとして扱う。
    serve_direct: bool,
}

impl TailscaleIdentity {
    /// 通す login の一覧から作る。形は設定を読むときに確かめてあるので、`@` のないものは使わない。
    /// `serve_direct` は [`crate::TailscaleIdentityConfig::serve_direct`]。
    pub fn new(logins: &[String], serve_direct: bool) -> Self {
        Self {
            allowed: logins
                .iter()
                .filter_map(|login| split_login(login))
                .collect(),
            serve_direct,
        }
    }

    /// 通す利用者がいるか。空なら見出しでは何も通さない。
    pub fn enabled(&self) -> bool {
        !self.allowed.is_empty()
    }

    /// 見出しの login が一覧にあり、相手が確かに loopback か。
    ///
    /// - TCP の相手が loopback でなければ通さない（tailnet や LAN から直接届いた要求の見出しは、相手が
    ///   好きに書ける）。相手が分からない要求も通さない。
    /// - 接続の初めに PROXY の行があれば（入口が送る。loopback の相手からの行だけを読む）、行が伝えた
    ///   相手が loopback のとき（Tailscale Serve → 入口の loopback の待ち受け → deck-service）だけ通す。
    /// - 行がなければ、`serve_direct` のときだけ通す。入口の後ろで行が来ないのは、入口が古いか、この版へ
    ///   行を送る印がないか、ほかの TCP の中継が前にあるときで、TCP の相手の `127.0.0.1` は本当の相手では
    ///   ないかもしれないので信じない。
    ///
    /// 見出しが2つ以上あるもの、文字として読めないものも通さない。
    pub fn allows(&self, headers: &HeaderMap, client: Option<&ClientAddr>) -> bool {
        if !self.enabled() {
            return false;
        }
        let Some(client) = client else {
            return false;
        };
        if !is_loopback(client.peer()) {
            return false;
        }
        let trusted = match client.relayed_from() {
            Some(source) => is_loopback(source),
            None => self.serve_direct,
        };
        if !trusted {
            return false;
        }
        let mut values = headers.get_all(TAILSCALE_USER_LOGIN).iter();
        let (Some(value), None) = (values.next(), values.next()) else {
            return false;
        };
        let Some((user, domain)) = value.to_str().ok().and_then(split_login) else {
            return false;
        };
        self.allowed.iter().any(|(u, d)| *u == user && *d == domain)
    }
}

fn is_loopback(addr: SocketAddr) -> bool {
    addr.ip().to_canonical().is_loopback()
}

/// `名前@ドメイン` を分け、ドメインを小文字にする。前後の空白は除く。
fn split_login(login: &str) -> Option<(String, String)> {
    let (user, domain) = login.trim().rsplit_once('@')?;
    (!user.is_empty() && !domain.is_empty())
        .then(|| (user.to_string(), domain.to_ascii_lowercase()))
}

/// 要求が出している `Authorization: Bearer <トークン>`。
fn bearer_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| {
            let (scheme, token) = value.trim().split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
        })
        .filter(|token| !token.is_empty())
}

/// 要求が出している Cookie の [`TOKEN_COOKIE`]。
fn cookie_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    cookies(headers, TOKEN_COOKIE)
        .filter_map(|value| std::str::from_utf8(value).ok())
        .filter(|token| !token.is_empty())
}

/// Cookie の `name=value` の1つを分ける。`=` がなければ、名前のない値として扱う（ブラウザもそう読む）。
pub(crate) fn split_pair(pair: &[u8]) -> (&[u8], &[u8]) {
    match pair.iter().position(|b| *b == b'=') {
        Some(at) => (pair[..at].trim_ascii(), pair[at + 1..].trim_ascii()),
        None => (&[], pair.trim_ascii()),
    }
}

/// Cookie の見出しの `name=value` を、バイト列のまま並べる。同じ host のほかのポートのページが置いた
/// Cookie も届くので、文字として読めないものが1つ混ざっただけで、ほかの Cookie を落とさない。
pub(crate) fn cookie_pairs(headers: &HeaderMap) -> impl Iterator<Item = &[u8]> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|value| value.as_bytes().split(|b| *b == b';'))
        .map(<[u8]>::trim_ascii)
        .filter(|pair| !pair.is_empty())
}

/// 名前が `name` の Cookie の値。
pub(crate) fn cookies<'a>(headers: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = &'a [u8]> {
    cookie_pairs(headers)
        .map(split_pair)
        .filter(move |(found, _)| *found == name.as_bytes())
        .map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn token() -> String {
        "0123456789abcdef".repeat(4)
    }

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn accepts_bearer_and_cookie() {
        let api = ApiToken::new(&token()).unwrap();
        let bearer = format!("Bearer {}", token());
        assert!(api.allows(&headers(&[(header::AUTHORIZATION, &bearer)])));
        let lower = format!("bearer {}", token());
        assert!(api.allows(&headers(&[(header::AUTHORIZATION, &lower)])));
        let cookie = format!("theme=dark; {TOKEN_COOKIE}={}", token());
        assert!(api.allows(&headers(&[(header::COOKIE, &cookie)])));
    }

    /// 同じ host のほかのポートのページが、文字として読めない Cookie を置いても、Deck に入れなくならない。
    #[test]
    fn other_cookies_that_are_not_text_do_not_hide_the_token() {
        let api = ApiToken::new(&token()).unwrap();
        for noise in ["name=日本語".as_bytes(), b"x=\xff\xfe", b"bare", b"=v"] {
            let mut cookie = noise.to_vec();
            cookie.extend_from_slice(format!("; {TOKEN_COOKIE}={}", token()).as_bytes());
            let mut map = HeaderMap::new();
            map.insert(header::COOKIE, HeaderValue::from_bytes(&cookie).unwrap());
            assert!(api.allows(&map), "{noise:?}");
        }
    }

    #[test]
    fn rejects_missing_wrong_and_other_schemes() {
        let api = ApiToken::new(&token()).unwrap();
        assert!(!api.allows(&HeaderMap::new()));
        let wrong = format!("Bearer {}", "f".repeat(64));
        assert!(!api.allows(&headers(&[(header::AUTHORIZATION, &wrong)])));
        let basic = format!("Basic {}", token());
        assert!(!api.allows(&headers(&[(header::AUTHORIZATION, &basic)])));
        let other_cookie = format!("x{TOKEN_COOKIE}={}", token());
        assert!(!api.allows(&headers(&[(header::COOKIE, &other_cookie)])));
        assert!(!api.allows(&headers(&[(header::AUTHORIZATION, "Bearer ")])));
    }

    #[test]
    fn rejects_weak_tokens_and_hides_the_value() {
        assert!(ApiToken::new("short").is_err());
        let api = ApiToken::new(&token()).unwrap();
        assert!(!format!("{api:?}").contains("0123"));
    }

    fn login(value: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.append(TAILSCALE_USER_LOGIN, HeaderValue::from_str(value).unwrap());
        map
    }

    fn direct(peer: &str) -> ClientAddr {
        ClientAddr::new(peer.parse().unwrap())
    }

    fn relayed(peer: &str, source: &str) -> ClientAddr {
        ClientAddr::relayed(peer.parse().unwrap(), source.parse().unwrap())
    }

    #[test]
    fn tailscale_login_is_trusted_only_from_loopback_and_the_list() {
        let identity = TailscaleIdentity::new(&["alice@Example.com".into()], true);
        let alice = login("alice@example.com");
        let allows =
            |headers: &HeaderMap, client: ClientAddr| identity.allows(headers, Some(&client));
        assert!(allows(&alice, direct("127.0.0.1:50000")));
        assert!(allows(&alice, direct("[::1]:50000")));
        assert!(allows(&alice, direct("[::ffff:127.0.0.1]:50000")));
        // ドメインは大文字と小文字を区別しない。名前は区別する。
        assert!(allows(&login("alice@EXAMPLE.COM"), direct("127.0.0.1:1")));
        assert!(!allows(&login("Alice@example.com"), direct("127.0.0.1:1")));
        // loopback の外（tailnet・LAN から直接）や、相手の分からない要求の見出しは信じない。
        assert!(!allows(&alice, direct("100.64.1.2:50000")));
        assert!(!allows(&alice, direct("192.168.1.2:50000")));
        assert!(!identity.allows(&alice, None));
        // 一覧にない、空、2つある、見出しがない。
        assert!(!allows(&login("bob@example.com"), direct("127.0.0.1:1")));
        assert!(!allows(&login(""), direct("127.0.0.1:1")));
        let mut twice = login("alice@example.com");
        twice.append(
            TAILSCALE_USER_LOGIN,
            HeaderValue::from_static("bob@example.com"),
        );
        assert!(!allows(&twice, direct("127.0.0.1:1")));
        assert!(!allows(&HeaderMap::new(), direct("127.0.0.1:1")));
    }

    #[test]
    fn behind_the_entry_only_a_line_naming_loopback_is_trusted() {
        // 既定（serve_direct なし）は、入口の後ろにいるものとして扱う。
        let identity = TailscaleIdentity::new(&["alice@example.com".into()], false);
        let alice = login("alice@example.com");
        let allows = |client: ClientAddr| identity.allows(&alice, Some(&client));
        // 行のない loopback の接続は、入口が古いか行を送らない設定のとき、tailnet の相手かもしれない。
        assert!(!allows(direct("127.0.0.1:50000")));
        assert!(!allows(direct("[::1]:50000")));
        // 入口が loopback の待ち受け（Tailscale Serve が中継する先）で受けたものは通す。
        assert!(allows(relayed("127.0.0.1:40000", "127.0.0.1:50000")));
        assert!(allows(relayed(
            "127.0.0.1:40000",
            "[::ffff:127.0.0.1]:50000"
        )));
        // 入口が loopback の外の待ち受けで受けたものは通さない。
        assert!(!allows(relayed("127.0.0.1:40000", "100.64.1.2:50000")));
        // loopback を名乗る行でも、loopback の外の相手から届いたものは通さない（待ち受けはそもそも
        // 読まないが、ここでも断る）。
        assert!(!allows(relayed("100.64.1.2:40000", "127.0.0.1:50000")));
        // serve_direct でも、行があれば行の相手で決める。
        let direct_serve = TailscaleIdentity::new(&["alice@example.com".into()], true);
        let client = relayed("127.0.0.1:40000", "100.64.1.2:50000");
        assert!(!direct_serve.allows(&alice, Some(&client)));
    }

    #[test]
    fn empty_tailscale_list_lets_nobody_in() {
        let identity = TailscaleIdentity::new(&[], true);
        assert!(!identity.enabled());
        assert!(!identity.allows(&login("alice@example.com"), Some(&direct("127.0.0.1:1"))));
    }

    #[cfg(unix)]
    #[test]
    fn file_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        fs::write(&path, format!("{}\n", token())).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            ApiToken::from_file(&path)
                .unwrap_err()
                .contains("chmod 600")
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(ApiToken::from_file(&path).unwrap().matches(&token()));
    }
}
