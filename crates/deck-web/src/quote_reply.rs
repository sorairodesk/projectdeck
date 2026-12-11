//! 発言を引用して返す（「引用して返す」）ときの、入力欄へ入れる文の決め事。
//!
//! 引用は表示の部品や保存するデータには持たせず、Markdown の引用（`> `）として入力欄の文に入れる。
//! 相手はエージェントなので、ふつうの文として送れば文脈として伝わる。長い出力を丸ごと入れると
//! 読みにくいので、先頭の数行だけを入れ、誰がいつ書いた発言から引いたかの印（[`source`]）を最後に
//! 添える。発言の番号は画面に出ておらず、dot の会話には複数のセッションの発言が並ぶので、番号では
//! 人にもエージェントにも、どの発言か分からない。
//! 入力欄のどこへ入れるかは [`crate::composer::insert`] が決める。

use unicode_segmentation::UnicodeSegmentation as _;

/// 引用に入れる行の数の上限（空行とコードの囲みの行は数えない）。
pub const QUOTE_LINES: usize = 4;

/// 引用に入れる文字の数の上限（行をまたいだ合計）。
pub const QUOTE_CHARS: usize = 200;

/// 途中で切ったときに、最後の行の末尾に付ける印。
const CUT_MARK: char = '…';

/// 引用の最後に添える、どの発言から引いたかの印。`at` は発言の時刻（画面の発言の見出しと同じ書き方）、
/// `speaker` は発言者（「Claude」「私」など）。
///
/// 例：`（12/11 10:32 の Claude の発言より）`、`（12/11 10:32 の私の発言より）`。英字の名前の前後だけ
/// 空ける。
pub fn source(speaker: &str, at: &str) -> String {
    let latin = |ch: Option<char>| ch.is_some_and(|ch| ch.is_ascii_alphanumeric());
    let before = if latin(speaker.chars().next()) {
        " "
    } else {
        ""
    };
    let after = if latin(speaker.chars().last()) {
        " "
    } else {
        ""
    };
    format!("（{at} の{before}{speaker}{after}の発言より）")
}

/// 引用に入れる行。
#[derive(Debug)]
enum Line<'a> {
    /// 文の行（コードの囲みの中の行も含む）。
    Text(&'a str),
    /// コードの囲みの行（` ```rust ` など）。
    Fence(&'a str),
}

/// 発言の本文から、入力欄へ入れる引用を作る。引く行（コードの囲みの行と空行のほか）がなければ `None`。
/// `source` は最後に添える印（[`source`]）。
///
/// 空行は飛ばし、先頭から [`QUOTE_LINES`] 行・[`QUOTE_CHARS`] 文字までを `> ` で始まる行にする。
/// そこで切ったら最後の行に「…」を付ける。コードの囲み（` ``` ` と `~~~`）の行は数えずにそのまま
/// 引用に入れ（中のコードが Markdown として読まれないように）、囲みの途中で切ったら閉じる行を足す。
/// 最後に `> （…の発言より）` の行を足す。末尾に改行は付けない（前後の文との間は、入れる側が
/// 空けて分ける）。
pub fn quote_reply(body: &str, source: &str) -> Option<String> {
    let mut lines = body
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .peekable();
    let mut picked: Vec<Line<'_>> = Vec::new();
    // 開いているコードの囲み（囲みの字と、その数）。
    let mut open: Option<(char, usize)> = None;
    let mut budget = QUOTE_CHARS;
    let mut counted = 0;
    let mut cut = false;
    while let Some(line) = lines.next() {
        match (open, fence(line)) {
            (Some(opened), Some(closing)) if closes(opened, closing, line) => {
                open = None;
                picked.push(Line::Fence(line));
                continue;
            }
            (None, Some(opening)) => {
                open = Some(opening);
                picked.push(Line::Fence(line));
                continue;
            }
            _ => {}
        }
        let count = line.chars().count();
        if count > budget {
            picked.push(Line::Text(head_chars(line, budget).trim_end()));
            cut = true;
            break;
        }
        picked.push(Line::Text(line));
        counted += 1;
        budget -= count;
        if counted == QUOTE_LINES || budget == 0 {
            // 残りが閉じる囲みの行だけなら、切ったことにしない（閉じる行は下で足す）。
            cut = match open {
                Some(opened) => {
                    lines.next_if(|next| fence(next).is_some_and(|f| closes(opened, f, next)));
                    lines.peek().is_some()
                }
                None => lines.peek().is_some(),
            };
            break;
        }
    }
    // 切った所で行が空になったら（上限の直前で次の行に入った）、その行は入れない。
    if matches!(picked.last(), Some(Line::Text(""))) {
        picked.pop();
    }
    // 中身の無いまま終わる囲みの開きは入れない。
    if open.is_some() && matches!(picked.last(), Some(Line::Fence(_))) {
        picked.pop();
        open = None;
    }
    let last_text = picked
        .iter()
        .rposition(|line| matches!(line, Line::Text(_)))?;
    let mut quote = String::new();
    for (index, line) in picked.iter().enumerate() {
        let (Line::Text(line) | Line::Fence(line)) = line;
        quote.push_str("> ");
        quote.push_str(line);
        if cut && index == last_text {
            quote.push(CUT_MARK);
        }
        quote.push('\n');
    }
    // 囲みの途中で切ったら閉じる（開いたときと同じ字を、同じ数だけ）。
    if let Some((mark, count)) = open {
        quote.push_str("> ");
        quote.extend(std::iter::repeat_n(mark, count));
        quote.push('\n');
    }
    quote.push_str("> ");
    quote.push_str(source);
    Some(quote)
}

/// コードの囲みの行（` ``` ` か `~~~` が3つ以上続いて始まる）なら、その字と数。
fn fence(line: &str) -> Option<(char, usize)> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|ch| matches!(ch, '`' | '~'))?;
    let count = line.chars().take_while(|ch| *ch == mark).count();
    (count >= 3).then_some((mark, count))
}

/// `line`（囲みの行 `closing`）が、開いている囲み `opened` を閉じるか。同じ字で、開いたときより
/// 少なくなく、後ろに何も書いていない行だけが閉じる。
fn closes(opened: (char, usize), closing: (char, usize), line: &str) -> bool {
    let rest = line.trim_start().trim_start_matches(closing.0);
    opened.0 == closing.0 && closing.1 >= opened.1 && rest.trim().is_empty()
}

/// 先頭から、`count` 文字を超えない所まで。書記素（絵文字の組み合わせ、濁点を合わせた字、異体字の
/// 選択子の付いた字など、見た目の1文字）の途中では切らない。
fn head_chars(line: &str, count: usize) -> &str {
    let mut taken = 0;
    for (index, grapheme) in line.grapheme_indices(true) {
        taken += grapheme.chars().count();
        if taken > count {
            return &line[..index];
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: &str = "（12/11 10:32 の Claude の発言より）";

    fn quote(body: &str) -> Option<String> {
        quote_reply(body, FROM)
    }

    #[test]
    fn names_who_wrote_it_and_when() {
        assert_eq!(source("Claude", "12/11 10:32"), FROM);
        assert_eq!(
            source("私", "12/11 10:32"),
            "（12/11 10:32 の私の発言より）"
        );
        assert_eq!(
            source("bot 2", "1/2 9:05"),
            "（1/2 9:05 の bot 2 の発言より）"
        );
    }

    #[test]
    fn quotes_a_short_message_whole_with_its_source() {
        assert_eq!(
            quote("ビルドが通りました。").as_deref(),
            Some("> ビルドが通りました。\n> （12/11 10:32 の Claude の発言より）")
        );
    }

    #[test]
    fn quotes_only_the_first_lines() {
        let body = "1行目\n2行目\n3行目\n4行目\n5行目";
        assert_eq!(
            quote(body),
            Some(format!("> 1行目\n> 2行目\n> 3行目\n> 4行目…\n> {FROM}"))
        );
        // ちょうど上限の行数なら、切っていないので印を付けない。
        let body = "1行目\n2行目\n3行目\n4行目";
        assert_eq!(
            quote(body),
            Some(format!("> 1行目\n> 2行目\n> 3行目\n> 4行目\n> {FROM}"))
        );
    }

    #[test]
    fn cuts_a_long_line_on_a_character_boundary() {
        let body = "あ".repeat(QUOTE_CHARS + 50);
        let quoted = quote(&body).unwrap();
        let first = quoted.lines().next().unwrap();
        assert_eq!(first, format!("> {}…", "あ".repeat(QUOTE_CHARS)));
        // 絵文字のような4バイトの文字でも、途中で切らない。
        let body = "😀".repeat(QUOTE_CHARS + 1);
        let quoted = quote(&body).unwrap();
        assert!(quoted.starts_with(&format!("> {}…\n", "😀".repeat(QUOTE_CHARS))));
    }

    #[test]
    fn does_not_cut_inside_a_grapheme() {
        // 上限の所に、つないだ絵文字（家族：4人を ZWJ でつなぐ、7文字）がかかるときは、その前で切る。
        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let body = format!("{}{family}あと", "あ".repeat(QUOTE_CHARS - 3));
        let first = quote(&body).unwrap().lines().next().unwrap().to_owned();
        assert_eq!(first, format!("> {}…", "あ".repeat(QUOTE_CHARS - 3)));
        // 異体字の選択子の付いた字（❤️）と、濁点を合わせた字（か + ゛）も分けない。
        for joined in ["❤\u{fe0f}", "か\u{3099}"] {
            let body = format!("{}{joined}あと", "あ".repeat(QUOTE_CHARS - 1));
            let first = quote(&body).unwrap().lines().next().unwrap().to_owned();
            assert_eq!(first, format!("> {}…", "あ".repeat(QUOTE_CHARS - 1)));
        }
        // 収まるなら、そのまま入れる。
        let body = format!("{}{family}あと", "あ".repeat(QUOTE_CHARS - 7));
        let first = quote(&body).unwrap().lines().next().unwrap().to_owned();
        assert_eq!(
            first,
            format!("> {}{family}…", "あ".repeat(QUOTE_CHARS - 7))
        );
    }

    #[test]
    fn counts_characters_across_lines() {
        let line = "い".repeat(150);
        let body = format!("{line}\n{line}\n{line}");
        let quoted = quote(&body).unwrap();
        let lines: Vec<&str> = quoted.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], format!("> {line}"));
        assert_eq!(lines[1], format!("> {}…", "い".repeat(QUOTE_CHARS - 150)));
        assert_eq!(lines[2], format!("> {FROM}"));
    }

    #[test]
    fn stops_at_the_limit_without_an_empty_line() {
        // 上限ちょうどで1行目が終わり、次の行が残るとき。
        let body = format!("{}\n次の行", "う".repeat(QUOTE_CHARS));
        assert_eq!(
            quote(&body),
            Some(format!("> {}…\n> {FROM}", "う".repeat(QUOTE_CHARS)))
        );
    }

    #[test]
    fn keeps_code_fences_inside_the_quote() {
        let body = "\n\n説明です。\n\n```rust\nfn main() {}\n```\n  \n終わり。\n";
        assert_eq!(
            quote(body),
            Some(format!(
                "> 説明です。\n> ```rust\n> fn main() {{}}\n> ```\n> 終わり。\n> {FROM}"
            ))
        );
    }

    #[test]
    fn closes_a_fence_cut_in_the_middle() {
        let body = "見てください。\n````sh\nls\n```\ncd /\npwd\n````\n終わり。";
        // 4行目（cd /）で切れる。中の ``` は閉じる行ではない（開いたのは4つ）。
        assert_eq!(
            quote(body),
            Some(format!(
                "> 見てください。\n> ````sh\n> ls\n> ```\n> cd /…\n> ````\n> {FROM}"
            ))
        );
        // 切った所の次が閉じる行だけなら、閉じて、切ったことにしない。
        let body = "~~~\n1\n2\n3\n4\n~~~";
        assert_eq!(
            quote(body),
            Some(format!("> ~~~\n> 1\n> 2\n> 3\n> 4\n> ~~~\n> {FROM}"))
        );
        // 長い行で切っても閉じる。
        let body = format!("```\n{}", "x".repeat(QUOTE_CHARS + 1));
        assert_eq!(
            quote(&body),
            Some(format!(
                "> ```\n> {}…\n> ```\n> {FROM}",
                "x".repeat(QUOTE_CHARS)
            ))
        );
    }

    #[test]
    fn drops_a_fence_that_opens_right_at_the_limit() {
        let body = "1\n2\n3\n4\n```\ncode\n```";
        assert_eq!(quote(body), Some(format!("> 1\n> 2\n> 3\n> 4…\n> {FROM}")));
    }

    #[test]
    fn quotes_nothing_from_an_empty_message() {
        assert_eq!(quote(""), None);
        assert_eq!(quote(" \n\n "), None);
        assert_eq!(quote("```\n```"), None);
        assert_eq!(quote("```rust\n\n```\n"), None);
    }

    #[test]
    fn keeps_existing_quotes_nested_and_drops_trailing_spaces() {
        assert_eq!(
            quote("> 前の引用  \r\n返事"),
            Some(format!("> > 前の引用\n> 返事\n> {FROM}"))
        );
    }
}
