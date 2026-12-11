//! 入力欄の「挿入」メニュー（`view::insert_menu`）の、ブラウザなしで試せる決め事。
//!
//! iPhone のキーボードでは打ちにくい Markdown の記号（コードの囲みの ```、引用の >）を、押すだけで
//! 入れる。入れられるのはコードの囲みと引用だけ（太字や箇条書きは、エージェントへの指示では
//! ほとんど使わないので置かない）。定型文（#72）を足すときも、同じメニューに並べる（入れる操作の
//! 置き場所は1つにする）。
//!
//! 欄で文を選んでいれば、その文に付け、選んでいなければカーソルの所に入れる。位置はバイトで受け取り
//! （欄の UTF-16 の位置は [`crate::composer::byte_range`] で直す）、返す [`Inserted`] のカーソルも
//! バイトの位置。

use std::ops::Range;

use crate::composer::{Inserted, floor_boundary};

/// メニューに並べる、入れる記号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Markup {
    /// コードの囲み（```）。選んだ文を囲む（中に行の頭の ``` があれば、それより長い記号で囲む）。
    /// 選んでいなければ空の囲みを入れ、中の空いた行にカーソルを置く。
    CodeFence,
    /// 引用（行の頭の `> `）。選んだ文の行すべてに付ける。選んでいなければカーソルの行に付ける。
    /// 行がみなもう引用なら、付ける代わりに1段外す。
    Quote,
}

impl Markup {
    /// メニューに並べる順。
    pub const ALL: [Self; 2] = [Self::CodeFence, Self::Quote];

    /// ボタンの文字。
    pub fn label(self) -> &'static str {
        match self {
            Self::CodeFence => "コード",
            Self::Quote => "引用",
        }
    }

    /// ボタンの読み上げ名。
    pub fn name(self) -> &'static str {
        match self {
            Self::CodeFence => "コードの囲み（```）を入れる",
            Self::Quote => "引用の印（>）を付ける",
        }
    }

    /// ボタンの見出し（何が起きるか）。
    pub fn hint(self) -> &'static str {
        match self {
            Self::CodeFence => {
                "選んだ文を ``` で囲む。選んでいなければ、空の囲みを入れて中にカーソルを置く"
            }
            Self::Quote => {
                "選んだ行の頭に > を付ける（もう付いていれば1段外す）。選んでいなければ、カーソルの行に付ける"
            }
        }
    }
}

/// 欄の文 `current` に記号を入れる。`selection` は欄で選んでいる範囲（バイト。何も選んでいなければ
/// カーソルの位置の空の範囲）で、分からなければ `None`（末尾の新しい行に入れる）。範囲の端が
/// 文字の途中を指していたら、その文字の前にする。
pub fn mark(current: &str, selection: Option<Range<usize>>, markup: Markup) -> Inserted {
    let known = selection.is_some();
    let range = selection.map_or(current.len()..current.len(), |range| {
        let start = floor_boundary(current, range.start.min(range.end));
        let end = floor_boundary(current, range.start.max(range.end));
        start..end
    });
    match markup {
        Markup::CodeFence => fence(current, range),
        Markup::Quote if known => quote_lines(current, range),
        Markup::Quote => quote_at_end(current),
    }
}

/// コードの囲み。囲みの記号は行の頭に置くので、行の途中から選んでいたら、その前で行を分ける
/// （分けた所の前の行の終わりの空白と、後ろの行の頭の空白は捨てる）。
fn fence(current: &str, range: Range<usize>) -> Inserted {
    let (before, rest) = current.split_at(range.start);
    let (chosen, after) = rest.split_at(range.end - range.start);
    // 選んだ文の頭の改行は、囲みの前に出す（囲みの中が空いた行で始まらないように）。
    let mut before = before;
    let mut chosen = chosen;
    loop {
        let lead = if chosen.starts_with('\n') {
            1
        } else if chosen.starts_with("\r\n") {
            2
        } else {
            break;
        };
        before = &current[..before.len() + lead];
        chosen = &chosen[lead..];
    }
    // 行の終わりまで選んでいたら、その改行は囲みの後ろの改行にする（囲みの中に空いた行を残さない）。
    let chosen = chosen
        .strip_suffix('\n')
        .map_or(chosen, |c| c.strip_suffix('\r').unwrap_or(c));
    // 行の途中で分けるなら、分けた所の空白を捨てる。
    let before = if before.is_empty() || before.ends_with('\n') {
        before
    } else {
        before.trim_end_matches([' ', '\t'])
    };
    let mut text = String::with_capacity(current.len() + 10);
    text.push_str(before);
    if !before.is_empty() && !before.ends_with('\n') {
        text.push('\n');
    }
    if chosen.is_empty() {
        // 空の囲み。カーソルは中の空いた行。後ろに文が続くなら、その前で行を分ける。
        text.push_str("```\n");
        let caret = text.len();
        text.push_str("\n```");
        if !after.is_empty() && !starts_with_newline(after) {
            text.push('\n');
            text.push_str(after.trim_start_matches([' ', '\t']));
        } else {
            text.push_str(after);
        }
        return Inserted { text, caret };
    }
    // 選んだ文の中に、行の頭の ``` があっても囲みが閉じないよう、それより長い記号で囲む。
    let marks = "`".repeat(fence_length(chosen));
    text.push_str(&marks);
    text.push('\n');
    text.push_str(chosen);
    text.push('\n');
    text.push_str(&marks);
    text.push('\n');
    // カーソルは囲みの下の行の頭（続けて書ける）。
    let caret = text.len();
    let after = after
        .strip_prefix('\n')
        .or_else(|| after.strip_prefix("\r\n"))
        .unwrap_or_else(|| after.trim_start_matches([' ', '\t']));
    text.push_str(after);
    Inserted { text, caret }
}

/// 改行で始まるか（`\n` か `\r\n`）。
fn starts_with_newline(text: &str) -> bool {
    text.starts_with('\n') || text.starts_with("\r\n")
}

/// `chosen` を囲む記号（`）の数。中の行の頭（字下げの空白のあと）に続く ` の一番長い並びより
/// 1つ多くし、3つより少なくはしない。
fn fence_length(chosen: &str) -> usize {
    let longest = chosen
        .split('\n')
        .map(|line| {
            line.trim_start_matches([' ', '\t'])
                .chars()
                .take_while(|&ch| ch == '`')
                .count()
        })
        .max()
        .unwrap_or(0);
    (longest + 1).max(3)
}

/// 選んだ文の行（何も選んでいなければカーソルの行）の頭に `> ` を付ける。空の行には `>` だけを
/// 付けて、引用を1つにつなぐ。行がみな（空の行を除いて）もう `>` で始まっていたら、付ける代わりに
/// 1段外す（押し直すと戻る）。
///
/// 引用のすぐ後ろの行が空でなく `>` でもなければ、間に空の行をはさむ（Markdown では、引用の後ろに
/// 続く行も引用に入ってしまう）。
fn quote_lines(current: &str, range: Range<usize>) -> Inserted {
    let first = current[..range.start].rfind('\n').map_or(0, |n| n + 1);
    // 次の行の頭まで選んでいたら（行を丸ごと選んだとき）、その行は含めない。
    let last = if !range.is_empty() && current[..range.end].ends_with('\n') {
        range.end - 1
    } else {
        range.end
    };
    let last = last.max(range.start);
    let end = current[last..]
        .find('\n')
        .map_or(current.len(), |n| last + n);
    // 改行が \r\n なら、最後の行の \r は後ろに回す（カーソルを \r の前に置く）。
    let end = if end > first && current[..end].ends_with('\r') {
        end - 1
    } else {
        end
    };
    let lines = &current[first..end];
    let quoted = lines
        .split('\n')
        .filter(|line| !is_blank(line))
        .all(|line| line.starts_with('>'))
        && !lines.split('\n').all(is_blank);
    let mut text = String::with_capacity(current.len() + 16);
    text.push_str(&current[..first]);
    // カーソルの行だけのとき、カーソルの手前で増えた（減った）バイト数。
    let mut shift = 0_isize;
    for (index, line) in lines.split('\n').enumerate() {
        if index > 0 {
            text.push('\n');
        }
        if quoted {
            let mark = if line.starts_with("> ") {
                2
            } else if line.starts_with('>') {
                1
            } else {
                0
            };
            if index == 0 {
                shift = -(mark.min(range.start - first) as isize);
            }
            text.push_str(&line[mark..]);
        } else if is_blank(line) && !range.is_empty() {
            text.push('>');
            text.push_str(line);
        } else {
            if index == 0 {
                shift = 2;
            }
            text.push_str("> ");
            text.push_str(line);
        }
    }
    let caret = if range.is_empty() {
        // カーソルは同じ文字の所に残す（行の終わりの \r より後ろには置かない）。
        range.start.saturating_add_signed(shift).min(text.len())
    } else {
        // カーソルは引用にした最後の行の終わり。
        text.len()
    };
    let after = &current[end..];
    if !quoted && lazy_follows(after) {
        text.push_str(if after.starts_with("\r\n") {
            "\r\n"
        } else {
            "\n"
        });
    }
    text.push_str(after);
    Inserted { text, caret }
}

/// 空の行（空白だけの行も）か。
fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// 引用の後ろの文 `after`（引用の最後の行の改行から）の次の行が、引用に入ってしまう行か（空でなく、
/// `>` でも始まらない）。
fn lazy_follows(after: &str) -> bool {
    let Some(rest) = after
        .strip_prefix('\n')
        .or_else(|| after.strip_prefix("\r\n"))
    else {
        return false;
    };
    let next = rest.split('\n').next().unwrap_or_default();
    !is_blank(next) && !next.trim_start().starts_with('>')
}

/// カーソルの位置が分からないときの引用。末尾に新しい行を作って `> ` を置く。
fn quote_at_end(current: &str) -> Inserted {
    let mut text = current.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("> ");
    let caret = text.len();
    Inserted { text, caret }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` をカーソルの位置にして、文とカーソルを1つの文字列で見る。
    fn shown(done: &Inserted) -> String {
        format!("{}|{}", &done.text[..done.caret], &done.text[done.caret..])
    }

    fn fence_of(current: &str, range: Option<Range<usize>>) -> String {
        shown(&mark(current, range, Markup::CodeFence))
    }

    fn quote_of(current: &str, range: Option<Range<usize>>) -> String {
        shown(&mark(current, range, Markup::Quote))
    }

    #[test]
    fn inserts_an_empty_fence_with_the_cursor_inside() {
        assert_eq!(fence_of("", Some(0..0)), "```\n|\n```");
        // 行の終わりにカーソルがあれば、次の行から囲む。
        let text = "これを見て：";
        assert_eq!(
            fence_of(text, Some(text.len()..text.len())),
            "これを見て：\n```\n|\n```"
        );
        // 行の頭なら、その行の前に入れる。
        assert_eq!(
            fence_of("上\n下", Some("上\n".len().."上\n".len())),
            "上\n```\n|\n```\n下"
        );
        // 行の途中なら、そこで行を分ける。
        assert_eq!(
            fence_of("前後", Some("前".len().."前".len())),
            "前\n```\n|\n```\n後"
        );
    }

    #[test]
    fn inserts_a_fence_at_the_end_when_the_cursor_is_unknown() {
        assert_eq!(fence_of("書きかけ", None), "書きかけ\n```\n|\n```");
        assert_eq!(fence_of("書きかけ\n", None), "書きかけ\n```\n|\n```");
        assert_eq!(fence_of("", None), "```\n|\n```");
    }

    #[test]
    fn wraps_the_selection_in_a_fence() {
        let text = "直して：\nlet a = 1;\nlet b = 2;\n続き";
        let start = "直して：\n".len();
        let end = "直して：\nlet a = 1;\nlet b = 2;".len();
        assert_eq!(
            fence_of(text, Some(start..end)),
            "直して：\n```\nlet a = 1;\nlet b = 2;\n```\n|続き"
        );
        // 行の終わりの改行まで選んでいても、囲みの中に空いた行を残さない。
        assert_eq!(
            fence_of(text, Some(start..end + 1)),
            "直して：\n```\nlet a = 1;\nlet b = 2;\n```\n|続き"
        );
        // 全部を選んだときは、囲みの下に書く行を作る。
        assert_eq!(fence_of("x", Some(0..1)), "```\nx\n```\n|");
        // 行の途中から選んでいたら、その前で行を分ける。
        assert_eq!(
            fence_of(
                "実行して cargo test を",
                Some("実行して ".len().."実行して cargo test".len())
            ),
            "実行して\n```\ncargo test\n```\n|を"
        );
    }

    #[test]
    fn moves_leading_line_breaks_of_the_selection_before_the_fence() {
        // 前の行の改行から選んでいても、囲みの中を空いた行で始めない。
        assert_eq!(
            fence_of("上\nx\n下", Some("上".len().."上\nx".len())),
            "上\n```\nx\n```\n|下"
        );
        assert_eq!(
            fence_of("上\r\nx", Some("上".len().."上\r\nx".len())),
            "上\r\n```\nx\n```\n|"
        );
        // 改行だけを選んでいたら、空の囲みにする。
        assert_eq!(
            fence_of("上\n下", Some("上".len().."上\n".len())),
            "上\n```\n|\n```\n下"
        );
    }

    #[test]
    fn trims_spaces_where_the_line_is_split() {
        assert_eq!(
            fence_of("前 後", Some("前 ".len().."前 ".len())),
            "前\n```\n|\n```\n後"
        );
        assert_eq!(
            fence_of("前  後", Some("前 ".len().."前 ".len())),
            "前\n```\n|\n```\n後"
        );
    }

    #[test]
    fn uses_a_longer_fence_around_a_fence() {
        let text = "```rust\nx\n```";
        assert_eq!(
            fence_of(text, Some(0..text.len())),
            "````\n```rust\nx\n```\n````\n|"
        );
        // 字下げした囲みや、もっと長い囲みでも、それより長くする。
        assert_eq!(
            fence_of("  `````\ny", Some(0.."  `````\ny".len())),
            "``````\n  `````\ny\n``````\n|"
        );
        // 行の途中の ``` は囲みを閉じないので、3つのまま。
        assert_eq!(
            fence_of("a ``` b", Some(0.."a ``` b".len())),
            "```\na ``` b\n```\n|"
        );
    }

    #[test]
    fn keeps_crlf_line_ends_out_of_the_fence() {
        assert_eq!(fence_of("a\r\nb", Some(0..3)), "```\na\n```\n|b");
    }

    #[test]
    fn quotes_the_line_under_the_cursor() {
        // カーソルは同じ文字の所に残る。
        assert_eq!(
            quote_of("1行目\n2行目", Some("1行目\n2".len().."1行目\n2".len())),
            "1行目\n> 2|行目"
        );
        assert_eq!(quote_of("", Some(0..0)), "> |");
        // 空の行の頭でも付ける。
        assert_eq!(
            quote_of("上\n", Some("上\n".len().."上\n".len())),
            "上\n> |"
        );
    }

    #[test]
    fn quotes_every_selected_line() {
        let text = "前\nあ\n\nい\n後";
        // 「あ」の頭から「い」の終わりまで。
        let start = "前\n".len();
        let end = "前\nあ\n\nい".len();
        // 後ろの行が引用に入らないよう、間に空の行をはさむ（カーソルは引用の終わりのまま）。
        assert_eq!(quote_of(text, Some(start..end)), "前\n> あ\n>\n> い|\n\n後");
        // 次の行の頭まで選んでいたら（行を丸ごと選んだ）、その行は含めない。
        let end = "前\nあ\n".len();
        assert_eq!(quote_of(text, Some(start..end)), "前\n> あ|\n\nい\n後");
    }

    #[test]
    fn keeps_the_next_line_out_of_the_quote() {
        // カーソルの行でも、後ろの行との間に空の行をはさむ。
        assert_eq!(quote_of("上\n下", Some(3..3)), "> 上|\n\n下");
        assert_eq!(quote_of("上\r\n下", Some(3..3)), "> 上|\r\n\r\n下");
        // \r と \n の間にカーソルがあっても、行の終わりに置く。
        assert_eq!(quote_of("上\r\n下", Some(4..4)), "> 上|\r\n\r\n下");
        // 後ろが空の行か、引用の行なら、はさまない。
        assert_eq!(quote_of("上\n\n下", Some(3..3)), "> 上|\n\n下");
        assert_eq!(quote_of("上\n> 下", Some(3..3)), "> 上|\n> 下");
    }

    #[test]
    fn removes_one_level_when_every_line_is_quoted() {
        // 選んだ行がみな引用なら、1段外す（押し直すと戻る）。
        let text = "> あ\n>\n> > い\n後";
        let end = "> あ\n>\n> > い".len();
        assert_eq!(quote_of(text, Some(0..end)), "あ\n\n> い|\n後");
        let again = mark("あ\n\n> い\n後", Some(0.."あ\n\n> い".len()), Markup::Quote);
        assert_eq!(shown(&again), "> あ\n>\n> > い|\n\n後");
        // 空の行は数えない。
        assert_eq!(quote_of(">a\n\n> b", Some(0..8)), "a\n\nb|");
        // カーソルの行も。カーソルは同じ文字の所に残す。
        assert_eq!(
            quote_of("> 引用", Some("> 引".len().."> 引".len())),
            "引|用"
        );
        // 印の中にカーソルがあれば、行の頭。
        assert_eq!(quote_of("> 引用", Some(1..1)), "|引用");
        // 1行でも引用でなければ、全部に付ける。
        assert_eq!(quote_of("> a\nb", Some(0..5)), "> > a\n> b|");
    }

    #[test]
    fn quotes_crlf_lines_without_breaking_them() {
        assert_eq!(quote_of("a\r\n\r\nb", Some(0..6)), "> a\r\n>\r\n> b|");
    }

    #[test]
    fn starts_a_quote_on_a_new_line_when_the_cursor_is_unknown() {
        assert_eq!(quote_of("", None), "> |");
        assert_eq!(quote_of("書きかけ", None), "書きかけ\n> |");
        assert_eq!(quote_of("書きかけ\n", None), "書きかけ\n> |");
    }

    #[test]
    fn handles_emoji_and_positions_inside_characters() {
        let text = "😀a😀";
        // 「😀」の途中（バイト 2）は、その文字の前に直る。
        assert_eq!(fence_of(text, Some(2..5)), "```\n😀a\n```\n|😀");
        assert_eq!(quote_of(text, Some(2..2)), "> |😀a😀");
        // 範囲の前後が入れ替わっていても、前から後ろ。
        assert_eq!(
            fence_of(text, Some(Range { start: 5, end: 0 })),
            "```\n😀a\n```\n|😀"
        );
    }
}
