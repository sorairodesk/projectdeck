//! 送る欄の順番待ち。
//!
//! 相手（作業のセッションか統括 dot）が作業中・順番待ち・判断待ちのときに送った発言は、すぐには
//! 渡さず、サービスの保存先にためる。相手のターンが終わったら、古い順に1つずつ渡す。渡す前なら、
//! 書き直しと取り消しができる。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない（ルート一覧の見本と Swift のクライアントの照合に入れない）。パスは [`queue_paths`] に置く。
//! Swift のアプリで使うときに、typeshare と `Route` に移す。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{CoordinatorId, IdempotencyKey, SessionId, Timestamp, WaitHold};

/// 順番待ちにためた発言の ID。サービスが作る。
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct QueuedMessageId(pub String);

impl fmt::Display for QueuedMessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// ためている発言1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedMessage {
    pub id: QueuedMessageId,
    pub text: String,
    /// 送るボタンを押した時刻。書き直しても変わらない。
    pub queued_at: Timestamp,
    /// 渡そうとした発言の状態（[`queued_states`]、#90）。まだ渡していない発言と、前の版のサービスでは省く。
    /// 知らない値は、書き直しも送り直しもできないものとして扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// `state` のわけ。`rejected` なら相手が断った文（秘密を伏せ、短く切ったもの）、`unknown` なら理由の名前
    /// （[`queued_reasons`]）。画面は、知らない名前を「届いたか分からない」とだけ見せる。わけがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// [`QueuedMessage::state`] の値。
pub mod queued_states {
    /// 渡して、受け付けの返事を待っている。書き直しも取り消しもできない。
    pub const SENDING: &str = "sending";
    /// 受け付けられなかった。書き直す、取り消す、もう一度送るのどれかを利用者が選ぶ。
    pub const REJECTED: &str = "rejected";
    /// 届いたか分からない。もう一度送ると二重に届くことがある。
    pub const UNKNOWN: &str = "unknown";
}

/// `unknown` の [`QueuedMessage::reason`] の値。
pub mod queued_reasons {
    /// 返事を待っている間に、Deck のサービスが止まった。
    pub const SERVICE_STOPPED: &str = "service_stopped";
    /// 返事を待っている間に、相手のプロセスがいなくなった。
    pub const EXECUTOR_GONE: &str = "executor_gone";
    /// 別の PC で動いていた相手に渡していた。
    pub const EXECUTOR_ELSEWHERE: &str = "executor_elsewhere";
}

/// ためている発言の一覧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedMessageList {
    /// 古い順（渡す順）。
    pub messages: Vec<QueuedMessage>,
    /// 相手の手が空いても渡せない発言だけが残っていれば、そのわけ。利用者が解くと渡る。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::waiting::known_wait_hold"
    )]
    pub hold: Option<WaitHold>,
}

/// ためている発言の本文を置き換える。値の置き換えなので、同じ要求を何度送っても同じ結果になる
/// （`idempotency_key` を持たない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateQueuedMessageRequest {
    pub text: String,
}

/// 渡せなかった発言を、もう一度送る（#90）。書き直しと違って値の置き換えではないので、通信の都合で同じ要求が
/// 二度届いても2回渡さないよう、鍵を持つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResendQueuedMessageRequest {
    pub idempotency_key: IdempotencyKey,
}

/// 順番待ちのパス。どれも本文と応答は JSON。
///
/// - `GET` [`queue_paths::session`] → [`QueuedMessageList`]。セッションへ送って、まだ渡していない発言。
/// - `GET` [`queue_paths::coordinator`] → [`QueuedMessageList`]。dot へ送って、まだ渡していない発言。
/// - `PUT` [`queue_paths::message`]（[`UpdateQueuedMessageRequest`]）→ [`QueuedMessage`]。書き直す。
/// - `DELETE` [`queue_paths::message`] → [`QueuedMessage`]（取り消した発言）。
/// - `POST` [`queue_paths::resend`]（[`ResendQueuedMessageRequest`]）→ [`QueuedMessage`]。`rejected` か `unknown` の発言を、
///   もう一度送る（#90）。返事を待っている発言と、もう続きを送れない会話への発言は `conflict`。版の
///   切り替えの準備中も、しばらく `conflict`。`rejected` の書き直しも同じ。
///
/// 書き直しと取り消しは、もう渡したか取り消した発言には `not_found` を返す。送るのは今までどおり
/// `POST /v2/sessions/{session}/messages` と `POST /v2/coordinators/{coordinator}/messages` で、
/// すぐ渡せないときは [`crate::SendOutcome::queued`] が `true` になる。
pub mod queue_paths {
    use super::{CoordinatorId, QueuedMessageId, SessionId};
    use crate::percent_encode;

    /// サービスの router に書くひな形。
    pub const SESSION_TEMPLATE: &str = "/v2/sessions/{session}/queue";
    pub const COORDINATOR_TEMPLATE: &str = "/v2/coordinators/{coordinator}/queue";
    pub const MESSAGE_TEMPLATE: &str = "/v2/queued-messages/{queued}";
    pub const RESEND_TEMPLATE: &str = "/v2/queued-messages/{queued}/resend";

    pub fn session(id: &SessionId) -> String {
        format!("/v2/sessions/{}/queue", percent_encode(&id.0))
    }

    pub fn coordinator(id: &CoordinatorId) -> String {
        format!("/v2/coordinators/{}/queue", percent_encode(&id.0))
    }

    pub fn message(id: &QueuedMessageId) -> String {
        format!("/v2/queued-messages/{}", percent_encode(&id.0))
    }

    pub fn resend(id: &QueuedMessageId) -> String {
        format!("/v2/queued-messages/{}/resend", percent_encode(&id.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_message_keeps_the_shape_older_clients_read() {
        let old = r#"{"id":"q1","text":"続けて","queued_at":"2026-12-01T09:30:00Z"}"#;
        let waiting: QueuedMessage = serde_json::from_str(old).unwrap();
        assert_eq!((&waiting.state, &waiting.reason), (&None, &None));
        assert_eq!(serde_json::to_string(&waiting).unwrap(), old);

        let unknown = QueuedMessage {
            state: Some(queued_states::UNKNOWN.into()),
            reason: Some(queued_reasons::SERVICE_STOPPED.into()),
            ..waiting
        };
        let shown = serde_json::to_value(&unknown).unwrap();
        assert_eq!(shown["state"], queued_states::UNKNOWN);
        assert_eq!(shown["reason"], queued_reasons::SERVICE_STOPPED);
        let id = QueuedMessageId("a/b".into());
        assert_eq!(
            queue_paths::resend(&id),
            format!("{}/resend", queue_paths::message(&id))
        );
    }
}
