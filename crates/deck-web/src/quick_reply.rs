//! 定型文（短い返事。#72）の、ブラウザなしで試せる決め事。
//!
//! 「了解」「違う、止まって聞いて」のような短い返事を、入力欄の「挿入」メニュー
//! （[`crate::insert_menu`]、`view::insert_menu`）に札として並べ、押すと欄のカーソルの所に入れる
//! （そのまま送りはしない。押し間違えて送らないよう、送るのはいつもの送るボタン）。長い決まった指示
//! （テストを回して結果だけ返す、など）は、エージェント（Claude Code など）の側のスラッシュコマンドに
//! 置くもので、ここには置かない（PC からも同じものを使えるように）。
//!
//! 書き換えは「定型文」の画面の欄に1行に1つずつ書いて保存する（1件ずつの編集や並べ替えはしない）。
//! 保存は端末の中（localStorage、[`STORAGE_KEY`]）だけで、サービスには送らない。なので iPhone と
//! Mac では分かれる（下書きと同じ。共有したい性質のものだが、割り切りとする）。
//!
//! 保存が無い（一度も保存していない）ときは、既定の定型文（[`DEFAULTS`]）を出す。空にして保存した
//! ときは、何も出さない（保存が無いのと、空にしたのとを分ける）。既定の定型文に戻すときは保存を消す。
//!
//! 保存の形の版が、この deck-web より新しいもの（新しい版の deck-web が書いた）は、読まずに既定の
//! 定型文を並べ、書き換えの画面も読むだけにする（新しい版の保存を上書きしない。[`QuickReplies::is_newer`]）。

use std::collections::HashSet;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::composer::{Inserted, floor_boundary};

/// 保存先（localStorage）の名前。
pub const STORAGE_KEY: &str = "deck-web.quick-replies";

/// 並べる定型文の数の上限。増えると選ぶ手間が増えるので、少なく抑える。
pub const MAX_ITEMS: usize = 10;

/// 定型文1つの長さの上限（文字）。短い返事に絞る。
pub const MAX_CHARS: usize = 80;

/// 保存が無いときに並べる、既定の定型文。
pub const DEFAULTS: [&str; 4] = ["了解", "続けて", "違う、止まって聞いて", "ありがとう"];

/// 保存の形の版。変えたら、前の版のものは読まずに既定の定型文にする（新しい版のものは
/// 読まずに、上書きもしない）。
const VERSION: u32 = 1;

/// 並べる定型文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickReplies {
    items: Vec<String>,
    /// 保存したものか（`false` なら既定の定型文）。
    saved: bool,
    /// 保存先に、この deck-web より新しい版の形で書いたものがある（読まずに既定の定型文を並べ、
    /// 上書きしない）。
    newer: bool,
}

impl Default for QuickReplies {
    fn default() -> Self {
        Self {
            items: DEFAULTS.iter().map(|&item| item.to_owned()).collect(),
            saved: false,
            newer: false,
        }
    }
}

/// 保存する形。
#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    items: Vec<String>,
}

/// 保存したものの版だけを読む形（新しい版で形が変わっていても、版は読めるように）。
#[derive(Deserialize)]
struct Version {
    v: u32,
}

impl QuickReplies {
    /// 保存したもの（[`parse`] で整えたもの）。空なら、何も並べない。
    pub fn saved(items: Vec<String>) -> Self {
        Self {
            items,
            saved: true,
            newer: false,
        }
    }

    /// 並べる定型文。
    pub fn items(&self) -> &[String] {
        &self.items
    }

    /// 保存したものか（`false` なら既定の定型文）。
    pub fn is_saved(&self) -> bool {
        self.saved
    }

    /// 保存先に、この deck-web より新しい版の形のものがあるか。あれば書き換えない（読むだけ）。
    pub fn is_newer(&self) -> bool {
        self.newer
    }

    /// 編集の欄に出す文（1行に1つ）。
    pub fn text(&self) -> String {
        self.items.join("\n")
    }

    /// 保存先の値から読む。`None`（保存が無い）や読めないもの、版の違うものは既定の定型文。
    /// 新しい版のものは、既定の定型文にして [`QuickReplies::is_newer`] の印を付ける。
    /// 読めたものも [`parse`] と同じ決まりで整える（手で書き換えられていても上限を超えない）。
    pub fn decode(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::default();
        };
        if serde_json::from_str::<Version>(raw).is_ok_and(|stored| stored.v > VERSION) {
            return Self {
                newer: true,
                ..Self::default()
            };
        }
        match serde_json::from_str::<Stored>(raw) {
            Ok(stored) if stored.v == VERSION => {
                Self::saved(tidy(stored.items.iter().map(String::as_str)).items)
            }
            _ => Self::default(),
        }
    }

    /// 保存先へ書く値。既定の定型文なら `None`（保存を消す）。
    pub fn encode(&self) -> Option<String> {
        self.saved.then(|| {
            serde_json::to_string(&Stored {
                v: VERSION,
                items: self.items.clone(),
            })
            .unwrap_or_default()
        })
    }
}

/// 欄の文を定型文に分けた結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    /// 並べる定型文（前後の空白を除き、空の行と重なりを除いたもの。多くて [`MAX_ITEMS`] 件）。
    pub items: Vec<String>,
    /// 外した行。
    pub dropped: Dropped,
}

/// 外した行の数（空の行は数えない）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dropped {
    /// [`MAX_CHARS`] 文字より長い行。
    pub too_long: usize,
    /// 前の行と同じ行。
    pub duplicate: usize,
    /// [`MAX_ITEMS`] 件より後ろの行。
    pub over: usize,
}

impl Dropped {
    /// 外した行が無いか。
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// 外す行の知らせ。`done` なら保存したあと（外しました）、でなければ保存する前（外します）。
    /// 無ければ `None`。
    pub fn note(self, done: bool) -> Option<String> {
        let mut parts = Vec::new();
        if self.too_long > 0 {
            parts.push(format!("{MAX_CHARS}字より長い {} 行", self.too_long));
        }
        if self.duplicate > 0 {
            parts.push(format!("同じ文が重なった {} 行", self.duplicate));
        }
        if self.over > 0 {
            parts.push(format!("{MAX_ITEMS}件より後ろの {} 行", self.over));
        }
        let verb = if done {
            "外しました"
        } else {
            "外します"
        };
        (!parts.is_empty()).then(|| format!("{}は{verb}。", parts.join("と、")))
    }
}

/// 欄の文（1行に1つ）を定型文に分ける。前後の空白は除き、空の行は飛ばす。長すぎる行と、前の行と
/// 同じ行は外し、残りの前から [`MAX_ITEMS`] 件を取る。
pub fn parse(text: &str) -> Parsed {
    tidy(text.lines())
}

fn tidy<'a>(lines: impl Iterator<Item = &'a str>) -> Parsed {
    let mut parsed = Parsed::default();
    let mut seen = HashSet::new();
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.chars().count() > MAX_CHARS {
            parsed.dropped.too_long += 1;
        } else if !seen.insert(line) {
            parsed.dropped.duplicate += 1;
        } else if parsed.items.len() >= MAX_ITEMS {
            parsed.dropped.over += 1;
        } else {
            parsed.items.push(line.to_owned());
        }
    }
    parsed
}

/// 札の文字。長い定型文は札では頭だけを見せる（CSS でも切るが、読み上げ名が長くなりすぎないよう）。
pub fn label(item: &str) -> String {
    const SHOWN: usize = 20;
    if item.chars().count() <= SHOWN {
        item.to_owned()
    } else {
        let head: String = item.chars().take(SHOWN - 1).collect();
        format!("{head}…")
    }
}

/// 札の読み上げ名。札では頭だけを見せる長い定型文も、全文を読み上げる。
pub fn name(item: &str) -> String {
    format!("「{item}」を入れる")
}

/// 欄の文 `current` に定型文 `item` を入れる。`selection` は欄で選んでいる範囲（バイト。何も選んで
/// いなければカーソルの位置の空の範囲）で、分からなければ `None`（末尾に入れる）。
///
/// 範囲を選んでいれば、その文を定型文で置き換える（ふつうの入力と同じ）。カーソルは入れた文の直後。
///
/// 区切りは、焦点があったか（範囲が分かるか）によらず同じ決まりにする：入れる所の直前の文字が
/// 空白や改行でなければ、1つ区切りを足してから入れる。入れる所が文の終わり（後ろに何も無い）なら
/// 改行（続けて押すと1行に1つずつ並ぶ）、文の途中なら空白（行を割らない）。直前が無い（文の頭、
/// 空の欄）か、空白・改行なら足さない。後ろの文との間には足さない。
pub fn put(current: &str, selection: Option<Range<usize>>, item: &str) -> Inserted {
    let (start, end) = selection.map_or((current.len(), current.len()), |range| {
        (
            floor_boundary(current, range.start.min(range.end)),
            floor_boundary(current, range.start.max(range.end)),
        )
    });
    let (before, after) = (&current[..start], &current[end..]);
    let sep = match before.chars().last() {
        Some(last) if !last.is_whitespace() => {
            if after.is_empty() {
                "\n"
            } else {
                " "
            }
        }
        _ => "",
    };
    let mut text = String::with_capacity(before.len() + sep.len() + item.len() + after.len());
    text.push_str(before);
    text.push_str(sep);
    text.push_str(item);
    let caret = text.len();
    text.push_str(after);
    Inserted { text, caret }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` をカーソルの位置にして、文とカーソルを1つの文字列で見る。
    fn put_of(current: &str, selection: Option<Range<usize>>, item: &str) -> String {
        let done = put(current, selection, item);
        format!("{}|{}", &done.text[..done.caret], &done.text[done.caret..])
    }

    #[test]
    fn puts_a_reply_at_the_cursor() {
        // 空の欄には、そのまま。
        assert_eq!(put_of("", Some(0..0), "了解"), "了解|");
        assert_eq!(put_of("", None, "了解"), "了解|");
        // 書きかけの文の終わり（カーソルが末尾）は、改行してから。焦点が無く末尾に入れるときも同じ。
        assert_eq!(
            put_of("書きかけ", Some("書きかけ".len().."書きかけ".len()), "了解"),
            "書きかけ\n了解|"
        );
        assert_eq!(put_of("書きかけ", None, "了解"), "書きかけ\n了解|");
        // 文の途中は、空白を挟んで行を割らない。後ろとの間には足さない。
        assert_eq!(
            put_of("前後", Some("前".len().."前".len()), "続けて"),
            "前 続けて|後"
        );
        // 文の頭や、空白・改行の後ろには足さない。
        assert_eq!(put_of("後ろ", Some(0..0), "了解"), "了解|後ろ");
        assert_eq!(put_of("書きかけ\n", None, "了解"), "書きかけ\n了解|");
        assert_eq!(put_of("書きかけ ", None, "了解"), "書きかけ 了解|");
        assert_eq!(
            put_of("前 後", Some("前 ".len().."前 ".len()), "了解"),
            "前 了解|後"
        );
        // 文字の途中を指していたら、その文字の前。
        assert_eq!(put_of("😀", Some(2..2), "了解"), "了解|😀");
    }

    #[test]
    fn repeated_taps_line_up_one_per_line() {
        let first = put("", None, "了解");
        let second = put(&first.text, Some(first.caret..first.caret), "続けて");
        assert_eq!(second.text, "了解\n続けて");
        let third = put(&second.text, None, "了解");
        assert_eq!(third.text, "了解\n続けて\n了解");
        assert_eq!(third.caret, third.text.len());
    }

    #[test]
    fn replaces_the_selected_text() {
        // 選んだ文を置き換える。直前が文字なら区切りを足す（後ろが残れば空白、無ければ改行）。
        assert_eq!(
            put_of("あいう", Some("あ".len().."あい".len()), "了解"),
            "あ 了解|う"
        );
        assert_eq!(
            put_of("あいう", Some("あ".len().."あいう".len()), "了解"),
            "あ\n了解|"
        );
        assert_eq!(put_of("あいう", Some(0.."あいう".len()), "了解"), "了解|");
        // 後ろから選んだ範囲（start > end）でも同じ。
        assert_eq!(
            put_of("あいう", Some("あい".len().."あ".len()), "了解"),
            "あ 了解|う"
        );
    }

    #[test]
    fn uses_the_defaults_until_saved() {
        let none = QuickReplies::decode(None);
        assert!(!none.is_saved());
        assert_eq!(none.items(), DEFAULTS);
        assert_eq!(none.encode(), None);
        assert!(!none.is_newer());
        // 読めないもの、前の版のものも既定の定型文。
        assert_eq!(QuickReplies::decode(Some("not json")), none);
        assert_eq!(QuickReplies::decode(Some(r#"{"v":0,"items":["a"]}"#)), none);
    }

    #[test]
    fn marks_a_newer_version_as_read_only() {
        // 新しい版のものは読まずに既定の定型文を並べ、上書きしない印を付ける（形が変わっていても）。
        for raw in [
            r#"{"v":99,"items":["a"]}"#,
            r#"{"v":2,"replies":[{"text":"a"}]}"#,
        ] {
            let newer = QuickReplies::decode(Some(raw));
            assert!(newer.is_newer(), "{raw}");
            assert!(!newer.is_saved());
            assert_eq!(newer.items(), DEFAULTS);
        }
        assert!(!QuickReplies::decode(Some(r#"{"v":1,"items":["a"]}"#)).is_newer());
    }

    #[test]
    fn keeps_an_empty_list_apart_from_never_saved() {
        let empty = QuickReplies::saved(Vec::new());
        let raw = empty.encode().unwrap();
        let back = QuickReplies::decode(Some(&raw));
        assert!(back.is_saved());
        assert!(back.items().is_empty());
        assert_eq!(back, empty);
    }

    #[test]
    fn round_trips_saved_items() {
        let saved = QuickReplies::saved(vec!["了解".into(), "続けて".into()]);
        let back = QuickReplies::decode(saved.encode().as_deref());
        assert_eq!(back, saved);
        assert_eq!(back.text(), "了解\n続けて");
    }

    #[test]
    fn tidies_what_was_stored() {
        let long = "あ".repeat(MAX_CHARS + 1);
        let raw = format!(r#"{{"v":1,"items":[" a ","","a","{long}","b"]}}"#);
        let back = QuickReplies::decode(Some(&raw));
        assert_eq!(back.items(), ["a", "b"]);
    }

    #[test]
    fn parses_one_reply_per_line() {
        let parsed = parse("  了解 \n\n続けて\r\n違う、止まって聞いて\n");
        assert_eq!(parsed.items, ["了解", "続けて", "違う、止まって聞いて"]);
        assert!(parsed.dropped.is_empty());
        assert_eq!(parsed.dropped.note(false), None);
        assert_eq!(parse("").items, Vec::<String>::new());
        assert_eq!(parse("\n  \n").items, Vec::<String>::new());
    }

    #[test]
    fn drops_long_duplicate_and_extra_lines() {
        let exact = "あ".repeat(MAX_CHARS);
        let long = "い".repeat(MAX_CHARS + 1);
        let mut lines = vec![exact.clone(), long, "a".into(), " a".into()];
        lines.extend((0..MAX_ITEMS).map(|n| format!("x{n}")));
        let parsed = parse(&lines.join("\n"));
        assert_eq!(parsed.items.len(), MAX_ITEMS);
        assert_eq!(parsed.items[0], exact);
        assert_eq!(parsed.items[1], "a");
        assert_eq!(
            parsed.dropped,
            Dropped {
                too_long: 1,
                duplicate: 1,
                over: 2
            }
        );
        assert_eq!(
            parsed.dropped.note(false).unwrap(),
            "80字より長い 1 行と、同じ文が重なった 1 行と、10件より後ろの 2 行は外します。"
        );
        assert_eq!(
            Dropped {
                too_long: 0,
                duplicate: 2,
                over: 0
            }
            .note(true)
            .unwrap(),
            "同じ文が重なった 2 行は外しました。"
        );
    }

    #[test]
    fn counts_characters_not_bytes() {
        // 日本語は1文字3バイトでも、80文字までは残す。
        let exact = "漢".repeat(MAX_CHARS);
        assert_eq!(parse(&exact).items, [exact]);
        let emoji = "😀".repeat(MAX_CHARS);
        assert_eq!(parse(&emoji).items, [emoji]);
    }

    #[test]
    fn shortens_long_labels() {
        assert_eq!(label("了解"), "了解");
        assert_eq!(name("了解"), "「了解」を入れる");
        let long = "あ".repeat(30);
        let shown = label(&long);
        assert_eq!(shown.chars().count(), 20);
        assert!(shown.ends_with('…'));
        // 読み上げ名は全文から。
        assert_eq!(name(&long), format!("「{long}」を入れる"));
    }
}
