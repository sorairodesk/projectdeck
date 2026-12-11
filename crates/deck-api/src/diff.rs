//! 作業用のセッションの worktree の変更（`GET /v2/sessions/{session}/diff`）。
//!
//! 起点のブランチ（[`SessionDiff::base`]）との分かれ目（merge-base）から、今の作業フォルダまでの
//! 変更を返す。ブランチに積んだコミット、まだコミットしていない変更、git が無視しない追跡していない
//! テキストのファイルを含む。行ごとに、元の側と新しい側の行番号を持つ（画面が行へコメントを付け、
//! その場所をセッションへ返すため）。
//!
//! 大きな変更は上限で切る。ファイルの数（[`MAX_DIFF_FILES`]）、1ファイルの行の数
//! （[`MAX_DIFF_LINES_PER_FILE`]）、全部の行の数（[`MAX_DIFF_TOTAL_LINES`]）、全部の行の大きさ
//! （[`MAX_DIFF_TOTAL_BYTES`]）、1行の長さ（[`MAX_DIFF_LINE_CHARS`]）。切ったところは `truncated` で示す。バイナリのファイルは、中身を出さず
//! に名前だけ並べる。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{SessionId, Timestamp};

/// 返すファイルの数の上限。超えた分は [`SessionDiff::omitted_files`] に数える。
pub const MAX_DIFF_FILES: u32 = 300;
/// 1ファイルで返す行の数の上限（前後の行を含む）。超えた分は省き、[`DiffFile::truncated`] を立てる。
pub const MAX_DIFF_LINES_PER_FILE: u32 = 2_000;
/// 全部のファイルで返す行の数の上限。超えたら残りのファイルは行を出さない。
pub const MAX_DIFF_TOTAL_LINES: u32 = 20_000;
/// 全部の行の大きさの上限（UTF-8 のバイト数。本文に、1行ごとの JSON の枠の分を足して数える）。超えたら
/// 残りのファイルは行を出さない。
pub const MAX_DIFF_TOTAL_BYTES: u32 = 2 * 1024 * 1024;
/// 1行の本文の長さの上限（文字）。超えた分は切り、[`DiffLine::cut`] を立てる。
pub const MAX_DIFF_LINE_CHARS: u32 = 1_000;

/// 作業の変更。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionDiff {
    /// この応答を作った時刻。
    pub generated_at: Timestamp,
    pub session: SessionId,
    /// 比べた起点（`origin/develop` など）。見つからなければ省き、そのときはコミットしていない変更
    /// だけ（`HEAD` との差）を返す。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// 起点との分かれ目のコミット（短い形）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    /// 作業フォルダのブランチ。ブランチの外（detached HEAD）なら省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub files: Vec<DiffFile>,
    /// 上限（[`MAX_DIFF_FILES`]）を超えて並べなかったファイルの数。
    pub omitted_files: u32,
    /// どこかを上限で切った（ファイルを省いた、行を省いた、出力が大きすぎて読み切らなかった）。
    pub truncated: bool,
}

/// ファイルの変わり方。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    /// git が追跡していない新しいファイル（無視するものは除く）。
    Untracked,
}

/// 変わったファイル1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffFile {
    /// worktree の中の相対パス（新しい側）。消したファイルは元の側のパス。
    pub path: String,
    /// 名前を変えたときの、元の側のパス。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: DiffFileStatus,
    /// バイナリ（中身は出さない）。
    pub binary: bool,
    /// 足した行の数。読んだ分だけを数える（出力を読み切らなかったときは少なめ）。
    pub additions: u32,
    /// 消した行の数。
    pub deletions: u32,
    pub hunks: Vec<DiffHunk>,
    /// 行を上限で省いた（[`MAX_DIFF_LINES_PER_FILE`]・[`MAX_DIFF_TOTAL_LINES`]・
    /// [`MAX_DIFF_TOTAL_BYTES`]）。全体の上限を超えたあとの追跡していないファイルは、名前だけを並べる。
    pub truncated: bool,
}

/// 変わった行のまとまり（`@@ -a,b +c,d @@`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffHunk {
    /// `@@` の行（後ろの関数名などを含む）。
    pub header: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

/// 行の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    /// 変わっていない前後の行。
    Context,
    Added,
    Removed,
}

/// 1行。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    /// 元の側の行番号（足した行にはない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_line: Option<u32>,
    /// 新しい側の行番号（消した行にはない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_line: Option<u32>,
    /// 行の本文（先頭の `+`・`-`・空白と、行の終わりの改行は含まない）。UTF-8 でない部分は置き換える。
    pub text: String,
    /// 本文を [`MAX_DIFF_LINE_CHARS`] で切った。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    /// 行の終わりが CRLF だった（本文からは `\r` を落としてある）。同じ本文の消した行と足した行で
    /// これだけが違えば、改行の形だけを変えた行。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cr: bool,
}
