//! 中身を読んで、種類と、秘密に見える文字列を調べる。うっかり混ざったものを拾うためで、分けて書く、暗号にする、
//! などで隠したものは見つけられない。

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::ops::Range;

use deck_api::MAX_DIFF_LINE_CHARS;
use sha2::{Digest, Sha256};

use super::Stop;
use crate::redact::{
    PRIVATE_KEY, key_headers, mask_text, mid_word, secret_shapes, without_overlaps,
};
use crate::worktree_diff::BINARY_PROBE_BYTES;

/// 1つのファイルで調べる量（バイト）。
pub(super) const FILE_BYTES: u64 = 6 * 1024 * 1024;
/// ログインの値とみなす長さ。
const LOGIN_CHARS: usize = 20;

/// 秘密に見える文字列1つ。値は持たない。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Form {
    pub kind: &'static str,
    value: [u8; 32],
}

/// 全部のファイルを合わせた、調べる量と覚える形の数の残り。時間と覚える量が、写しの中身しだいで増えないように。
pub(super) struct Quota {
    pub bytes: u64,
    pub forms: usize,
}

impl Default for Quota {
    fn default() -> Self {
        Self {
            bytes: 64 * 1024 * 1024,
            forms: 10_000,
        }
    }
}

/// 中身を読んで分かったこと。
#[derive(Debug, Default)]
pub(super) struct Seen {
    pub binary: bool,
    pub not_utf8: bool,
    pub long_line: bool,
    /// `#!` で始まる。
    pub script: bool,
    pub forms: BTreeMap<Form, u32>,
    pub login: bool,
    /// 上限で、全部は調べていない。
    pub unchecked: bool,
}

impl Seen {
    pub(super) fn read(from: impl Read, login: &[String], quota: &mut Quota) -> io::Result<Self> {
        let room = FILE_BYTES.min(quota.bytes);
        let mut bytes = Vec::new();
        from.take(room + 1).read_to_end(&mut bytes)?;
        let unchecked = bytes.len() as u64 > room;
        if unchecked {
            bytes.truncate(room as usize);
            // 途中で切れた形を、別の値と数えない。
            if let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') {
                bytes.truncate(end + 1);
            }
        }
        quota.bytes -= bytes.len() as u64;
        let text = String::from_utf8_lossy(&bytes);
        let long = |line: &str| line.chars().nth(MAX_DIFF_LINE_CHARS as usize).is_some();
        let mut seen = Self {
            binary: bytes[..bytes.len().min(BINARY_PROBE_BYTES)].contains(&0),
            not_utf8: matches!(text, std::borrow::Cow::Owned(_)),
            long_line: text.split('\n').any(long),
            // `#![` は Rust の属性。
            script: text.starts_with("#!") && !text.starts_with("#!["),
            forms: BTreeMap::new(),
            login: has_login(&text, login),
            unchecked,
        };
        for (value, kind) in counted(&text) {
            let value = Sha256::digest(value).into();
            let form = Form { kind, value };
            if let Some(count) = seen.forms.get_mut(&form) {
                *count += 1;
            } else if quota.forms > 0 {
                quota.forms -= 1;
                seen.forms.insert(form, 1);
            } else {
                seen.unchecked = true;
                break;
            }
        }
        Ok(seen)
    }

    /// 行ごとに伏せられるか。何行にもわたる鍵と、途中で切って見せる行の中のものは、伏せそこなう。
    pub(super) fn can_mask(&self) -> bool {
        !self.unchecked
            && (self.forms.is_empty()
                || !self.long_line && self.forms.keys().all(|form| form.kind != PRIVATE_KEY))
    }
}

/// 秘密に見える文字列の範囲と種類。[`crate::redact`] の表に、取り込みだけの形を足す（試験の見本に多い形なので、
/// merge の前の検査も使う共通の表には入れない）。重なりは除かない。
fn ranges(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut found = secret_shapes(text);
    found.extend(shaped(text, "eyJ", jwt).map(|range| (range, "JWT")));
    found.extend(shaped(text, "sk-", api_key).map(|range| (range, "API キー")));
    found
}

/// 数えるもの。終わりの行がない鍵の範囲は文の終わりまで続くので、その中のトークンと別の鍵の頭も数える。
fn counted(text: &str) -> impl Iterator<Item = (&str, &'static str)> {
    let (keys, tokens): (Vec<_>, Vec<_>) = ranges(text)
        .into_iter()
        .partition(|(_, kind)| *kind == PRIVATE_KEY);
    // 終わりの行がない鍵は、頭の行だけで数えないと、別の所を直しただけで変わる。
    let whole = keys
        .into_iter()
        .filter(|(range, _)| text[range.clone()].trim_end().ends_with('-'));
    let heads = key_headers(text).map(|range| (range, PRIVATE_KEY));
    without_overlaps(tokens)
        .into_iter()
        .chain(whole)
        .chain(heads)
        .map(|(range, kind)| (&text[range], kind))
}

fn has_login(text: &str, login: &[String]) -> bool {
    login.iter().any(|value| text.contains(value.as_str()))
}

/// 名前（かリンクの指す先）に秘密があれば、取り込めないわけ。
pub(super) fn in_name(name: &str, login: &[String]) -> Vec<Stop> {
    let kinds: BTreeSet<&str> = ranges(name).into_iter().map(|(_, kind)| kind).collect();
    let secrets = kinds.into_iter().map(|kind| Stop::Secret(kind.into()));
    secrets
        .chain(has_login(name, login).then_some(Stop::Login))
        .collect()
}

/// [`in_name`] で見つけたものを伏せた名前。
pub(super) fn masked_name(name: &str, login: &[String]) -> String {
    let mut name = name.to_string();
    for value in login {
        name = name.replace(value.as_str(), &mask_text("ログインの値"));
    }
    masked(&name)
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
    for (range, kind) in without_overlaps(ranges(line)) {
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
