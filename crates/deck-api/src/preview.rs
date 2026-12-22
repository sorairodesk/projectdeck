//! 作っているアプリのプレビュー（dev server）を、Track ごとに始める・止める・様子を見る口（#102 の2段目）。
//!
//! 動かすのは、Track の作業の worktree の `.deck/hooks.json` の `preview` に書いた、承認済みのコマンドだけ
//! （docs/worktree-hooks.md の「プレビュー（dev server）」）。始める要求はポートが開くのを待たずに返すので、
//! 開いたかは [`PREVIEW_PATH`] を読み直して見る（[`PreviewState::Starting`] から [`PreviewState::Running`] へ）。
//!
//! dev server のポートと URL は返さない（Deck の外から dev server へ直接つなぐ道を作らない）。見るときは、
//! [`PREVIEW_OPEN_PATH`] で、Deck を通す入口の URL を取る。Swift には書き出さず（typeshare なし）、[`crate::Route`] にも入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{SessionId, TrackId};

/// プレビューの様子（`GET`、問い合わせは [`PreviewQuery`]、応答は [`TrackPreview`]）。
pub const PREVIEW_PATH: &str = "/v2/track-preview";
/// 始める（`POST`、本文は [`PreviewRequest`]、応答は [`TrackPreview`]）。もう動いていれば今のものを返す。
pub const PREVIEW_START_PATH: &str = "/v2/track-preview/start";
/// 止める（`POST`、本文は [`PreviewRequest`]、応答は [`TrackPreview`]）。終わるまで待つ（長くて数秒）。
/// 動いていなければ何もしない。
pub const PREVIEW_STOP_PATH: &str = "/v2/track-preview/stop";
/// 使っている印（`POST`、本文は [`PreviewRequest`]、応答は [`TrackPreview`]）。だれも触らないと 30 分で
/// 止まるので、見ているあいだは送り続ける。動いていなければ何も起きず、今の様子が返る。
pub const PREVIEW_TOUCH_PATH: &str = "/v2/track-preview/touch";
/// 出力の最後（`GET`、問い合わせは [`PreviewQuery`]、応答は [`TrackPreviewLog`]）。止まったあとも読める。
pub const PREVIEW_LOG_PATH: &str = "/v2/track-preview/log";
/// 見る入口の URL を取る（`POST`、本文は [`PreviewRequest`]、応答は [`PreviewOpening`]）。動いているか
/// 始めている途中で、入口が待ち受けているとき（[`TrackPreview::viewable`]）だけ取れる。
pub const PREVIEW_OPEN_PATH: &str = "/v2/track-preview/open";
/// アプリのページが言うソースのパスを、worktree のファイルと突き合わせる（`POST`、本文は
/// [`ResolvePreviewSourceRequest`]、応答は [`PreviewSourceMatches`]）。
pub const PREVIEW_SOURCE_RESOLVE_PATH: &str = "/v2/track-preview/source/resolve";
/// ソースの、ある行の前後を読む（`GET`、問い合わせは [`PreviewSourceQuery`]、応答は [`PreviewSource`]）。
pub const PREVIEW_SOURCE_PATH: &str = "/v2/track-preview/source";

/// 1度に突き合わせるパスの数の上限。
pub const PREVIEW_SOURCE_FILES_MAX: usize = 8;
/// 突き合わせるパスの長さの上限（文字）。長いものは、ないものとして扱う。
pub const PREVIEW_SOURCE_PATH_CHARS: usize = 512;
/// 同じパスで終わるファイルが2つ以上あるとき、返す数の上限。
pub const PREVIEW_SOURCE_PATHS_MAX: usize = 5;
/// 読むときに返す、行の前後の行数。
pub const PREVIEW_SOURCE_AROUND: u32 = 20;

/// 返す出力の長さの上限（バイト。伏字にしたあと）。
pub const PREVIEW_LOG_MAX_BYTES: usize = 16 * 1024;

/// どの Track のプレビューか（`GET` の問い合わせ）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewQuery {
    pub track: TrackId,
}

/// どの Track のプレビューか（`POST` の本文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewRequest {
    pub track: TrackId,
}

/// プレビューの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewState {
    /// 動いていない（始めていない、止めた、だれも触らないので止まった）。
    Stopped,
    /// 始めている（ポートが開くのを待っている。長くて 3 分）。
    Starting,
    /// 動いている（ポートが開いた）。
    Running,
    /// 失敗して止まった（ポートが開かなかった、コマンドが自分で終わった）。
    Failed,
}

/// `.deck/hooks.json` の今の中身で、プレビューを始めてよいか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewApproval {
    /// `preview` が書いてない（`.deck/hooks.json` がない場合も）。
    Missing,
    /// `.deck/hooks.json` を読めない（形が違うなど）。
    Unreadable,
    /// 今の中身の承認がまだ。承認するまで始められない。
    Needed,
    /// 承認済み。始められる。
    Approved,
}

/// Track のプレビューの様子。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPreview {
    pub track: TrackId,
    pub state: PreviewState,
    pub approval: PreviewApproval,
    /// 終わったわけ（画面に出せる文）。まだ終わっていないときと、利用者が止めたとき、わけの記録がない
    /// とき（Deck を起こし直したあとなど）は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 今、Deck を通して見られるか（[`PREVIEW_OPEN_PATH`]）。Deck に入口の設定がなければ、いつも `false`。
    #[serde(default)]
    pub viewable: bool,
}

/// 見る入口（[`PREVIEW_OPEN_PATH`]）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewOpening {
    /// 開く URL。1回だけ使える切符が入っているので、記録や画面の文に出さない。
    pub url: String,
    /// 切符を使えるまでの秒数。
    pub expires_secs: u64,
}

impl std::fmt::Debug for PreviewOpening {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreviewOpening(…)")
    }
}

/// プレビューの出力の最後。鍵らしい文字列と個人情報の形は伏字にしてある。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPreviewLog {
    pub track: TrackId,
    /// 今の回（動いていなければ直前の回）の出力の最後（[`PREVIEW_LOG_MAX_BYTES`] まで）。まだ出力がなければ空。
    /// 改行で終わっていない最後の語は、書いている途中かもしれないので `…` にする。
    pub text: String,
    /// これより前の出力を省いた。
    pub truncated: bool,
}

/// アプリのページで選んだ要素の、ソースの候補。`files` はページが言うままのもので、信じない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvePreviewSourceRequest {
    pub track: TrackId,
    /// [`PREVIEW_SOURCE_FILES_MAX`] 件まで。ファイルのパスとして読む。URL から取ったものは、ページの側で問い合わせ
    /// （`?t=…`）・`%` の符号・`/@fs` などを外しておく。
    pub files: Vec<String>,
}

/// 突き合わせた結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewSourceMatches {
    pub track: TrackId,
    /// 突き合わせた worktree で動く作業のセッション。Track に worktree が2つ以上あると、開いているセッションの
    /// ものとは限らない。
    pub sessions: Vec<SessionId>,
    /// 頼んだ `files` と同じ順。
    pub files: Vec<PreviewSourceMatch>,
}

/// 1つのパスに当たった、worktree のファイル（追跡しているか、無視していないもの）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewSourceMatch {
    /// worktree の一番上からのパス（[`PREVIEW_SOURCE_PATHS_MAX`] 件まで）。空ならない。2つ以上なら決められない
    /// （dev server が worktree の中のどのフォルダで動いているかは分からないため）。
    pub paths: Vec<String>,
    /// `paths` のほかにも当たったものがある（多すぎるか、消したか、開けない）。
    #[serde(default)]
    pub more: bool,
}

impl PreviewSourceMatch {
    /// 1つに決まったファイル。
    pub fn decided(&self) -> Option<&str> {
        match self.paths.as_slice() {
            [one] if !self.more => Some(one),
            _ => None,
        }
    }
}

/// ソースのどこを読むか。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewSourceQuery {
    pub track: TrackId,
    /// worktree の一番上からのパス（[`PreviewSourceMatch::paths`]）。
    pub path: String,
    /// 1 から。省くか、ファイルの行数を超えていれば、頭から読む。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// ソースの一部。鍵らしい文字列と個人情報の形は伏字にしてある。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewSource {
    /// 読んだ worktree で動く作業のセッション（[`PreviewSourceMatches::sessions`] と同じ意味）。突き合わせたあとに
    /// 作業が増えると、別の worktree を読むことがある。
    pub sessions: Vec<SessionId>,
    pub path: String,
    /// 頼まれた行。頭から読んだときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// `lines` の最初の行の番号（1 から）。
    pub start: u32,
    /// 長すぎる行は、途中までで `…` にする。
    pub lines: Vec<String>,
    /// ファイル全体の行数。
    pub total: u32,
}
