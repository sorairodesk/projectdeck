//! Markdown の解析。Issue と PR の本文、会話の発言、入力欄のプレビューで使う。
//! 解析は pulldown-cmark（CommonMark と GFM の表、取り消し線、タスクリスト）に任せ、
//! ここでは画面に出してよい形の木（[`Block`]、[`Inline`]）に直す。
//!
//! 安全のため、HTML は解釈せず文字のまま出す。リンクの行き先は `http`、`https`、`mailto` だけを開き、
//! 画像は取りに行かずリンクにする。木には HTML や生の属性を持たせないので、描画側で XSS は起きない。

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag};
use std::iter::Peekable;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Code(String),
    /// 改行（行末の改行も見た目の改行にする。チャット向け）。
    Break,
    Emphasis(Vec<Inline>),
    Strong(Vec<Inline>),
    Strike(Vec<Inline>),
    /// 開いてよい行き先（`http`、`https`、`mailto`）だけが入る。
    Link {
        href: String,
        children: Vec<Inline>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// タスクリストの項目なら、済んでいるか。
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Paragraph(Vec<Inline>),
    /// 1〜6。
    Heading(u8, Vec<Inline>),
    Quote(Vec<Block>),
    List {
        /// 番号つきの列なら最初の番号。
        start: Option<u64>,
        items: Vec<Item>,
    },
    Code {
        lang: Option<String>,
        body: String,
    },
    Table {
        align: Vec<Align>,
        head: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Rule,
}

type Events<'a> = Peekable<Parser<'a>>;

/// 入れ子（引用・リスト・強調）をたどる深さの上限。これより深い分は平らな文字にする。
/// 数 KB の `> > > …` で再帰が深くなり、スタックが溢れて画面が止まるのを防ぐ。
const MAX_DEPTH: usize = 32;

/// 閉じ（`End`）まで、中の入れ子を数えながら読み捨て、文字だけを平らに取り出す。
fn flatten(events: &mut Events) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    for event in events.by_ref() {
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                push_text(&mut out, &text)
            }
            Event::Code(code) => push_text(&mut out, &code),
            Event::SoftBreak | Event::HardBreak => out.push(Inline::Break),
            _ => {}
        }
    }
    out
}

/// 行の中の入れ子を読む。深すぎるときは平らにする。
fn nested(events: &mut Events, depth: usize) -> Vec<Inline> {
    if depth >= MAX_DEPTH {
        flatten(events)
    } else {
        inlines(events, depth + 1)
    }
}

pub fn parse(source: &str) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut events = Parser::new_ext(source, options).peekable();
    let mut blocks = blocks(&mut events, 0);
    for block in &mut blocks {
        linkify_block(block);
    }
    blocks
}

/// 開いてよいリンク先か。`javascript:` や `data:` と、サービスの中を指す相対の指定は開かない。
/// API から来た外部 URL をリンク先にする。開いてよい形でなければ `#` に落とす。
pub fn safe_external(url: String) -> String {
    if safe_href(&url) { url } else { "#".to_owned() }
}

pub fn safe_href(href: &str) -> bool {
    let lower = href.trim().to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

fn push_text(out: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(Inline::Text(last)) => last.push_str(text),
        _ => out.push(Inline::Text(text.to_string())),
    }
}

/// 閉じ（`End`）まで読んで、ブロックの並びにする。閉じは読み捨てる。
fn blocks(events: &mut Events, depth: usize) -> Vec<Block> {
    let mut out = Vec::new();
    // 行の長さが短い列では、段落の印がなく文が直接来る。その文はひとまとめにして段落にする。
    let mut loose = Vec::new();
    fn flush(out: &mut Vec<Block>, loose: &mut Vec<Inline>) {
        if !loose.is_empty() {
            out.push(Block::Paragraph(std::mem::take(loose)));
        }
    }
    while let Some(event) = events.next() {
        match event {
            Event::End(_) => break,
            Event::Start(Tag::Paragraph) => {
                flush(&mut out, &mut loose);
                out.push(Block::Paragraph(inlines(events, depth)));
            }
            Event::Start(Tag::Heading { level, .. }) => {
                flush(&mut out, &mut loose);
                out.push(Block::Heading(heading_level(level), inlines(events, depth)));
            }
            Event::Start(Tag::BlockQuote(_)) => {
                flush(&mut out, &mut loose);
                if depth >= MAX_DEPTH {
                    out.push(Block::Paragraph(flatten(events)));
                } else {
                    out.push(Block::Quote(blocks(events, depth + 1)));
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                flush(&mut out, &mut loose);
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                        .next()
                        .filter(|lang| !lang.is_empty())
                        .map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                let mut body = String::new();
                for event in events.by_ref() {
                    match event {
                        Event::Text(text) => body.push_str(&text),
                        Event::End(_) => break,
                        _ => {}
                    }
                }
                if body.ends_with('\n') {
                    body.pop();
                }
                out.push(Block::Code { lang, body });
            }
            Event::Start(Tag::List(start)) => {
                flush(&mut out, &mut loose);
                if depth >= MAX_DEPTH {
                    out.push(Block::Paragraph(flatten(events)));
                } else {
                    out.push(list(events, start, depth + 1));
                }
            }
            Event::Start(Tag::Table(align)) => {
                flush(&mut out, &mut loose);
                out.push(table(events, &align, depth));
            }
            Event::Rule => {
                flush(&mut out, &mut loose);
                out.push(Block::Rule);
            }
            // 生の HTML のブロックは、解釈せず文字のまま、行を保って出す。
            Event::Start(Tag::HtmlBlock) => {
                flush(&mut out, &mut loose);
                let mut html = String::new();
                for event in events.by_ref() {
                    match event {
                        Event::Html(text) | Event::Text(text) => html.push_str(&text),
                        Event::End(_) => break,
                        _ => {}
                    }
                }
                let mut lines = Vec::new();
                for (i, line) in html.trim_end_matches('\n').split('\n').enumerate() {
                    if i > 0 {
                        lines.push(Inline::Break);
                    }
                    push_text(&mut lines, line);
                }
                out.push(Block::Paragraph(lines));
            }
            other => inline_event(other, events, &mut loose, depth),
        }
    }
    flush(&mut out, &mut loose);
    out
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn list(events: &mut Events, start: Option<u64>, depth: usize) -> Block {
    let mut items = Vec::new();
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::Item) => {
                // 項目の間に空行があると、タスクの印は段落の中に来る。
                let mut task = None;
                let mut first = None;
                match events.peek() {
                    Some(Event::TaskListMarker(done)) => {
                        task = Some(*done);
                        events.next();
                    }
                    Some(Event::Start(Tag::Paragraph)) => {
                        events.next();
                        if let Some(Event::TaskListMarker(done)) = events.peek() {
                            task = Some(*done);
                            events.next();
                        }
                        first = Some(Block::Paragraph(inlines(events, depth)));
                    }
                    _ => {}
                }
                let mut item_blocks: Vec<Block> = first.into_iter().collect();
                item_blocks.extend(blocks(events, depth));
                items.push(Item {
                    task,
                    blocks: item_blocks,
                });
            }
            Event::End(_) => break,
            _ => {}
        }
    }
    Block::List { start, items }
}

fn table(events: &mut Events, align: &[Alignment], depth: usize) -> Block {
    let align = align
        .iter()
        .map(|align| match align {
            Alignment::None => Align::None,
            Alignment::Left => Align::Left,
            Alignment::Center => Align::Center,
            Alignment::Right => Align::Right,
        })
        .collect();
    let mut head = Vec::new();
    let mut rows = Vec::new();
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::TableHead) => head = cells(events, depth),
            Event::Start(Tag::TableRow) => rows.push(cells(events, depth)),
            Event::End(_) => break,
            _ => {}
        }
    }
    Block::Table { align, head, rows }
}

fn cells(events: &mut Events, depth: usize) -> Vec<Vec<Inline>> {
    let mut cells = Vec::new();
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::TableCell) => cells.push(inlines(events, depth)),
            Event::End(_) => break,
            _ => {}
        }
    }
    cells
}

/// 閉じ（`End`）まで読んで、行の中の要素にする。閉じは読み捨てる。
fn inlines(events: &mut Events, depth: usize) -> Vec<Inline> {
    let mut out = Vec::new();
    while let Some(event) = events.next() {
        if matches!(event, Event::End(_)) {
            break;
        }
        inline_event(event, events, &mut out, depth);
    }
    out
}

fn inline_event(event: Event, events: &mut Events, out: &mut Vec<Inline>, depth: usize) {
    match event {
        Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => push_text(out, &text),
        Event::Code(code) => out.push(Inline::Code(code.to_string())),
        Event::SoftBreak | Event::HardBreak => out.push(Inline::Break),
        Event::Start(Tag::Emphasis) => out.push(Inline::Emphasis(nested(events, depth))),
        Event::Start(Tag::Strong) => out.push(Inline::Strong(nested(events, depth))),
        Event::Start(Tag::Strikethrough) => out.push(Inline::Strike(nested(events, depth))),
        Event::Start(Tag::Link { dest_url, .. }) => {
            let children = nested(events, depth);
            link(out, &dest_url, children);
        }
        // 画像は取りに行かず、開けるリンクにする。
        Event::Start(Tag::Image { dest_url, .. }) => {
            let alt = nested(events, depth);
            let mut children = vec![Inline::Text("画像：".to_string())];
            if alt.is_empty() {
                // 行き先は、開けないときに link() が括弧で足す。
                children = vec![Inline::Text("画像".to_string())];
            } else {
                children.extend(alt);
            }
            link(out, &dest_url, children);
        }
        // ここで扱わない囲みは、中身だけを出す。
        Event::Start(_) => out.extend(nested(events, depth)),
        _ => {}
    }
}

fn link(out: &mut Vec<Inline>, href: &str, mut children: Vec<Inline>) {
    if safe_href(href) {
        out.push(Inline::Link {
            href: href.trim().to_string(),
            children,
        });
    } else {
        // 開けない行き先は、行き先を文字で見せる。
        out.append(&mut children);
        if !href.is_empty() {
            push_text(out, &format!("（{href}）"));
        }
    }
}

fn linkify_block(block: &mut Block) {
    match block {
        Block::Paragraph(inlines) | Block::Heading(_, inlines) => linkify(inlines),
        Block::Quote(blocks) => blocks.iter_mut().for_each(linkify_block),
        Block::List { items, .. } => items
            .iter_mut()
            .flat_map(|item| item.blocks.iter_mut())
            .for_each(linkify_block),
        Block::Table { head, rows, .. } => head
            .iter_mut()
            .chain(rows.iter_mut().flatten())
            .for_each(linkify),
        Block::Code { .. } | Block::Rule => {}
    }
}

/// 文字の中の `http://` と `https://` から始まる URL を、リンクにする。リンクの中とコードは触らない。
fn linkify(inlines: &mut Vec<Inline>) {
    let mut out = Vec::with_capacity(inlines.len());
    for inline in std::mem::take(inlines) {
        match inline {
            Inline::Text(text) => split_urls(&text, &mut out),
            Inline::Emphasis(mut children) => {
                linkify(&mut children);
                out.push(Inline::Emphasis(children));
            }
            Inline::Strong(mut children) => {
                linkify(&mut children);
                out.push(Inline::Strong(children));
            }
            Inline::Strike(mut children) => {
                linkify(&mut children);
                out.push(Inline::Strike(children));
            }
            other => out.push(other),
        }
    }
    *inlines = out;
}

fn split_urls(text: &str, out: &mut Vec<Inline>) {
    let mut rest = text;
    while let Some(at) = rest.find("http") {
        if !(rest[at..].starts_with("http://") || rest[at..].starts_with("https://")) {
            push_text(out, &rest[..at + 4]);
            rest = &rest[at + 4..];
            continue;
        }
        // 単語の途中（`xhttp://`）は、URL にしない。
        let url_end = rest[at..]
            .find(|c: char| !c.is_ascii_graphic() || matches!(c, '<' | '>' | '"' | '`'))
            .map_or(rest.len(), |end| at + end);
        let preceded = rest[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let url = trim_url(&rest[at..url_end]);
        if preceded || url.len() <= "https://".len() {
            let skip = at + url.len().max(1);
            push_text(out, &rest[..skip.min(rest.len())]);
            rest = &rest[skip.min(rest.len())..];
            continue;
        }
        push_text(out, &rest[..at]);
        out.push(Inline::Link {
            href: url.to_string(),
            children: vec![Inline::Text(url.to_string())],
        });
        rest = &rest[at + url.len()..];
    }
    push_text(out, rest);
}

/// 文の終わりの記号は、URL に含めない。`)` は、対の `(` が URL の中にあるときだけ残す。
fn trim_url(url: &str) -> &str {
    let mut url = url;
    loop {
        let trimmed = url.trim_end_matches(['.', ',', ']', ':', ';', '!', '?', '*', '\'']);
        let trimmed = if trimmed.ends_with(')')
            && trimmed.matches(')').count() > trimmed.matches('(').count()
        {
            &trimmed[..trimmed.len() - 1]
        } else {
            trimmed
        };
        if trimmed.len() == url.len() {
            return url;
        }
        url = trimmed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Inline {
        Inline::Text(s.to_string())
    }

    fn only_paragraph(source: &str) -> Vec<Inline> {
        match parse(source).as_slice() {
            [Block::Paragraph(inlines)] => inlines.clone(),
            other => panic!("段落1つのはずが {other:?}"),
        }
    }

    /// 木の中のリンクの行き先を全部集める。
    fn hrefs(blocks: &[Block]) -> Vec<String> {
        fn inline(inlines: &[Inline], out: &mut Vec<String>) {
            for item in inlines {
                match item {
                    Inline::Link { href, children } => {
                        out.push(href.clone());
                        inline(children, out);
                    }
                    Inline::Emphasis(c) | Inline::Strong(c) | Inline::Strike(c) => inline(c, out),
                    _ => {}
                }
            }
        }
        fn block(blocks: &[Block], out: &mut Vec<String>) {
            for b in blocks {
                match b {
                    Block::Paragraph(i) | Block::Heading(_, i) => inline(i, out),
                    Block::Quote(b) => block(b, out),
                    Block::List { items, .. } => items.iter().for_each(|i| block(&i.blocks, out)),
                    Block::Table { head, rows, .. } => {
                        head.iter()
                            .chain(rows.iter().flatten())
                            .for_each(|c| inline(c, out));
                    }
                    Block::Code { .. } | Block::Rule => {}
                }
            }
        }
        let mut out = Vec::new();
        block(blocks, &mut out);
        out
    }

    #[test]
    fn reads_headings_by_level_and_not_hash_tags() {
        let blocks = parse("# 大\n### 小\n#タグ");
        assert_eq!(blocks[0], Block::Heading(1, vec![text("大")]));
        assert_eq!(blocks[1], Block::Heading(3, vec![text("小")]));
        assert_eq!(blocks[2], Block::Paragraph(vec![text("#タグ")]));
    }

    #[test]
    fn reads_nested_lists_tasks_and_ordered_start() {
        let blocks = parse("- [x] 済\n- [ ] 未\n  - 子\n\n3. 三\n4. 四");
        let Block::List { start, items } = &blocks[0] else {
            panic!("列のはず: {blocks:?}");
        };
        assert_eq!(*start, None);
        assert_eq!(items[0].task, Some(true));
        assert_eq!(items[1].task, Some(false));
        assert!(
            items[1]
                .blocks
                .iter()
                .any(|b| matches!(b, Block::List { .. }))
        );
        assert!(matches!(&blocks[1], Block::List { start: Some(3), items } if items.len() == 2));
    }

    #[test]
    fn reads_gfm_tables_with_alignment_and_escaped_pipes() {
        let blocks = parse("| a | b |\n|:--|--:|\n| `x\\|y` | 1\\|2 |");
        let Block::Table { align, head, rows } = &blocks[0] else {
            panic!("表のはず: {blocks:?}");
        };
        assert_eq!(align, &[Align::Left, Align::Right]);
        assert_eq!(head, &[vec![text("a")], vec![text("b")]]);
        assert_eq!(rows[0][0], vec![Inline::Code("x|y".into())]);
        assert_eq!(rows[0][1], vec![text("1|2")]);
    }

    #[test]
    fn reads_code_blocks_with_language_and_tilde_fences() {
        let blocks = parse("```rust\nlet x = 1;\n```\n\n~~~\nplain\n~~~");
        assert_eq!(
            blocks[0],
            Block::Code {
                lang: Some("rust".into()),
                body: "let x = 1;".into()
            }
        );
        assert_eq!(
            blocks[1],
            Block::Code {
                lang: None,
                body: "plain".into()
            }
        );
        // 閉じていない囲みは、最後まで1つのコードにする。
        assert!(matches!(&parse("```\nabc")[0], Block::Code { body, .. } if body == "abc"));
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        // 1MB のスタックの別スレッドで、深い入れ子を読んで木の後始末まで通す。
        let handle = std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(|| {
                for source in [
                    format!("{}x", "> ".repeat(5000)),
                    format!("{}x", "- ".repeat(5000)),
                    format!("{}x{}", "*".repeat(5000), "*".repeat(5000)),
                ] {
                    assert!(!parse(&source).is_empty());
                }
            })
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn keeps_task_markers_in_loose_lists() {
        let blocks = parse("- [x] a\n\n- [ ] b\n\n  続き");
        let Block::List { items, .. } = &blocks[0] else {
            panic!("リストのはず: {blocks:?}");
        };
        assert_eq!(items[0].task, Some(true));
        assert_eq!(items[1].task, Some(false));
        assert_eq!(items[1].blocks.len(), 2);
        assert_eq!(items[0].blocks, vec![Block::Paragraph(vec![text("a")])]);
    }

    #[test]
    fn keeps_lines_of_html_blocks_as_text() {
        let blocks = parse("<div>\n<b>x</b>\n</div>\n\n<p>y</p>\n\ntext");
        assert_eq!(
            blocks[0],
            Block::Paragraph(vec![
                text("<div>"),
                Inline::Break,
                text("<b>x</b>"),
                Inline::Break,
                text("</div>")
            ])
        );
        assert_eq!(blocks[1], Block::Paragraph(vec![text("<p>y</p>")]));
        assert_eq!(blocks[2], Block::Paragraph(vec![text("text")]));
    }

    #[test]
    fn linkifies_many_urls_in_linear_time() {
        let source = "https://x.co/ ".repeat(20000);
        let start = std::time::Instant::now();
        assert_eq!(parse(&source).len(), 1);
        assert!(start.elapsed().as_secs() < 2);
        assert_eq!(
            only_paragraph("![](javascript:1)"),
            vec![text("画像（javascript:1）")]
        );
    }

    #[test]
    fn keeps_a_choices_fence_as_a_code_block_with_its_language() {
        // choices の囲みを押せるボタンにする。言語名と中身がそのまま取り出せること。
        let blocks = parse("前置き\n\n```choices\nA\nB\n```");
        assert_eq!(
            blocks[1],
            Block::Code {
                lang: Some("choices".into()),
                body: "A\nB".into()
            }
        );
    }

    #[test]
    fn reads_strikethrough_emphasis_and_keeps_line_breaks() {
        let inlines = only_paragraph("~~消~~ _斜_ **太**\n次の行");
        assert_eq!(inlines[0], Inline::Strike(vec![text("消")]));
        assert_eq!(inlines[2], Inline::Emphasis(vec![text("斜")]));
        assert_eq!(inlines[4], Inline::Strong(vec![text("太")]));
        assert!(inlines.contains(&Inline::Break));
    }

    #[test]
    fn links_bare_urls_without_trailing_punctuation() {
        let inlines =
            only_paragraph("見て https://example.com/a_b_c. と (https://example.com/x)。");
        assert!(inlines.contains(&Inline::Link {
            href: "https://example.com/a_b_c".into(),
            children: vec![text("https://example.com/a_b_c")],
        }));
        assert!(inlines.contains(&Inline::Link {
            href: "https://example.com/x".into(),
            children: vec![text("https://example.com/x")],
        }));
        // 単語の途中と、行き先のない文字は、リンクにしない。
        assert_eq!(
            only_paragraph("xhttps://a.b と https://"),
            vec![text("xhttps://a.b と https://")]
        );
        // コードの中は、そのまま。
        assert_eq!(
            only_paragraph("`https://a.b`"),
            vec![Inline::Code("https://a.b".into())]
        );
    }

    #[test]
    fn does_not_script_through_links_or_html() {
        let hostile = [
            "[x](javascript:alert(1))",
            "[x](JaVaScRiPt:alert(1))",
            "[x]( javascript:alert(1))",
            "[x](java\tscript:alert(1))",
            "[x](data:text/html;base64,PHNjcmlwdD4=)",
            "[x](vbscript:msgbox)",
            "[x](//evil.example/a)",
            "[x](/web/../admin)",
            "[x][r]\n\n[r]: javascript:alert(1)",
            "<javascript:alert(1)>",
            "![x](javascript:alert(1))",
            "![x](data:image/svg+xml;base64,AAAA)",
            "<a href=\"javascript:alert(1)\">x</a>",
            "<img src=x onerror=alert(1)>",
            "<script>alert(1)</script>",
            "<iframe src=\"https://evil.example\"></iframe>",
            "| a |\n|---|\n| <script>alert(1)</script> |",
            "- <img src=x onerror=alert(1)>",
        ];
        for source in hostile {
            let blocks = parse(source);
            for href in hrefs(&blocks) {
                assert!(safe_href(&href), "{source:?} から安全でないリンク {href:?}");
            }
        }
        // 開けない行き先は文字として残り、HTML は文字のまま出る。
        let inlines = only_paragraph("[x](javascript:alert(1))");
        assert_eq!(inlines, vec![text("x（javascript:alert(1)）")]);
        let inlines = only_paragraph("a <b onclick=alert(1)>c</b>");
        assert_eq!(inlines, vec![text("a <b onclick=alert(1)>c</b>")]);
        assert_eq!(
            parse("<script>alert(1)</script>"),
            vec![Block::Paragraph(vec![text("<script>alert(1)</script>")])]
        );
    }

    #[test]
    fn opens_safe_links_and_turns_images_into_links() {
        let inlines =
            only_paragraph("[a](https://e.com) ![図](https://e.com/p.png) ![z](javascript:1)");
        assert!(matches!(&inlines[0], Inline::Link { href, .. } if href == "https://e.com"));
        assert!(matches!(&inlines[2], Inline::Link { href, children }
            if href == "https://e.com/p.png" && children[0] == text("画像：") && children[1] == text("図")));
        assert!(
            inlines
                .iter()
                .all(|i| !matches!(i, Inline::Link { href, .. } if href.starts_with("javascript")))
        );
        assert!(
            only_paragraph("<mailto:a@b.c>")
                .iter()
                .any(|i| matches!(i, Inline::Link { href, .. } if href == "mailto:a@b.c"))
        );
    }

    #[test]
    fn same_source_gives_the_same_tree() {
        // 入力欄のプレビューと、送ったあとの表示は、同じ `parse` を通る。
        let source = "# 題\n\n- [ ] a\n\n```js\n1\n```\n";
        assert_eq!(parse(source), parse(source));
    }

    #[test]
    fn survives_odd_input() {
        for source in [
            "",
            "\n\n",
            "```",
            "| a |\n|",
            "[",
            "![",
            "*",
            "> > >",
            "- - - -",
            "\u{0}",
            "&amp; &lt;",
        ] {
            let _ = parse(source);
        }
        assert_eq!(only_paragraph("&lt;b&gt;"), vec![text("<b>")]);
    }
}
