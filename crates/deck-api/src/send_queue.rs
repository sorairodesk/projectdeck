//! 送る欄の順番待ち。
//!
//! 相手（作業のセッションか統括 dot）が作業中・順番待ち・判断待ちのときに送った発言は、すぐには
//! 渡さず、サービスの保存先にためる。相手のターンが終わったら、古い順に1つずつ渡す。渡す前なら、
//! 書き直しと取り消しができる。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない（`routes.json` と Swift のクライアントの照合に入れない）。パスは [`queue_paths`] に置く。
//! Swift のアプリで使うときに、typeshare と `Route` に移す。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{CoordinatorId, SessionId, Timestamp};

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
}

/// ためている発言の一覧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueuedMessageList {
    /// 古い順（渡す順）。
    pub messages: Vec<QueuedMessage>,
}

/// ためている発言の本文を置き換える。値の置き換えなので、同じ要求を何度送っても同じ結果になる
/// （`idempotency_key` を持たない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateQueuedMessageRequest {
    pub text: String,
}

/// 順番待ちのパス。どれも本文と応答は JSON。
///
/// - `GET` [`queue_paths::session`] → [`QueuedMessageList`]。セッションへ送って、まだ渡していない発言。
/// - `GET` [`queue_paths::coordinator`] → [`QueuedMessageList`]。dot へ送って、まだ渡していない発言。
/// - `PUT` [`queue_paths::message`]（[`UpdateQueuedMessageRequest`]）→ [`QueuedMessage`]。書き直す。
/// - `DELETE` [`queue_paths::message`] → [`QueuedMessage`]（取り消した発言）。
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

    pub fn session(id: &SessionId) -> String {
        format!("/v2/sessions/{}/queue", percent_encode(&id.0))
    }

    pub fn coordinator(id: &CoordinatorId) -> String {
        format!("/v2/coordinators/{}/queue", percent_encode(&id.0))
    }

    pub fn message(id: &QueuedMessageId) -> String {
        format!("/v2/queued-messages/{}", percent_encode(&id.0))
    }
}
