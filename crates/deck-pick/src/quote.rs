//! 会話の右に開いた画面の欄（iframe）から、選んだ要素を会話の入力欄へ引用する取り決め。
//!
//! 欄の中の画面（`?embed=quote` で開いた deck-web）と、それを開いた会話の画面は、同じオリジンの
//! `postMessage` で話す。メッセージは JSON の文字列にする。指示メモの API は通さず、引用は Markdown の
//! 引用ブロックにして、ふつうの会話として bot に送る。DOM を使わないので native の試験にかける。

use deck_api::{PageContext, PickedElement};
use serde::{Deserialize, Serialize};

use crate::selector::chain_parts;

/// 欄の画面を開く URL に付ける問い合わせ（`/web/?embed=quote#/...`）。
pub const EMBED_QUERY: &str = "embed=quote";

/// 会話の画面から欄の画面へ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "deck_quote", rename_all = "snake_case")]
pub enum ToFrame {
    /// 要素を選ぶ状態に入る・出る。
    Picking { on: bool },
}

/// 欄の画面から会話の画面へ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "deck_quote", rename_all = "snake_case")]
pub enum FromFrame {
    /// 欄の画面が準備できた。
    Ready,
    /// 欄の画面の側で選ぶ状態が終わった（Esc など）。
    Picking { on: bool },
    /// 要素を1つ選んだ。
    Picked {
        page: PageContext,
        element: PickedElement,
    },
}

/// 欄の画面が、親の画面へ送ってよいか（欄の画面として開かれた印があるか）。
pub fn is_embedded(search: &str) -> bool {
    search
        .trim_start_matches('?')
        .split('&')
        .any(|part| part == EMBED_QUERY)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 選んだ要素を、bot が場所を特定できる Markdown の引用にする。末尾に空行を1つ足す。
///
/// 画面の URL（ハッシュまで）と部品の印のつながり、要素の文字、セレクタ、位置を載せる。
pub fn quote_markdown(page: &PageContext, element: &PickedElement) -> String {
    let mut lines = vec![format!(
        "**画面**：{}（{}）",
        one_line(&page.title),
        one_line(&page.url)
            .replace(&format!("?{EMBED_QUERY}"), "")
            .replace(&format!("&{EMBED_QUERY}"), "")
    )];
    if element.ui_marks.is_empty() {
        lines.push(format!("**要素**：`{}`", one_line(&element.tag)));
    } else {
        lines.push(format!(
            "**部品**：{}",
            one_line(&chain_parts(&element.ui_marks).join(" › "))
        ));
    }
    if !element.text.trim().is_empty() {
        lines.push(format!("**文字**：「{}」", one_line(&element.text)));
    }
    lines.push(format!(
        "**セレクタ**：`{}` ／ 位置 x {}, y {}, {}×{}",
        one_line(&element.selector).replace('`', "'"),
        element.rect.x,
        element.rect.y,
        element.rect.width,
        element.rect.height,
    ));
    let mut out = lines
        .iter()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    out.push_str("\n\n");
    out
}

/// 入力欄の今の中身の末尾に引用を足した文。中身があれば、空行で区切る。
pub fn append_quote(current: &str, quote: &str) -> String {
    let current = current.trim_end();
    if current.is_empty() {
        quote.to_owned()
    } else {
        format!("{current}\n\n{quote}")
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{PageRect, UiMark, Viewport};

    use super::*;

    fn page() -> PageContext {
        PageContext {
            url: "http://h/web/#/projects/p1/works".to_owned(),
            title: "看板".to_owned(),
            viewport: Viewport {
                width: 800,
                height: 600,
            },
        }
    }

    fn element(marks: Vec<UiMark>) -> PickedElement {
        PickedElement {
            ui_marks: marks,
            selector: "main > div:nth-of-type(2)".to_owned(),
            tag: "div".to_owned(),
            text: "#348  P2 直す".to_owned(),
            rect: PageRect {
                x: 10,
                y: 20,
                width: 300,
                height: 80,
            },
        }
    }

    #[test]
    fn quote_names_page_part_text_and_selector() {
        let marks = vec![
            UiMark {
                name: "column".to_owned(),
                key: Some("todo".to_owned()),
            },
            UiMark {
                name: "work-card".to_owned(),
                key: Some("o/r#348".to_owned()),
            },
        ];
        let quote = quote_markdown(&page(), &element(marks));
        assert_eq!(
            quote,
            "> **画面**：看板（http://h/web/#/projects/p1/works）\n\
             > **部品**：column[todo] › work-card[o/r#348]\n\
             > **文字**：「#348 P2 直す」\n\
             > **セレクタ**：`main > div:nth-of-type(2)` ／ 位置 x 10, y 20, 300×80\n\n"
        );
    }

    #[test]
    fn unmarked_element_shows_its_tag_and_omits_empty_text() {
        let mut bare = element(Vec::new());
        bare.text = "  ".to_owned();
        let quote = quote_markdown(&page(), &bare);
        assert!(quote.contains("> **要素**：`div`\n"));
        assert!(!quote.contains("文字"));
    }

    #[test]
    fn every_line_is_quoted_even_if_text_has_newlines() {
        let mut multi = element(Vec::new());
        multi.text = "a\nb\n\nc".to_owned();
        let quote = quote_markdown(&page(), &multi);
        assert!(
            quote
                .lines()
                .filter(|l| !l.is_empty())
                .all(|l| l.starts_with("> "))
        );
        assert!(quote.contains("「a b c」"));
    }

    #[test]
    fn embed_mark_is_dropped_from_the_quoted_url() {
        let mut framed = page();
        framed.url = "http://h/web/?embed=quote#/projects/p1".to_owned();
        assert!(
            quote_markdown(&framed, &element(Vec::new()))
                .contains("（http://h/web/#/projects/p1）")
        );
    }

    #[test]
    fn append_separates_with_a_blank_line() {
        assert_eq!(append_quote("", "> q\n\n"), "> q\n\n");
        assert_eq!(append_quote("前の文\n", "> q\n\n"), "前の文\n\n> q\n\n");
        assert_eq!(
            append_quote(&append_quote("", "> a\n\n"), "> b\n\n"),
            "> a\n\n> b\n\n"
        );
    }

    #[test]
    fn messages_round_trip_as_json() {
        let picked = FromFrame::Picked {
            page: page(),
            element: element(Vec::new()),
        };
        let json = serde_json::to_string(&picked).unwrap();
        assert!(json.contains("\"deck_quote\":\"picked\""));
        assert_eq!(serde_json::from_str::<FromFrame>(&json).unwrap(), picked);
        assert_eq!(
            serde_json::to_string(&ToFrame::Picking { on: true }).unwrap(),
            "{\"deck_quote\":\"picking\",\"on\":true}"
        );
        assert!(serde_json::from_str::<ToFrame>("{\"x\":1}").is_err());
    }

    #[test]
    fn embedded_is_detected_from_the_query() {
        assert!(is_embedded("?embed=quote"));
        assert!(is_embedded("?a=1&embed=quote"));
        assert!(!is_embedded(""));
        assert!(!is_embedded("?embed=other"));
    }
}
