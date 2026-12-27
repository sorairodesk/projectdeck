//! ページから取った文の整え方と、要素の境目で割れた秘密の伏せ方。
//!
//! 色分けや `<b>`・`<br>`・表の行で割れた秘密は、割れたままだと形で見つけられない。境目を外した文でも読み、
//! 見つけた範囲を、割れた1つずつの文に戻して伏せる。
//!
//! 端末の逃がし（`ESC[32m` など）も、文の途中の境目として読む。[`tidy`] は逃がしを残し、伏せるとき（[`hide`]・
//! [`hide_words`]・[`redacted`]）に落とす。先に落とすと、逃がしの終わりに見えた文字が鍵や番号の頭だったときに、残りが
//! 鍵や番号に見えなくなる（#1637）。

use std::ops::Range;

use crate::redact::{
    PRIVATE_KEY, combined, key_ranges, mask_text, personal, personal_shapes, terminal_middle,
    terminal_short, token_enough, token_ranges_at, url_user,
};

/// 終わりの行のない秘密鍵を、終わりを決めて読み直す回数。これより多ければ、残りは全部伏せる。
const OPEN_KEYS_MAX: usize = 20;

/// 前の文との境目。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Edge {
    /// つながって見える（`<b>` など）。
    Joined,
    /// 1つの文の途中の、端末の逃がし。個人情報はつながっているのと、秘密はボタンの端と同じに読む。
    Code,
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
    /// 頭が、前の文から続く伏字の中。
    continued: bool,
}

/// 制御文字と幅のない文字を外し、空白の並びを1つにする。端末の逃がしは残す（伏せるときに落とす）。
pub fn tidy(text: &str) -> String {
    let unseen = |c: &char| matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    let text: String = text
        .chars()
        .filter(|c| !unseen(c))
        .map(|c| if c.is_control() && !esc(c) { ' ' } else { c })
        .collect();
    if text.trim_matches(|c| c == ' ' || esc(c)).is_empty() {
        return String::new();
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 端末の逃がしの頭（ESC と、ESC と `[` を1文字にしたもの）。
fn esc(c: char) -> bool {
    matches!(c, '\u{1b}' | '\u{9b}')
}

/// 端末の逃がしをまるごと落とし、空白1つにした文。
fn without_codes(text: &str) -> String {
    if !text.contains(esc) {
        return text.to_owned();
    }
    let runs = runs(text).map(|(_, run)| run).collect::<Vec<_>>().join(" ");
    runs.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` を端末の逃がしで分けた、すぐ前の逃がしと文（どちらも空のことがある）。
fn runs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = Some(("", text));
    std::iter::from_fn(move || {
        let (code, text) = rest?;
        let (run, next) = text.split_at(text.find(esc).unwrap_or(text.len()));
        rest = (!next.is_empty()).then(|| next.split_at(code_len(next)));
        Some((code, run))
    })
}

/// `text` の頭の端末の逃がし（`ESC[1;32m`・`ESC(B`・`ESC7` など）の長さ。逃がしの形でなければ、頭の文字だけ。
/// 終わりの英字が鍵の頭なら、それは含めない。
fn code_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let byte = |at: usize| bytes.get(at).copied().unwrap_or(0);
    let head = text.chars().next().map_or(0, char::len_utf8);
    let mut at = match (byte(0), byte(1)) {
        (0x1b, b'[') => 2,
        (0x1b, b'(' | b')') if byte(2).is_ascii_alphanumeric() => return 3,
        (0x1b, b'=' | b'>') => return 2,
        (0x1b, b) if terminal_short(b) => return 2,
        (0x1b, _) => return head,
        _ => head,
    };
    while matches!(byte(at), b'0'..=b'?') {
        at += 1;
    }
    at += usize::from(terminal_middle(byte(at)));
    if byte(at).is_ascii_alphabetic() || byte(at) == b'~' {
        at + usize::from(token_enough(&text[at..]).is_none())
    } else {
        head
    }
}

/// 伏せたあとの文を、見せる長さに切る。端末の逃がしが残っていれば落とす。
pub fn cut(text: &str, max: usize) -> String {
    let text = without_codes(text);
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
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

/// 整えた（[`tidy`]）1つの文を伏せる。1行なので、終わりの行のない秘密鍵は、文の終わりまで伏せる。
pub fn redacted(text: &str) -> String {
    let hidden = Read::new(&[(Edge::Apart, text)], false).hide().remove(0);
    without_codes(hidden.as_ref().map_or(text, |hidden| &hidden.text))
}

/// 空白で分かれた語や、コンソールの値を、つなげても読んで伏せ、空白でつなぐ。
pub fn hide_words<'a>(words: impl Iterator<Item = &'a str>) -> String {
    let pieces: Vec<(Edge, &str)> = words
        .filter(|word| !word.is_empty())
        .map(|word| (Edge::Control, word))
        .collect();
    let hidden = Read::new(&pieces, true).hide();
    let mut out = String::new();
    for ((_, word), hidden) in pieces.iter().zip(&hidden) {
        let continued = hidden.as_ref().is_some_and(|hidden| hidden.continued);
        let word = hidden.as_ref().map_or(*word, |hidden| &hidden.text);
        if !continued && !word.is_empty() && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    // 伏せたもののすぐ隣は、伏せたあとで見つかることがある。
    redacted(&out)
}

/// 画面の順に並べた文 `pieces`（空のものはない）を伏せ、端末の逃がしを落とす。変わらないものは `None`。割れた秘密は、
/// 頭のある文にだけ伏字を置き、続きは取り除く。
pub fn hide(pieces: &[(Edge, &str)]) -> Vec<Option<Hidden>> {
    let mut hidden = Read::new(pieces, false).hide();
    for (hidden, (_, text)) in hidden.iter_mut().zip(pieces) {
        if text.contains(esc) {
            let hidden = hidden.get_or_insert_with(|| Hidden {
                text: (*text).to_owned(),
                secrets: Vec::new(),
                continued: false,
            });
            hidden.text = without_codes(&hidden.text);
        }
    }
    hidden
}

/// 範囲（境目を外した文の中）と種類。
type Shape = (Range<usize>, &'static str);

/// 端末の逃がしで分けた文の1つ。空のこともある。
struct Run<'a> {
    /// 元の文の番号。
    piece: usize,
    edge: Edge,
    /// すぐ前の逃がし。
    code: &'a str,
    text: &'a str,
}

/// つないで読む文。
#[derive(Default)]
struct Joined {
    text: String,
    /// 写した所ごとの、`text` の中の位置・[`Read::plain`] の中の位置・長さ（端末の逃がしの残りは、長さ 0）。
    places: Vec<(usize, usize, usize)>,
    /// 境目の、`text` の中の位置と種類。
    edges: Vec<(usize, Edge)>,
}

impl Joined {
    fn push(&mut self, plain: usize, text: &str, len: usize) {
        self.places.push((self.text.len(), plain, len));
        self.text.push_str(text);
    }

    /// 境目に `between` を置く。空白でつなぐときは、1つの文として読む。
    fn edge(&mut self, edge: Edge, between: &str) {
        let apart = edge == Edge::Apart;
        self.text.push_str(if apart { "\n" } else { between });
        if between != SPACE {
            self.edges.push((self.text.len(), edge));
        }
    }

    /// 範囲を、境目を外した文の中の範囲に直す。逃がしの中だけの範囲は空になる。
    fn plain(&self, range: &Range<usize>) -> Range<usize> {
        let place = |at: usize, end: usize| {
            let place = self.places.partition_point(|(start, ..)| *start <= at) - 1;
            let (start, plain, len) = self.places[place];
            plain + (at + end - start).min(len)
        };
        place(range.start, 0)..place(range.end - 1, 1)
    }

    /// `hidden`（`plain` の中の範囲。頭の順で、重なりはない）を印に替えた文。鍵のすぐ隣の番号やメールは、鍵とつながって
    /// 読めないことがある。`鍵@ホスト` は、URL でなければ、鍵にメールの名前がつながったものとみなす。
    fn without(&self, hidden: &[Shape]) -> Self {
        let mut out = Self::default();
        let ends = self.places.iter().skip(1).map(|(start, ..)| *start);
        for ((start, plain, len), end) in self.places.iter().zip(ends.chain([self.text.len()])) {
            let text = &self.text[*start..end];
            let (mut from, to) = (*plain, plain + len);
            let first = hidden.partition_point(|(range, _)| range.end <= from);
            for (range, kind) in &hidden[first..] {
                if range.start >= to {
                    break;
                }
                let before = from..range.start.max(from);
                let copied = &text[before.start - plain..before.end - plain];
                out.push(before.start, copied, before.len());
                from = range.end.min(to);
                let named = !personal(kind)
                    && text[from - plain..].starts_with('@')
                    && !url_user(&self.text[..start + before.end - plain]);
                out.push(from, if named { "\0x" } else { MARK }, 0);
            }
            // あとの空白や、端末の逃がしの残りも写す。
            out.push(from, &text[from - plain..], to - from);
        }
        out
    }

    /// 範囲を境目で分けた、前の境目の種類と範囲（同じ所の境目は1つにする）。最初のものは、境目のあとではない。
    fn split(&self, range: &Range<usize>) -> impl Iterator<Item = (Edge, Range<usize>)> {
        let end = range.end;
        let first = self.edges.partition_point(|(at, _)| *at <= range.start);
        let mut edges = self.edges[first..].iter().peekable();
        let mut next = Some((Edge::Joined, range.start));
        std::iter::from_fn(move || {
            let (edge, from) = next.take()?;
            while let Some((at, edge)) = edges.next_if(|(at, _)| *at < end) {
                let last = next.map_or(*edge, |(last, _)| *edge.max(&last));
                next = Some((last, *at));
                if edges.peek().is_none_or(|(after, _)| after != at) {
                    break;
                }
            }
            Some((edge, from..next.map_or(end, |(_, at)| at)))
        })
    }

    /// トークンの範囲のうち、伏せる分。もう形になったあとのボタン・リンク・逃がしは、続きに見えるときだけ含める（鍵の隣の
    /// 「Copy」まで伏せない）。
    fn token(&self, range: Range<usize>) -> Range<usize> {
        let Some(enough) = token_enough(&self.text[range.start..]) else {
            return range;
        };
        for (edge, part) in self.split(&range).skip(1) {
            let apart = matches!(edge, Edge::Code | Edge::Control);
            let key = || {
                part.len() >= 8 && self.text[part.clone()].contains(|c: char| c.is_ascii_digit())
            };
            if apart && part.start >= range.start + enough && !key() {
                return range.start..part.start;
            }
        }
        range
    }
}

/// 境目に置くもの：何も置かない、語の切れ目になる印、空白。
const NOTHING: &str = "";
const MARK: &str = "\0";
const SPACE: &str = " ";

struct Read<'a> {
    pieces: &'a [(Edge, &'a str)],
    runs: Vec<Run<'a>>,
    /// 境目を外した文。
    plain: String,
    /// 文ごとの、`plain` の中の頭の位置。
    starts: Vec<usize>,
    /// 空白で分かれた語（[`hide_words`]）。
    words: bool,
}

impl<'a> Read<'a> {
    fn new(pieces: &'a [(Edge, &'a str)], words: bool) -> Self {
        let runs = pieces.iter().enumerate().flat_map(|(piece, (edge, text))| {
            runs(text).enumerate().map(move |(at, (code, text))| Run {
                piece,
                edge: if at == 0 { *edge } else { Edge::Code },
                code,
                text,
            })
        });
        let mut read = Self {
            pieces,
            runs: runs.collect(),
            plain: String::new(),
            starts: Vec::new(),
            words,
        };
        for (at, run) in read.runs.iter().enumerate() {
            if at > 0 && run.edge == Edge::Apart {
                read.plain.push('\n');
            }
            read.starts.push(read.plain.len());
            read.plain.push_str(run.text);
        }
        read
    }

    /// 境目の読み方を替えて何通りかに読み、どれかで見つけたものは、どれも伏せる。形は1つずつ見て選び、重なりは最後に
    /// まとめる（まとめてから選ぶと、選ばれなかった形の隣の形まで残る。#1637）。
    fn hide(&self) -> Vec<Option<Hidden>> {
        // 割れていないもの。文の頭は語の頭とみなす。
        let (mut secrets, mut personal) = self.found(&self.joined(|_| MARK), &[]);
        personal.sort_by_key(|(range, _)| range.start);
        let whole = personal.clone();
        let mut readings = vec![
            self.joined(|_| NOTHING),
            // 番号の隣の部品が語で始まるか終わると、つなげた文では長い語の一部に見える。
            self.joined(|at| match self.number_beside_word(at) {
                true => MARK,
                false => NOTHING,
            }),
        ];
        let codes = self.runs.len() > self.pieces.len();
        if codes {
            // 逃がしに見えた文字が、鍵や番号の頭かもしれない。
            readings.extend([MARK, NOTHING].map(|between| self.with_codes(between)));
        }
        let mut add = |readings: Vec<Joined>, secrets: &mut Vec<Shape>| {
            for text in readings {
                let found = self.found(&text, &whole);
                secrets.extend(found.0);
                personal.extend(found.1);
            }
        };
        add(readings, &mut secrets);
        if self.words {
            // 空白で区切った1つの文としても読む。
            let mut spaced = vec![self.joined(|at| match self.runs[at].edge {
                Edge::Code => MARK,
                _ => SPACE,
            })];
            spaced.extend(codes.then(|| self.with_codes(SPACE)));
            let without = spaced.iter().flat_map(|text| {
                let (secrets, personal) = self.found(text, &whole);
                [Vec::new(), personal]
                    .map(|personal| text.without(&combined(secrets.clone(), personal)))
            });
            let without = without.collect();
            add(spaced, &mut secrets);
            add(without, &mut secrets);
        }
        self.apply(&combined(secrets, personal))
    }

    /// 境目に `between` を置いてつなぐ。区切りは、いつも改行にする。
    fn joined(&self, between: impl Fn(usize) -> &'static str) -> Joined {
        let mut out = Joined::default();
        for (at, run) in self.runs.iter().enumerate() {
            if at > 0 {
                out.edge(run.edge, between(at));
            }
            out.push(self.starts[at], run.text, run.text.len());
        }
        out
    }

    /// 端末の逃がしのうち ESC だけを空白にして、残りは文として読む形でつなぐ。空白で分かれた語なら、その空白も境目。
    fn with_codes(&self, between: &str) -> Joined {
        let mut out = Joined::default();
        // 今の文の頭と、空白を置くか。
        let (mut head, mut gap) = (0, false);
        for (at, run) in self.runs.iter().enumerate() {
            if at > 0 && run.edge != Edge::Code {
                out.edge(run.edge, between);
                (head, gap) = (out.text.len(), false);
            }
            gap |= !run.code.is_empty();
            let code = run.code.trim_start_matches(esc);
            for (text, plain) in [(code, false), (run.text, true)] {
                let mut from = 0;
                for word in text.split(' ') {
                    gap |= from > 0;
                    if !word.is_empty() {
                        if gap && out.text.len() > head {
                            if self.words {
                                out.edge(Edge::Control, between);
                            } else {
                                out.text.push_str(SPACE);
                            }
                        }
                        gap = false;
                        let (from, len) = if plain { (from, word.len()) } else { (0, 0) };
                        out.push(self.starts[at] + from, word, len);
                    }
                    from += word.len() + 1;
                }
            }
        }
        out
    }

    /// `at` の文の頭が、番号と語の境目か。
    fn number_beside_word(&self, at: usize) -> bool {
        let (before, after) = self.plain.as_bytes().split_at(self.starts[at]);
        let (Some(before), Some(after)) = (before.last(), after.first()) else {
            return false;
        };
        before.is_ascii_digit() && after.is_ascii_alphabetic()
            || before.is_ascii_alphabetic() && after.is_ascii_digit()
    }

    /// `joined` を読んで見つけた、秘密と個人情報の形。`whole` は、割れていない個人情報（頭の順）。
    fn found(&self, joined: &Joined, whole: &[Shape]) -> (Vec<Shape>, Vec<Shape>) {
        // 前の語にくっついていても、文の頭から始まるトークンは伏せる。
        let heads: Vec<usize> = joined.edges.iter().map(|(at, _)| *at).collect();
        let mut secrets = token_ranges_at(&joined.text, &heads, |range| joined.token(range));
        let mut personal = personal_shapes(&joined.text, &secrets);
        let keys = keys(&joined.text);
        secrets.extend(keys.into_iter().map(|range| (range, PRIVATE_KEY)));
        personal.retain(|shape| reads_as_one(joined, shape, whole));
        for shapes in [&mut secrets, &mut personal] {
            for (range, _) in shapes.iter_mut() {
                *range = joined.plain(range);
            }
            shapes.retain(|(range, _)| !range.is_empty());
        }
        (secrets, personal)
    }

    /// 範囲を、1つずつの文に戻して伏せる。端末の逃がしは残す。
    fn apply(&self, shapes: &[Shape]) -> Vec<Option<Hidden>> {
        let mut out: Vec<Option<Hidden>> = self.pieces.iter().map(|_| None).collect();
        let mut shapes = shapes.iter().peekable();
        // 逃がしで分けた文ごとの、見せる文。
        let mut texts = Vec::with_capacity(self.runs.len());
        // 今の元の文の頭。
        let mut head = 0;
        for (at, run) in self.runs.iter().enumerate() {
            let (start, end) = (self.starts[at], self.starts[at] + run.text.len());
            if run.edge != Edge::Code {
                head = start;
            }
            let (mut text, mut done) = (String::new(), start);
            while let Some((range, kind)) = shapes.peek().filter(|(range, _)| range.start < end) {
                let (from, to) = (range.start.max(start), range.end.min(end));
                if from < to {
                    let hidden = out[run.piece].get_or_insert_with(|| Hidden {
                        text: String::new(),
                        secrets: Vec::new(),
                        continued: false,
                    });
                    text.push_str(&self.plain[done..from]);
                    if range.start >= start {
                        text.push_str(&mask_text(kind));
                    }
                    hidden.continued |= range.start < head;
                    if !personal(kind) {
                        hidden.secrets.push(self.plain[from..to].to_owned());
                    }
                    done = to;
                }
                if range.end > end {
                    break;
                }
                shapes.next();
            }
            text.push_str(&self.plain[done..end]);
            texts.push(text);
        }
        for (run, text) in self.runs.iter().zip(texts) {
            if let Some(hidden) = &mut out[run.piece] {
                hidden.text.push_str(run.code);
                hidden.text.push_str(&text);
            }
        }
        out
    }
}

/// 個人情報の形が、1つの文に収まるか、割れていても1つに読んでよいか。`whole` は、割れていないもの（頭の順）。
fn reads_as_one(joined: &Joined, (range, kind): &Shape, whole: &[Shape]) -> bool {
    let parts: Vec<_> = joined.split(range).collect();
    if parts.len() == 1 {
        return true;
    }
    // 縦に並んだ別々の数や、ボタンの隣の語を、1つに読まない。
    let near = parts.iter().all(|(edge, _)| *edge <= Edge::Code);
    // 1〜2桁ずつ並んだ数は、時刻や日付のことが多い。
    let mut digits = parts
        .iter()
        .flat_map(|(_, part)| joined.text[part.clone()].split(|c: char| !c.is_ascii_digit()));
    let bits = !joined.text[range.clone()].contains('@') && digits.all(|run| run.len() <= 2);
    // 同じ種類のものが、割れずに中に収まっている。はみ出た分は隣の部品（`tanaka@corp.jp` の隣の「Edit」など）。
    let plain = joined.plain(range);
    let from = whole.partition_point(|(other, _)| other.start < plain.start);
    let known = whole[from..]
        .iter()
        .take_while(|(other, _)| other.start < plain.end)
        .any(|(other, same)| same == kind && other.end <= plain.end);
    near && !bits && !known
}

/// 秘密鍵の範囲（重なりは除かない）。終わりの行のないものは、鍵の中身に見える行までにする（文書の例の頭の行だけで、
/// 画面の残りを全部伏せない）。
fn keys(text: &str) -> Vec<Range<usize>> {
    let mut keys = Vec::new();
    let mut from = 0;
    for _ in 0..OPEN_KEYS_MAX {
        for range in key_ranges(&text[from..]) {
            keys.push(from + range.start..from + range.end);
        }
        // 終わりの行のないものは、最後の1つだけ。
        let Some(open) = keys
            .last_mut()
            .filter(|key| key.end == text.len() && !text[(*key).clone()].contains(END))
        else {
            return keys;
        };
        open.end = open_key_end(text, open.start);
        from = open.end;
        if from == text.len() {
            return keys;
        }
    }
    keys.push(from..text.len());
    keys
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

    /// 番号とメール、鍵とメールがつながったものは、タグの境目でどう割れても、形を1つずつ見て伏せる（#1637）。
    #[test]
    fn joined_shapes_split_by_tags_are_hidden() {
        let key = key();
        let secret = mask_text("GitHub のトークン");
        let (mail, phone) = (mask_text("メールアドレス"), mask_text("電話番号"));
        let my_number = mask_text("マイナンバー");
        for (pieces, want) in [
            // 番号が1つの文に収まっていても、それを含むメールは伏せる。
            (
                vec![
                    (Apart, "%2B81-90-1234-5678%2Ctaro"),
                    (Joined, "@corp.co.jp"),
                ],
                mail.clone(),
            ),
            (
                vec![
                    (Apart, "tel=3D090-1234-5678%2Ctaro@corp"),
                    (Joined, ".co.jp 後"),
                ],
                format!("tel={mail} 後"),
            ),
            (
                vec![(Apart, "\\a08012345679%20taro"), (Joined, "@corp.co.jp")],
                format!("\\{mail}"),
            ),
            (
                vec![
                    (Apart, "マイナンバー 3994 6049 0219 (03)1777"),
                    (Joined, "-8459"),
                ],
                format!("マイナンバー {my_number}"),
            ),
            // メールはボタンの端をまたぐので見ないが、番号は伏せる。
            (
                vec![
                    (Apart, "(03)1234-"),
                    (Joined, "5678%0Ataro"),
                    (Control, "@corp.co.jp"),
                ],
                format!("{phone}%0Ataro@corp.co.jp"),
            ),
            (
                vec![(Apart, "=3D("), (Control, "03)1234-"), (Joined, "5678")],
                format!("=3D({phone}"),
            ),
            // 逃がしが割れていて、鍵や番号は1つの文に収まっている。
            (
                vec![
                    (Apart, "%1B%5B1"),
                    (Joined, "%3B32mKEY%20taro@corp"),
                    (Joined, ".co.jp"),
                ],
                format!("{mail}{secret}{mail}"),
            ),
            (
                vec![
                    (Apart, "=3"),
                    (Joined, "DKEY%0Ataro@corp"),
                    (Joined, ".co.jp"),
                ],
                format!("={mail}{secret}{mail}"),
            ),
            (
                vec![(Apart, "=3"), (Joined, "DKEY")],
                format!("=3D{secret}"),
            ),
            (
                vec![(Apart, "%1B%5B32"), (Control, "mKEY 後")],
                format!("%1B%5B32m{secret} 後"),
            ),
            (
                vec![(Apart, "=3"), (Joined, "D090-1234-5678 後")],
                format!("=3D{phone} 後"),
            ),
            // 割れた番号の隣に、語が続く。
            (
                vec![(Apart, "03-1234-"), (Joined, "5678"), (Joined, "abc")],
                format!("{phone}abc"),
            ),
            (
                vec![(Apart, "abc"), (Joined, "03-1234-"), (Joined, "5678")],
                format!("abc{phone}"),
            ),
            // 隣の部品と、鍵の前の語は残す。
            (
                vec![
                    (Apart, "Edit-"),
                    (Joined, "KEY-taro@corp.co.jp"),
                    (Joined, "Copy"),
                ],
                format!("Edit-{secret}{mail}Copy"),
            ),
            (
                vec![
                    (Apart, "x"),
                    (Joined, "090-1234-5678%2Ctaro@corp.co.jp"),
                    (Joined, "Copy"),
                ],
                format!("x{mail}Copy"),
            ),
        ] {
            let pieces: Vec<(Edge, String)> = pieces
                .into_iter()
                .map(|(edge, text)| (edge, text.replace("KEY", &key)))
                .collect();
            let pieces: Vec<(Edge, &str)> = pieces.iter().map(|(e, t)| (*e, &**t)).collect();
            assert_eq!(shown(&pieces).concat(), want, "{pieces:?}");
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
        // 1つの文なら、終わりまで伏せる。
        assert_eq!(
            redacted(&format!("前 {begin} MIIEvQ 説明")),
            format!("前 {mask}")
        );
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
        for edge in [Line, Control, Joined] {
            for part in [
                "sk-ant-",
                "sk-ant-\u{1b}[m",
                "a@b.jp",
                "0312-34-",
                "\u{1b}",
                "\u{1b}[m@",
            ] {
                hide(&vec![(edge, part); 20_000]);
            }
            let long = "sk-ant-".repeat(8);
            assert!(hide(&vec![(edge, &*long); 5_000])[0].is_some());
        }
        hide_words(["sk-ant-a1b2c3d4e5f6g7h8i9j0k1@b.jp"; 10_000].into_iter());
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
            assert_eq!(redacted(&tidy(&format!("前{code}後"))), "前 後", "{code:?}");
            assert_eq!(shown(&[(Apart, &format!("前{code}後"))]), ["前 後"]);
            assert_eq!(cut(&format!("前{code}後"), 9), "前 後");
            for before in ["", "word", "語"] {
                let hidden = redacted(&tidy(&format!("{before}{code}{key} 後")));
                let space = if before.is_empty() { "" } else { " " };
                assert_eq!(hidden, format!("{before}{space}{mask} 後"), "{code:?}");
            }
            assert_eq!(
                redacted(&tidy(&format!("1{code}090-1234-5678"))),
                format!("1 {}", mask_text("電話番号")),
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
            let want = format!("{phone} {card} {card} 後");
            assert_eq!(redacted(&text), want, "{code:?}");
        }
        assert_eq!(
            redacted(&tidy("1\u{1b}[m2 3\u{0}4 a\u{1b}[m5")),
            "1 2 3 4 a 5"
        );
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
            ("a\u{1b}[1-q", "a [1-q"),
            ("a\u{1b}(", "a ("),
            ("a\u{1b}(03)1", "a 3)1"),
            ("a\u{1b}(03", "a 3"),
            ("a\u{1b}語", "a 語"),
            ("a\u{1b}Error", "a rror"),
            ("a\u{1b}Take", "a Take"),
            ("[31m と (B と [0K", "[31m と (B と [0K"),
            ("配列[m] 1\u{7}2", "配列[m] 1 2"),
        ] {
            assert_eq!(redacted(&tidy(text)), want, "{text:?}");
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
                format!("マイナンバー {my_number})"),
            ),
            (
                "マイナンバー\u{1b})123456789018 後",
                format!("マイナンバー {my_number} 後"),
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
                format!("a {}", mask_text("カード番号")),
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
            ("\u{1b}[h@mail.kaisha.jp", mail.clone()),
            ("a \u{1b}[0m\u{1b}[h@mail.kaisha.jp", format!("a {mail}")),
            ("a \u{1b}7@mail.kaisha.jp", format!("a {mail}")),
            ("taro@corp.co.jp\u{1b}[0m@kaisha.co.jp", mail.clone()),
            // URL の `//user@host` は、詰めると伏せない形になる。
            (
                "https://taro\u{1b}[0m@corp.co.jp",
                format!("https://taro {mail}"),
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

    /// 逃がしとタグの境目が、鍵・番号・メールの途中で重なっても伏せる。逃がしの終わりに見えた文字が値の頭でも伏せる（#1637）。
    #[test]
    fn terminal_codes_beside_tags_do_not_show_the_rest() {
        let key = key();
        let secret = mask_text("GitHub のトークン");
        let slack = mask_text("Slack のトークン");
        let (mail, phone) = (mask_text("メールアドレス"), mask_text("電話番号"));
        for (pieces, want) in [
            (
                vec![
                    (Apart, "03-1234-"),
                    (Joined, "5678\u{1b}[0m"),
                    (Joined, "abc"),
                ],
                format!("{phone}abc"),
            ),
            (
                vec![
                    (Apart, "abc"),
                    (Joined, "\u{1b}[0m03-1234-"),
                    (Joined, "5678"),
                ],
                format!("abc{phone}"),
            ),
            (
                vec![(Apart, "\u{1b}[xoxb"), (Joined, "-123456789012-abcdef")],
                slack.clone(),
            ),
            (
                vec![(Apart, "\u{1b}(0"), (Joined, "3)1234-5678 後")],
                format!("{phone} 後"),
            ),
            (
                vec![(Apart, "-\u{1b}(090"), (Joined, "-50"), (Joined, "38-3850")],
                format!("- {phone}"),
            ),
            (
                vec![(Apart, "\u{1b}(t@corp."), (Joined, "co.jp")],
                mail.clone(),
            ),
            (
                vec![(Apart, "\u{1b}[t"), (Joined, "@corp.co.jp")],
                mail.clone(),
            ),
            (
                vec![(Apart, "taro.y\u{1b}[0m@corp"), (Joined, ".co.jp 後")],
                format!("{mail} 後"),
            ),
            // 鍵のあとの逃がしが文の端にあっても、続きは伏せる。
            (
                vec![(Apart, "KEY\u{1b}"), (Joined, "8AKIAAKIA")],
                secret.clone(),
            ),
            // 色の境目は、ボタンの端と同じに、隣の語を残す。
            (
                vec![(Apart, "KEY\u{1b}[0mabc"), (Control, "Copy")],
                format!("{secret} abcCopy"),
            ),
            (
                vec![(Apart, "tanaka@corp.jp\u{1b}[0mEdit")],
                format!("{mail} Edit"),
            ),
            // 近くに逃がしがあっても、日付は伏せない。
            (
                vec![
                    (Apart, "\u{1b}[1m09"),
                    (Joined, "10"),
                    (Joined, "11"),
                    (Joined, "12"),
                    (Joined, "13\u{1b}[0m"),
                ],
                "0910111213".to_owned(),
            ),
            // 前の鍵の続きに見える文字（`ghp`）が、次の割れた鍵の頭。
            (
                vec![
                    (Apart, "7"),
                    (Joined, "KEY"),
                    (Joined, "ghp_a1B2"),
                    (Joined, "c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8 後"),
                ],
                format!("7{secret} 後"),
            ),
        ] {
            let pieces: Vec<(Edge, String)> = pieces
                .into_iter()
                .map(|(edge, text)| (edge, tidy(&text.replace("KEY", &key))))
                .collect();
            let pieces: Vec<(Edge, &str)> = pieces.iter().map(|(e, t)| (*e, &**t)).collect();
            assert_eq!(shown(&pieces).concat(), want, "{pieces:?}");
        }
    }

    /// 同じ形の鍵が続いて割れているとき、ボタンの端で切った鍵の中から始まる鍵も、終わりまで伏せる。
    #[test]
    fn a_token_inside_a_cut_token_is_hidden() {
        let first = ["xoxb-", "UGTOzyHpnLleNY"].concat();
        let second = ["xoxb-", "vIlKxga"].concat();
        let pieces = [
            (Joined, &*first),
            (Line, &*second),
            (Control, "fgBR"),
            (Joined, "GHN 後"),
        ];
        assert_eq!(
            shown(&pieces).concat(),
            format!("{} 後", mask_text("Slack のトークン"))
        );
    }

    /// 1つの語の中で、伏せたもののすぐ隣にある番号や鍵も伏せる（#1637）。
    #[test]
    fn words_beside_hidden_ones_are_hidden() {
        let (secret, aws) = (
            mask_text("GitHub のトークン"),
            ["AKIA", "ABCDEFGHIJ123456"].concat(),
        );
        let slack = ["xoxb-", "123456789012"].concat();
        let (phone, mail) = (mask_text("電話番号"), mask_text("メールアドレス"));
        let card = mask_text("カード番号");
        for (text, want) in [
            ("a@corp.jp:03-1234-5678", format!("{mail}:{phone}")),
            (
                "taro@corp.co.jp.AWStaro@corp.co.jp",
                format!("{mail}{}{mail}", mask_text("AWS のアクセスキー")),
            ),
            ("語4111 1111 1111 1111%41 後", format!("語{card}%41 後")),
            (
                "xoxb-1234\u{1b}[31mabcdef-4111 1111 1111 1111",
                format!("{} {card}", mask_text("Slack のトークン")),
            ),
            ("\u{1b}[32mKEY\u{1b}[0m 後", format!("{secret} 後")),
            (
                "SPLIT\u{1b}7J1234567LSLACK-abcdef 後",
                format!(
                    "{} {} 後",
                    mask_text("AWS のアクセスキー"),
                    mask_text("Slack のトークン")
                ),
            ),
            ("KEY\u{1b}(AWSSLACK-abcdef 後", format!("{secret} 後")),
            // 鍵にメールの名前がつながって、ホストのすぐ隣も伏字になるもの。
            (
                "=3DKEY%0A@corp.co.jp.03-1234-5678",
                format!("=3D{secret}{mail}.{phone}"),
            ),
            (
                "=3DSLACKtaro@corp.co.jp.03-1234-5678",
                format!("=3D{}{mail}.{phone}", mask_text("Slack のトークン")),
            ),
            (
                "a-b@corp.co.jp.KEY@kaisha.co.jp",
                format!("{mail}{secret}{mail}"),
            ),
        ] {
            let text = tidy(
                &text
                    .replace("KEY", &key())
                    .replace("AWS", &aws)
                    .replace("SLACK", &slack)
                    .replace("SPLIT", &aws[..13]),
            );
            assert_eq!(hide_words(text.split(' ')), want, "{text:?}");
        }
    }

    #[test]
    fn a_word_at_the_cut_is_dropped() {
        assert_eq!(clip("短い", 5), "短い");
        assert_eq!(clip("前の文 ghp_a1B2c3", 9), "前の文 …");
        assert_eq!(clip("あいうえお", 3), "あいう…");
        assert_eq!(tidy(" a\u{200b}b\n\tc "), "ab c");
        assert_eq!(tidy(" \u{1b}\n\u{1b}"), "");
    }
}
