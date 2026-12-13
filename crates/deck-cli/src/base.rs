//! deck-cli の値の型。
//!
//! trait は置かない。API を呼ぶ実装は1つで、テストは deck-api の見本の JSON を返す仮のサービスで足りるため。

use std::fmt;

use deck_api::ApiError;

/// 呼び出すサービス。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// 例: `http://127.0.0.1:18765`（末尾の `/` なし）。
    pub base_url: String,
}

impl Endpoint {
    /// ルートのパス（`deck_api::Route::path` の `{…}` を置き換えたもの）を足した URL。
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }
}

/// CLI の失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// 引数が正しくない。
    Usage(String),
    /// サービスに届かない。
    Unreachable(String),
    /// サービスが失敗を返した。
    Api(ApiError),
    /// 送る前に、サービスの今の状態を見て止めた（判断待ちがもう閉じている、Track がないなど）。
    Rejected(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::Usage(message) => write!(f, "使い方: {message}"),
            CliError::Unreachable(message) => write!(f, "サービスに届かない: {message}"),
            CliError::Api(error) => write!(f, "{:?}: {}", error.kind, error.message),
            CliError::Rejected(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CliError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_joins_without_double_slash() {
        let endpoint = Endpoint {
            base_url: "http://127.0.0.1:18765/".into(),
        };
        assert_eq!(endpoint.url("/v2/state"), "http://127.0.0.1:18765/v2/state");
    }
}
