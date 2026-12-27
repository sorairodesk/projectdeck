//! ページから取った文の整え方と、要素の境目で割れた秘密の伏せ方。
//!
//! 色分けや `<b>`・`<br>`・表の行で割れた秘密は、割れたままだと形で見つけられない。境目を外した文でも読み、
//! 見つけた範囲を、割れた1つずつの文に戻して伏せる。

use std::ops::Range;

use crate::redact::{
    PRIVATE_KEY, ends_like_mail_name, mail_host_at_start, mask_text, number_at_start, personal,
    redacted, shape_ranges, starts_like_token, terminal_middle, terminal_short, token_at_start,
};

/// 終わりの行のない秘密鍵を、終わりを決めて読み直す回数。これより多ければ、残りは全部伏せる。
const OPEN_KEYS_MAX: usize = 20;

/// 前の文との境目。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Edge {
    /// つながって見える（`<b>` など）。
    Joined,
    /// 改行と、知らない役割の端。秘密なら、つながっているのと同じに読む。
    Line,
    /// ボタンやリンクの端。秘密なら、またいで読む。もう形になった秘密は、続きに見えるときだけ。
    Control,
    /// 空白か、段落などの区切り。秘密鍵だけ、またいで読む。
    Apart,
}

/// 伏せた文。
#[derive(Debug, PartialEq, Eq)]
pub struct Hidden {
    pub text: String,
    /// 伏せた秘密の、この文にあった分（部品の名前から消すのに使う。外に出さない）。
    pub secrets: Vec<String>,
}

/// 端末の逃がし・制御文字・幅のない文字を外し、空白の並びを1つにする。
/// 逃がしを挟んで並んだ数の間は、改行しない空白（U+00A0）にする。メールアドレスの `@` の隣は、間を置かずに詰める。
pub fn tidy(text: &str) -> String {
    let unseen = |c: &char| matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    let text: String = text.chars().filter(|c| !unseen(c)).collect();
    let mut out = String::with_capacity(text.len());
    let mut gap: Option<Gap> = None;
    let mut rest = &*text;
    while let Some(c) = rest.chars().next() {
        if c.is_control() || c.is_whitespace() {
            let (_, after) = rest.split_at(c.len_utf8());
            let (code, after) = after.split_at(control_len(rest) - c.len_utf8());
            let gap = gap.get_or_insert_default();
            if code.is_empty() {
                (gap.space, gap.last) = (true, None);
            } else {
                (gap.code, gap.last) = (true, Some(code));
            }
            rest = after;
            continue;
        }
        if let Some(gap) = gap.take() {
            gap.fill(&mut out, rest);
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// 前の文字との間にあったもの。
#[derive(Default)]
struct Gap<'a> {
    /// 空白か、逃がしでない制御文字があった。
    space: bool,
    /// 端末の逃がしがあった。
    code: bool,
    /// すぐ前の逃がし（頭の制御文字は外す）。間に空白があれば `None`。
    last: Option<&'a str>,
}

impl Gap<'_> {
    /// `out` と、続く文 `rest` の間を埋める。ふつうは空白1つ。
    fn fill(self, out: &mut String, rest: &str) {
        let ascii_digit = |c: char| c.is_ascii_digit();
        let host = self.last.is_some() && mail_host_at_start(rest);
        let joined = self.code && !self.space;
        if joined
            && (host && ends_like_mail_name(out)
                || out.ends_with('@') && rest.starts_with(|c: char| c.is_ascii_alphanumeric()))
        {
            // 色を分けたメールアドレス。間を置くと、名前かホストだけが残る（#1637）。
            return;
        }
        if !out.is_empty() {
            // 逃がしを挟んだ2つの数は、ふつうの空白でつなぐと1つの長い数に見えて、番号が伏せられない。ほかも詰めない
            // （前の語に続く鍵や番号が、語の途中に見える）。
            let numbers = out.ends_with(ascii_digit) && rest.starts_with(ascii_digit);
            out.push(if self.code && numbers { '\u{a0}' } else { ' ' });
        }
        if host {
            // 前に名前がない `@ホスト`。逃がしの終わりに見えた文字が、1文字の名前かもしれないので残す。
            out.push_str(self.last.unwrap_or_default());
        }
    }
}

/// `text` の頭の制御文字の長さ。端末の逃がし（`ESC[1;32m`・`ESC(B`・`ESC7` など）なら、その終わりまで。ESC だけを外すと、
/// 残った `[m` の直後の鍵が語の途中に見えて伏せられない（#1637）。終わりの文字が鍵の頭か番号の途中なら、それは残す
/// （外すと残りが鍵や番号に見えない）。
fn control_len(text: &str) -> usize {
    let control = text.chars().next().map_or(0, char::len_utf8);
    let bytes = text.as_bytes();
    let byte = |at: usize| bytes.get(at).copied().unwrap_or(0);
    // `at` の文字で終わる逃がしの終わり。
    let to = |at: usize| at + usize::from(!starts_like_token(&text[at..]));
    // `at` の数字に数字が続けば、`(03)…` や `(1234 …)` の番号の途中とみなす。ただし、続くほうだけが番号に読めれば、別の
    // もの。
    let in_number = |at: usize| {
        byte(at).is_ascii_digit()
            && byte(at + 1).is_ascii_digit()
            && (number_at_start(&text[at..]) || !number_at_start(&text[at + 1..]))
    };
    let params = match text.chars().next() {
        Some('\u{9b}') => control,
        Some('\u{1b}') if byte(1) == b'[' => 2,
        Some('\u{1b}') => {
            return match byte(1) {
                b'(' | b')' if byte(2).is_ascii_alphabetic() => to(2),
                b'(' | b')' if byte(2).is_ascii_digit() && !in_number(2) => 3,
                b'=' | b'>' => 2,
                b if terminal_short(b) && !in_number(1) => 2,
                _ => control,
            };
        }
        _ => return control,
    };
    let mut at = params;
    while matches!(byte(at), b'0'..=b'?') {
        at += 1;
    }
    at += usize::from(terminal_middle(byte(at)));
    if byte(at).is_ascii_alphabetic() || byte(at) == b'~' {
        to(at)
    } else {
        control
    }
}

/// 伏せたあとの文を、見せる長さに切る。
pub fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// 伏せる前の文を、読む長さに切る。端で切れた語は、秘密の頭かもしれないので捨てる。
pub fn clip(text: &str, max: usize) -> String {
    let Some((at, _)) = text.char_indices().nth(max) else {
        return text.to_owned();
    };
    let kept = text[..at].trim_end_matches(|c: char| c.is_ascii() && !c.is_ascii_whitespace());
    format!("{kept}…")
}

/// 空白で分かれた語や、コンソールの値を、つなげても読んで伏せ、空白でつなぐ。
pub fn hide_words<'a>(words: impl Iterator<Item = &'a str>) -> String {
    let pieces: Vec<(Edge, &str)> = words
        .filter(|word| !word.is_empty())
        .map(|word| (Edge::Control, word))
        .collect();
    let hidden = hide(&pieces);
    let words: Vec<&str> = pieces
        .iter()
        .zip(&hidden)
        .map(|((_, word), hidden)| hidden.as_ref().map_or(*word, |hidden| &hidden.text))
        .filter(|word| !word.is_empty())
        .collect();
    redacted(&words.join(" "))
}

/// 画面の順に並べた文 `pieces`（空のものはない）を伏せる。変わらないものは `None`。割れた秘密は、頭のある
/// 文にだけ伏字を置き、続きは取り除く。
pub fn hide(pieces: &[(Edge, &str)]) -> Vec<Option<Hidden>> {
    // 境目に印を置いた文と、外した文。区切りは、どちらでも改行にする。
    let (mut marked, mut plain) = (String::new(), String::new());
    let mut starts = Vec::with_capacity(pieces.len());
    for (at, (edge, text)) in pieces.iter().enumerate() {
        if at > 0 {
            if *edge == Edge::Apart {
                marked.push('\n');
                plain.push('\n');
            } else {
                marked.push('\0');
            }
        }
        starts.push((plain.len(), marked.len()));
        marked.push_str(text);
        plain.push_str(text);
    }
    let read = Read {
        pieces,
        plain: &plain,
        starts: &starts,
    };
    let mut found = read.whole(&marked);
    found.extend(read.split(&found));
    found.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    let mut merged: Vec<Shape> = Vec::new();
    for (range, kind) in found {
        match merged.last_mut() {
            Some((last, _)) if range.start < last.end => last.end = last.end.max(range.end),
            _ => merged.push((range, kind)),
        }
    }
    read.apply(&merged)
}

/// 範囲（境目を外した文の中）と種類。
type Shape = (Range<usize>, &'static str);

struct Read<'a> {
    pieces: &'a [(Edge, &'a str)],
    plain: &'a str,
    /// 文ごとの頭の位置（境目を外した文・印を置いた文）。
    starts: &'a [(usize, usize)],
}

impl Read<'_> {
    /// `at` の文字がある文。
    fn piece(&self, at: usize) -> usize {
        self.starts.partition_point(|(start, _)| *start <= at) - 1
    }

    /// 割れていないもの。文の頭は語の頭とみなす。
    fn whole(&self, marked: &str) -> Vec<Shape> {
        let place = |at: usize| {
            let piece = self.starts.partition_point(|(_, start)| *start <= at) - 1;
            let (plain, start) = self.starts[piece];
            (piece, plain + at - start)
        };
        shapes(marked)
            .into_iter()
            .filter_map(|(range, kind)| {
                let ((first, from), (last, to)) = (place(range.start), place(range.end - 1));
                // 縦に並んだ別々の数を、1つの番号と読まない。
                (first == last || !personal(kind)).then_some((from..to + 1, kind))
            })
            .collect()
    }

    /// 境目で割れたもの。`whole` は割れていないもの。
    fn split(&self, whole: &[Shape]) -> Vec<Shape> {
        let mut found = Vec::new();
        for (range, kind) in shapes(self.plain) {
            let (first, last) = (self.piece(range.start), self.piece(range.end - 1));
            if kind == PRIVATE_KEY {
                found.push((range, kind));
            } else if first == last {
                // 割れていない。
            } else if personal(kind) {
                let joined = self.pieces[first + 1..=last]
                    .iter()
                    .all(|(edge, _)| *edge == Edge::Joined);
                let known = whole
                    .iter()
                    .any(|(other, _)| other.start < range.end && range.start < other.end);
                // 1〜2桁ずつ並んだ数は、時刻や日付のことが多い。
                let runs = (first..=last).flat_map(|at| {
                    let (start, text) = (self.starts[at].0, self.pieces[at].1);
                    let from = range.start.max(start) - start;
                    text[from..text.len().min(range.end - start)]
                        .split(|c: char| !c.is_ascii_digit())
                });
                let bits =
                    !self.plain[range.clone()].contains('@') && runs.map(str::len).all(|n| n <= 2);
                if joined && !known && !bits {
                    found.push((range, kind));
                }
            } else {
                found.extend(self.token(range.start));
            }
        }
        // 前の語にくっついていて、文の頭から始まり、途中で割れているもの。
        let mut done = 0;
        for (at, (edge, _)) in self.pieces.iter().enumerate().skip(1) {
            let start = self.starts[at].0;
            if *edge != Edge::Apart
                && start >= done
                && self.plain[..start].ends_with(|c: char| c.is_ascii_alphanumeric())
                && let Some((range, kind)) = self.token(start)
            {
                done = range.end;
                found.push((range, kind));
            }
        }
        found
    }

    /// `start` から始まるトークン。もう形になったあとのボタンやリンクは、続きに見えるときだけ含める（鍵の隣の
    /// 「Copy」まで伏せない）。
    fn token(&self, start: usize) -> Option<Shape> {
        let (len, enough, kind) = token_at_start(&self.plain[start..])?;
        let end = start + len;
        for at in self.piece(start) + 1..=self.piece(end - 1) {
            let (edge, text) = self.pieces[at];
            let from = self.starts[at].0;
            let more = &self.plain[from..end.min(from + text.len())];
            let key = more.len() >= 8 && more.contains(|c: char| c.is_ascii_digit());
            if edge == Edge::Control && from >= start + enough && !key {
                return Some((start..from, kind));
            }
        }
        Some((start..end, kind))
    }

    /// 範囲を、1つずつの文に戻して伏せる。
    fn apply(&self, shapes: &[Shape]) -> Vec<Option<Hidden>> {
        let mut out: Vec<Option<Hidden>> = self.pieces.iter().map(|_| None).collect();
        // 文ごとの、もう写した所。
        let mut copied = vec![0; self.pieces.len()];
        for (range, kind) in shapes {
            let first = self.piece(range.start);
            for at in first..=self.piece(range.end - 1) {
                let (start, text) = (self.starts[at].0, self.pieces[at].1);
                let from = range.start.max(start) - start;
                let to = (range.end - start).min(text.len());
                if from >= to {
                    continue;
                }
                let hidden = out[at].get_or_insert_with(|| Hidden {
                    text: String::new(),
                    secrets: Vec::new(),
                });
                hidden.text.push_str(&text[copied[at]..from]);
                if at == first {
                    hidden.text.push_str(&mask_text(kind));
                }
                if !personal(kind) {
                    hidden.secrets.push(text[from..to].to_owned());
                }
                copied[at] = to;
            }
        }
        for (at, hidden) in out.iter_mut().enumerate() {
            if let Some(hidden) = hidden {
                hidden.text.push_str(&self.pieces[at].1[copied[at]..]);
            }
        }
        out
    }
}

/// 伏せる形の範囲。終わりの行のない秘密鍵は、鍵の中身に見える行までにする（文書の例の頭の行だけで、画面の
/// 残りを全部伏せない）。
fn shapes(text: &str) -> Vec<Shape> {
    let mut found = Vec::new();
    let mut from = 0;
    for _ in 0..OPEN_KEYS_MAX {
        let open = |range: &Range<usize>, kind: &str| {
            kind == PRIVATE_KEY && range.end == text.len() && !text[range.clone()].contains(END)
        };
        let mut next = None;
        for (range, kind) in shape_ranges(&text[from..]) {
            let range = from + range.start..from + range.end;
            if open(&range, kind) {
                let end = open_key_end(text, range.start);
                next = Some(end);
                found.push((range.start..end, kind));
            } else {
                found.push((range, kind));
            }
        }
        match next {
            Some(end) if end < text.len() => from = end,
            _ => return found,
        }
    }
    found.push((from..text.len(), PRIVATE_KEY));
    found
}

/// 秘密鍵の終わりの行の頭（この表で自分を見つけないよう、分けて書く）。
const END: &str = concat!("-----", "END");

/// 秘密鍵の中身の、最初の行の長さの下限。
const BODY_MIN: usize = 16;

/// 頭の行のあと、中身の最初の行を探す行の数（「Copy」などが挟まることがある）。行の番号は数えない。
const BODY_WITHIN: usize = 5;

/// `start` の頭の行のあとに、鍵の中身に見える行が続く所。
fn open_key_end(text: &str, start: usize) -> usize {
    let line_end = |from: usize| text[from..].find('\n').map_or(text.len(), |end| from + end);
    let head = line_end(start);
    let (mut end, mut at, mut others) = (head, head, 0);
    while at < text.len() && (end > head || others < BODY_WITHIN) {
        let next = line_end(at + 1);
        let line = text[at + 1..next].replace('\0', "");
        let (numbered, line) = without_line_number(&line);
        let number = numbered && line.is_empty();
        let inside = line
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c))
            || ["Proc-Type:", "DEK-Info:"]
                .iter()
                .any(|head| line.starts_with(head));
        at = next;
        others += usize::from(!number);
        if inside && (end > head || line.len() >= BODY_MIN) {
            end = next;
        } else if end > head && !number {
            break;
        }
    }
    end
}

/// 行の頭の番号（`12`・`12:`・`(12)`・`12 | …` など、6桁まで）を外す。外したかも返す。番号と中身が続くときは、
/// あいだに記号か空白があるものだけを番号とみなす（中身も数字で始まることがある）。区切りの記号だけの行
/// （記号が別のマスにある表）も、番号と同じに扱う。
fn without_line_number(line: &str) -> (bool, &str) {
    let mark = |c: char| c.is_whitespace() || "()[]#:.|（）［］＃：．｜".contains(c);
    let rest = line.trim_start_matches(mark);
    if rest.is_empty() {
        return (true, "");
    }
    let digits: usize = rest
        .chars()
        .take_while(|c| c.is_numeric())
        .map(char::len_utf8)
        .sum();
    let after = &rest[digits..];
    let body = after.trim_start_matches(mark);
    let split = body.is_empty() || body.len() < after.len();
    if digits > 0 && rest[..digits].chars().count() <= 6 && split {
        (true, body)
    } else {
        (false, line)
    }
}

#[cfg(test)]
mod tests {
    use super::Edge::{Apart, Control, Joined, Line};
    use super::*;

    /// 偽の値は、マージキューの検査に掛からないよう実行時に組み立てる。
    fn key() -> String {
        ["ghp_a1B2", "c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"].concat()
    }

    fn shown(pieces: &[(Edge, &str)]) -> Vec<String> {
        hide(pieces)
            .into_iter()
            .zip(pieces)
            .map(|(hidden, (_, text))| hidden.map_or((*text).to_owned(), |hidden| hidden.text))
            .collect()
    }

    #[test]
    fn split_secrets_are_hidden() {
        let key = key();
        let mask = mask_text("GitHub のトークン");
        let (head, tail) = key.split_at(8);
        assert!(hide(&[]).is_empty());
        assert_eq!(hide(&[(Joined, "ふつうの"), (Joined, "文")]), [None, None]);
        for edge in [Joined, Line, Control] {
            assert_eq!(
                shown(&[(Apart, "前"), (edge, head), (edge, tail), (Apart, "後ろ 1")]),
                ["前", &mask, "", "後ろ 1"]
            );
        }
        // 前に語があるもの。1文字ずつ割れたもの。
        let mut pieces = vec![(Apart, "token")];
        pieces.extend(key.split("").filter(|c| !c.is_empty()).map(|c| (Joined, c)));
        assert_eq!(shown(&pieces).concat(), format!("token{mask}"));
        // 伏せた分は、名前から消すために返す。
        let hidden = hide(&[(Apart, head), (Control, tail)]);
        assert_eq!(hidden[1].as_ref().unwrap().secrets, [tail]);
        // 1つの文に2つ。
        let two = format!("a {key} b {key}");
        assert_eq!(shown(&[(Apart, &two)]), [format!("a {mask} b {mask}")]);
    }

    /// 隣の部品まで伏せない。鍵の続きに見えるものは伏せる。
    #[test]
    fn neighbours_stay() {
        let key = key();
        let mask = mask_text("GitHub のトークン");
        assert_eq!(
            shown(&[(Apart, &key), (Control, "Copy"), (Control, "Edit")]),
            [&mask, "Copy", "Edit"]
        );
        let long = ["sk-ant-", "a1b2c3d4e5f6g7h8i9j0k1"].concat();
        let shown_long = shown(&[(Apart, &long), (Control, "z9y8x7w6v5"), (Control, "Copy")]);
        assert_eq!(shown_long[1..], ["", "Copy"]);
        // 折り返した長い鍵は、数字のない行のあとも伏せる。
        let folded = [(Apart, &*long), (Line, "QwErTyUiOp"), (Line, "z9y8")];
        assert_eq!(shown(&folded)[1..], ["", ""]);
        let mail = mask_text("メールアドレス");
        assert_eq!(
            shown(&[
                (Apart, "tanaka@corp.jp"),
                (Control, "Edit"),
                (Control, "Logout")
            ]),
            [&mail, "Edit", "Logout"]
        );
        assert_eq!(
            shown(&[(Apart, "tanaka@"), (Joined, "corp.jp")]),
            [&mail, ""]
        );
        let days = [
            (Apart, "09"),
            (Joined, "10"),
            (Joined, "11"),
            (Joined, "12"),
            (Joined, "13"),
        ];
        assert_eq!(shown(&days), ["09", "10", "11", "12", "13"]);
        // 短い切れ端があっても、メールと、まとまった桁のある番号は伏せる。
        let split_mail = [(Apart, "tanaka"), (Joined, "1"), (Joined, "@corp.jp")];
        assert_eq!(shown(&split_mail), [&*mail, "", ""]);
        let short = [
            (Apart, "03"),
            (Joined, "-"),
            (Joined, "1234"),
            (Joined, "-"),
            (Joined, "5678"),
        ];
        assert_eq!(shown(&short).concat(), mask_text("電話番号"));
        let phone = [(Apart, "090"), (Joined, "-1234-"), (Joined, "5678")];
        assert_eq!(shown(&phone), [&*mask_text("電話番号"), "", ""]);
        for edge in [Line, Control, Apart] {
            assert_eq!(
                shown(&[(Apart, "0901234"), (edge, "5678")]),
                ["0901234", "5678"]
            );
        }
    }

    #[test]
    fn private_keys_are_hidden_across_lines() {
        let line = |word: &str| format!("-----{word} PRIVATE KEY-----");
        let (begin, end) = (line("BEGIN"), line("END"));
        let mask = mask_text(PRIVATE_KEY);
        for edge in [Joined, Line, Control, Apart] {
            let all = [
                (Apart, "前"),
                (edge, &*begin),
                (edge, "MIIEvQ"),
                (edge, "AbCd=="),
                (edge, &*end),
                (Apart, "後ろ"),
            ];
            assert_eq!(shown(&all).concat(), format!("前{mask}後ろ"), "{edge:?}");
        }
        // 終わりの行がないときは、中身に見える行まで。
        let open = [
            (Apart, &*begin),
            (Apart, "1"),
            (Apart, "MIIEvQIBADANBgkqhkiG"),
            (Apart, "AbCd"),
            (Apart, "ここから 説明"),
            (Apart, "Save"),
        ];
        assert_eq!(shown(&open), [&mask, "", "", "", "ここから 説明", "Save"]);
        // 行の番号だけが先に並ぶ。
        for numbers in [
            ["1", "2", "3", "4", "5", "6"],
            ["1:", "2:", "3:", "4:", "5:", "6:"],
            ["1.", "2)", "3 |", "４", "５：", "６"],
            ["(1)", "[2]", "#3", "4｜", "（5）", "6"],
        ] {
            let mut lines = vec![(Apart, &*begin)];
            lines.extend(numbers.map(|n| (Apart, n)));
            lines.extend([
                (Apart, "MIIEvQIBADANBgkqhkiG"),
                (Apart, "7:"),
                (Apart, "AbCd"),
            ]);
            assert_eq!(shown(&lines).concat(), mask, "{numbers:?}");
        }
        let beside = [
            (Apart, &*begin),
            (Apart, "1: MIIEvQIBADANBgkqhkiG"),
            (Apart, "2: AbCd"),
            (Apart, "ここから 説明"),
        ];
        assert_eq!(shown(&beside).concat(), format!("{mask}ここから 説明"));
        // 番号・区切りの記号・中身が別々のマスにある表。番号は6桁まで。
        let table = [
            (Apart, &*begin),
            (Apart, "99998"),
            (Apart, "|"),
            (Apart, "MIIEvQIBADANBgkqhkiG"),
            (Apart, "99999"),
            (Apart, "|"),
            (Apart, "AbCd"),
            (Apart, "100000 | EfGh"),
            (Apart, "ここから 説明"),
        ];
        assert_eq!(shown(&table).concat(), format!("{mask}ここから 説明"));
        // 頭の行と中身のあいだに、短い文が挟まっていても伏せる。
        let copied = [
            (Apart, &*begin),
            (Control, "Copy"),
            (Apart, "MIIEvQIBADANBgkqhkiG"),
            (Apart, "AbCd"),
        ];
        assert_eq!(shown(&copied), [&mask, "", "", ""]);
        let example = [(Apart, &*begin), (Apart, "Save"), (Apart, "Cancel")];
        assert_eq!(shown(&example), [&mask, "Save", "Cancel"]);
        // 終わりの行のない頭の行ばかりでも、手間取らない。
        let many = [(Apart, &*begin), (Apart, "説 明")].repeat(5_000);
        assert!(!shown(&many).concat().contains("BEGIN"));
    }

    #[test]
    fn words_are_read_together() {
        let key = key();
        let mask = mask_text("GitHub のトークン");
        let split = |text: &str| hide_words(text.split(' '));
        assert_eq!(
            split(&format!("鍵 {} {} 後", &key[..8], &key[8..])),
            format!("鍵 {mask} 後")
        );
        assert_eq!(split("保存 する"), "保存 する");
        assert_eq!(split("090 1234 5678"), mask_text("電話番号"));
        assert_eq!(
            split("tanaka@corp.jp b"),
            format!("{} b", mask_text("メールアドレス"))
        );
    }

    /// 長い文と多い文で、手間取らない。
    #[test]
    fn long_texts_are_quick() {
        let began = std::time::Instant::now();
        assert_eq!(hide(&vec![(Joined, "色のついた語"); 20_000])[0], None);
        let long = "sk-ant-".repeat(40_000);
        assert!(hide(&[(Apart, &long)])[0].is_some());
        assert!(hide(&vec![(Joined, "sk-ant-"); 20_000])[0].is_some());
        assert!(began.elapsed() < std::time::Duration::from_secs(20));
    }

    /// 端末の逃がしは、まるごと落とす（ESC だけを空白にすると、残った `[m` のあとの鍵が語の途中に見える。#1637）。
    #[test]
    fn terminal_codes_are_dropped_whole() {
        let key = key();
        let mask = mask_text("GitHub のトークン");
        for code in [
            "\u{1b}[m",
            "\u{1b}[K",
            "\u{1b}[0K",
            "\u{1b}[1;32m",
            "\u{1b}[?25h",
            "\u{1b}[2 q",
            "\u{1b}[200~",
            "\u{1b}(B",
            "\u{1b}(0",
            "\u{1b})A",
            "\u{1b}7",
            "\u{1b}c",
            "\u{1b}=",
            "\u{9b}m",
            "\u{9b}1;32m",
            "\u{1b}[31m\u{1b}[K",
        ] {
            assert_eq!(tidy(&format!("前{code}後")), "前 後", "{code:?}");
            for before in ["", "word", "語"] {
                let hidden = redacted(&tidy(&format!("{before}{code}{key} 後")));
                let space = if before.is_empty() { "" } else { " " };
                assert_eq!(hidden, format!("{before}{space}{mask} 後"), "{code:?}");
            }
            assert_eq!(
                redacted(&tidy(&format!("1{code}090-1234-5678"))),
                format!("1\u{a0}{}", mask_text("電話番号")),
                "{code:?}"
            );
        }
    }

    /// 逃がしを挟んで並んだ番号は、別々に伏せる（1つの長い数と読まない）。
    #[test]
    fn numbers_between_terminal_codes_stay_apart() {
        let (card, phone) = (mask_text("カード番号"), mask_text("電話番号"));
        for code in [
            "\u{1b}[32m",
            " \u{1b}[m\u{1b}[K ",
            "\n\u{1b}[1;32m",
            "\u{1b}(B",
        ] {
            let text = tidy(&format!(
                "090-1234-5678{code}4111 1111 1111 1111{code}4111 1111 1111 1111{code}後"
            ));
            let want = format!("{phone}\u{a0}{card}\u{a0}{card} 後");
            assert_eq!(redacted(&text), want, "{code:?}");
        }
        assert_eq!(tidy("1\u{1b}[m2 3\u{0}4 a\u{1b}[m5"), "1\u{a0}2 3 4 a 5");
    }

    /// 逃がしの終わりに見える文字が鍵や番号の頭なら、落とさない（落とすと、残りが鍵に見えなくなる）。
    #[test]
    fn terminal_codes_do_not_eat_what_follows() {
        let aws = ["AKIA", "ABCDEFGHIJ123456"].concat();
        let slack = ["xoxb-", "123456789012-abcdefXYZ"].concat();
        let claude = ["sk-ant-", "a1b2c3d4e5f6g7h8i9j0k1"].concat();
        for secret in [&*key(), &aws, &slack, &claude] {
            for before in [
                "\u{1b}", "\u{1b}[", "\u{1b}[0", "\u{1b}[ ", "\u{1b}(", "\u{9b}", "\u{9b}1;",
            ] {
                let hidden = redacted(&tidy(&format!("a{before}{secret}")));
                assert!(hidden.ends_with(']'), "{before:?}: {hidden}");
            }
        }
        for number in ["090-1234-5678", "(03)1234-5678", "+81 90-1234-5678"] {
            for before in ["\u{1b}", "\u{1b}[", "\u{9b}"] {
                let hidden = redacted(&tidy(&format!("a{before}{number} 後")));
                let end = format!("{} 後", mask_text("電話番号"));
                assert!(hidden.ends_with(&end), "{before:?}: {hidden}");
            }
        }
        // `ESC(0` は逃がしだが、`(` のあとが番号なら残す。
        for (number, kind) in [
            ("090-1234-5678", "電話番号"),
            ("4111 1111 1111 1111", "カード番号"),
        ] {
            let hidden = redacted(&tidy(&format!("a\u{1b}({number}) 後")));
            assert!(
                hidden.ends_with(&format!("{}) 後", mask_text(kind))),
                "{hidden}"
            );
        }
        for before in ["\u{1b}", "\u{1b}[", "\u{1b}[1"] {
            let begin = ["-----", "BEGIN PRIVATE KEY-----"].concat();
            let text = tidy(&format!("{before}{begin}"));
            assert!(text.ends_with(&begin), "{before:?}: {text}");
        }
        // 逃がしでないものは、制御文字だけを空白にする。
        for (text, want) in [
            ("a\u{1b}", "a"),
            ("a\u{1b}[", "a ["),
            ("a\u{1b}[31", "a [31"),
            ("a\u{1b}[31。", "a [31。"),
            ("a\u{1b}[1  q", "a [1 q"),
            ("a\u{1b}(", "a ("),
            ("a\u{1b}(03)1", "a (03)1"),
            ("a\u{1b}(03", "a (03"),
            ("a\u{1b}語", "a 語"),
            ("a\u{1b}Error", "a rror"),
            ("a\u{1b}Take", "a Take"),
            ("[31m と (B と [0K", "[31m と (B と [0K"),
            ("配列[m] 1\u{7}2", "配列[m] 1 2"),
        ] {
            assert_eq!(tidy(text), want, "{text:?}");
        }
        // 終わりのない逃がしが並んでも、手間取らない。
        let began = std::time::Instant::now();
        for part in [
            "\u{1b}",
            "\u{1b}[",
            "\u{1b}[1;",
            "\u{9b}1",
            "1;",
            "\u{1b}(0",
        ] {
            tidy(&part.repeat(60_000 / part.len()));
            tidy(&format!("\u{1b}[{}", part.repeat(60_000 / part.len())));
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(20));
    }

    /// 逃がしの終わりに見える文字が番号の途中なら、種類によらず残す（#1637）。
    #[test]
    fn terminal_codes_do_not_eat_digits() {
        let (phone, my_number) = (mask_text("電話番号"), mask_text("マイナンバー"));
        for (text, want) in [
            (
                "マイナンバー\u{1b}(1234 5678 9018)",
                format!("マイナンバー ({my_number})"),
            ),
            (
                "マイナンバー\u{1b})123456789018 後",
                format!("マイナンバー ){my_number} 後"),
            ),
            (
                "個人番号\u{1b}7234 5678 9015 後",
                format!("個人番号 {my_number} 後"),
            ),
            (
                "マイナンバー\u{1b}71234 5678 9018",
                format!("マイナンバー {my_number}"),
            ),
            ("03\u{1b}(1234)5678 後", format!("{phone} 後")),
            (
                "a\u{1b}(4070 9854 2220 8925",
                format!("a ({}", mask_text("カード番号")),
            ),
            ("a\u{1b}(03)1234-5678", format!("a {phone}")),
            ("a\u{1b}(0(03)1234-5678", format!("a {phone}")),
            ("a\u{1b}(0+81 90-1234-5678", format!("a {phone}")),
        ] {
            assert_eq!(redacted(&tidy(text)), want, "{text:?}");
        }
    }

    /// メールの途中の逃がしは、間を置かずに詰める。詰める相手がなければ、逃がしの切れ端を名前と読んで伏せる（#1637）。
    #[test]
    fn mail_addresses_split_by_terminal_codes_are_hidden() {
        let mail = mask_text("メールアドレス");
        for (text, want) in [
            (
                "taro.y\u{1b}[31m@corp.co.jp\u{1b}[0m 後",
                format!("{mail} 後"),
            ),
            ("\u{1b}[31mtaro.y\u{1b}[0m@corp.co.jp", mail.clone()),
            ("taro.y\u{1b}[0m\u{1b}(B@corp.co.jp", mail.clone()),
            ("taro.y@\u{1b}[1mcorp.co.jp", mail.clone()),
            ("090-1234-5678\u{1b}[0m@corp.co.jp", mail.clone()),
            ("\u{1b}[h@mail.kaisha.jp", format!("[{mail}")),
            ("a \u{1b}[0m\u{1b}[h@mail.kaisha.jp", format!("a [{mail}")),
            ("a \u{1b}7@mail.kaisha.jp", format!("a {mail}")),
            (
                "taro@corp.co.jp\u{1b}[0m@kaisha.co.jp",
                format!("{mail} [{mail}"),
            ),
            // URL の `//user@host` は、詰めると伏せない形になる。
            (
                "https://taro\u{1b}[0m@corp.co.jp",
                format!("https://taro [{mail}"),
            ),
            // メールでないものは、今までどおり逃がしを落とす。
            ("npm i\u{1b}[36m@types/node", "npm i @types/node".to_owned()),
            ("\u{1b}[36m@dataclass", "@dataclass".to_owned()),
            ("a \u{1b}[36m@a.b", "a @a.b".to_owned()),
            ("taro\u{1b}[0m @corp.co.jp", "taro @corp.co.jp".to_owned()),
        ] {
            assert_eq!(redacted(&tidy(text)), want, "{text:?}");
        }
        let began = std::time::Instant::now();
        for part in ["\u{1b}[m@", "a\u{1b}[m@b.jp", "a@\u{1b}[m", "\u{1b}[m@a."] {
            tidy(&part.repeat(60_000 / part.len()));
            tidy(&format!(
                "{}\u{1b}[m@a.jp",
                part.repeat(60_000 / part.len())
            ));
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn a_word_at_the_cut_is_dropped() {
        assert_eq!(clip("短い", 5), "短い");
        assert_eq!(clip("前の文 ghp_a1B2c3", 9), "前の文 …");
        assert_eq!(clip("あいうえお", 3), "あいう…");
        assert_eq!(tidy(" a\u{200b}b\n\tc "), "ab c");
    }
}
