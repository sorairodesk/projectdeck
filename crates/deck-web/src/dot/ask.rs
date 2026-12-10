//! bot の返答の中の、利用者への問いと選択肢。
//!
//! bot は、利用者に聞くことを見出し「この会話で聞いていること」の下に書き、選択肢を
//! ```` ```choices ```` の囲みで出す。Deck の判断待ちに出したものは、別の見出し
//! 「Deck の判断待ちに出したこと」の下に書く（`deck-agent` の dot の指示文）。
//! ここでは本文をその見出しで区切り、色つきの枠で描く部分を決める。選択肢の囲みの取り出しは
//! [`crate::choices`] に任せる。

use deck_api::MessageRole;

use crate::choices::{self, Choice, Segment};

const ASK_HEADING: &str = "この会話で聞いていること";
const DECK_HEADING: &str = "Deck の判断待ちに出したこと";

/// 本文を描き分ける単位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// 普通の Markdown。
    Plain(String),
    /// 利用者に聞いていること。「あなたの判断が要る」枠で出す。
    Ask(String),
    /// Deck の判断待ちに出したこと。ここでは答えない。
    DeckWait(String),
    /// 選択肢。答えるボタンは入力欄の上の選択パネルに出す。
    Choices(Vec<Choice>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Ask,
    DeckWait,
}

/// 本文を分ける。
pub fn parts(source: &str) -> Vec<Part> {
    let mut out = Vec::new();
    for (kind, text) in sections(source) {
        let segments = choices::split(&text);
        let mut iter = segments.into_iter().peekable();
        while let Some(segment) = iter.next() {
            match segment {
                // 判断待ちの下の選択肢は、ここでは答えないので読むだけの文にする。
                Segment::Choices(items) if kind == Kind::DeckWait => {
                    let list: String = items
                        .iter()
                        .map(|c| format!("- {}\n", c.answer()))
                        .collect();
                    out.push(Part::DeckWait(list));
                }
                Segment::Choices(items) => out.push(Part::Choices(items)),
                Segment::Markdown(text) => out.push(match kind {
                    Kind::Ask => Part::Ask(text),
                    Kind::DeckWait => Part::DeckWait(text),
                    // 見出しがなくても、選択肢の直前の文は問いとして枠に入れる。
                    Kind::Plain if matches!(iter.peek(), Some(Segment::Choices(_))) => {
                        Part::Ask(text)
                    }
                    Kind::Plain => Part::Plain(text),
                }),
            }
        }
    }
    out
}

/// 見出しで区切る。コードの囲みの中の `#` は見出しにしない。
fn sections(source: &str) -> Vec<(Kind, String)> {
    let mut out: Vec<(Kind, String)> = vec![(Kind::Plain, String::new())];
    let mut in_fence = false;
    for line in source.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        } else if !in_fence && let Some(kind) = heading_kind(line) {
            out.push((kind, String::new()));
        }
        if let Some((_, text)) = out.last_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    out.into_iter()
        .map(|(kind, text)| {
            let kind = if kind != Kind::Plain && says_nothing(&text) {
                Kind::Plain
            } else {
                kind
            };
            (kind, text)
        })
        .filter(|(_, text)| !text.trim().is_empty())
        .collect()
}

/// 問いの見出しなら、その種類。ほかの見出しは `Plain`（前の区切りを閉じる）。
fn heading_kind(line: &str) -> Option<Kind> {
    let rest = line.trim_start().trim_start_matches('#');
    let hashes = line.trim_start().len() - rest.len();
    if hashes == 0 || hashes > 6 || !rest.starts_with(' ') {
        return None;
    }
    let title = rest.trim();
    Some(if title.contains(ASK_HEADING) {
        Kind::Ask
    } else if title.contains(DECK_HEADING) {
        Kind::DeckWait
    } else {
        Kind::Plain
    })
}

/// 見出しの下が「なし」だけなら、問いではない。
fn says_nothing(text: &str) -> bool {
    let body: String = text.lines().skip(1).collect::<Vec<_>>().join("\n");
    let body = body.trim().trim_matches(|c: char| "。.-*・ \n".contains(c));
    body.is_empty()
        || body.starts_with("なし")
        || body.starts_with("特になし")
        || body.starts_with("ありません")
}

/// 最新の未回答の選択肢。`items` は1つのセッションの発言を古い順に並べたもの（番号、役割、本文）。
/// 利用者が自分で書いた発言（Deck の知らせは数えない。#303）が後にあれば、答え済みとして `None`。
pub fn pending_choices(items: &[(u32, MessageRole, String)]) -> Option<(u32, Vec<Choice>)> {
    let (seq, items_found) = items.iter().rev().find_map(|(seq, role, text)| {
        if *role != MessageRole::Assistant {
            return None;
        }
        parts(text).into_iter().rev().find_map(|p| match p {
            Part::Choices(c) => Some((*seq, c)),
            _ => None,
        })
    })?;
    let answered = items
        .iter()
        .any(|(s, role, text)| *s > seq && choices::counts_as_answer(*role, text));
    (!answered).then_some((seq, items_found))
}

#[cfg(test)]
mod tests {
    use super::*;
    use MessageRole::{Assistant, User};

    #[test]
    fn heading_sections_become_ask_and_deck_wait() {
        let source = "報告です。\n\n## この会話で聞いていること\n\nどちらにしますか？\n```choices\n1. A\n2. B\n```\n\n## Deck の判断待ちに出したこと\n\n書き込みの承認\n\n## 次\n\nおわり";
        let got = parts(source);
        assert_eq!(got.len(), 5, "{got:?}");
        assert!(matches!(&got[0], Part::Plain(t) if t.contains("報告です")));
        assert!(matches!(&got[1], Part::Ask(t) if t.contains("どちらにしますか")));
        assert!(matches!(&got[2], Part::Choices(c) if c.len() == 2));
        assert!(matches!(&got[3], Part::DeckWait(t) if t.contains("書き込みの承認")));
        assert!(matches!(&got[4], Part::Plain(t) if t.contains("おわり")));
    }

    #[test]
    fn choices_under_the_deck_wait_heading_do_not_open_the_panel() {
        let source = "## Deck の判断待ちに出したこと\n\n承認\n```choices\n1. 許可\n2. 拒否\n```";
        assert!(parts(source).iter().all(|p| matches!(p, Part::DeckWait(_))));
        assert!(pending_choices(&[(1, Assistant, source.to_string())]).is_none());
    }

    #[test]
    fn a_question_before_choices_without_heading_is_framed() {
        let got = parts("どれにしますか？\n```choices\n1. A\n```");
        assert!(matches!(&got[0], Part::Ask(_)));
        assert!(matches!(&got[1], Part::Choices(_)));
    }

    #[test]
    fn plain_text_and_empty_headings_stay_plain() {
        assert!(matches!(&parts("ただの報告")[0], Part::Plain(_)));
        for source in [
            "## この会話で聞いていること\nなし",
            "## この会話で聞いていること\n\n特になし。\n",
            "## Deck の判断待ちに出したこと\n- なし",
        ] {
            assert!(
                parts(source).iter().all(|p| matches!(p, Part::Plain(_))),
                "{source}"
            );
        }
    }

    #[test]
    fn headings_inside_code_fences_are_ignored() {
        let got = parts("```\n## この会話で聞いていること\nx\n```");
        assert!(got.iter().all(|p| matches!(p, Part::Plain(_))));
    }

    #[test]
    fn latest_unanswered_choices_stay_until_the_user_answers() {
        let q = |n: &str| format!("聞く\n```choices\n1. {n}\n```");
        let mut items = vec![
            (1, Assistant, q("A")),
            (2, User, "1. A".to_string()),
            (3, Assistant, q("B")),
            (4, Assistant, "続報".to_string()),
        ];
        let (seq, c) = pending_choices(&items).unwrap();
        assert_eq!((seq, c[0].text.as_str()), (3, "B"));
        // Deck の知らせは答えに数えない。
        items.push((5, User, "［Deck からの作業の知らせ］終わりました。".into()));
        assert!(pending_choices(&items).is_some());
        // 自由に書いて送っても答え済み。
        items.push((6, User, "どちらでもない".into()));
        assert!(pending_choices(&items).is_none());
        assert!(pending_choices(&[]).is_none());
    }
}
