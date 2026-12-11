//! Vault の書類から、frontmatter・リンク・タグを読み出す。決まりは `deck_api` の `vault.rs` の
//! 冒頭の「検索・リンク・タグ」。

/// バックリンクに付ける、リンクを書いた行の長さ（文字）の上限。
const CONTEXT_MAX_CHARS: usize = 120;

/// frontmatter（頭の `---` で挟んだ部分）。
pub(super) struct Frontmatter {
    /// `(キー, 値, 行)`。`key: [a, b]` と `- a` の並びは、値1つずつに分ける。
    items: Vec<(String, String, u32)>,
    /// 閉じる `---` の行（1から）。
    pub(super) end_line: u32,
}

impl Frontmatter {
    /// `keys` のどれかのキーの値（空でないもの）と行。
    pub(super) fn values<'a>(
        &'a self,
        keys: &'a [&str],
    ) -> impl Iterator<Item = (&'a str, u32)> + 'a {
        self.items
            .iter()
            .filter(|(key, value, _)| keys.contains(&key.as_str()) && !value.is_empty())
            .map(|(_, value, line)| (value.as_str(), *line))
    }
}

fn unquote(text: &str) -> String {
    text.trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .to_string()
}

/// 頭の frontmatter を読む。閉じていなければ `None`。キーは行の頭から書いたもの（字下げなし）だけ。
pub(super) fn frontmatter(text: &str) -> Option<Frontmatter> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return None;
    }
    let mut items = Vec::new();
    let mut list_key: Option<String> = None;
    for (index, line) in lines.enumerate() {
        let number = u32::try_from(index + 2).unwrap_or(u32::MAX);
        let line = line.trim_end();
        if line == "---" || line == "..." {
            return Some(Frontmatter {
                items,
                end_line: number,
            });
        }
        if let Some(key) = &list_key {
            if let Some(item) = line.trim_start().strip_prefix("- ") {
                items.push((key.clone(), unquote(item), number));
                continue;
            }
            list_key = None;
        }
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_string();
        let rest = rest.trim();
        if rest.is_empty() {
            list_key = Some(key);
        } else if let Some(inner) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            for item in inner.split(',') {
                items.push((key.clone(), unquote(item), number));
            }
        } else {
            items.push((key, unquote(rest), number));
        }
    }
    None
}

/// リンクの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinkKind {
    /// `[[名前]]`。先はファイルの集まりで決まる。
    Wiki,
    /// Markdown の `[文字](パス)`。先は書いた書類の場所で決まる。
    Path,
}

impl LinkKind {
    pub(super) fn code(self) -> i64 {
        match self {
            LinkKind::Wiki => 0,
            LinkKind::Path => 1,
        }
    }

    pub(super) fn from_code(code: i64) -> Self {
        match code {
            1 => LinkKind::Path,
            _ => LinkKind::Wiki,
        }
    }
}

/// 書いてあるリンク1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawLink {
    pub(super) kind: LinkKind,
    /// 書いてあるリンク先。
    pub(super) raw: String,
    /// 先を探す鍵。`Wiki` は名前（見出しと表示を除く）、`Path` は企画のフォルダから見たパス。
    pub(super) key: String,
    pub(super) line: u32,
    pub(super) context: String,
}

/// 書類から読み出したリンクとタグ。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Parsed {
    pub(super) links: Vec<RawLink>,
    /// `(タグ, 行)`。書いてある順で、重なることがある。
    pub(super) tags: Vec<(String, u32)>,
}

/// Markdown の書類 `source`（企画のフォルダから見たパス）の本文から、リンクとタグを読み出す。
pub(super) fn parse(source: &str, text: &str) -> Parsed {
    let mut parsed = Parsed::default();
    let mut skip_until = 0;
    if let Some(front) = frontmatter(text) {
        skip_until = front.end_line;
        for (value, line) in front.values(&["tags", "tag"]) {
            for tag in value.split(|c: char| c == ',' || c.is_whitespace()) {
                let tag = tag.trim().trim_start_matches('#').trim_end_matches('/');
                if !tag.is_empty() {
                    parsed.tags.push((tag.to_string(), line));
                }
            }
        }
    }
    let mut fence: Option<(char, usize)> = None;
    for (index, line) in text.lines().enumerate() {
        let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        if number <= skip_until {
            continue;
        }
        let trimmed = line.trim_start();
        if line.len() - trimmed.len() <= 3
            && let Some((mark, count)) = fence_of(trimmed)
        {
            match fence {
                None => fence = Some((mark, count)),
                Some((open, need))
                    if open == mark
                        && count >= need
                        && trimmed.trim_start_matches(mark).trim().is_empty() =>
                {
                    fence = None
                }
                Some(_) => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let clean = without_inline_code(line);
        let context = context_of(line);
        // 同じ行の2種類のリンクを、書いてある位置の順に並べる。
        let mut found = Vec::new();
        scan_wiki(&clean, number, &context, &mut found);
        scan_paths(source, &clean, number, &context, &mut found);
        found.sort_by_key(|(at, _)| *at);
        parsed.links.extend(found.into_iter().map(|(_, link)| link));
        scan_tags(&clean, number, &mut parsed.tags);
    }
    parsed
}

/// コードブロックの柵（```` ``` ```` か `~~~` を3つ以上）。
fn fence_of(line: &str) -> Option<(char, usize)> {
    let mark = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let count = line.chars().take_while(|c| *c == mark).count();
    (count >= 3).then_some((mark, count))
}

/// インラインのコード（同じ数のバッククォートで挟んだ部分）を空白にする。
fn without_inline_code(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = chars.clone();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '`' {
            i += 1;
            continue;
        }
        let run = chars[i..].iter().take_while(|c| **c == '`').count();
        let mut j = i + run;
        let mut closed = None;
        while j < chars.len() {
            if chars[j] == '`' {
                let other = chars[j..].iter().take_while(|c| **c == '`').count();
                if other == run {
                    closed = Some(j + other);
                    break;
                }
                j += other;
            } else {
                j += 1;
            }
        }
        match closed {
            Some(end) => {
                out[i..end].iter_mut().for_each(|c| *c = ' ');
                i = end;
            }
            None => i += run,
        }
    }
    out.into_iter().collect()
}

fn context_of(line: &str) -> String {
    let line = line.trim();
    match line.char_indices().nth(CONTEXT_MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

/// `[[名前]]`（`![[…]]`・`[[名前|表示]]`・`[[名前#見出し]]` も）。
fn scan_wiki(line: &str, number: u32, context: &str, out: &mut Vec<(usize, RawLink)>) {
    let mut from = 0;
    while let Some(found) = line[from..].find("[[") {
        let start = from + found;
        let after = &line[start + 2..];
        let Some(end) = after.find("]]") else {
            return;
        };
        let inner = &after[..end];
        from = start + 2 + end + 2;
        let raw = inner.split('|').next().unwrap_or("").trim();
        let name = raw.split(['#', '^']).next().unwrap_or("").trim();
        if name.is_empty() || name.contains('[') {
            continue;
        }
        out.push((
            start,
            RawLink {
                kind: LinkKind::Wiki,
                raw: raw.to_string(),
                key: name.to_string(),
                line: number,
                context: context.to_string(),
            },
        ));
    }
}

/// Markdown の `[文字](パス)`（`![…](…)` も）。外のリンク（`scheme:` で始まるもの）と、ページの中の
/// `#見出し` だけのものは数えない。
fn scan_paths(
    source: &str,
    line: &str,
    number: u32,
    context: &str,
    out: &mut Vec<(usize, RawLink)>,
) {
    let mut from = 0;
    while let Some(found) = line[from..].find("](") {
        let open = from + found;
        from = open + 2;
        if !line[..open].contains('[') {
            continue;
        }
        let target = &line[open + 2..];
        let raw = if let Some(inner) = target.strip_prefix('<') {
            match inner.find('>') {
                Some(end) => &inner[..end],
                None => continue,
            }
        } else {
            let end = target.find(')').unwrap_or(target.len());
            target[..end].split_whitespace().next().unwrap_or("")
        };
        if raw.is_empty() || raw.starts_with('#') || has_scheme(raw) {
            continue;
        }
        let bare = raw.split(['#', '?']).next().unwrap_or("");
        let Some(key) = resolve_relative(source, &percent_decode(bare)) else {
            continue;
        };
        out.push((
            open,
            RawLink {
                kind: LinkKind::Path,
                raw: raw.to_string(),
                key,
                line: number,
                context: context.to_string(),
            },
        ));
    }
}

/// `http:`・`mailto:` のように、`英字` で始まる scheme と `:` が頭にあるか。
fn has_scheme(target: &str) -> bool {
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `%XX` を戻す。UTF-8 として読めなければそのまま。
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// 書類 `source` から見た `target` を、企画のフォルダから見たパスにする。`/` で始まれば企画のフォルダから。
/// 企画のフォルダの外へ出れば `None`。
pub(super) fn resolve_relative(source: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = match target.strip_prefix('/') {
        Some(_) => Vec::new(),
        None => dir_of(source)
            .split('/')
            .filter(|p| !p.is_empty())
            .collect(),
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// パスのフォルダの部分（`a/b/c.md` → `a/b`、`c.md` → ``）。
pub(super) fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// 本文の `#タグ`。行の頭か空白のあとの `#` に、文字・数字・`_`・`-`・`/` が続くもの。数字だけは数えない。
fn scan_tags(line: &str, number: u32, out: &mut Vec<(String, u32)>) {
    let mut previous: Option<char> = None;
    for (index, c) in line.char_indices() {
        if c == '#' && previous.is_none_or(char::is_whitespace) {
            let rest = &line[index + 1..];
            let len: usize = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))
                .map(char::len_utf8)
                .sum();
            let tag = rest[..len].trim_end_matches('/');
            if !tag.is_empty() && !tag.chars().all(|c| c.is_ascii_digit()) {
                out.push((tag.to_string(), number));
            }
        }
        previous = Some(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(parsed: &Parsed) -> Vec<(LinkKind, &str, u32)> {
        parsed
            .links
            .iter()
            .map(|l| (l.kind, l.key.as_str(), l.line))
            .collect()
    }

    #[test]
    fn frontmatter_lists_and_scalars() {
        let text = "---\ntitle: 案\ntags: [設計, \"vault\"]\ntrack:\n  - a\n  - 'b'\n---\n本文\n";
        let front = frontmatter(text).unwrap();
        assert_eq!(front.end_line, 7);
        let tags: Vec<_> = front.values(&["tags"]).collect();
        assert_eq!(tags, [("設計", 3), ("vault", 3)]);
        let tracks: Vec<_> = front.values(&["track", "tracks"]).map(|v| v.0).collect();
        assert_eq!(tracks, ["a", "b"]);
        assert!(frontmatter("---\ntags: x\n").is_none());
        assert!(frontmatter("tags: x\n").is_none());
    }

    #[test]
    fn wiki_and_markdown_links() {
        let text = "[[計画]] と [[sub/メモ|表示]] と ![[図.png]]\n\
                    [仕様](../spec/a%20b.md#節) [外](https://example.com) [頁](#見出し)\n\
                    [上の](/top.md) [逃げる](../../x.md) [[#見出しだけ]]\n";
        let parsed = parse("notes/day.md", text);
        assert_eq!(
            keys(&parsed),
            [
                (LinkKind::Wiki, "計画", 1),
                (LinkKind::Wiki, "sub/メモ", 1),
                (LinkKind::Wiki, "図.png", 1),
                (LinkKind::Path, "spec/a b.md", 2),
                (LinkKind::Path, "top.md", 3),
            ]
        );
        assert_eq!(parsed.links[1].raw, "sub/メモ");
        assert_eq!(parsed.links[3].raw, "../spec/a%20b.md#節");
    }

    #[test]
    fn tags_in_text_and_frontmatter() {
        let text = "---\ntags: 設計, 2026/12\n---\n# 見出し\n本文 #Vault と #進捗/週 #123 a#b\n\
                    url https://x.example/#frag (#カッコ) #末尾/\n";
        let parsed = parse("a.md", text);
        let tags: Vec<_> = parsed.tags.iter().map(|(t, l)| (t.as_str(), *l)).collect();
        assert_eq!(
            tags,
            [
                ("設計", 2),
                ("2026/12", 2),
                ("Vault", 5),
                ("進捗/週", 5),
                ("末尾", 6)
            ]
        );
    }

    #[test]
    fn code_is_not_scanned() {
        let text = "```rust\n[[中]] #中\n```\n`[[インライン]] #インライン` [[外]] #外\n~~~\n#中2\n";
        let parsed = parse("a.md", text);
        assert_eq!(keys(&parsed), [(LinkKind::Wiki, "外", 4)]);
        assert_eq!(parsed.tags, [("外".to_string(), 4)]);
    }

    #[test]
    fn relative_paths_stay_inside() {
        assert_eq!(
            resolve_relative("a/b.md", "c.md").as_deref(),
            Some("a/c.md")
        );
        assert_eq!(
            resolve_relative("a/b.md", "../c.md").as_deref(),
            Some("c.md")
        );
        assert_eq!(resolve_relative("a/b.md", "../../c.md"), None);
        assert_eq!(
            resolve_relative("a/b.md", "/x/./y.md").as_deref(),
            Some("x/y.md")
        );
        assert_eq!(percent_decode("a%20b%E6%97%A5"), "a b日");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%日本"), "%日本");
    }
}
