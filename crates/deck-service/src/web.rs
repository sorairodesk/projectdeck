//! deck-ui と deck-web の Web（WASM と静的ファイル）を API と同じオリジンで配る。CORS は足さない。
//!
//! 配るのは `crates/deck-ui/web/build.sh` の出力先のように、決めた1つのフォルダの中のファイルだけ。
//! deck-web（Leptos）は、そのフォルダの `web/` に置く（`crates/deck-web/build.sh`）ので、`/web/` で開く。

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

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

/// 配るフォルダと、gzip に圧縮した本文。WASM は数 MB あり、要求のたびに圧縮すると
/// 毎回数百ミリ秒かかるので、ファイルが変わるまで使い回す。
pub(crate) struct WebFiles {
    root: PathBuf,
    /// ファイルごとの `ETag` と圧縮した本文。
    gzipped: Mutex<HashMap<PathBuf, (String, Bytes)>>,
}

/// これより小さいファイルは圧縮しない（`CompressionLayer` の既定と同じ扱いに任せる）。
const GZIP_MIN_BYTES: u64 = 1024;

fn compressible(content_type: &str) -> bool {
    content_type.starts_with("text/")
        || matches!(
            content_type,
            "application/wasm" | "application/json" | "image/svg+xml"
        )
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            parts.next() == Some("gzip")
                && !parts.any(|p| matches!(p, "q=0" | "q=0.0" | "q=0.00" | "q=0.000"))
        })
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
        }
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
            let packed = (packable && accepts_gzip(headers))
                .then(|| self.gzip(&path, &etag))
                .flatten();
            let mut response = match packed {
                Some(body) => {
                    let mut response = Response::new(Body::from(body));
                    response
                        .headers_mut()
                        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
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
}
