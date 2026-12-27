//! 中身を読んで、種類と、秘密に見える文字列を調べる。うっかり混ざったものを拾うためで、分けて書く、暗号にする、
//! などで隠したものは見つけられない。

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read};
use std::ops::Range;

use deck_api::MAX_DIFF_LINE_CHARS;
use sha2::{Digest, Sha256};

use crate::redact::{PRIVATE_KEY, mask_text, mid_word, secret_shapes, without_overlaps};
use crate::worktree_diff::BINARY_PROBE_BYTES;

/// 一度に読む量。続きは、行の終わりまで読む。
const PIECE: u64 = 4 * 1024 * 1024;
/// 行の終わりを探して読み足す量の上限。
const REST_OF_LINE: u64 = 64 * 1024 * 1024;
/// ログインの値とみなす長さ。
const LOGIN_CHARS: usize = 20;

/// 秘密に見える文字列1つ。値は持たない。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Form {
    pub kind: &'static str,
    value: [u8; 32],
}

/// 中身を読んで分かったこと。
#[derive(Debug, Default)]
pub(super) struct Seen {
    pub binary: bool,
    pub not_utf8: bool,
    pub long_line: bool,
    pub forms: BTreeMap<Form, u32>,
    pub login: bool,
}

impl Seen {
    pub(super) fn read(from: impl Read, login: &[String]) -> io::Result<Self> {
        let mut from = BufReader::new(from);
        let mut seen = Self::default();
        let mut piece = Vec::new();
        let mut first = true;
        loop {
            piece.clear();
            (&mut from).take(PIECE).read_to_end(&mut piece)?;
            if piece.is_empty() {
                return Ok(seen);
            }
            if piece.last() != Some(&b'\n') {
                (&mut from)
                    .take(REST_OF_LINE)
                    .read_until(b'\n', &mut piece)?;
            }
            if std::mem::take(&mut first) {
                seen.binary = piece[..piece.len().min(BINARY_PROBE_BYTES)].contains(&0);
            }
            seen.add(&piece, login);
        }
    }

    fn add(&mut self, piece: &[u8], login: &[String]) {
        let text = String::from_utf8_lossy(piece);
        self.not_utf8 |= matches!(text, std::borrow::Cow::Owned(_));
        let long = |line: &str| line.chars().nth(MAX_DIFF_LINE_CHARS as usize).is_some();
        self.long_line |= text.split('\n').any(long);
        self.login |= login.iter().any(|value| text.contains(value.as_str()));
        for (range, kind) in ranges(&text) {
            let mut value = &text[range];
            // 終わりの行がない鍵は、文の終わりまでが範囲になる。頭の行だけで数えないと、別の所を直しただけで変わる。
            if kind == PRIVATE_KEY && !value.trim_end().ends_with('-') {
                value = value.lines().next().unwrap_or_default();
            }
            let value = Sha256::digest(value).into();
            *self.forms.entry(Form { kind, value }).or_default() += 1;
        }
    }

    /// 行ごとに伏せられるか。何行にもわたる鍵と、途中で切って見せる行の中のものは、伏せそこなう。
    pub(super) fn can_mask(&self) -> bool {
        self.forms.is_empty()
            || !self.long_line && self.forms.keys().all(|form| form.kind != PRIVATE_KEY)
    }
}

/// 秘密に見える文字列の範囲と種類。[`crate::redact`] の表に、取り込みだけの形を足す（試験の見本に多い形なので、
/// merge の前の検査も使う共通の表には入れない）。
fn ranges(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut found = secret_shapes(text);
    found.extend(shaped(text, "eyJ", jwt).map(|range| (range, "JWT")));
    found.extend(shaped(text, "sk-", api_key).map(|range| (range, "API キー")));
    without_overlaps(found)
}

/// `head` で始まり、`ends` が長さを認めたもの。
fn shaped<'a>(
    text: &'a str,
    head: &'static str,
    ends: fn(&str) -> Option<usize>,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut done = 0;
    text.match_indices(head).filter_map(move |(at, _)| {
        if at < done || mid_word(&text[..at]) {
            return None;
        }
        let body = &text[at..];
        let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
        let body = &body[..body.find(|c| !is_part(c)).unwrap_or(body.len())];
        // 認めなかったものも、続きの中から探し直さない（同じ頭が並ぶ長い文で、時間がかかる）。
        done = at + body.len();
        ends(body).map(|len| at..at + len)
    })
}

fn jwt(body: &str) -> Option<usize> {
    let parts: Vec<&str> = body.split('.').take(3).collect();
    let whole = parts.len() == 3 && parts.iter().all(|part| part.len() >= 10);
    whole.then_some(body.len())
}

/// `sk-` で始まる名前（CSS のクラスなど）を外すため、長さのほかに、大文字と数字が混ざるかを見る。
fn api_key(body: &str) -> Option<usize> {
    let body = body.split('.').next().unwrap_or_default();
    let mixed = body.contains(|c: char| c.is_ascii_uppercase())
        && body.contains(|c: char| c.is_ascii_digit());
    (mixed && body.len() >= 35).then_some(body.len())
}

/// 1行の、秘密に見える文字列を伏せる。
pub(super) fn masked(line: &str) -> String {
    let mut out = String::new();
    let mut from = 0;
    for (range, kind) in ranges(line) {
        out.push_str(&line[from..range.start]);
        out.push_str(&mask_text(kind));
        from = range.end;
    }
    out.push_str(&line[from..]);
    out
}

/// `value` の中の長い文字列を、全部 `out` に足す。
pub(super) fn long_texts(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) if text.chars().count() >= LOGIN_CHARS => {
            out.push(text.clone());
        }
        serde_json::Value::Array(items) => items.iter().for_each(|item| long_texts(item, out)),
        serde_json::Value::Object(items) => items.values().for_each(|item| long_texts(item, out)),
        _ => {}
    }
}
