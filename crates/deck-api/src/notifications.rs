//! 判断待ちをスマホに知らせる通知（ntfy）の設定（#355）。
//!
//! 送り先の初めの値は設定ファイルの `ntfy` に書く。画面から送るかどうか・送り先・中身の量を変えられ、
//! テストの1通を送って届くかを確かめられる。鍵（トークン）のファイルは設定ファイルにだけ書け、画面からは
//! 変えられない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::Timestamp;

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
}

/// 画面から変えられる、判断待ちが開いてから送るまでの秒数の上限。
pub const MAX_NOTIFICATION_DELAY_SECS: u32 = 3600;
