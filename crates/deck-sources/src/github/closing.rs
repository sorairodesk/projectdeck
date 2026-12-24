//! PR の本文の `Closes #番号` を読む（#1485）。
//!
//! GitHub は、既定の枝（main）以外に向けた PR の `Closes` を「閉じる Issue」に数えない。develop 向けの PR でも
//! Track につなげるように、本文からも読む。書き方は GitHub に合わせる。
//!
//! - 語は [`WORDS`]（大文字と小文字は区別しない、後ろに `:` があってもよい）。1つの語は、すぐ後ろの Issue
//!   1つだけを指す（`Closes #1, #2` は #1 だけ）。
//! - Issue は `#12`・`owner/repo#12`・Issue の URL。ほかのリポジトリを指すものは読まない。
//! - 読むのは、本文で最初に閉じると書いた1つだけ（`Refs` と同じ）。1つの PR を2つの Issue の作業に付けると、PR の
//!   link は1つの Track にしか付かないので、もう片方の Track が merge のあとも終わらない。
//! - 例や引用として書いたものは読まない：コードの囲み、行の中のコード、引用（`>` と `<blockquote>`。更新の PR に
//!   貼られる、ほかのリポジトリの変更の一覧など）、HTML のコメント（ひな形の説明）。Markdown のすべては読まない：
//!   4字下げのコード、`<pre>`・`<code>`、属性の付いた `<blockquote>`、行をまたぐ行の中のコードは、ふつうの文として
//!   読む。

use deck_api::RepoRef;

const WORDS: [&str; 9] = [
    "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
];

/// 除いた所に置く字。前後の語と番号がつながって読まれないように、空白にはしない。
const CUT: &str = "`";

/// 本文が最初に閉じると書いている、`repo` の Issue の番号。
pub(super) fn first_closing(repo: &RepoRef, body: &str) -> Option<u32> {
    let text = prose(&body.to_ascii_lowercase());
    let name = format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase();
    let heads = [
        "#".to_owned(),
        format!("{name}#"),
        format!("https://github.com/{name}/issues/"),
    ];
    let mut first: Option<(usize, u32)> = None;
    for word in WORDS {
        for (start, _) in text.match_indices(word) {
            if text[..start].ends_with(joins_a_word) {
                continue;
            }
            let rest = &text[start + word.len()..];
            let rest = rest.strip_prefix(':').unwrap_or(rest);
            let target = rest.trim_start_matches([' ', '\t']);
            if target.len() == rest.len() {
                continue;
            }
            let issue = heads
                .iter()
                .find_map(|head| number(target.strip_prefix(head)?));
            if let Some(issue) = issue
                && first.is_none_or(|(at, _)| start < at)
            {
                first = Some((start, issue));
            }
        }
    }
    first.map(|(_, issue)| issue)
}

/// 頭の番号。後ろに字が続くもの（`#12a`）は番号ではない。
fn number(text: &str) -> Option<u32> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    if text[end..].starts_with(joins_a_word) {
        return None;
    }
    text[..end].parse().ok()
}

fn joins_a_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// 本文から、例や引用として書いた所を除いた文。
fn prose(body: &str) -> String {
    let mut kept = String::new();
    // 開いているコードの囲みの字と長さ。
    let mut fence: Option<(char, usize)> = None;
    let mut comment = false;
    for line in body.lines() {
        let line = match (comment, line.split_once("-->")) {
            (false, _) => line,
            (true, Some((_, after))) => after,
            (true, None) => continue,
        };
        comment = false;
        kept.push('\n');
        // 囲みの中の `- ` は、箇条書きの印ではない。
        let text = if fence.is_some() {
            line.trim_start()
        } else {
            after_list_mark(line)
        };
        let mark = text.chars().next().filter(|c| matches!(c, '`' | '~'));
        let long = mark.map_or(0, |mark| text.chars().take_while(|c| *c == mark).count());
        if let Some((open, length)) = fence {
            // 後ろに字のある行は、囲みを閉じない。
            if mark == Some(open) && long >= length && text[long..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        // ` の囲みを始める行は、後ろに ` を持たない（持てば行の中のコード）。
        if let Some(mark) = mark
            && long >= 3
            && !(mark == '`' && text[long..].contains('`'))
        {
            fence = Some((mark, long));
            continue;
        }
        if text.starts_with('>') {
            continue;
        }
        let line = without_code_spans(line);
        let (shown, open) = without_blocks(&line, "<!--", "-->");
        kept.push_str(&shown);
        comment = open;
    }
    without_blocks(&kept, "<blockquote>", "</blockquote>").0
}

/// 字下げと、箇条書きの印（`- `・`1. ` など）を外した行。
fn after_list_mark(line: &str) -> &str {
    let mut text = line.trim_start();
    loop {
        let digits = text.trim_start_matches(|c: char| c.is_ascii_digit());
        let mark = if digits.len() < text.len() {
            digits.strip_prefix(['.', ')'])
        } else {
            text.strip_prefix(['-', '*', '+'])
        };
        match mark.filter(|rest| rest.starts_with([' ', '\t'])) {
            Some(rest) => text = rest.trim_start(),
            None => return text,
        }
    }
}

/// 行の中のコード（同じ数の ` で囲んだ所）を除く。閉じていない ` は、ただの字とする。
fn without_code_spans(line: &str) -> String {
    let mut kept = String::new();
    let mut rest = line;
    while let Some(at) = rest.find('`') {
        let long = ticks(&rest[at..]);
        let inner = &rest[at + long..];
        kept.push_str(&rest[..at]);
        kept.push_str(CUT);
        rest = span_end(inner, long).map_or(inner, |end| &inner[end..]);
    }
    kept.push_str(rest);
    kept
}

/// `text` の中の、ちょうど `long` 個並んだ ` の終わりの位置。
fn span_end(text: &str, long: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(next) = text[at..].find('`') {
        let run = ticks(&text[at + next..]);
        at += next + run;
        if run == long {
            return Some(at);
        }
    }
    None
}

fn ticks(text: &str) -> usize {
    text.len() - text.trim_start_matches('`').len()
}

/// `open` から次の `close` までを除いた文と、閉じていない `open` があって終わりまで除いたか。
fn without_blocks(text: &str, open: &str, close: &str) -> (String, bool) {
    let mut kept = String::new();
    let mut rest = text;
    while let Some((before, inner)) = rest.split_once(open) {
        kept.push_str(before);
        kept.push_str(CUT);
        let Some((_, after)) = inner.split_once(close) else {
            return (kept, true);
        };
        rest = after;
    }
    kept.push_str(rest);
    (kept, false)
}
