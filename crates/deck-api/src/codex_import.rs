//! Codex が専用の写しの中で変えたものを、利用者が見て作業フォルダへ取り込むところ（#90）。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に入れない。CLI と
//! MCP の口もない。取り込む・続ける・捨てる（書き込み）は、Deck の画面を開いている人だけで、
//! [`crate::SCREEN_HEADER`] が要る。
//!
//! 名前・行の本文・わけは、サービスが制御文字と向きを変える文字を見える形にしてある。画面は、ただの文字として出す。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{BindingTarget, DiffHunk};

/// 取り込みを待つ会話の変更（`GET`）→ [`CodexImport`]。まだ調べていなければ調べるので、数分かかることがある。
pub const CODEX_IMPORT_PATH: &str = "/v2/sessions/{session}/codex-import";
/// `POST`、本文は [`TakeCodexChangesRequest`] → [`CodexImport`]（取り込んだ後の様子）。
pub const CODEX_IMPORT_TAKE_PATH: &str = "/v2/sessions/{session}/codex-import/take";
/// 途中で止まった取り込みを続ける（`POST`、本文なし）→ [`CodexImport`]。
pub const CODEX_IMPORT_CONTINUE_PATH: &str = "/v2/sessions/{session}/codex-import/continue";
/// 取り込まずに捨てる（`POST`、本文なし）→ [`CodexImport`]。
pub const CODEX_IMPORT_DROP_PATH: &str = "/v2/sessions/{session}/codex-import/drop";
/// Codex で始める前の、写しに入らない変更の数（`POST`、本文は [`CodexTargetRequest`]）→ [`CodexUncommitted`]。
/// Issue の作業フォルダがまだなければ用意するので、画面を開いている人だけ。
pub const CODEX_UNCOMMITTED_PATH: &str = "/v2/codex/uncommitted";
/// その作業が取り込み待ちか（`POST`、本文は [`CodexTargetRequest`]、読むだけ）→ [`CodexImportWaits`]。
pub const CODEX_IMPORT_WAITS_PATH: &str = "/v2/codex/import-waits";
/// この口での [`crate::SCREEN_HEADER`] の値。
pub const CODEX_IMPORT_SCREEN: &str = "codex-import";

/// 会話の「取り込み」の様子。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CodexImport {
    /// この会話は、取り込みを待っていない。
    NotWaiting,
    /// Codex が終わったと確かめるのを待っている。少し後に読み直す。
    Checking,
    /// 見せて、取り込めるもの。
    Changes(CodexChanges),
    /// 取り込みを途中まで書いて止まった。続けるか、捨てる。
    Stopped { why: String },
    /// 変更を見せられない。捨てることはできる。
    Unavailable { why: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexChanges {
    /// 差分の版。取り込むときに、そのまま返す。
    pub version: String,
    pub changes: Vec<CodexChange>,
    /// `.gitignore` で無視されるものの数。
    pub ignored: usize,
    /// 読めなかったか、上限で見られなかったもの。1つでもあれば、取り込めない。
    pub unread: Vec<String>,
}

/// 変わったもの1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexChange {
    /// 利用者が選んで取り込むときに返す道のり。取り込めないものにはない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// 画面に出す道のり。
    pub shown: String,
    /// 控えの時の姿。足したものにはない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<CodexFile>,
    /// 今の姿。消したものにはない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<CodexFile>,
    pub sort: CodexSort,
    /// 目立たせるわけか、取り込めないわけ。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// 行の差分。文字でないもの、大きすぎるもの、取り込めないものにはない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<CodexLines>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodexSort {
    /// いつも取り込む。
    Plain,
    /// 利用者が1つずつ選んだときだけ取り込む。
    Marked,
    /// 取り込めない。
    Refused,
}

/// ファイルなどの姿。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CodexFile {
    File {
        exec: bool,
        bytes: u64,
        sha256: String,
    },
    /// リンク、ソケットなど、普通のファイルでないもの。
    Other,
}

/// 1つのファイルの、行の差分。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexLines {
    pub hunks: Vec<DiffHunk>,
    pub additions: u32,
    pub deletions: u32,
    /// 上限で、残りの行を省いた。
    pub truncated: bool,
    /// 終わりに改行がない。
    pub open_end_before: bool,
    pub open_end_after: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeCodexChangesRequest {
    /// 見せた差分の版。
    pub version: String,
    /// 目立たせるもののうち、利用者が選んだもの（[`CodexChange::id`]）。
    pub picked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodexTargetRequest {
    pub target: BindingTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexUncommitted {
    /// 作業フォルダの、commit していない変更の数。
    pub uncommitted: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexImportWaits {
    pub waiting: bool,
}
