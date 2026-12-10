//! 選んだ要素から、送る値（印、セレクタ、文字）と画面に出す名前を組み立てる。

use deck_api::{MAX_PICK_SELECTOR_CHARS, MAX_PICK_TEXT_CHARS, PageRect, PickedElement, UiMark};

/// 印の属性名。
pub const MARK_ATTR: &str = "data-ui";
/// 印が表すデータの ID の属性名。
pub const KEY_ATTR: &str = "data-ui-key";
/// セレクタがまだ決まっていても、印が見つからないあいだ外側へたどる段数。
const MAX_UNANCHORED_LEVELS: usize = 6;

/// 選んだ要素から外側へ並べた、1段分の情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Level {
    pub tag: String,
    /// 同じタグの兄弟の中で何番目か（1 から）。
    pub nth: u32,
    pub mark: Option<UiMark>,
}

fn quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\a "),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn segment(level: &Level) -> String {
    match &level.mark {
        Some(UiMark { name, key }) => {
            let mut out = format!("[{MARK_ATTR}={}]", quoted(name));
            if let Some(key) = key {
                out.push_str(&format!("[{KEY_ATTR}={}]", quoted(key)));
            }
            out
        }
        None => format!("{}:nth-of-type({})", level.tag, level.nth),
    }
}

/// `levels`（選んだ要素が先頭、外側が後ろ）から CSS セレクタを作る。
///
/// 内側から1段ずつ足し、`unique`（文書の中で1つに決まるか）になったところで止める。
/// ただし外側にまだ印があるうちは、壊れにくくするために印まで（最大 6 段）たどる。
/// [`MAX_PICK_SELECTOR_CHARS`] を超える前に止める。
pub fn build_selector(levels: &[Level], unique: impl Fn(&str) -> bool) -> String {
    let mut selector = String::new();
    let mut anchored = false;
    for (index, level) in levels.iter().enumerate() {
        let next = match index {
            0 => segment(level),
            _ => format!("{} > {selector}", segment(level)),
        };
        if next.chars().count() > MAX_PICK_SELECTOR_CHARS {
            break;
        }
        selector = next;
        anchored |= level.mark.is_some();
        let mark_ahead = levels[index + 1..].iter().any(|l| l.mark.is_some());
        let settled = anchored || !mark_ahead || index + 1 >= MAX_UNANCHORED_LEVELS;
        if settled && unique(&selector) {
            break;
        }
    }
    match levels.first() {
        // 印の値だけで上限を超えるときは、タグと順番で指す。
        Some(level) if selector.is_empty() => format!("{}:nth-of-type({})", level.tag, level.nth),
        _ => selector,
    }
}

/// 印の並び。外側から内側へ。
pub fn ui_marks(levels: &[Level]) -> Vec<UiMark> {
    levels.iter().rev().filter_map(|l| l.mark.clone()).collect()
}

/// 空白をつめ、[`MAX_PICK_TEXT_CHARS`] 文字で切る。
pub fn clip_text(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(MAX_PICK_TEXT_CHARS).collect()
}

/// 送る形の要素にする。`text` は見えている文字をそのまま渡してよい。
pub fn picked_element(
    levels: &[Level],
    unique: impl Fn(&str) -> bool,
    text: &str,
    rect: PageRect,
) -> PickedElement {
    PickedElement {
        ui_marks: ui_marks(levels),
        selector: build_selector(levels, unique),
        tag: levels.first().map(|l| l.tag.clone()).unwrap_or_default(),
        text: clip_text(text),
        rect,
    }
}

fn mark_label(mark: &UiMark) -> String {
    match &mark.key {
        Some(key) => format!("{}[{key}]", mark.name),
        None => mark.name.clone(),
    }
}

/// 欄に出す印のつながり（`works-board[p1] › column[todo]`）。印がなければ空。
pub fn chain_parts(marks: &[UiMark]) -> Vec<String> {
    marks.iter().map(mark_label).collect()
}

/// 枠の名札の名前（`work-card · o/r#1`）。要素そのものに印がなければ、近い印とタグ名を出す。
pub fn tag_label(levels: &[Level]) -> String {
    let Some((index, mark)) = levels
        .iter()
        .enumerate()
        .find_map(|(i, l)| l.mark.as_ref().map(|m| (i, m)))
    else {
        return levels.first().map(|l| l.tag.clone()).unwrap_or_default();
    };
    let mut out = mark.name.clone();
    if let Some(key) = &mark.key {
        out.push_str(&format!(" · {key}"));
    }
    if index > 0
        && let Some(own) = levels.first()
    {
        out.push_str(&format!(" › {}", own.tag));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(tag: &str, nth: u32) -> Level {
        Level {
            tag: tag.into(),
            nth,
            mark: None,
        }
    }

    fn marked(tag: &str, name: &str, key: Option<&str>) -> Level {
        Level {
            tag: tag.into(),
            nth: 1,
            mark: Some(UiMark {
                name: name.into(),
                key: key.map(Into::into),
            }),
        }
    }

    fn card() -> Vec<Level> {
        vec![
            marked("a", "work-card", Some("o/r#1")),
            plain("li", 2),
            plain("ul", 1),
            marked("section", "column", Some("todo")),
            marked("div", "works-board", Some("p1")),
        ]
    }

    #[test]
    fn unique_mark_alone_is_the_selector() {
        assert_eq!(
            build_selector(&card(), |_| true),
            r#"[data-ui="work-card"][data-ui-key="o/r#1"]"#
        );
    }

    #[test]
    fn unmarked_element_is_anchored_to_the_nearest_mark() {
        let mut levels = vec![plain("span", 3)];
        levels.extend(card());
        assert_eq!(
            build_selector(&levels, |_| true),
            r#"[data-ui="work-card"][data-ui-key="o/r#1"] > span:nth-of-type(3)"#
        );
    }

    #[test]
    fn outer_levels_are_added_until_unique() {
        let levels = vec![
            marked("span", "work-entry", Some("req")),
            plain("span", 4),
            marked("a", "work-card", Some("o/r#1")),
        ];
        let selector = build_selector(&levels, |s| s.contains("work-card"));
        assert_eq!(
            selector,
            r#"[data-ui="work-card"][data-ui-key="o/r#1"] > span:nth-of-type(4) > [data-ui="work-entry"][data-ui-key="req"]"#
        );
    }

    #[test]
    fn without_marks_stops_as_soon_as_unique() {
        let levels = vec![plain("button", 2), plain("div", 1), plain("main", 1)];
        assert_eq!(
            build_selector(&levels, |s| s.starts_with("div")),
            "div:nth-of-type(1) > button:nth-of-type(2)"
        );
    }

    #[test]
    fn quotes_in_keys_are_escaped() {
        let levels = vec![marked("div", "x", Some(r#"a"b\c"#))];
        assert_eq!(
            build_selector(&levels, |_| true),
            r#"[data-ui="x"][data-ui-key="a\"b\\c"]"#
        );
    }

    #[test]
    fn selector_stays_within_the_limit() {
        let long = "k".repeat(MAX_PICK_SELECTOR_CHARS);
        let levels = vec![plain("span", 2), marked("div", "x", Some(&long))];
        assert_eq!(build_selector(&levels, |_| false), "span:nth-of-type(2)");
        let levels = vec![marked("div", "x", Some(&long))];
        assert_eq!(build_selector(&levels, |_| true), "div:nth-of-type(1)");
    }

    #[test]
    fn marks_are_listed_outer_to_inner() {
        let marks = ui_marks(&card());
        assert_eq!(
            chain_parts(&marks),
            ["works-board[p1]", "column[todo]", "work-card[o/r#1]"]
        );
    }

    #[test]
    fn text_is_collapsed_and_cut_by_characters() {
        assert_eq!(clip_text("  #1\n\n P2\t題名 "), "#1 P2 題名");
        let long = "あ".repeat(MAX_PICK_TEXT_CHARS + 5);
        assert_eq!(clip_text(&long).chars().count(), MAX_PICK_TEXT_CHARS);
    }

    #[test]
    fn tag_label_names_the_mark_and_the_inner_tag() {
        assert_eq!(tag_label(&card()), "work-card · o/r#1");
        let mut levels = vec![plain("span", 1)];
        levels.extend(card());
        assert_eq!(tag_label(&levels), "work-card · o/r#1 › span");
        assert_eq!(tag_label(&[plain("p", 1)]), "p");
    }
}
