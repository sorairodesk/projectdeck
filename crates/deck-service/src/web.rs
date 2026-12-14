//! deck-ui と deck-web の Web（WASM と静的ファイル）を API と同じオリジンで配る。CORS は足さない。
//!
//! 配るのは `crates/deck-ui/web/build.sh` の出力先のように、決めた1つのフォルダの中のファイルだけ。
//! deck-web（Leptos）は、そのフォルダの `web/` に置く（`crates/deck-web/build.sh`）ので、`/web/` で開く。

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use flate2::Compression;
use flate2::write::GzEncoder;

/// URL のパスを `root` の中のファイルにする。`..` などで外を指すパスは断る。
fn resolve(root: &Path, url_path: &str) -> Option<PathBuf> {
    let trimmed = url_path.trim_start_matches('/');
    // 末尾が `/` のパス（`/` と `/web/`）は、その中の `index.html` を指す。
    let relative = if trimmed.is_empty() || trimmed.ends_with('/') {
        format!("{trimmed}index.html")
    } else {
        trimmed.to_owned()
    };
    // パーセント符号は展開しないので、`%2e%2e` は `..` にならず、ただの名前になる。
    let relative = Path::new(&relative);
    relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then(|| root.join(relative))
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "webmanifest") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        _ => "application/octet-stream",
    }
}

/// `build.sh` が内容のハッシュを付けた URL（`?v=…`）か。中身が変われば URL も変わる。
pub(crate) fn is_versioned(query: Option<&str>) -> bool {
    query.is_some_and(|query| query.split('&').any(|pair| pair.starts_with("v=")))
}

/// 配るフォルダと、gzip・brotli に圧縮した本文。WASM は数 MB あり、要求のたびに圧縮すると
/// 毎回数百ミリ秒かかるので、ファイルが変わるまで使い回す。
pub(crate) struct WebFiles {
    root: PathBuf,
    /// ファイルごとの `ETag` と圧縮した本文。
    gzipped: Mutex<HashMap<PathBuf, (String, Bytes)>>,
    /// ファイルごとの `ETag` と brotli の本文。本文が `None` なら、その版を作っている途中。
    brotli: Arc<BrotliCache>,
}

/// brotli の強さ（0〜11）。いちばん強くすると、gzip より3割ほど小さくなる代わりに、
/// 数 MB の WASM で十数秒かかる。1回だけなので、いちばん強くする。
const BROTLI_QUALITY: u32 = 11;
/// brotli の窓の大きさ（2 の何乗バイトか）。既定の値。
const BROTLI_WINDOW: u32 = 22;
/// これより大きいファイルの brotli は裏で作り、できるまでは gzip を返す（要求を待たせない）。
const BROTLI_INLINE_MAX_BYTES: u64 = 256 * 1024;

/// これより小さいファイルは圧縮しない（`CompressionLayer` の既定と同じ扱いに任せる）。
const GZIP_MIN_BYTES: u64 = 1024;

fn compressible(content_type: &str) -> bool {
    content_type.starts_with("text/")
        || matches!(
            content_type,
            "application/wasm" | "application/json" | "image/svg+xml"
        )
}

/// `Accept-Encoding` が `coding`（`gzip`・`br`）を受け取ると言っているか。`q=0` は断りとみなす。
fn accepts(headers: &HeaderMap, coding: &str) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            parts.next() == Some(coding)
                && !parts.any(|p| matches!(p, "q=0" | "q=0.0" | "q=0.00" | "q=0.000"))
        })
}

type BrotliCache = Mutex<HashMap<PathBuf, (String, Option<Bytes>)>>;

fn locked(
    cache: &BrotliCache,
) -> std::sync::MutexGuard<'_, HashMap<PathBuf, (String, Option<Bytes>)>> {
    cache.lock().unwrap_or_else(|p| p.into_inner())
}

fn brotli_bytes(raw: &[u8]) -> Option<Bytes> {
    let mut encoder =
        brotli::CompressorWriter::new(Vec::new(), 64 * 1024, BROTLI_QUALITY, BROTLI_WINDOW);
    encoder.write_all(raw).ok()?;
    Some(Bytes::from(encoder.into_inner()))
}

/// 末尾に `/` を足した転送先。先頭の `/`（と、ブラウザが `/` と同じに読む `\`）を1つにそろえ、
/// 必ず `/` 1つで始まるパスにする。`//web` をそのまま返すと `//web/` は別のホストを指す URL
/// （protocol-relative）として読まれ、外のサイトへ転送させられる。
fn slash_redirect(url_path: &str) -> String {
    format!("/{}/", url_path.trim_start_matches(['/', '\\']))
}

impl WebFiles {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            gzipped: Mutex::default(),
            brotli: Arc::default(),
        }
    }

    /// できている brotli の本文。まだなら作り始めて `None` を返す（呼んだ側は gzip にする）。
    /// 小さいファイルはその場で作る。大きいファイルは裏の thread で1回だけ作る。
    fn brotli(&self, path: &Path, etag: &str, size: u64) -> Option<Bytes> {
        let lock = || locked(&self.brotli);
        match lock().get(path) {
            Some((tag, body)) if tag == etag => return body.clone(),
            _ => {}
        }
        if size <= BROTLI_INLINE_MAX_BYTES {
            let body = brotli_bytes(&fs::read(path).ok()?)?;
            lock().insert(path.to_path_buf(), (etag.to_string(), Some(body.clone())));
            return Some(body);
        }
        {
            let mut map = lock();
            // ロックを取り直す間に、ほかの要求が作り始めていれば任せる。
            if map.get(path).is_some_and(|(tag, _)| tag == etag) {
                return None;
            }
            map.insert(path.to_path_buf(), (etag.to_string(), None));
        }
        let (owned, tag, cache) = (
            path.to_path_buf(),
            etag.to_string(),
            Arc::clone(&self.brotli),
        );
        let spawned = std::thread::Builder::new()
            .name("web-brotli".into())
            .spawn(move || {
                let body = fs::read(&owned).ok().and_then(|raw| brotli_bytes(&raw));
                let mut map = locked(&cache);
                // 作る間にファイルが配り直されていたら、古い版の本文は捨てる。
                if map.get(&owned).is_some_and(|(current, _)| *current == tag) {
                    match body {
                        Some(body) => {
                            map.insert(owned, (tag, Some(body)));
                        }
                        // 読めなければ印を外し、次の要求で作り直す。
                        None => {
                            map.remove(&owned);
                        }
                    }
                }
            });
        if spawned.is_err() {
            lock().remove(path);
        }
        None
    }

    fn gzip(&self, path: &Path, etag: &str) -> Option<Bytes> {
        let lock = || self.gzipped.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((tag, body)) = lock().get(path)
            && tag == etag
        {
            return Some(body.clone());
        }
        // 圧縮の間はロックを持たない。初回に重なれば、それぞれが圧縮する。
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&fs::read(path).ok()?).ok()?;
        let body = Bytes::from(encoder.finish().ok()?);
        lock().insert(path.to_path_buf(), (etag.to_string(), body.clone()));
        Some(body)
    }

    /// ファイルがなければ `None`。更新時刻と大きさから `ETag` を作り、変わっていなければ 304 を返す
    /// （通信の少ない状態で WASM を毎回送らないため）。`versioned` の URL は、確かめ直さずに使わせる。
    pub(crate) fn response(
        &self,
        url_path: &str,
        versioned: bool,
        headers: &HeaderMap,
    ) -> Option<Response> {
        let path = resolve(&self.root, url_path)?;
        if url_path == "/" && !path.is_file() && self.root.join("web/index.html").is_file() {
            // 根に画面がなく `/web/` にあるとき（deckctl の版の配信物）は、`/` を `/web/` へ移す。
            // `https://<名前>/` だけで開けるようにする（#627）。配る物しだいで変わるので、ブラウザが
            // 覚えない一時の転送にする。
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::TEMPORARY_REDIRECT;
            response
                .headers_mut()
                .insert(header::LOCATION, HeaderValue::from_static("/web/"));
            return Some(response);
        }
        if !url_path.ends_with('/') && fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            // `/web` は `/web/` へ。相対 URL（`./style.css`）が `/web/` の下を指すようにする。
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::PERMANENT_REDIRECT;
            response.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&slash_redirect(url_path)).ok()?,
            );
            return Some(response);
        }
        let metadata = fs::metadata(&path).ok().filter(|m| m.is_file())?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |elapsed| elapsed.as_nanos());
        let etag = format!("\"{modified:x}-{:x}\"", metadata.len());
        let unchanged = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            // 圧縮した応答では、ETag に弱い印（`W/`）が付いて戻る。
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|tag| tag.trim().trim_start_matches("W/") == etag)
            });
        let content_type = content_type(&path);
        let packable = compressible(content_type) && metadata.len() >= GZIP_MIN_BYTES;
        let mut response = if unchanged {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response
        } else {
            // brotli を受け取れるなら brotli、まだできていなければ gzip にする。
            let packed = packable
                .then(|| {
                    accepts(headers, "br")
                        .then(|| self.brotli(&path, &etag, metadata.len()))
                        .flatten()
                        .map(|body| (body, "br"))
                        .or_else(|| {
                            accepts(headers, "gzip")
                                .then(|| self.gzip(&path, &etag))
                                .flatten()
                                .map(|body| (body, "gzip"))
                        })
                })
                .flatten();
            let mut response = match packed {
                Some((body, coding)) => {
                    let mut response = Response::new(Body::from(body));
                    response
                        .headers_mut()
                        .insert(header::CONTENT_ENCODING, HeaderValue::from_static(coding));
                    response
                }
                None => Response::new(Body::from(fs::read(&path).ok()?)),
            };
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            response
        };
        let headers = response.headers_mut();
        // `?v=` の URL は中身ごとに変わるので長く持たせる。ほか（`index.html`）は、配り直したらすぐ
        // 使われるように、毎回 ETag で確かめさせる。
        let cache = if versioned && !url_path.ends_with(".html") && !url_path.ends_with('/') {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        if packable {
            headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
        }
        if let Ok(value) = HeaderValue::from_str(&etag) {
            headers.insert(header::ETAG, value);
        }
        Some(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_files_inside_the_root() {
        let root = Path::new("/srv/web");
        assert_eq!(resolve(root, "/"), Some(root.join("index.html")));
        assert_eq!(resolve(root, "/deck_ui.js"), Some(root.join("deck_ui.js")));
        assert_eq!(resolve(root, "/../secret"), None);
        assert_eq!(resolve(root, "/a/../../secret"), None);
        // 先頭の `/` を落としたあとに絶対パスが残らない。
        assert_eq!(resolve(root, "//etc/passwd"), Some(root.join("etc/passwd")));
    }

    #[test]
    fn redirects_always_start_with_a_single_slash() {
        assert_eq!(slash_redirect("/web"), "/web/");
        assert_eq!(slash_redirect("//web"), "/web/");
        assert_eq!(slash_redirect("//evil.example/web"), "/evil.example/web/");
        assert_eq!(slash_redirect("/\\evil.example"), "/evil.example/");
        assert_eq!(slash_redirect("web"), "/web/");
    }

    #[test]
    fn a_trailing_slash_means_the_index_of_that_folder() {
        let root = Path::new("/srv/web");
        assert_eq!(resolve(root, "/web/"), Some(root.join("web/index.html")));
        assert_eq!(resolve(root, "/web/a.js"), Some(root.join("web/a.js")));
        assert_eq!(resolve(root, "/../web/"), None);
    }

    fn files(dir: &Path) -> WebFiles {
        WebFiles::new(dir.to_path_buf())
    }

    #[test]
    fn serves_the_index_of_a_subfolder_and_redirects_without_the_slash() {
        let dir = std::env::temp_dir().join(format!("deck-web-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("web")).unwrap();
        fs::write(dir.join("index.html"), "top").unwrap();
        fs::write(dir.join("web/index.html"), "leptos").unwrap();
        let files = files(&dir);
        let headers = HeaderMap::new();

        let index = files.response("/web/", false, &headers).unwrap();
        assert_eq!(index.status(), StatusCode::OK);
        assert_eq!(
            index.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert_eq!(index.headers()[header::CACHE_CONTROL], "no-cache");

        let redirect = files.response("/web", false, &headers).unwrap();
        assert_eq!(redirect.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(redirect.headers()[header::LOCATION], "/web/");
        // 先頭の `/` が重なっても、別のホストを指す `//web/` にはしない。
        for path in ["//web", "///web"] {
            let redirect = files.response(path, false, &headers).expect(path);
            assert_eq!(redirect.status(), StatusCode::PERMANENT_REDIRECT, "{path}");
            assert_eq!(redirect.headers()[header::LOCATION], "/web/", "{path}");
        }
        // `\web` という名前のフォルダはないので、転送もせず見つからない。
        assert!(files.response("/\\web", false, &headers).is_none());
        // 転送先は `\` が前にあっても、`/` 1つで始まる。
        assert_eq!(slash_redirect("/\\web"), "/web/");

        // 既存の `/` は変わらない。
        assert_eq!(
            files.response("/", false, &headers).unwrap().status(),
            StatusCode::OK
        );
        assert!(files.response("/web/missing.js", false, &headers).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    async fn body_of(response: Response) -> Vec<u8> {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    fn unbrotli(body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut brotli::Decompressor::new(body, 4096), &mut out).unwrap();
        out
    }

    fn with_encoding(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(value));
        headers
    }

    #[tokio::test]
    async fn small_files_are_brotli_when_accepted_and_gzip_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let body = "deck ".repeat(1000);
        fs::write(dir.path().join("a.js"), &body).unwrap();
        let files = files(dir.path());

        let packed = files
            .response("/a.js", true, &with_encoding("gzip, deflate, br"))
            .unwrap();
        assert_eq!(packed.headers()[header::CONTENT_ENCODING], "br");
        assert_eq!(packed.headers()[header::VARY], "accept-encoding");
        assert_eq!(unbrotli(&body_of(packed).await), body.as_bytes());

        // brotli を断れば gzip。どちらも断れば、そのまま。
        let gzipped = files
            .response("/a.js", true, &with_encoding("gzip, br;q=0"))
            .unwrap();
        assert_eq!(gzipped.headers()[header::CONTENT_ENCODING], "gzip");
        let plain = files
            .response("/a.js", true, &with_encoding("identity"))
            .unwrap();
        assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(body_of(plain).await, body.as_bytes());

        // 配り直したら、作り直した本文を返す。
        fs::write(dir.path().join("a.js"), "new ".repeat(2000)).unwrap();
        let packed = files.response("/a.js", true, &with_encoding("br")).unwrap();
        assert_eq!(
            unbrotli(&body_of(packed).await),
            "new ".repeat(2000).as_bytes()
        );
    }

    #[tokio::test]
    async fn large_files_get_gzip_until_the_brotli_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        // 大きく、同じ並びの少ない本文（圧縮に少し時間がかかる）。
        let body: Vec<u8> = (0..BROTLI_INLINE_MAX_BYTES as usize + 4096)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 % 64 + b'0')
            .collect();
        fs::write(dir.path().join("deck_web_bg.wasm"), &body).unwrap();
        let files = files(dir.path());
        let headers = with_encoding("gzip, br");

        let first = files.response("/deck_web_bg.wasm", true, &headers).unwrap();
        assert_eq!(first.headers()[header::CONTENT_ENCODING], "gzip");

        let mut waited = 0;
        let packed = loop {
            let response = files.response("/deck_web_bg.wasm", true, &headers).unwrap();
            if response.headers()[header::CONTENT_ENCODING] == "br" {
                break response;
            }
            assert!(waited < 600, "brotli の本文ができない");
            waited += 1;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };
        assert_eq!(unbrotli(&body_of(packed).await), body);
    }
}
