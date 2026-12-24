//! deck-web の値の型。通信の層と画面の層が受け渡すものだけを置く。

use std::fmt;

use deck_api::{ApiError, ApiErrorHint, Detail, IdempotencyKey};

/// サービスとの接続の状態。画面の上に出す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// 最初の取得を待っている。
    Connecting,
    /// 出来事のストリームがつながっていて、手元の状態は最新。
    Online,
    /// サービスに届かない。手元の状態（あれば）は前回のまま。理由は画面にそのまま出す。
    Offline(String),
}

/// 通信の失敗。
#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// サービスに届かない。前回の表示を残し、オフラインと出す。
    Offline(String),
    /// サービスが失敗を返した。
    Api(ApiError),
    /// 応答を deck-api の型として読めない。
    Decode(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Offline(reason) => write!(f, "サービスに届かない（{reason}）"),
            // サービスは `message` を画面に出せる文で返す（パスや OS の生のエラーは入れない。#375）。
            // 前置きを付けると、読む文が長くなるだけなので、そのまま出す（#342、#324）。
            ClientError::Api(error) => f.write_str(deck_api::without_code(&error.message)),
            ClientError::Decode(reason) => write!(f, "応答を読めない（{reason}）"),
        }
    }
}

impl ClientError {
    /// サービスが「このセッションはもう再開できない。続けるなら新しいセッションで」と断ったか（#449）。
    /// 少し待てば通る断り（`retry_later`）や、印のない失敗は含めない。
    pub fn needs_new_session(&self) -> bool {
        matches!(self, ClientError::Api(error) if error.hint == Some(ApiErrorHint::NewSession))
    }

    /// サービスが発言を相手へ書いたが、届いたか分からないか。同じ鍵で送り直しても渡さないので、もう一度送るかは、
    /// 会話を見た利用者が決める（#487）。
    pub fn delivery_unknown(&self) -> bool {
        matches!(self, ClientError::Api(error)
            if error.approval_kind.as_deref() == Some(deck_api::approval_kinds::DELIVERY_UNKNOWN))
    }
}

/// 通信量のモード。省通信では、サービスに途中経過の文字・長いツール出力・添付を送らせない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataMode {
    Normal,
    Saver,
}

impl DataMode {
    /// 出来事のストリームに付ける `detail`。通常は省かず、省通信は先頭だけにする。
    pub fn detail(self) -> Detail {
        match self {
            DataMode::Normal => Detail::Full,
            DataMode::Saver => Detail::Summary,
        }
    }

    pub fn is_saver(self) -> bool {
        self == DataMode::Saver
    }
}

/// 省通信になっている理由。帯に出す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaverReason {
    /// 利用者が切り替えた。
    Chosen,
    /// ブラウザのデータ節約の設定（`navigator.connection.saveData`）。
    SaveData,
    /// 回線が遅いとブラウザが見ている（`effectiveType` が 3g 以下）。
    SlowLine,
}

/// いまのモードと、省通信ならその理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeState {
    pub mode: DataMode,
    pub reason: Option<SaverReason>,
}

impl ModeState {
    pub const NORMAL: ModeState = ModeState {
        mode: DataMode::Normal,
        reason: None,
    };

    pub fn saver(reason: SaverReason) -> Self {
        Self {
            mode: DataMode::Saver,
            reason: Some(reason),
        }
    }
}

/// ブラウザが知らせる回線の情報（`navigator.connection`）。iOS の Safari は出さない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkHint {
    pub save_data: bool,
    pub effective_type: Option<String>,
    /// 下りの速さの見積もり（kbps）。Chrome の `downlink`（Mbps）を直したもの。
    pub downlink_kbps: Option<u32>,
}

/// 送って結果が分からない内容と、その `idempotency_key`。同じ内容を送り直すときは同じ鍵を使い、
/// サービスが二重に実行しないようにする。内容を変えたら新しい鍵にする。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryKey<T>(Option<(T, IdempotencyKey)>);

impl<T> Default for RetryKey<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Clone + PartialEq> RetryKey<T> {
    /// `value` を送るときの鍵。直前に送ろうとした内容と同じなら、その鍵を返す。
    pub fn key_for(
        &mut self,
        value: &T,
        new_key: impl FnOnce() -> IdempotencyKey,
    ) -> IdempotencyKey {
        match &self.0 {
            Some((sent, key)) if sent == value => key.clone(),
            _ => {
                let key = new_key();
                self.0 = Some((value.clone(), key.clone()));
                key
            }
        }
    }

    /// 送れたら呼ぶ。次に同じ内容を送れば、別の要求になる。
    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::ApiErrorKind;

    #[test]
    fn only_a_refusal_marked_new_session_asks_for_a_new_session() {
        let conflict = ApiError::new(ApiErrorKind::Conflict, "再開できない");
        assert!(
            ClientError::Api(conflict.clone().with_hint(ApiErrorHint::NewSession))
                .needs_new_session()
        );
        assert!(
            !ClientError::Api(conflict.clone().with_hint(ApiErrorHint::RetryLater))
                .needs_new_session()
        );
        assert!(!ClientError::Api(conflict.clone()).needs_new_session());
        assert!(!ClientError::Api(conflict).delivery_unknown());
        assert!(!ClientError::Offline("切れた".into()).needs_new_session());
    }

    #[test]
    fn the_code_of_a_refusal_while_the_bot_is_stopped_is_not_shown() {
        let shown = |message: &str| {
            ClientError::Api(ApiError::new(ApiErrorKind::Conflict, message)).to_string()
        };
        assert_eq!(shown("bot_pause_fenced: 停止中です"), "停止中です");
        assert_eq!(shown("企画: 見つからない"), "企画: 見つからない");
    }

    #[test]
    fn the_same_value_is_resent_with_the_same_key() {
        let mut count = 0;
        let mut next = || {
            count += 1;
            IdempotencyKey(format!("k{count}"))
        };
        let mut retry = RetryKey::default();
        assert_eq!(retry.key_for(&"a", &mut next).0, "k1");
        assert_eq!(retry.key_for(&"a", &mut next).0, "k1");
        assert_eq!(retry.key_for(&"b", &mut next).0, "k2");
        assert_eq!(retry.key_for(&"a", &mut next).0, "k3");
        retry.clear();
        assert_eq!(retry.key_for(&"a", &mut next).0, "k4");
    }
}
