//! 会話の中の選択肢。bot が決まった印（```` ```choices ````）で囲んで出した番号つきの行を、
//! 押して答えられる選択肢として取り出す。Markdown の解析（[`crate::markdown`]）には触れず、
//! 本文を「そのまま Markdown に渡す部分」と「選択肢」に分けるだけにする。

/// 選択肢の1つ。押すと `{number}. {text}` を送る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub number: String,
    pub text: String,
}

impl Choice {
    /// 送る文。
    pub fn answer(&self) -> String {
        format!("{}. {}", self.number, self.text)
    }
}

/// 選択肢への答えとして数える発言か。利用者が自分で送った、本文のある発言だけを数える。
/// Deck の知らせ（作業・自動・答えの知らせ）と ほかのエージェントの窓口からの発言も利用者の発言の形で
/// 届くが、利用者が選択肢に答えたものではないので数えない。数えると、選択肢を押す前に知らせが
/// 1件届いただけで押せなくなる。ツールの結果だけの発言（本文が空）も数えない。
pub fn counts_as_answer(role: deck_api::MessageRole, text: &str) -> bool {
    role == deck_api::MessageRole::User
        && !text.trim().is_empty()
        && crate::notice::parse(text).is_none()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// 選択肢以外の部分。Markdown としてそのまま描く。
    Markdown(String),
    Choices(Vec<Choice>),
}

/// 本文を分ける。選択肢の囲みは、言語が `choices` で、番号つきの行が1つ以上あるものだけ。
/// ほかのコードの囲みの中は見ない。閉じていない囲み（返答の途中）は分けない。
pub fn split(source: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut text = String::new();
    // 囲みの中の行（開きの行を含む）と、選択肢の囲みか。
    let mut fence: Option<(Vec<&str>, bool)> = None;
    for line in source.lines() {
        let is_fence = line.trim_start().starts_with("```");
        match (&mut fence, is_fence) {
            (None, true) => {
                let lang = line.trim_start().trim_start_matches('`').trim();
                fence = Some((vec![line], lang == "choices"));
            }
            (None, false) => push_line(&mut text, line),
            (Some((lines, _)), false) => lines.push(line),
            (Some(_), true) => {
                let (lines, marked) = fence.take().unwrap_or_default();
                let found = if marked {
                    parse(&lines[1..])
                } else {
                    Vec::new()
                };
                if found.is_empty() {
                    for l in lines {
                        push_line(&mut text, l);
                    }
                    push_line(&mut text, line);
                } else {
                    if !text.trim().is_empty() {
                        out.push(Segment::Markdown(std::mem::take(&mut text)));
                    }
                    out.push(Segment::Choices(found));
                }
            }
        }
    }
    if let Some((lines, _)) = fence {
        for l in lines {
            push_line(&mut text, l);
        }
    }
    if !text.trim().is_empty() {
        out.push(Segment::Markdown(text));
    }
    out
}

fn push_line(text: &mut String, line: &str) {
    text.push_str(line);
    text.push('\n');
}

/// `1. 文` か `1) 文` の行だけを取る。
fn parse(lines: &[&str]) -> Vec<Choice> {
    lines
        .iter()
        .filter_map(|line| {
            let line = line.trim();
            let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            if digits == 0 || digits > 3 {
                return None;
            }
            let rest = line[digits..]
                .strip_prefix(". ")
                .or_else(|| line[digits..].strip_prefix(") "))?;
            let text = rest.trim();
            (!text.is_empty()).then(|| Choice {
                number: line[..digits].to_string(),
                text: text.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(number: &str, text: &str) -> Choice {
        Choice {
            number: number.into(),
            text: text.into(),
        }
    }

    #[test]
    fn splits_text_and_choices() {
        let parts = split("どれにしますか。\n```choices\n1. 案A\n2) 案B\n説明\n```\n以上");
        assert_eq!(
            parts,
            vec![
                Segment::Markdown("どれにしますか。\n".into()),
                Segment::Choices(vec![choice("1", "案A"), choice("2", "案B")]),
                Segment::Markdown("以上\n".into()),
            ]
        );
        assert_eq!(choice("1", "案A").answer(), "1. 案A");
    }

    #[test]
    fn only_the_users_own_text_answers_choices() {
        use deck_api::MessageRole::{Assistant, System, User};
        assert!(counts_as_answer(User, "1. 案A"));
        assert!(counts_as_answer(User, "どちらでもない。案C で"));
        // 知らせと窓口からの発言は、利用者の発言の形でも答えに数えない。
        for notice in [
            "［Deck からの作業の知らせ］セッション s1 がターンを終えました。",
            "［Deck からの自動の知らせ］マージキューに入れた PR の結果です。\nPR: #1 x\n状態: merged",
            "［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、利用者が答えました。",
            "  【ほかのエージェントの窓口から】利用者が ほかのエージェントで頼んだこと",
        ] {
            assert!(!counts_as_answer(User, notice), "{notice}");
        }
        assert!(!counts_as_answer(User, "  \n"));
        assert!(!counts_as_answer(Assistant, "1. 案A"));
        assert!(!counts_as_answer(System, "1. 案A"));
    }

    #[test]
    fn leaves_other_fences_and_empty_choices_alone() {
        for source in [
            "```choices\nなし\n```",
            "```\n1. 案A\n```",
            "```rust\n```choices\n1. a\n```",
            "```choices\n1. 途中",
        ] {
            assert_eq!(
                split(source),
                vec![Segment::Markdown(format!("{source}\n"))],
                "{source}"
            );
        }
    }
}
