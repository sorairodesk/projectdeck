//! 作っているアプリの枠の中で選んだ要素と、そのソース（#102）。枠のページとの知らせの読み方と、画面と会話に
//! 出す文を決める（試せるように画面の部品から分けておく）。
//!
//! 枠の中のページは信じない。知らせはアプリのコードがまねて送れるので、長さと文字を確かめ、文字としてだけ
//! 出す。ソースの場所は Deck が worktree の中で確かめたものだけを使う（[`deck_api::PREVIEW_SOURCE_RESOLVE_PATH`]）。

use deck_api::{PreviewSourceMatch, PreviewSourceMatches, SessionId};
use serde::Deserialize;

/// 枠のページへ：要素を選ぶ状態に入る・出る。
pub const START: &str = r#"{"deck_inspect":"start"}"#;
pub const STOP: &str = r#"{"deck_inspect":"stop"}"#;

/// 1つの知らせの長さの上限（バイト）。
const MESSAGE_MAX: usize = 64 * 1024;
const TEXT_CHARS: usize = 200;
const SELECTOR_CHARS: usize = 500;
const NAME_CHARS: usize = 80;

/// 枠のページから（`crates/deck-service/src/preview_proxy/inspect.js`）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "deck_inspect", rename_all = "snake_case")]
pub enum FromApp {
    /// ページを読み込んだ。
    Ready,
    /// 選ぶ状態に入った・出た。
    Picking { on: bool },
    /// 1つ選んだ（選ぶ状態は終わっている）。
    Picked(Picked),
}

/// 選んだ要素。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Picked {
    pub page: Page,
    pub element: Element,
    /// ソースの候補。内側から外側へ。
    pub sources: Vec<Hint>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Page {
    pub path: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Element {
    pub tag: String,
    pub text: String,
    pub selector: String,
}

/// ページが言うソースの場所。ファイルが分からなければ、部品の名前だけ。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Hint {
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub name: Option<String>,
}

/// 見えない文字を落とし、空白をつめて、`max` 文字までにする（画面で見た文と、会話に入る文を同じにする）。
fn clean(text: &str, max: usize) -> String {
    let shown: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                    | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
        })
        .collect();
    let words: Vec<&str> = shown.split(' ').filter(|word| !word.is_empty()).collect();
    words.join(" ").chars().take(max).collect()
}

/// 枠のページからの知らせを読む。形の違うものは `None`。
pub fn read(text: &str) -> Option<FromApp> {
    if text.len() > MESSAGE_MAX {
        return None;
    }
    let mut message = serde_json::from_str(text).ok()?;
    if let FromApp::Picked(picked) = &mut message {
        let Picked {
            page,
            element,
            sources,
        } = picked;
        page.path = clean(&page.path, TEXT_CHARS);
        page.title = clean(&page.title, TEXT_CHARS);
        element.tag = clean(&element.tag, NAME_CHARS);
        element.text = clean(&element.text, TEXT_CHARS);
        element.selector = clean(&element.selector, SELECTOR_CHARS);
        sources.truncate(deck_api::PREVIEW_SOURCE_FILES_MAX);
        for hint in sources {
            hint.name = hint
                .name
                .take()
                .map(|name| clean(&name, NAME_CHARS))
                .filter(|name| !name.is_empty());
        }
    }
    Some(message)
}

/// `url` のオリジン（`http://deck:28767`）。
pub fn origin_of(url: &str) -> Option<&str> {
    let host = url.find("://")? + 3;
    let end = url[host..]
        .find(['/', '?', '#'])
        .unwrap_or(url.len() - host);
    Some(&url[..host + end])
}

/// 突き合わせるパス。場所の分からない候補は飛ばす。
pub fn files(picked: &Picked) -> Vec<String> {
    let files = picked.sources.iter().filter_map(|hint| hint.file.clone());
    files.collect()
}

/// 候補の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// 部品の名前。
    pub name: Option<String>,
    /// 開けるファイル。1つなら決まり、2つ以上はどれかを選ぶ。
    pub places: Vec<Place>,
    /// 開けないわけや、決まらないことの断り。
    pub note: Option<String>,
}

/// ソースの場所。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    pub line: Option<u32>,
    pub name: Option<String>,
}

impl Place {
    pub fn label(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        }
    }
}

/// 候補を、突き合わせた結果と合わせて並べる。
pub fn rows(picked: &Picked, found: &PreviewSourceMatches) -> Vec<Row> {
    let mut matches = found.files.iter();
    let rows = picked.sources.iter().map(|hint| {
        let name = hint.name.clone();
        let Some(file) = &hint.file else {
            return Row {
                name,
                places: Vec::new(),
                note: Some("ファイルは分かりません".to_owned()),
            };
        };
        let none = PreviewSourceMatch::default();
        let found = matches.next().unwrap_or(&none);
        let note = match found.paths.as_slice() {
            [] => Some(format!(
                "作業のフォルダに見つかりません：{}",
                clean(file, TEXT_CHARS)
            )),
            _ if found.decided().is_some() => None,
            _ => Some("同じ名前のファイルがほかにもあるので、決められません".to_owned()),
        };
        let place = |path: &String| Place {
            path: path.clone(),
            line: hint.line,
            name: hint.name.clone(),
        };
        Row {
            name,
            places: found.paths.iter().map(place).collect(),
            note,
        }
    });
    rows.collect()
}

/// 初めに開く場所：一番内側の、1つに決まったもの。
pub fn first(rows: &[Row]) -> Option<Place> {
    rows.iter()
        .find(|row| row.note.is_none())
        .and_then(|row| row.places.first().cloned())
}

/// ソースを読んだ worktree が、開いている会話のものでないか。同じ worktree に別のセッションが増えることも
/// あるので、含むかだけを見る。
pub fn elsewhere(sessions: &[SessionId], here: &SessionId) -> bool {
    !sessions.contains(here)
}

/// 会話の入力欄に入れる引用。ソースの中身は入れない（場所が分かれば、セッションは自分で読める）。
pub fn quote(picked: &Picked, place: Option<&Place>, elsewhere: bool) -> String {
    let code = |text: &str| format!("`{}`", text.replace('`', "'"));
    let mut lines = vec![format!(
        "**作っているアプリの画面**：{}{}",
        code(&picked.page.path),
        named(&picked.page.title)
    )];
    if let Some(place) = place {
        lines.push(format!(
            "**ソース**（アプリの表示から求めた場所）：{}{}",
            code(&place.label()),
            named(place.name.as_deref().unwrap_or_default())
        ));
    }
    let element = &picked.element;
    let text = match element.text.is_empty() {
        true => String::new(),
        false => format!("「{}」", element.text),
    };
    lines.push(format!("**要素**：{}{text}", code(&element.tag)));
    if !element.selector.is_empty() {
        lines.push(format!("**セレクタ**：{}", code(&element.selector)));
    }
    if elsewhere {
        lines.push("**注意**：この会話とは別の作業フォルダで動くアプリ".to_owned());
    }
    let mut out: String = lines.iter().map(|line| format!("> {line}\n")).collect();
    out.push('\n');
    out
}

fn named(name: &str) -> String {
    match name.is_empty() {
        true => String::new(),
        false => format!("（{name}）"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(sources: serde_json::Value) -> Picked {
        let message = serde_json::json!({
            "deck_inspect": "picked",
            "page": { "path": "/settings", "title": "設定" },
            "element": { "tag": "button", "text": "保存", "selector": "main > `x`" },
            "sources": sources,
        });
        match read(&message.to_string()) {
            Some(FromApp::Picked(picked)) => picked,
            other => panic!("{other:?}"),
        }
    }

    fn found(files: &[(&[&str], bool)]) -> PreviewSourceMatches {
        PreviewSourceMatches {
            track: deck_api::TrackId("t".into()),
            sessions: vec![SessionId("s".into())],
            files: files
                .iter()
                .map(|(paths, more)| PreviewSourceMatch {
                    paths: paths.iter().map(|path| (*path).to_owned()).collect(),
                    more: *more,
                })
                .collect(),
        }
    }

    /// 送る側（inspect.js）と同じ形を読む。形の違うものと長すぎるものは捨てる。
    #[test]
    fn messages_from_the_page_are_checked() {
        assert_eq!(read(r#"{"deck_inspect":"ready"}"#), Some(FromApp::Ready));
        assert_eq!(
            read(r#"{"deck_inspect":"picking","on":true}"#),
            Some(FromApp::Picking { on: true })
        );
        for bad in [
            "",
            "ready",
            "{}",
            r#"{"deck_inspect":"start"}"#,
            r#"{"deck_inspect":"picking"}"#,
            r#"{"deck_inspect":"picked"}"#,
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
        let long = format!(
            r#"{{"deck_inspect":"ready","x":"{}"}}"#,
            "a".repeat(MESSAGE_MAX)
        );
        assert_eq!(read(&long), None);
        let many = picked(serde_json::json!(vec![serde_json::json!({}); 20]));
        assert_eq!(many.sources.len(), deck_api::PREVIEW_SOURCE_FILES_MAX);
        for ours in [START, STOP] {
            assert!(serde_json::from_str::<serde_json::Value>(ours).is_ok());
        }
    }

    #[test]
    fn hidden_characters_and_line_breaks_are_dropped() {
        assert_eq!(clean(" a\n\n> b\u{2028}c\t", 10), "a > b c");
        assert_eq!(clean("a\u{202e}b\u{200b}c\u{0}\u{e0041}d", 10), "abcd");
        assert_eq!(clean("あいうえお", 3), "あいう");
    }

    #[test]
    fn the_origin_is_the_part_before_the_path() {
        assert_eq!(
            origin_of("http://deck:28767/.deck-preview/enter?ticket=a"),
            Some("http://deck:28767")
        );
        assert_eq!(origin_of("https://p.example"), Some("https://p.example"));
        assert_eq!(origin_of("/x"), None);
    }

    #[test]
    fn rows_follow_the_answers_of_the_deck() {
        let picked = picked(serde_json::json!([
            { "file": "/src/Button.tsx", "line": 3, "name": "Button" },
            { "name": "Box" },
            { "file": "/src/index.ts" },
            { "file": "/src/gone.ts" },
            { "file": "/src/moved.ts" },
        ]));
        assert_eq!(files(&picked).len(), 4);
        let rows = rows(
            &picked,
            &found(&[
                (&["web/src/Button.tsx"], false),
                (&["a/src/index.ts", "b/src/index.ts"], false),
                (&[], true),
                (&["a/src/moved.ts"], true),
            ]),
        );
        let counts: Vec<_> = rows
            .iter()
            .map(|row| (row.places.len(), row.note.is_some()))
            .collect();
        assert_eq!(
            counts,
            [(1, false), (0, true), (2, true), (0, true), (1, true)]
        );
        let place = first(&rows).unwrap();
        assert_eq!(place.label(), "web/src/Button.tsx:3");
        assert_eq!(first(&rows[1..]), None, "決まらないものを勝手に開かない");
        assert!(elsewhere(&[SessionId("s".into())], &SessionId("me".into())));
    }

    #[test]
    fn the_quote_names_the_place_and_stays_a_quote() {
        let picked = picked(serde_json::json!([]));
        let place = Place {
            path: "web/src/Button.tsx".into(),
            line: Some(3),
            name: Some("Button".into()),
        };
        assert_eq!(
            quote(&picked, Some(&place), false),
            "> **作っているアプリの画面**：`/settings`（設定）\n\
             > **ソース**（アプリの表示から求めた場所）：`web/src/Button.tsx:3`（Button）\n\
             > **要素**：`button`「保存」\n\
             > **セレクタ**：`main > 'x'`\n\n"
        );
        let bare = quote(&picked, None, true);
        assert!(!bare.contains("ソース") && bare.contains("別の作業フォルダ"));
        assert!(bare.trim_end().lines().all(|line| line.starts_with("> ")));
    }
}
