//! 作業場所で開くターミナル（#170）の口。
//!
//! 今は Web 版とエージェント（`curl` など）だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも
//! [`crate::Route`] に入れない。MCP の道具も作らない。
//!
//! 要求は、人（Deck の画面）のものかトークン（`Authorization: Bearer`）のものかに分ける。トークンの要求からは、
//! 人が開いた端末は見えない（ID を出しても、ないものと同じ答えになる）。画面からの要求には
//! [`TERMINAL_SCREEN_HEADER`] を付ける。ブラウザは WebSocket に見出しを足せないので、[`terminal_paths::IO`]
//! だけは `Origin` で見る。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{HostId, ProjectId, SessionId, Timestamp, TrackId};

/// パス。
pub mod terminal_paths {
    /// 使えるか・上限・開いている端末の一覧（`GET`、応答は [`super::TerminalList`]）と、開く（`POST`、本文は
    /// [`super::OpenTerminalRequest`]、応答は 201 と [`super::OpenedTerminal`]）。
    pub const TERMINALS: &str = "/v2/terminals";
    /// スイッチを変える（`PUT`、本文は [`super::TerminalSettings`]、応答は [`super::TerminalList`]）。人だけ。
    /// 使わせなくした端末は、閉じ終えてから答える（長くて数秒）。
    pub const SETTINGS: &str = "/v2/terminals/settings";
    /// 全部閉じる（`POST`、本文も応答の本文もない）。人だけ。閉じ終えてから答える。
    pub const CLOSE_ALL: &str = "/v2/terminals/close-all";
    /// 1つ閉じる（`POST`、本文も応答の本文もない）。閉じ終えてから答える。
    pub const CLOSE: &str = "/v2/terminals/{id}/close";
    /// つなぐ（WebSocket）。
    ///
    /// - 画面からのバイナリは打った文字（1回 [`super::TERMINAL_INPUT_MAX_BYTES`] まで）、文字の文は
    ///   [`super::TerminalClientMessage`]。最初に `attach` を送る。
    /// - サービスからのバイナリは、最初の8バイト（ビッグエンディアン）が出力の位置で、残りが出力。文字の文は
    ///   [`super::TerminalServerMessage`]。
    pub const IO: &str = "/v2/terminals/{id}/io";
}

/// Deck の画面だけが付ける見出し。値は [`TERMINAL_SCREEN`]。
pub const TERMINAL_SCREEN_HEADER: &str = crate::SCREEN_HEADER;
pub const TERMINAL_SCREEN: &str = "terminal";

/// 1回に送れる、打った文字の量。
pub const TERMINAL_INPUT_MAX_BYTES: usize = 64 * 1024;

/// 端末を開いたもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalOwner {
    /// 人（Deck の画面）。
    Person,
    /// トークン（エージェント）。
    Token,
}

/// スイッチ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalSettings {
    /// 端末を使う。
    pub enabled: bool,
    /// トークンの要求（エージェント）にも使わせる。
    pub agents: bool,
}

/// 同時に開ける数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalLimits {
    /// 1台の PC で。
    pub per_host: u32,
    /// そのうち、トークンの要求で。
    pub tokens_per_host: u32,
}

/// 開いている端末。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalSummary {
    pub id: String,
    pub owner: TerminalOwner,
    /// 端末が動いている PC。
    pub host: HostId,
    pub session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    pub opened_at: Timestamp,
    /// 画面がつながっている。
    pub connected: bool,
}

/// 一覧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalList {
    /// この要求の相手が、今、端末を開ける（同時の数は見ない）。
    pub available: bool,
    /// 開けないわけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 今のスイッチ。人の要求にだけ入る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<TerminalSettings>,
    pub limits: TerminalLimits,
    /// 開いた順。トークンの要求には、トークンで開いたものだけを出す。
    pub terminals: Vec<TerminalSummary>,
}

/// 開く。動かすコマンドを選ぶ欄は作らない（知らない欄があれば断る）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenTerminalRequest {
    /// この作業セッションの worktree で開く。
    pub session: SessionId,
    pub cols: u16,
    pub rows: u16,
}

/// 開いた端末。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenedTerminal {
    pub terminal: TerminalSummary,
}

/// 画面からサービスへの、文字の文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TerminalClientMessage {
    /// つなぐ。最初に送る。
    Attach {
        /// 持っている出力の次の位置。何も持っていなければ省く。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
        /// 流し直す量の上限。省くと、溜めてある分の全部。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u32>,
    },
    /// 窓の大きさを変える。
    Resize { cols: u16, rows: u16 },
    /// この位置の手前まで受け取った。送らないと、出力はある量で止まる。
    Ack { position: u64 },
}

/// 閉じたわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCloseReason {
    /// シェルが自分で終わった。
    Shell,
    /// 「閉じる」。
    Asked,
    /// 「全部閉じる」。
    AskedAll,
    /// スイッチを切った。
    SwitchedOff,
    /// つないだまま、打たずに時間が来た。
    Idle,
    /// 切れたまま時間が来た。
    Detached,
    /// 開いてからの上限。
    Longest,
    /// 版の切り替えか、サービスの停止。
    ServiceStopped,
}

/// サービスから画面への、文字の文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalServerMessage {
    /// つながった。
    Ready {
        terminal: TerminalSummary,
    },
    /// ここから [`Self::ReplayEnd`] までは、溜めてあった出力。この間と、描き終わるまでは、画面から何も
    /// 送らない（古い問い合わせへの返事が、シェルに打ち込まれるため）。
    ReplayStart {
        /// 最初の位置。
        position: u64,
        /// 持っている分の続きではないので、画面を消してから描く。
        restart: bool,
    },
    ReplayEnd,
    /// この秒数のあとに、このわけで閉じる。
    Notice {
        reason: TerminalCloseReason,
        seconds: u64,
    },
    /// ほかの画面がつないだ。このあと切れる。自動ではつなぎ直さない。
    Taken,
    /// 端末が閉じた。このあと切れる。
    Closed {
        reason: TerminalCloseReason,
        /// シェルの終了コード。信号で終わったときは省く。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
    },
}
