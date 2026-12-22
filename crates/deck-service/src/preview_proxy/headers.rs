//! 中継の頭の書き換え。dev server へ Deck の資格を渡さず、応答で Deck を巻き込む見出しを消す。

use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use deck_api::TOKEN_COOKIE;

use crate::ApiToken;
use crate::auth::{cookie_pairs, split_pair};

/// 入口の Cookie の名前の頭。後ろに待ち受けのポートを付ける（同じ host の別の Deck と混ざらないように）。
pub const COOKIE_PREFIX: &str = "deck_preview_";

/// 中継の間だけの見出し（RFC 9110 の 7.6.1）と、こちらで付け直すもの。
const HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// 書き換えに使うもの。
#[derive(Debug, Clone)]
pub struct Rewrite {
    /// dev server のポート。
    pub port: u16,
    /// 入口のオリジン（`<scheme>://<Host の値>`）。
    pub own_origin: String,
    /// 枠に入れてよい Deck のオリジン。
    pub deck_origin: String,
    pub https: bool,
}

impl Rewrite {
    fn upstream_origin(&self) -> String {
        format!("http://localhost:{}", self.port)
    }
}

fn is_hop(name: &HeaderName, listed: &[String]) -> bool {
    HOP.contains(&name.as_str()) || listed.iter().any(|l| l == name.as_str())
}

/// `Connection` に並んだ名前。
fn connection_listed(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|b| *b == b','))
        .map(|name| String::from_utf8_lossy(name).trim().to_ascii_lowercase())
        .collect()
}

/// Deck が使う名前の Cookie か。名前が空のもの（`=deck_token=…` は、名前つきとして読む相手がいる）も、
/// 予約した名前として扱う。
fn reserved_cookie(name: &[u8]) -> bool {
    let name = name.to_ascii_lowercase();
    name.is_empty() || name == TOKEN_COOKIE.as_bytes() || name.starts_with(COOKIE_PREFIX.as_bytes())
}

fn is_token(token: Option<&ApiToken>, value: &[u8]) -> bool {
    token.is_some_and(|token| std::str::from_utf8(value).is_ok_and(|value| token.matches(value)))
}

/// dev server へ渡す見出し。`Host` と長さ・`Connection` は、送る側（[`super::upstream`]）が付ける。
pub fn to_upstream(source: &HeaderMap, rewrite: &Rewrite, token: Option<&ApiToken>) -> HeaderMap {
    let listed = connection_listed(source);
    // 時刻で確かめる続きの読み込みは、続きでなく全部を返させる。
    let by_date = source
        .get_all(header::IF_RANGE)
        .iter()
        .any(|value| !value.as_bytes().ends_with(b"\""));
    let mut out = HeaderMap::new();
    for (name, value) in source {
        let text = name.as_str();
        if is_hop(name, &listed)
            || matches!(
                text,
                "host"
                    | "content-length"
                    | "expect"
                    | "cookie"
                    | "forwarded"
                    | "via"
                    | "x-real-ip"
                    | "service-worker"
                    // 更新時刻だけで 304 を返す dev server は、別の Track の同じパスの写しを使わせる
                    // （オリジンを Track で共有するため）。中身で決まる ETag だけで確かめさせる。
                    | "if-modified-since"
                    | "if-unmodified-since"
            )
            || text.starts_with("x-forwarded-")
            || text.starts_with("tailscale-")
            || (by_date && matches!(text, "if-range" | "range"))
        {
            continue;
        }
        let value = match text {
            "authorization" => {
                let secret = value.as_bytes().trim_ascii();
                let secret = secret
                    .iter()
                    .position(|b| *b == b' ')
                    .map_or(secret, |at| secret[at + 1..].trim_ascii());
                if is_token(token, secret) {
                    continue;
                }
                value.clone()
            }
            // 受ける側で、自分のオリジンだけだと確かめてある。
            "origin" => match HeaderValue::from_str(&rewrite.upstream_origin()) {
                Ok(value) => value,
                Err(_) => continue,
            },
            "referer" => {
                let Some(rest) = value
                    .to_str()
                    .ok()
                    .and_then(|v| v.strip_prefix(rewrite.own_origin.as_str()))
                    .filter(|rest| rest.is_empty() || rest.starts_with('/'))
                else {
                    continue;
                };
                match HeaderValue::from_str(&format!("{}{rest}", rewrite.upstream_origin())) {
                    Ok(value) => value,
                    Err(_) => continue,
                }
            }
            _ => value.clone(),
        };
        out.append(name.clone(), value);
    }
    let kept: Vec<&[u8]> = cookie_pairs(source)
        .filter(|pair| {
            let (name, value) = split_pair(pair);
            !reserved_cookie(name) && !is_token(token, value)
        })
        .collect();
    if !kept.is_empty()
        && let Ok(value) = HeaderValue::from_bytes(&kept.join(&b"; "[..]))
    {
        out.insert(header::COOKIE, value);
    }
    out
}

/// ブラウザへ返す見出し。長さは、送る側が本文の形に合わせて残すか決める。
pub fn to_browser(source: &HeaderMap, rewrite: &Rewrite) -> HeaderMap {
    let listed = connection_listed(source);
    let mut out = HeaderMap::new();
    let mut no_store = false;
    for (name, value) in source {
        let text = name.as_str();
        if is_hop(name, &listed)
            || matches!(
                text,
                // host 全体に効き、同じ host の Deck まで巻き込むもの。
                "strict-transport-security"
                    | "clear-site-data"
                    | "alt-svc"
                    | "public-key-pins"
                    | "public-key-pins-report-only"
                    | "service-worker-allowed"
                    | "x-frame-options"
                    // `to_upstream` の If-Modified-Since と同じわけ。
                    | "last-modified"
            )
        {
            continue;
        }
        let value = match text {
            "set-cookie" => set_cookie(value, rewrite.https),
            "location" | "content-location" => Some(location(value, rewrite)),
            "content-security-policy" => {
                for policy in policies(value, rewrite.https) {
                    out.append(name.clone(), policy);
                }
                None
            }
            "referrer-policy" if value.as_bytes().trim_ascii() == b"no-referrer" => {
                // 同じオリジンのフォームの POST まで `Origin: null` になり、受ける側の確かめで断られる。
                Some(HeaderValue::from_static("same-origin"))
            }
            "cache-control" => {
                no_store |= value
                    .as_bytes()
                    .to_ascii_lowercase()
                    .windows(8)
                    .any(|w| w == b"no-store");
                None
            }
            _ => Some(value.clone()),
        };
        if let Some(value) = value {
            out.append(name.clone(), value);
        }
    }
    // ポートを Track で共有するので、別の Track の同じパスの写しを、確かめずに使わせない。
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if no_store { "no-store" } else { "no-cache" }),
    );
    out.append(
        header::CONTENT_SECURITY_POLICY,
        frame_policy(&rewrite.deck_origin),
    );
    out.entry("cross-origin-resource-policy")
        .or_insert(HeaderValue::from_static("same-origin"));
    out
}

/// 枠に入れてよいのは、自分と Deck だけ。
pub fn frame_policy(deck_origin: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("frame-ancestors 'self' {deck_origin}"))
        .unwrap_or(HeaderValue::from_static("frame-ancestors 'self'"))
}

fn set_cookie(value: &HeaderValue, https: bool) -> Option<HeaderValue> {
    let mut parts = value.as_bytes().split(|b| *b == b';');
    let first = parts.next()?.trim_ascii();
    if reserved_cookie(split_pair(first).0) {
        return None;
    }
    let mut out = first.to_vec();
    for part in parts {
        let part = part.trim_ascii();
        let (name, attribute) = match part.iter().position(|b| *b == b'=') {
            Some(at) => (part[..at].trim_ascii(), part[at + 1..].trim_ascii()),
            None => (part, &b""[..]),
        };
        // Deck の host のほかへ広げない。http の入口では Secure の Cookie は保存されない。
        if name.eq_ignore_ascii_case(b"domain") || (!https && name.eq_ignore_ascii_case(b"secure"))
        {
            continue;
        }
        out.extend_from_slice(b"; ");
        if !https
            && name.eq_ignore_ascii_case(b"samesite")
            && attribute.eq_ignore_ascii_case(b"none")
        {
            out.extend_from_slice(b"SameSite=Lax");
        } else {
            out.extend_from_slice(part);
        }
    }
    HeaderValue::from_bytes(&out).ok()
}

/// dev server 自身を指す URL を、入口のものにする。パスだけにすると、`//ほかの host` で外へ飛ばせるので、
/// 入口のオリジンを付ける。
fn location(value: &HeaderValue, rewrite: &Rewrite) -> HeaderValue {
    let bytes = value.as_bytes();
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        let prefix = format!("http://{host}:{}", rewrite.port);
        if let Some(rest) = bytes.strip_prefix(prefix.as_bytes())
            && matches!(rest.first(), None | Some(b'/' | b'?' | b'#'))
        {
            let url = [rewrite.own_origin.as_bytes(), rest].concat();
            return HeaderValue::from_bytes(&url).unwrap_or_else(|_| value.clone());
        }
    }
    value.clone()
}

/// アプリの CSP から、枠の決まり（Deck の枠に出せなくなる）と、http の入口で資源を全部 https にする
/// 指示だけを外す。
fn policies(value: &HeaderValue, https: bool) -> Vec<HeaderValue> {
    value
        .as_bytes()
        .split(|b| *b == b',')
        .filter_map(|policy| {
            let kept: Vec<&[u8]> = policy
                .split(|b| *b == b';')
                .map(<[u8]>::trim_ascii)
                .filter(|directive| {
                    let name = directive
                        .split(u8::is_ascii_whitespace)
                        .next()
                        .unwrap_or_default();
                    !directive.is_empty()
                        && !name.eq_ignore_ascii_case(b"frame-ancestors")
                        && (https || !name.eq_ignore_ascii_case(b"upgrade-insecure-requests"))
                })
                .collect();
            (!kept.is_empty())
                .then(|| HeaderValue::from_bytes(&kept.join(&b"; "[..])).ok())
                .flatten()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn rewrite() -> Rewrite {
        Rewrite {
            port: 10_000,
            own_origin: "http://deck:28767".into(),
            deck_origin: "http://deck".into(),
            https: false,
        }
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_bytes(value.as_bytes()).unwrap());
        }
        map
    }

    fn sent(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let token = ApiToken::new(TOKEN).unwrap();
        to_upstream(&headers(pairs), &rewrite(), Some(&token))
    }

    fn back(pairs: &[(&'static str, &str)]) -> HeaderMap {
        to_browser(&headers(pairs), &rewrite())
    }

    /// Track でオリジンを共有するので、更新時刻では「変わっていない」と確かめさせない。
    #[test]
    fn dates_do_not_validate_a_copy() {
        let date = "Tue, 22 Dec 2026 08:00:00 GMT";
        let out = sent(&[
            ("if-modified-since", date),
            ("if-unmodified-since", date),
            ("if-range", date),
            ("range", "bytes=5-"),
            ("if-none-match", "\"a\""),
        ]);
        let names: Vec<_> = out.keys().map(|name| name.as_str()).collect();
        assert_eq!(names, ["if-none-match"]);
        let kept = sent(&[("if-range", "\"a\""), ("range", "bytes=5-")]);
        assert_eq!(kept.len(), 2);
        let out = back(&[("last-modified", date), ("etag", "\"a\"")]);
        assert!(!out.contains_key("last-modified") && out.contains_key("etag"));
    }

    #[test]
    fn deck_credentials_never_reach_the_app() {
        let old = "f".repeat(64);
        let cookie = format!(
            "名前=日本語; {TOKEN_COOKIE}={old}; {COOKIE_PREFIX}28767=abc; app=1; copy={TOKEN}; ={TOKEN_COOKIE}=x; bare"
        );
        let out = sent(&[
            ("cookie", &cookie),
            ("cookie", &format!("{TOKEN_COOKIE}={TOKEN}; app2=2")),
            ("authorization", &format!("Bearer {TOKEN}")),
            ("tailscale-user-login", "a@b"),
            ("x-forwarded-for", "100.64.0.9"),
            ("x-real-ip", "100.64.0.9"),
            ("forwarded", "for=x"),
            ("via", "x"),
            ("host", "deck:28767"),
            ("expect", "100-continue"),
            ("connection", "keep-alive, x-secret"),
            ("x-secret", "1"),
            ("accept", "*/*"),
        ]);
        assert_eq!(
            out.get("cookie").unwrap().as_bytes(),
            "名前=日本語; app=1; app2=2".as_bytes()
        );
        let mut names: Vec<_> = out.keys().map(|n| n.as_str().to_owned()).collect();
        names.sort();
        assert_eq!(names, ["accept", "cookie"]);
        // アプリが自分で付けたものは渡す。
        let own = sent(&[("authorization", "Bearer mine")]);
        assert_eq!(own["authorization"], "Bearer mine");
    }

    #[test]
    fn the_app_sees_itself_as_localhost() {
        let out = sent(&[
            ("origin", "http://deck:28767"),
            ("referer", "http://deck:28767/a?b=1"),
        ]);
        assert_eq!(out["origin"], "http://localhost:10000");
        assert_eq!(out["referer"], "http://localhost:10000/a?b=1");
        for other in ["http://deck/web/", "http://deck:287670/", "http://x/"] {
            assert!(!sent(&[("referer", other)]).contains_key("referer"));
        }
    }

    #[test]
    fn headers_that_reach_the_whole_host_are_removed() {
        let out = back(&[
            ("strict-transport-security", "max-age=1"),
            ("clear-site-data", "\"cookies\""),
            ("alt-svc", "h3=\":1\""),
            ("service-worker-allowed", "/"),
            ("x-frame-options", "DENY"),
            ("transfer-encoding", "chunked"),
            ("cache-control", "max-age=31536000, immutable"),
            ("referrer-policy", "no-referrer"),
            ("etag", "\"a\""),
        ]);
        let mut names: Vec<_> = out.keys().map(|n| n.as_str().to_owned()).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "cache-control",
                "content-security-policy",
                "cross-origin-resource-policy",
                "etag",
                "referrer-policy",
            ]
        );
        assert_eq!(out["cache-control"], "no-cache");
        assert_eq!(out["referrer-policy"], "same-origin");
        assert_eq!(
            back(&[("cache-control", "private, No-Store")])["cache-control"],
            "no-store"
        );
    }

    #[test]
    fn the_app_cannot_touch_deck_cookies() {
        for cookie in [
            format!("{TOKEN_COOKIE}=; Max-Age=0; Path=/"),
            format!(" {TOKEN_COOKIE} =x"),
            format!("={TOKEN_COOKIE}=x"),
            format!("{COOKIE_PREFIX}28767=x"),
            TOKEN_COOKIE.to_string(),
        ] {
            assert!(
                !back(&[("set-cookie", &cookie)]).contains_key("set-cookie"),
                "{cookie}"
            );
        }
        let out = back(&[
            (
                "set-cookie",
                "a=名; Domain=deck; Secure; HttpOnly; SameSite=None; Path=/",
            ),
            ("set-cookie", "b=2"),
        ]);
        let all: Vec<_> = out.get_all("set-cookie").iter().collect();
        assert_eq!(
            all[0].as_bytes(),
            "a=名; HttpOnly; SameSite=Lax; Path=/".as_bytes()
        );
        assert_eq!(all[1], "b=2");
    }

    #[test]
    fn redirects_stay_inside() {
        let go = |to: &str| back(&[("location", to)])["location"].clone();
        assert_eq!(go("http://localhost:10000/a?b"), "http://deck:28767/a?b");
        assert_eq!(go("http://127.0.0.1:10000"), "http://deck:28767");
        assert_eq!(go("http://[::1]:10000/"), "http://deck:28767/");
        assert_eq!(
            go("http://localhost:10000//evil.example/"),
            "http://deck:28767//evil.example/"
        );
        for other in [
            "/login",
            "https://example.com/",
            "http://localhost:100001/",
            "http://localhost:10000@evil.example/",
        ] {
            assert_eq!(go(other), other);
        }
    }

    #[test]
    fn only_the_frame_rule_of_the_app_is_replaced() {
        let out = back(&[(
            "content-security-policy",
            "default-src 'self'; Frame-Ancestors 'none'; upgrade-insecure-requests, frame-ancestors 'none'",
        )]);
        let all: Vec<_> = out.get_all("content-security-policy").iter().collect();
        assert_eq!(
            all,
            ["default-src 'self'", "frame-ancestors 'self' http://deck"]
        );
        let https = Rewrite {
            https: true,
            ..rewrite()
        };
        let out = to_browser(
            &headers(&[("content-security-policy", "upgrade-insecure-requests")]),
            &https,
        );
        assert_eq!(out.get_all("content-security-policy").iter().count(), 2);
    }
}
