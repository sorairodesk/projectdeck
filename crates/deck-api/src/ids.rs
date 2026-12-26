//! ID と、画面に出す基本の値。ID は種類ごとに newtype にして、取り違えをビルドで止める。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

// typeshare はマクロを展開せずにソースを読むので、型の定義はマクロにせず1つずつ書く。
// Display の実装だけをマクロでまとめる。
macro_rules! display_inner {
    ($($name:ident),*) => {
        $(impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        })*
    };
}

/// ID の文字列が、ファイルやフォルダの名前とコマンドの引数にそのまま使える形か。
///
/// 英数字と `-` `_` `.` だけで、1〜128文字、先頭は `.` と `-` でない（`..` や隠しファイル、
/// 別の指定として読まれる値にならない）。ID の newtype は読み込むときに中身を確かめないので、
/// パスや引数に使う側でこれを通す。
pub fn is_plain_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && !id.starts_with(['.', '-'])
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Deck の内部の企画 ID。名前・GitHub Project の ID・会話の ID とは別に持つ。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ProjectId(pub String);

/// Agent のセッションの ID。Claude Code ならそのセッションの UUID をそのまま使う。
/// どの提供元かは [`crate::AgentSession::provider`] で区別する。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct SessionId(pub String);

/// セッションが動くホスト（例: `deck-server`）。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct HostId(pub String);

/// 判断待ちの ID。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct AttentionId(pub String);

/// 統括 dot の ID。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct CoordinatorId(pub String);

/// 節目の報告の ID。サービスが作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ReportId(pub String);

/// 報告のスレッドの ID。サービスが作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ThreadId(pub String);

/// スレッドの投稿の ID。サービスが作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ThreadPostId(pub String);

/// 会話の中の省略した本文（ツールの入出力、添付）の ID。本文は別のルートで取る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct BlockId(pub String);

/// 送信で始まったターンの ID。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct TurnId(pub String);

/// 再送で二重に処理しないための鍵。クライアントが送信ごとに作る（UUID など）。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct IdempotencyKey(pub String);

/// 保存した Idea の ID。Markdown のファイル名（拡張子なし）でもある。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct IdeaId(pub String);

/// Track（Issue・PR・書類・会話をまとめた単位）の ID。サービスが
/// `tr{作った時刻の秒の16進}-{乱数16桁の16進}` の形で作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct TrackId(pub String);

/// UI の指示メモの ID。サービスが
/// `un{作った時刻の秒の16進}-{乱数16桁の16進}` の形で作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct UiNoteId(pub String);

/// UI の指示に貼った画像の ID。サービスが
/// `pi{作った時刻の秒の16進}-{乱数16桁の16進}` の形で作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct PickImageId(pub String);

/// 会話に添付する画像の ID。サービスが
/// `at{作った時刻の秒の16進}-{乱数16桁の16進}` の形で作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct AttachmentId(pub String);

/// 企画と作業に付けるタグ。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct Tag(pub String);

display_inner!(
    ProjectId,
    SessionId,
    HostId,
    AttentionId,
    CoordinatorId,
    ReportId,
    ThreadId,
    ThreadPostId,
    BlockId,
    TurnId,
    IdempotencyKey,
    IdeaId,
    TrackId,
    UiNoteId,
    PickImageId,
    AttachmentId,
    Tag
);

/// GitHub のリポジトリ。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct RepoRef {
    pub owner: String,
    pub name: String,
}

/// Issue の番号。
#[typeshare]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct IssueNumber(pub u32);

/// 作業（カード）の参照。企画・リポジトリ・Issue の3つで1枚のカードを指す。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct WorkRef {
    pub project: ProjectId,
    pub repo: RepoRef,
    pub issue: IssueNumber,
}

/// カンバンの列。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    Idea,
    Todo,
    InProgress,
    /// PR と確認の手順がそろい、利用者のレビュー・動作確認を待つ。
    Preview,
    Done,
}

/// 優先度（GitHub のタグ `priority:0/1/2/3/4`）。値は小さいほど高く、0 が最も高い。
/// 旧3段階（`P1`/`P2`/`P3`）はそのまま `1`/`2`/`3` に対応し、並び順は変わらない。
/// シリアライズは `p0`〜`p4` で、保存済みの `p1`/`p2`/`p3` は読み替えなしに読める。
#[typeshare]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
    P4,
}

impl Priority {
    /// この版で新しく付けてよい優先度。
    ///
    /// `P0`・`P4` を知らない前の版は、保存先に1つでもあると状態を読めず、起動できない。戻せるように、
    /// 値を読める版を先に出し、その版が「前の版」になってから書き始める（`docs/data-compat.md`）。
    /// 次の版で `P0`・`P4` を足す。書く道（API、bot の `create_track`、GitHub のラベル、設定の企画、
    /// 旧データの取り込み）はどれもここを見る。
    pub const WRITABLE: &'static [Priority] = &[Priority::P1, Priority::P2, Priority::P3];

    /// この版で新しく付けてよいか（[`Priority::WRITABLE`]）。読むのと表示は、どの値でもできる。
    pub fn is_writable(self) -> bool {
        Self::WRITABLE.contains(&self)
    }

    /// GitHub ラベルや並び順で使う数値（0 が最も高い）。
    pub fn value(self) -> u8 {
        match self {
            Priority::P0 => 0,
            Priority::P1 => 1,
            Priority::P2 => 2,
            Priority::P3 => 3,
            Priority::P4 => 4,
        }
    }

    /// #775 で決めた表示名。P4 は、Idea を期限まで寝かせる「保留」と分けて「いつか」にした（#868）。
    pub fn label(self) -> &'static str {
        match self {
            Priority::P0 => "最優先",
            Priority::P1 => "急ぎ",
            Priority::P2 => "普通",
            Priority::P3 => "後でいい",
            Priority::P4 => "いつか",
        }
    }

    /// 数値（0〜4）から作る。範囲外は `None`。
    pub fn from_value(value: u8) -> Option<Self> {
        match value {
            0 => Some(Priority::P0),
            1 => Some(Priority::P1),
            2 => Some(Priority::P2),
            3 => Some(Priority::P3),
            4 => Some(Priority::P4),
            _ => None,
        }
    }

    /// GitHub ラベルの名前（`priority:0`〜`priority:4`）から作る。ほかは `None`。
    /// 正規形（数字1文字）以外は受け付けない（`priority:01` や `priority:+1` はタグのまま残す）。
    pub fn from_github_label(name: &str) -> Option<Self> {
        let rest = name.strip_prefix("priority:")?;
        if !matches!(rest.as_bytes(), [b'0'..=b'4']) {
            return None;
        }
        Self::from_value(rest.as_bytes()[0] - b'0')
    }
}

#[cfg(test)]
mod priority_tests {
    use super::*;

    #[test]
    fn five_levels_in_ascending_order() {
        assert!(Priority::P0 < Priority::P1);
        assert!(Priority::P1 < Priority::P2);
        assert!(Priority::P2 < Priority::P3);
        assert!(Priority::P3 < Priority::P4);
        assert_eq!(Priority::P0.value(), 0,);
        assert_eq!(Priority::P4.value(), 4);
    }

    #[test]
    fn labels_are_the_names_decided_in_775() {
        assert_eq!(Priority::P0.label(), "最優先");
        assert_eq!(Priority::P1.label(), "急ぎ");
        assert_eq!(Priority::P2.label(), "普通");
        assert_eq!(Priority::P3.label(), "後でいい");
        assert_eq!(Priority::P4.label(), "いつか");
    }

    #[test]
    fn serializes_as_p0_to_p4_and_reads_old_p1_to_p3() {
        for (priority, text) in [
            (Priority::P0, "\"p0\""),
            (Priority::P1, "\"p1\""),
            (Priority::P2, "\"p2\""),
            (Priority::P3, "\"p3\""),
            (Priority::P4, "\"p4\""),
        ] {
            assert_eq!(serde_json::to_string(&priority).unwrap(), text);
            assert_eq!(serde_json::from_str::<Priority>(text).unwrap(), priority);
        }
        // 保存済みの旧3段階は読み替えなしに同じ値で読める。
        assert_eq!(
            serde_json::from_str::<Priority>("\"p1\"").unwrap(),
            Priority::P1
        );
        assert_eq!(
            serde_json::from_str::<Priority>("\"p3\"").unwrap(),
            Priority::P3
        );
    }

    #[test]
    fn github_label_round_trip_and_out_of_range() {
        for (name, priority) in [
            ("priority:0", Priority::P0),
            ("priority:1", Priority::P1),
            ("priority:2", Priority::P2),
            ("priority:3", Priority::P3),
            ("priority:4", Priority::P4),
        ] {
            assert_eq!(Priority::from_github_label(name), Some(priority));
        }
        assert_eq!(Priority::from_github_label("priority:5"), None);
        assert_eq!(Priority::from_github_label("priority:9"), None);
        assert_eq!(Priority::from_github_label("priority:P0"), None);
        assert_eq!(Priority::from_github_label("priority:"), None);
        assert_eq!(Priority::from_github_label("feature"), None);
        // 正規形（数字1文字）以外は優先度にしない。
        assert_eq!(Priority::from_github_label("priority:01"), None);
        assert_eq!(Priority::from_github_label("priority:004"), None);
        assert_eq!(Priority::from_github_label("priority:+1"), None);
        assert_eq!(Priority::from_github_label("priority: 1"), None);
        assert_eq!(Priority::from_github_label("Priority:1"), None);
    }
}

/// サービスの全体の版番号。画面に出る値が変わるたびに1つ増える（いつ上げるかは `api.rs` の
/// 「版番号（rev）を上げるとき」）。
///
/// スナップショットの `ETag`、出来事のストリームの `since` と SSE の `id:` に使う。
/// API の整数で `i64` を使うのは、これと [`crate::UsageTotal`] だけ。typeshare は `i64` をそのままでは受けないので、
/// JS で正確に表せる 54 ビットの範囲（`I54`）として書き出す。
#[typeshare(serialized_as = "I54")]
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct Rev(pub i64);

impl Rev {
    /// HTTP の `ETag` の値（引用符つき）。
    pub fn etag(self) -> String {
        format!("\"{}\"", self.0)
    }

    /// `If-None-Match` の値から版番号を読む。弱い ETag（`W/"…"`）も受ける。
    pub fn from_etag(value: &str) -> Option<Self> {
        let value = value.trim();
        let value = value.strip_prefix("W/").unwrap_or(value);
        let inner = value.strip_prefix('"')?.strip_suffix('"')?;
        inner.parse().ok().map(Rev)
    }
}

impl fmt::Display for Rev {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_round_trip() {
        assert_eq!(Rev(42).etag(), "\"42\"");
        assert_eq!(Rev::from_etag("\"42\""), Some(Rev(42)));
        assert_eq!(Rev::from_etag("W/\"42\""), Some(Rev(42)));
        assert_eq!(Rev::from_etag("42"), None);
        assert_eq!(Rev::from_etag("\"x\""), None);
    }
}

#[cfg(test)]
mod plain_id_tests {
    use super::is_plain_id;

    #[test]
    fn plain_ids_are_safe_for_paths_and_arguments() {
        for ok in [
            "PD-DEV-0001",
            "p",
            "th19a3f-0123456789abcdef",
            "9b2f8c4e-1d2a-4f3b-8c5d-6e7f8a9b0c1d",
            "a.b_c",
            "_inbox",
        ] {
            assert!(is_plain_id(ok), "{ok}");
        }
        let long = "a".repeat(129);
        for ng in [
            "",
            ".",
            "..",
            ".hidden",
            "../etc",
            "a/b",
            "a\\b",
            "-x",
            "--dangerously-skip-permissions",
            "a b",
            "a\nb",
            "a:b",
            "企画",
            long.as_str(),
        ] {
            assert!(!is_plain_id(ng), "{ng:?}");
        }
    }
}
