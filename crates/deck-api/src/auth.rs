//! サービスの API（`/v2/…`）のトークン認証の取り決め。
//!
//! サービスの設定に `api_token_file` を書くと、`/v2/…` のすべての要求にトークンが要る。
//! 書かなければ認証はなく、今までどおり信頼できる経路（loopback と tailnet）だけで使う前提になる。
//!
//! - ブラウザでないクライアント（deck-cli、deck-ui のネイティブ版）は `Authorization: Bearer <トークン>` を付ける。
//!   トークンは環境変数 [`TOKEN_FILE_ENV`] が指すファイルから読む。
//! - ブラウザ（deck-web）は `/login` の画面でトークンを1回入れ、[`AUTH_SESSION_PATH`] に送る。サービスは
//!   [`TOKEN_COOKIE`] の Cookie（HttpOnly、SameSite=Strict）を返し、以後の要求（SSE と画像も）はそれで通る。
//! - トークンがないか違う要求には、HTTP 401 と [`crate::ApiError`]（`kind` は `forbidden`）を返す。
//!   古いアプリが読めるように、[`crate::ApiErrorKind`] に値は足さない。

/// トークンを渡して Cookie を受け取る（POST、本文は `{"token": "…"}`）・Cookie を消す（DELETE）パス。
/// トークンがなくても呼べる。
pub const AUTH_SESSION_PATH: &str = "/v2/auth/session";

/// トークンを入れる画面のパス（`/v2` の外。トークンなしで開ける）。
pub const LOGIN_PATH: &str = "/login";

/// ブラウザがトークンを持つ Cookie の名前。
pub const TOKEN_COOKIE: &str = "deck_token";

/// クライアントがトークンのファイルの場所を受け取る環境変数。
pub const TOKEN_FILE_ENV: &str = "PROJECT_DECK_TOKEN_FILE";

/// トークンの長さの下限（文字数）。`openssl rand -hex 32` の64文字なら足りる。
pub const MIN_TOKEN_LEN: usize = 32;

/// トークンとして使える形か。[`MIN_TOKEN_LEN`] 文字以上で、ヘッダーと Cookie にそのまま書ける文字
/// （英数字と `-` `.` `_` `~` `+` `/` `=`）だけ。
pub fn token_well_formed(token: &str) -> bool {
    token.len() >= MIN_TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
}

/// トークンのファイルの中身からトークンを取り出す。前後の空白と改行は除く。
pub fn token_from_file_text(text: &str) -> Result<String, String> {
    let token = text.trim();
    if token_well_formed(token) {
        Ok(token.to_owned())
    } else {
        Err(format!(
            "トークンは{MIN_TOKEN_LEN}文字以上で、英数字と - . _ ~ + / = だけにする（例: openssl rand -hex 32）"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_hex_tokens_and_rejects_short_or_odd_ones() {
        let hex = "0123456789abcdef".repeat(4);
        assert!(token_well_formed(&hex));
        assert_eq!(token_from_file_text(&format!("{hex}\n")).unwrap(), hex);
        assert!(!token_well_formed("short"));
        assert!(!token_well_formed(&format!("{hex} x")));
        assert!(!token_well_formed(&format!("{hex};x")));
        assert!(!token_well_formed(&format!("{hex}\u{3042}")));
        assert!(token_from_file_text("   \n").is_err());
    }
}
