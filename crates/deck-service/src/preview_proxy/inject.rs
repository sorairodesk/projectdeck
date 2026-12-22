//! アプリの HTML のページに、要素を選ぶスクリプト（`inspect.js`）を1つ入れる（#102）。
//!
//! 入れるのは、Deck の枠の中へのページの移動の、ふつうの HTML の応答だけ。アプリの CSP はゆるめない。今の
//! 決まりのままで動かないページには入れない（止められた要素は自分を消せず、残るため）。
//!
//! 場所は、文書の頭から順に読んで決める（文字で探すと、スクリプトの中の `"<head>"` に当たる）。読むのは
//! 頭の [`HEAD_MAX`] だけで、あとは流したままにする。

use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};
use tokio_stream::StreamExt;

const SCRIPT: &str = include_str!("inspect.js");
/// スクリプトを配る場所の頭。後ろに中身のハッシュと `.js` が付く。
const PATH_HEAD: &str = "/.deck-preview/inspect-";
/// 今のスクリプトを配る場所。
static PATH: LazyLock<String> = LazyLock::new(|| {
    let hash: String = Sha256::digest(SCRIPT)
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{PATH_HEAD}{hash}.js")
});

/// 入れる場所を決めるために、ためて読む長さの上限。
const HEAD_MAX: usize = 16 * 1024;
/// 入れる場所を決めるまでに待つ長さ。過ぎたら、入れずに流す（頭だけ返して待つページを止めない）。
const HEAD_WAIT: Duration = Duration::from_secs(1);

/// `path` がスクリプトの場所なら、その応答。中身は公開のリポジトリにあるものと同じなので、Cookie は見ない。
pub fn script(path: &str) -> Option<Response> {
    path.strip_prefix(PATH_HEAD)?;
    // 前の版のページが頼むハッシュの違うものにも、今の中身を返す（要素が残らないように）。
    let keep = match path == PATH.as_str() {
        true => "public, max-age=31536000, immutable",
        false => "no-store",
    };
    let headers = [
        (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
        (header::CACHE_CONTROL, keep),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ];
    Some((headers, SCRIPT).into_response())
}

/// 枠の中へのページの移動か。`Sec-Fetch-Dest` は https か localhost でしか付かない。ないときは、ブラウザが
/// 移動にだけ付ける `application/xml` で見分ける（Turbo や jQuery が HTML を取るときは `text/html` だけ）。
pub fn is_page_visit(method: &Method, headers: &HeaderMap) -> bool {
    let has = |name, word: &[u8]| {
        headers
            .get_all(name)
            .iter()
            .any(|value| find(&value.as_bytes().to_ascii_lowercase(), word).is_some())
    };
    method == Method::GET
        && has(header::ACCEPT, b"text/html")
        && headers.get("sec-fetch-dest").map_or_else(
            || has(header::ACCEPT, b"application/xml"),
            |dest| dest == "iframe",
        )
}

/// ページの移動の要求を、そのまま入れられる応答が返るものにする：圧縮なし、全部、写しを確かめない（入れる前の
/// 写しを使わせない）。
pub fn ask_plain(headers: &mut HeaderMap) {
    for name in [header::IF_NONE_MATCH, header::IF_RANGE, header::RANGE] {
        headers.remove(name);
    }
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
}

/// この応答に入れてよければ、入れる要素。
pub fn element_for(status: StatusCode, headers: &HeaderMap, https: bool) -> Option<String> {
    let starts = |name, word: &[u8]| {
        headers.get(name).is_some_and(|value| {
            let value = value.as_bytes().trim_ascii();
            value.len() >= word.len() && value[..word.len()].eq_ignore_ascii_case(word)
        })
    };
    let plain = !headers.contains_key(header::CONTENT_ENCODING)
        || starts(header::CONTENT_ENCODING, b"identity");
    let whole = !status.is_redirection()
        && !matches!(status, StatusCode::PARTIAL_CONTENT | StatusCode::NO_CONTENT);
    if !plain
        || !whole
        || !starts(header::CONTENT_TYPE, b"text/html")
        || starts(header::CONTENT_DISPOSITION, b"attachment")
    {
        return None;
    }
    let nonce = match allowed(headers, https)? {
        Some(nonce) => format!(" nonce=\"{nonce}\""),
        None => String::new(),
    };
    Some(format!("<script src=\"{}\"{nonce}></script>", *PATH))
}

/// アプリの CSP の全部の方針が、このスクリプトを動かしてよいとするか。よければ、付ける nonce（要らなければ
/// `None`）。
fn allowed(headers: &HeaderMap, https: bool) -> Option<Option<String>> {
    // nonce の要る方針が2つ以上あれば、どれにもあるものだけが使える。
    let mut nonces: Option<Vec<String>> = None;
    for value in headers.get_all(header::CONTENT_SECURITY_POLICY) {
        for policy in value.to_str().ok()?.split(',') {
            let directives: Vec<(String, Vec<&str>)> = policy
                .split(';')
                .filter_map(|directive| {
                    let mut words = directive.split_ascii_whitespace();
                    Some((words.next()?.to_ascii_lowercase(), words.collect()))
                })
                .collect();
            // 同じ名前が2つあれば、先のものだけが効く。
            let find = |name: &str| {
                directives
                    .iter()
                    .find(|(found, _)| found == name)
                    .map(|(_, sources)| sources)
            };
            let has = |sources: &[&str], word: &str| {
                sources
                    .iter()
                    .any(|source| source.eq_ignore_ascii_case(word))
            };
            // 自分のオリジンを持てないページでは、同じオリジンのスクリプトとして読めない。
            let runs = ["allow-scripts", "allow-same-origin"];
            if find("sandbox").is_some_and(|flags| !runs.iter().all(|flag| has(flags, flag))) {
                return None;
            }
            // スクリプトの決まりがない方針は、止めない。
            let Some(sources) = ["script-src-elem", "script-src", "default-src"]
                .into_iter()
                .find_map(find)
            else {
                continue;
            };
            let scheme = if https { "https:" } else { "http:" };
            if !has(sources, "'strict-dynamic'")
                && ["'self'", "*", scheme]
                    .iter()
                    .any(|word| has(sources, word))
            {
                continue;
            }
            let mut found: Vec<String> = sources
                .iter()
                .filter_map(|source| {
                    let quoted = source.strip_prefix('\'')?.strip_suffix('\'')?;
                    let (word, nonce) = quoted.split_once('-')?;
                    let fits = |c: char| c.is_ascii_alphanumeric() || "+/_=-".contains(c);
                    (word.eq_ignore_ascii_case("nonce")
                        && !nonce.is_empty()
                        && nonce.chars().all(fits))
                    .then(|| nonce.to_owned())
                })
                .collect();
            if let Some(before) = nonces {
                found.retain(|nonce| before.contains(nonce));
            }
            if found.is_empty() {
                return None;
            }
            nonces = Some(found);
        }
    }
    Some(nonces.and_then(|nonces| nonces.into_iter().next()))
}

/// 本文に `element` を入れる。入れたら、本文の長さや写しの見出しを `headers` から外す。
pub async fn insert(headers: &mut HeaderMap, body: Body, element: &str) -> Body {
    let mut parts = body.into_data_stream();
    let deadline = Instant::now() + HEAD_WAIT;
    let mut held: Vec<u8> = Vec::new();
    let mut after: Option<Result<Bytes, axum::Error>> = None;
    let at = loop {
        match place(&held) {
            Place::At(at) => break Some(at),
            Place::Nowhere => break None,
            Place::More(_) if held.len() >= HEAD_MAX => break None,
            Place::More(_) => {}
        }
        match timeout_at(deadline, parts.next()).await {
            Ok(Some(Ok(part))) => held.extend_from_slice(&part),
            // 途中で切れたことは、そのまま伝える。
            Ok(Some(Err(error))) => {
                after = Some(Err(error));
                break None;
            }
            // 短いページの終わり。
            Ok(None) => match place(&held) {
                Place::More(at) => break at,
                _ => break None,
            },
            Err(_) => break None,
        }
    };
    if let Some(at) = at {
        held.splice(at..at, element.bytes());
        for name in [
            "content-length",
            "etag",
            "accept-ranges",
            "digest",
            "content-digest",
            "repr-digest",
            "content-md5",
        ] {
            headers.remove(name);
        }
    }
    let first = (!held.is_empty()).then(|| Ok(Bytes::from(held)));
    let rest = parts.map(|part| part.map_err(io::Error::other));
    let start = tokio_stream::iter(
        first
            .into_iter()
            .chain(after.map(|part| part.map_err(io::Error::other))),
    );
    Body::from_stream(start.chain(rest))
}

/// 入れる場所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    At(usize),
    /// 入れる場所がない（部品だけの HTML など）。
    Nowhere,
    /// 続きを読まないと決まらない。ここで終わりなら、入れる場所。
    More(Option<usize>),
}

/// 文書の頭の、注釈・doctype・`<html>`・`<head>` だけを順に読み、`<head>`（なければ `<html>`、なければ
/// doctype）のすぐ後ろを返す。
fn place(text: &[u8]) -> Place {
    const BOM: &[u8] = b"\xEF\xBB\xBF";
    if BOM.len() > text.len() && BOM.starts_with(text) {
        return Place::More(None);
    }
    let mut at = if text.starts_with(BOM) { BOM.len() } else { 0 };
    let mut found = None;
    loop {
        at += text[at..]
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        let rest = &text[at..];
        if rest.starts_with(b"<!--") {
            // `<!-->` も1つの注釈。
            match find(&rest[2..], b"-->") {
                Some(end) => at += 2 + end + 3,
                None => return Place::More(found),
            }
            continue;
        }
        let tag = [&b"<!doctype"[..], b"<html", b"<head"]
            .into_iter()
            .find(|tag| rest.len() >= tag.len() && rest[..tag.len()].eq_ignore_ascii_case(tag));
        let Some(tag) = tag else {
            let could_be = [&b"<!--"[..], b"<!doctype", b"<html", b"<head"]
                .into_iter()
                .any(|tag| rest.len() < tag.len() && tag[..rest.len()].eq_ignore_ascii_case(rest));
            return match (could_be, found) {
                (true, _) => Place::More(found),
                (false, Some(at)) => Place::At(at),
                (false, None) => Place::Nowhere,
            };
        };
        // `<header>` などの、頭だけが同じ別の名前。
        match rest.get(tag.len()) {
            None => return Place::More(found),
            Some(b'>' | b'/') => {}
            Some(byte) if byte.is_ascii_whitespace() => {}
            Some(_) => return found.map_or(Place::Nowhere, Place::At),
        }
        // 引用符で囲んだ属性の値の中の `>` は、終わりではない（doctype では終わり）。囲みは `=` の後ろで始まる。
        let mut quote = None;
        let mut before = 0;
        let end = rest.iter().position(|&byte| {
            match quote {
                Some(open) if open == byte => quote = None,
                Some(_) => return false,
                None if byte == b'>' => return true,
                None if matches!(byte, b'"' | b'\'') && before == b'=' => quote = Some(byte),
                None => {}
            }
            if !byte.is_ascii_whitespace() {
                before = byte;
            }
            false
        });
        let Some(end) = end else {
            return Place::More(found);
        };
        at += end + 1;
        if tag == b"<head" {
            return Place::At(at);
        }
        found = Some(at);
    }
}

fn find(text: &[u8], word: &[u8]) -> Option<usize> {
    text.windows(word.len()).position(|part| part == word)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ELEMENT: &str = "<S>";

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_bytes(value.as_bytes()).unwrap());
        }
        map
    }

    /// `text` を `step` バイトずつ流して、入れた結果。
    async fn put(text: &[u8], step: usize) -> Vec<u8> {
        let parts: Vec<io::Result<Bytes>> = text
            .chunks(step)
            .map(|part| Ok(Bytes::copy_from_slice(part)))
            .collect();
        let body = Body::from_stream(tokio_stream::iter(parts));
        let body = insert(&mut HeaderMap::new(), body, ELEMENT).await;
        axum::body::to_bytes(body, usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    /// `|` の所に入る（なければ入らない）。1バイトずつ届いても同じ。
    #[tokio::test]
    async fn the_element_goes_right_after_the_head_tag() {
        for page in [
            "<!DOCTYPE html>\n<html lang=\"ja\"><head>|<title>x</title></head></html>",
            "\u{feff}<!-- <head> --> <!doctype html><HTML><HEAD data-x=\"a>b\">|<meta>",
            "<!--><html data-x='>'><head\n>|x",
            // <head> を省いたページ。スクリプトの中の文字には当たらない。
            "<!doctype html>|<title>x</title><script>const a = \"<head>\";</script>",
            "<html data-x=it's a = \"b>\"><head>|<script>var a='<div>';</script>",
            "<!doctype html><html>|<body><header></header>",
            "<html>|<header>x</header>",
            "<html>|",
            "<!doctype html>|",
            "<!doctype html \">|<p>",
            "<div><head></head></div>",
            "<header>x</header>",
            "<heading>",
            "text",
            "",
            "<!-- 終わらない <head>",
            "{\"a\": \"<head>\"}",
        ] {
            let plain = page.replace('|', "");
            let want = page.replace('|', ELEMENT);
            for step in [1, 7, 4096] {
                let out = put(plain.as_bytes(), step).await;
                assert_eq!(String::from_utf8(out).unwrap(), want, "{step}");
            }
        }
        let utf16: Vec<u8> = "<html><head>"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(put(&utf16, 5).await, utf16);
        let long = format!("<!--{}--><head>", "x".repeat(HEAD_MAX * 2));
        assert!(put(long.as_bytes(), 1000).await == long.as_bytes());
        let big = format!("<head>{}", "あ".repeat(100_000));
        let out = put(big.as_bytes(), 1000).await;
        assert_eq!(out.len(), big.len() + ELEMENT.len());
    }

    /// 頭だけ返して待つページは、止めずに流す。途中で切れたことも伝わる。
    #[tokio::test(start_paused = true)]
    async fn a_slow_or_broken_page_is_passed_on() {
        let (sender, receiver) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(4);
        sender.send(Ok(Bytes::from("<!doct"))).await.unwrap();
        let mut kept = headers(&[("etag", "\"a\"")]);
        let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver));
        let body = insert(&mut kept, body, ELEMENT).await;
        assert!(kept.contains_key("etag"));
        let mut parts = body.into_data_stream();
        assert_eq!(parts.next().await.unwrap().unwrap(), "<!doct");
        sender
            .send(Ok(Bytes::from("ype html><head>")))
            .await
            .unwrap();
        assert_eq!(parts.next().await.unwrap().unwrap(), "ype html><head>");
        sender.send(Err(io::Error::other("x"))).await.unwrap();
        assert!(parts.next().await.unwrap().is_err());

        let broken: Vec<io::Result<Bytes>> =
            vec![Ok(Bytes::from("<!doc")), Err(io::Error::other("x"))];
        let body = Body::from_stream(tokio_stream::iter(broken));
        let body = insert(&mut HeaderMap::new(), body, ELEMENT).await;
        let mut parts = body.into_data_stream();
        assert_eq!(parts.next().await.unwrap().unwrap(), "<!doc");
        assert!(parts.next().await.unwrap().is_err());
    }

    #[tokio::test]
    async fn marks_of_the_plain_copy_are_removed() {
        let mut map = headers(&[
            ("content-length", "6"),
            ("etag", "\"a\""),
            ("accept-ranges", "bytes"),
            ("x-app", "1"),
        ]);
        let _ = insert(&mut map, Body::from("<head>"), ELEMENT).await;
        let names: Vec<_> = map.keys().map(|name| name.as_str()).collect();
        assert_eq!(names, ["x-app"]);
    }

    #[test]
    fn only_a_visit_to_a_page_is_asked_plainly() {
        let html = (
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        );
        assert!(is_page_visit(&Method::GET, &headers(&[html])));
        assert!(is_page_visit(
            &Method::GET,
            &headers(&[html, ("sec-fetch-dest", "iframe")])
        ));
        for (method, pairs) in [
            (Method::POST, vec![html]),
            (Method::HEAD, vec![html]),
            (Method::GET, vec![("accept", "*/*")]),
            (
                Method::GET,
                vec![("accept", "text/html, application/xhtml+xml")],
            ),
            (Method::GET, vec![("accept", "text/html, */*; q=0.01")]),
            (Method::GET, vec![]),
            (Method::GET, vec![html, ("sec-fetch-dest", "document")]),
            (Method::GET, vec![html, ("sec-fetch-dest", "empty")]),
        ] {
            assert!(!is_page_visit(&method, &headers(&pairs)), "{pairs:?}");
        }
        let mut asked = headers(&[
            ("accept-encoding", "gzip, br"),
            ("if-none-match", "\"a\""),
            ("range", "bytes=0-"),
            ("cookie", "a=1"),
        ]);
        ask_plain(&mut asked);
        assert_eq!(asked["accept-encoding"], "identity");
        assert_eq!(asked.len(), 2);
    }

    #[test]
    fn only_plain_pages_take_the_element() {
        let takes = |status: u16, pairs: &[(&'static str, &str)]| {
            element_for(
                StatusCode::from_u16(status).unwrap(),
                &headers(pairs),
                false,
            )
            .is_some()
        };
        let html = ("content-type", "Text/HTML; charset=utf-8");
        assert!(takes(200, &[html]) && takes(404, &[html]));
        assert!(takes(200, &[html, ("content-encoding", "identity")]));
        for (status, pairs) in [
            (200, vec![]),
            (200, vec![("content-type", "application/json")]),
            (200, vec![html, ("content-encoding", "gzip")]),
            (
                200,
                vec![html, ("content-disposition", "attachment; filename=a")],
            ),
            (204, vec![html]),
            (206, vec![html]),
            (302, vec![html]),
            (304, vec![html]),
        ] {
            assert!(!takes(status, &pairs), "{status} {pairs:?}");
        }
    }

    #[test]
    fn the_policy_of_the_app_is_obeyed() {
        let ask = |policies: &[&str]| {
            let mut map = HeaderMap::new();
            for policy in policies {
                map.append(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_str(policy).unwrap(),
                );
            }
            allowed(&map, false)
        };
        let nonce = |text: &str| Some(Some(text.to_owned()));
        for free in [
            &[][..],
            &["frame-ancestors 'self'; img-src x"],
            &["default-src 'self'"],
            &["default-src 'none'; script-src 'SELF' 'unsafe-inline'"],
            &["script-src 'none'; script-src-elem *"],
            &["script-src http:"],
            &["sandbox allow-scripts allow-same-origin; script-src 'self'"],
        ] {
            assert_eq!(ask(free), Some(None), "{free:?}");
        }
        for closed in [
            &["default-src 'none'"][..],
            &["script-src 'self'; script-src-elem 'none'"],
            &["script-src 'self', script-src 'none'"],
            &["script-src 'self'", "default-src 'none'"],
            &["script-src 'self' 'strict-dynamic'"],
            &["script-src https:"],
            &["script-src 'sha256-abc='"],
            &["script-src"],
            &["sandbox"],
            &["sandbox allow-scripts"],
            &["script-src 'nonce-a', script-src 'nonce-b'"],
            &["script-src 'nonce-a\"b'"],
            // 先に書いたものだけが効く。
            &["script-src 'none'; script-src 'self'"],
        ] {
            assert_eq!(ask(closed), None, "{closed:?}");
        }
        assert_eq!(
            ask(&["script-src 'nonce-aB+/_=-1' 'strict-dynamic'"]),
            nonce("aB+/_=-1")
        );
        assert_eq!(
            ask(&[
                "script-src 'self'",
                "script-src 'nonce-a' 'nonce-b', default-src 'nonce-b'"
            ]),
            nonce("b")
        );
        let map = headers(&[
            ("content-type", "text/html"),
            ("content-security-policy", "script-src 'nonce-x'"),
        ]);
        let element = element_for(StatusCode::OK, &map, false).unwrap();
        assert!(element.contains(" nonce=\"x\">"), "{element}");
    }

    #[test]
    fn the_script_is_served_by_its_hash() {
        let now = script(&PATH).unwrap();
        assert!(
            now.headers()[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .contains("immutable")
        );
        let old = script("/.deck-preview/inspect-0.js").unwrap();
        assert_eq!(old.headers()[header::CACHE_CONTROL], "no-store");
        assert!(script("/.deck-preview/enter").is_none());
        // 要素の中に、終わりの印になる文字がない。
        assert!(!PATH.contains(['"', '<', '>']));
    }
}
