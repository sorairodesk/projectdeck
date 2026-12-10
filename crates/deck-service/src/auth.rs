//! API（`/v2/…`）のトークン認証。取り決めは [`deck_api::AUTH_SESSION_PATH`] の周りの説明を見る。
//!
//! トークンそのものは持たず、SHA-256 だけを持つ。比べるときも、出されたトークンのハッシュを
//! 時間が一定の方法で比べる。

use std::fs;
use std::path::Path;

use axum::http::{HeaderMap, header};
use deck_api::{TOKEN_COOKIE, token_from_file_text};
use sha2::{Digest, Sha256};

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
        presented_tokens(headers).any(|token| self.matches(token))
    }
}

/// 要求が出しているトークン。`Authorization: Bearer <トークン>` と、Cookie の [`TOKEN_COOKIE`]。
fn presented_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    let bearer = headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| {
            let (scheme, token) = value.trim().split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
        });
    let cookies = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name.trim() == TOKEN_COOKIE).then(|| value.trim())
        });
    bearer.chain(cookies).filter(|token| !token.is_empty())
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
