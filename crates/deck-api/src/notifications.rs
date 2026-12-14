//! 判断待ちをスマホに知らせる通知（ntfy）の設定（#355）。
//!
//! 送り先の初めの値は設定ファイルの `ntfy` に書く。画面から送るかどうか・送り先・中身の量を変えられ、
//! テストの1通を送って届くかを確かめられる。鍵（トークン）のファイルは設定ファイルにだけ書け、画面からは
//! 変えられない。
//!
//! 答えのない重い判断待ちを知らせ直す間隔と回数（#237）も、ここで画面から変える。設定ファイルには
//! 書かず、既定は [`RENOTIFY_AFTER_MINUTES_DEFAULT`] 分おき・[`RENOTIFY_MAX_DEFAULT`] 回。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{AttentionId, AttentionStatus, Timestamp};

/// 通知の今の設定（`GET /v2/notification-settings`、`POST /v2/notification-settings` の応答）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationSettings {
    /// 判断待ちを知らせるか。送り先（`topic`）がなければ常に `false`。
    pub enabled: bool,
    /// ntfy のサーバー（`https://ntfy.sh` など）。
    pub server: String,
    /// 送る topic。まだ決めていなければ省く。ntfy.sh では topic を知る人は誰でも読めるので、推測されない
    /// 名前にする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// 鍵（トークン）を付けて送るか。鍵は設定ファイルの `ntfy.token_file` にだけ書ける。サーバーを設定
    /// ファイルと別のものに変えると、鍵をほかのサーバーへ渡さないよう付けない。
    pub uses_token: bool,
    /// 判断待ちの中身（問いと作業）も送るか。`false` なら種類だけを送る。
    pub detail: bool,
    /// 通知を押したときに開く Deck の Web 版の URL。省くと通知を押しても何も開かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<String>,
    /// 判断待ちが開いてから送るまで待つ秒数。その間に答えたものは送らない。
    pub delay_secs: u32,
    /// 答えのない重い判断待ち（リスクの段階が高いか戻せないもの）を知らせ直すまでの分（#237）。前の
    /// 知らせ（開いたとき、または前の知らせ直し）から数える。
    pub renotify_after_minutes: u32,
    /// 1件の判断待ちを知らせ直す回数の上限（#237）。0 なら知らせ直さない。
    pub renotify_max: u32,
    /// 画面で変えた値があるか（`reset` で設定ファイルの値に戻せる）。
    pub changed_on_screen: bool,
    /// サービスが起きてから最後に送ったときの結果。まだ送っていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<NotificationAttempt>,
}

/// 通知を1通送った結果（`POST /v2/notification-settings/test` の応答でもある）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationAttempt {
    pub at: Timestamp,
    /// 画面から送ったテストの1通か。
    pub test: bool,
    /// ntfy のサーバーが受け取ったか。スマホに届いたかまでは分からない。
    pub ok: bool,
    /// 送れなかったわけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 通知の設定を変える（`POST /v2/notification-settings`）。省いた項目は変えない。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetNotificationSettingsRequest {
    /// 画面で変えた値をすべて消し、設定ファイルの値に戻す。ほかの項目より先に効く。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// `http://` か `https://` で始める。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// 英数字と `-`・`_` の1〜64文字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<bool>,
    /// `http://` か `https://` で始める。空の文字列で、押しても何も開かないようにする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<String>,
    /// 0〜3600。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_secs: Option<u32>,
    /// [`RENOTIFY_AFTER_MINUTES_MIN`]〜[`RENOTIFY_AFTER_MINUTES_MAX`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renotify_after_minutes: Option<u32>,
    /// 0〜[`RENOTIFY_MAX_LIMIT`]。0 で知らせ直さない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renotify_max: Option<u32>,
}

/// 画面から変えられる、判断待ちが開いてから送るまでの秒数の上限。
pub const MAX_NOTIFICATION_DELAY_SECS: u32 = 3600;

/// 答えのない重い判断待ちを知らせ直すまでの分の既定（4時間）。
pub const RENOTIFY_AFTER_MINUTES_DEFAULT: u32 = 240;
/// 知らせ直すまでの分の下限。うるさくならないよう 30 分より短くはしない。
pub const RENOTIFY_AFTER_MINUTES_MIN: u32 = 30;
/// 知らせ直すまでの分の上限（1日）。
pub const RENOTIFY_AFTER_MINUTES_MAX: u32 = 24 * 60;
/// 1件を知らせ直す回数の既定。
pub const RENOTIFY_MAX_DEFAULT: u32 = 2;
/// 1件を知らせ直す回数の上限。
pub const RENOTIFY_MAX_LIMIT: u32 = 5;

/// 知らせ直しの履歴（`GET /v2/renotify-log`、#237）のパス。今は Web 版と CLI が読むだけなので、
/// 型は Swift に書き出さず、[`crate::Route`] にも入れない。
pub const RENOTIFY_LOG_PATH: &str = "/v2/renotify-log";
/// 知らせ直しの履歴を残す件数の上限。超えたら古いものから消す。
pub const RENOTIFY_LOG_KEPT: u32 = 500;

/// `GET /v2/renotify-log` の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenotifyLogQuery {
    /// この判断待ちの分だけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionId>,
}

/// 知らせ直しの履歴（`GET /v2/renotify-log` の応答）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenotifyLog {
    /// 知らせ直した（または送れずに諦めた）回。新しい順。最大 [`RENOTIFY_LOG_KEPT`] 件。
    pub entries: Vec<RenotifyLogEntry>,
}

/// 知らせ直し1回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenotifyLogEntry {
    pub attention: AttentionId,
    /// 何回目の知らせ直しか（1から）。
    pub round: u32,
    /// 送った（または諦めた）時刻。
    pub at: Timestamp,
    /// 送れたか。`false` は、何度か試して送れずにその回を諦めたもの。
    pub sent: bool,
    /// 判断待ちの問い。保存から見つからなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 判断待ちの今の状態。保存から見つからなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AttentionStatus>,
    /// 答えた（閉じた）時刻。まだ開いていれば省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<Timestamp>,
}
