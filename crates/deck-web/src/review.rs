//! 作業の変更（diff）の行へのコメント（#101）の、ブラウザなしで試せる決め事。
//!
//! 変更の画面で行を押してコメントを書くと、送る前のレビューとして溜まる（[`Review`]）。溜めたものは
//! 端末の中（localStorage、[`storage_key`]）にセッションごとに残し、サービスには送らない。
//! 「まとめて送る」で、同じセッションへ1つの発言（[`Review::message`]）にして送る。送れたら空にする。
//!
//! 行番号は変わるので、発言には行の内容も1行添える（エージェントが行がずれても探せるように）。
//! 行番号は新しい側（今の作業フォルダのファイル）のものを使い、消した行だけは元の側の番号を書く。

use crate::sort::SmallSort;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

/// 保存先（localStorage）の名前の頭。後ろにセッションの ID を付ける。
pub const STORAGE_PREFIX: &str = "deck-web.review:";

/// 1つのセッションに溜めるコメントの数の上限。
pub const MAX_COMMENTS: usize = 100;

/// コメント1つの本文の長さの上限（見た目の文字＝書記素）。
pub const MAX_BODY_CHARS: usize = 2_000;

/// 発言に添える行の内容の長さの上限（見た目の文字＝書記素）。
pub const MAX_QUOTE_CHARS: usize = 200;

/// 保存の形の版。違う版のものは読まない。
const VERSION: u32 = 1;

/// セッションのレビューの保存先の名前。
pub fn storage_key(session: &str) -> String {
    format!("{STORAGE_PREFIX}{session}")
}

/// コメントを付けた行の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSide {
    /// 足した行。
    Added,
    /// 変わっていない前後の行。
    Context,
    /// 消した行（新しい側の行番号がない）。
    Removed,
}

/// 行へのコメント1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    /// 一覧の中で見分ける番号。
    pub id: u32,
    /// worktree の中の相対パス。
    pub path: String,
    pub side: LineSide,
    /// 新しい側の行番号（消した行にはない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_line: Option<u32>,
    /// 元の側の行番号（足した行にはない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_line: Option<u32>,
    /// その行の内容。
    pub line_text: String,
    /// コメントの本文。
    pub body: String,
}

impl Comment {
    /// 一覧に出す場所（`path:42`、消した行は `path（元の 12 行目・消した行）`）。
    pub fn place(&self) -> String {
        self.place_with(&self.path)
    }

    /// 発言に書く場所。パスに改行・制御文字・`` ` `` があれば、エスケープしてコードの囲みに入れる
    /// （発言の形を崩さないように）。
    fn message_place(&self) -> String {
        self.place_with(&message_path(&self.path))
    }

    fn place_with(&self, path: &str) -> String {
        match (self.new_line, self.old_line) {
            (Some(new), _) => format!("{path}:{new}"),
            (None, Some(old)) => format!("{path}（元の {old} 行目・消した行）"),
            (None, None) => path.to_string(),
        }
    }

    /// 変更のその行（パス・行番号・行の内容）に付いたコメントか。行番号が同じでも内容が違えば、
    /// 取り直したあとで行がずれたもの。
    pub fn is_on(
        &self,
        path: &str,
        new_line: Option<u32>,
        old_line: Option<u32>,
        text: &str,
    ) -> bool {
        self.path == path
            && self.new_line == new_line
            && self.old_line == old_line
            && self.line_text == text
    }

    /// 並べる順（パス、行番号）。
    fn order(&self) -> (&str, u32, u32) {
        (
            self.path.as_str(),
            self.new_line.or(self.old_line).unwrap_or(0),
            self.id,
        )
    }
}

/// 送る前のレビュー（溜めたコメント）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Review {
    comments: Vec<Comment>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    comments: Vec<Comment>,
}

/// 新しいコメント（番号を振る前）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewComment {
    pub path: String,
    pub side: LineSide,
    pub new_line: Option<u32>,
    pub old_line: Option<u32>,
    pub line_text: String,
    pub body: String,
}

impl Review {
    pub fn comments(&self) -> &[Comment] {
        &self.comments
    }

    pub fn len(&self) -> usize {
        self.comments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.comments.is_empty()
    }

    /// もう足せないか。
    pub fn is_full(&self) -> bool {
        self.comments.len() >= MAX_COMMENTS
    }

    /// コメントを足す。本文が空、または上限に達していたら足さずに `false`。本文は前後の空白を落とし、
    /// 長すぎる分は切る。一覧はパスと行番号の順に保つ。
    pub fn add(&mut self, new: NewComment) -> bool {
        let body = new.body.trim();
        if body.is_empty() || self.is_full() {
            return false;
        }
        let id = self
            .comments
            .iter()
            .map(|c| c.id)
            .max()
            .map_or(1, |id| id + 1);
        self.comments.push(Comment {
            id,
            path: new.path,
            side: new.side,
            new_line: new.new_line,
            old_line: new.old_line,
            line_text: new.line_text,
            body: cut_graphemes(body, MAX_BODY_CHARS).to_string(),
        });
        self.comments
            .small_sort_by(|a, b| a.order().cmp(&b.order()));
        true
    }

    /// 番号 `id` のコメントを外す。外したら `true`。
    pub fn remove(&mut self, id: u32) -> bool {
        let before = self.comments.len();
        self.comments.retain(|c| c.id != id);
        self.comments.len() != before
    }

    /// `ids` のコメントを外す（送れたもの）。外したら `true`。
    pub fn remove_all(&mut self, ids: &[u32]) -> bool {
        let before = self.comments.len();
        self.comments.retain(|c| !ids.contains(&c.id));
        self.comments.len() != before
    }

    /// 保存する文字列。空なら `None`（保存を消す）。
    pub fn encode(&self) -> Option<String> {
        if self.comments.is_empty() {
            return None;
        }
        serde_json::to_string(&Stored {
            version: VERSION,
            comments: self.comments.clone(),
        })
        .ok()
    }

    /// 保存から読む。読めないもの、違う版のものは空。
    pub fn decode(raw: &str) -> Self {
        match serde_json::from_str::<Stored>(raw) {
            Ok(stored) if stored.version == VERSION => {
                let mut review = Self {
                    comments: stored.comments,
                };
                review.comments.truncate(MAX_COMMENTS);
                review
                    .comments
                    .small_sort_by(|a, b| a.order().cmp(&b.order()));
                review
            }
            _ => Self::default(),
        }
    }

    /// セッションへ送る1つの発言。空なら `None`。
    ///
    /// ```text
    /// レビューのコメント（2件）
    /// - src/lib.rs:42 `let x = 1;`
    ///   ここは定数にしてください
    /// - src/old.rs（元の 12 行目・消した行） `old();`
    ///   消さずに残してください
    /// ```
    pub fn message(&self) -> Option<String> {
        if self.comments.is_empty() {
            return None;
        }
        let mut out = format!("レビューのコメント（{}件）\n", self.comments.len());
        for comment in &self.comments {
            out.push_str(&format!(
                "- {} {}\n",
                comment.message_place(),
                inline_code(&comment.line_text)
            ));
            for line in comment.body.lines() {
                if line.trim().is_empty() {
                    out.push('\n');
                } else {
                    out.push_str(&format!("  {line}\n"));
                }
            }
        }
        out.push_str(
            "\n行番号は今の作業フォルダのファイル（変更の新しい側）の行です。行がずれていたら、添えた行の内容で探してください。",
        );
        Some(out)
    }
}

/// 行の内容を Markdown のインラインコードにする。中の `` ` `` より長い囲みを使い、前後の空白は落とす。
/// 空の行は「（空行）」。
pub fn inline_code(line: &str) -> String {
    let text = cut_graphemes(line.trim(), MAX_QUOTE_CHARS);
    if text.is_empty() {
        return "（空行）".to_string();
    }
    let cut = if text.len() < line.trim().len() {
        "…"
    } else {
        ""
    };
    format!("{}{cut}", code_span(text))
}

/// 発言に書くパス。改行・制御文字・`` ` `` を含むものは、制御文字を `\n` などの形に書き換えて、
/// インラインコードに入れる。ふつうのパスはそのまま。
fn message_path(path: &str) -> String {
    if !path.chars().any(|c| c.is_control() || c == '`') {
        return path.to_string();
    }
    let escaped: String = path
        .chars()
        .map(|c| match c {
            '\n' => "\\n".to_string(),
            '\r' => "\\r".to_string(),
            '\t' => "\\t".to_string(),
            c if c.is_control() => c.escape_unicode().to_string(),
            c => c.to_string(),
        })
        .collect();
    code_span(&escaped)
}

/// 文字列を Markdown のインラインコードにする。中の `` ` `` より長い囲みを使う。
fn code_span(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    // 囲みと接する所が `` ` `` なら、間に空白を入れる（Markdown の決まり）。
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// 先頭から `max` 個の書記素（見た目の1文字）まで。結合文字や絵文字の途中で切らない。
pub fn cut_graphemes(text: &str, max: usize) -> &str {
    match text.grapheme_indices(true).nth(max) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(path: &str, new_line: Option<u32>, old_line: Option<u32>, body: &str) -> NewComment {
        NewComment {
            path: path.into(),
            side: match (new_line, old_line) {
                (Some(_), None) => LineSide::Added,
                (None, _) => LineSide::Removed,
                _ => LineSide::Context,
            },
            new_line,
            old_line,
            line_text: "    let x = 1;".into(),
            body: body.into(),
        }
    }

    #[test]
    fn comments_stay_sorted_and_can_be_removed() {
        let mut review = Review::default();
        assert!(review.add(new("b.rs", Some(3), None, "b")));
        assert!(review.add(new("a.rs", Some(10), Some(9), "a10")));
        assert!(review.add(new("a.rs", Some(2), None, "a2")));
        assert!(!review.add(new("a.rs", Some(2), None, "   ")));
        let order: Vec<_> = review.comments().iter().map(|c| c.body.as_str()).collect();
        assert_eq!(order, ["a2", "a10", "b"]);
        let id = review.comments()[0].id;
        assert!(review.comments()[0].is_on("a.rs", Some(2), None, "    let x = 1;"));
        // 同じ行番号でも、内容が違えば別の行（ずれた）。
        assert!(!review.comments()[0].is_on("a.rs", Some(2), None, "other"));
        assert!(review.remove(id));
        assert!(!review.remove(id));
        assert_eq!(review.len(), 2);
    }

    #[test]
    fn message_has_place_line_and_body() {
        let mut review = Review::default();
        review.add(new(
            "src/lib.rs",
            Some(42),
            None,
            "定数にしてください\n\n理由も書く",
        ));
        review.add(new("src/old.rs", None, Some(12), "残してください"));
        let message = review.message().unwrap();
        assert_eq!(
            message,
            "レビューのコメント（2件）\n\
             - src/lib.rs:42 `let x = 1;`\n  定数にしてください\n\n  理由も書く\n\
             - src/old.rs（元の 12 行目・消した行） `let x = 1;`\n  残してください\n\
             \n行番号は今の作業フォルダのファイル（変更の新しい側）の行です。行がずれていたら、添えた行の内容で探してください。"
        );
        assert_eq!(Review::default().message(), None);
    }

    #[test]
    fn inline_code_fences_backticks_and_marks_cuts() {
        assert_eq!(inline_code("a `b` c"), "``a `b` c``");
        assert_eq!(inline_code("`x`"), "`` `x` ``");
        assert_eq!(inline_code("   "), "（空行）");
        let long = "x".repeat(MAX_QUOTE_CHARS + 5);
        let quoted = inline_code(&long);
        assert!(quoted.ends_with("`…"));
        assert_eq!(quoted.matches('x').count(), MAX_QUOTE_CHARS);
    }

    #[test]
    fn stored_review_round_trips_and_rejects_other_versions() {
        let mut review = Review::default();
        review.add(new("a.rs", Some(1), None, "x"));
        let raw = review.encode().unwrap();
        assert_eq!(Review::decode(&raw), review);
        assert_eq!(Review::default().encode(), None);
        assert!(Review::decode("{\"version\":99,\"comments\":[]}").is_empty());
        assert!(Review::decode("not json").is_empty());
        assert_eq!(storage_key("s1"), "deck-web.review:s1");
    }

    #[test]
    fn bodies_are_cut_and_the_list_is_bounded() {
        let mut review = Review::default();
        let long = "あ".repeat(MAX_BODY_CHARS + 10);
        assert!(review.add(new("a.rs", Some(1), None, &long)));
        assert_eq!(review.comments()[0].body.chars().count(), MAX_BODY_CHARS);
        for n in 1..MAX_COMMENTS {
            assert!(review.add(new("a.rs", Some(n as u32 + 1), None, "x")));
        }
        assert!(review.is_full());
        assert!(!review.add(new("a.rs", Some(999), None, "x")));
    }

    #[test]
    fn sent_comments_are_removed_together() {
        let mut review = Review::default();
        review.add(new("a.rs", Some(1), None, "x"));
        review.add(new("a.rs", Some(2), None, "y"));
        review.add(new("a.rs", Some(3), None, "z"));
        let ids: Vec<u32> = review.comments()[..2].iter().map(|c| c.id).collect();
        assert!(review.remove_all(&ids));
        assert!(!review.remove_all(&ids));
        assert_eq!(review.len(), 1);
        assert_eq!(review.comments()[0].body, "z");
    }

    #[test]
    fn odd_paths_are_escaped_and_cuts_keep_graphemes() {
        let mut review = Review::default();
        review.add(new("a\nb`c.rs", Some(1), None, "x"));
        let message = review.message().unwrap();
        assert!(message.contains("- ``a\\nb`c.rs``:1 "), "{message}");
        assert_eq!(review.comments()[0].place(), "a\nb`c.rs:1");
        // 家族の絵文字（結合したもの）や濁点の結合文字の途中で切らない。
        let family = "👨\u{200d}👩\u{200d}👧";
        assert_eq!(cut_graphemes(&format!("{family}{family}"), 1), family);
        assert_eq!(cut_graphemes("か\u{3099}き", 1), "か\u{3099}");
    }
}
