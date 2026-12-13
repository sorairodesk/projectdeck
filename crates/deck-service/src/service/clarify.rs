//! 作業の前の確認（clarify、#95 の最初の段）。
//!
//! 統括 dot は、Track の作業を `start_track_session` で始める前に、Issue と Track の書類を読んで、
//! 作るものが変わる曖昧な点だけを `ask_user` で聞く（spec-kit の `/speckit.clarify` と同じく、
//! 1回に5問まで、選択肢と推す案を付けて）。曖昧な点がなければ聞かない。
//!
//! 始めるときは `clarify` で、何を確かめたかを渡す：
//!
//! - `asked`：聞いた問いの attention の ID。答えが出たもの（利用者が答えた、期限で推す案になった、
//!   おやすみモードで推す案になった）だけを渡せる。開いたままの問い、答えずに閉じた問い、ほかの dot の
//!   問いは断る。
//! - `none`：聞くことがなかった理由の1行。小さい Track を遅くしないための道。
//!
//! 答えは「作業の前に決めたこと」として作業セッションへの最初の指示の後ろに Deck が足す。dot が
//! 指示に写し忘れても、作業セッションには届く。区画の待ちで後から始まるときも、足した指示のまま
//! 始まる。
//!
//! `clarify` は今は省ける（必須にしない。Issue #95 の「任意・軽量」）。省いたときは何も足さない。

use deck_api::{
    ApiError, AttentionAnswer, AttentionId, AttentionItem, AttentionResolution, AttentionStatus,
    CoordinatorId,
};
use serde::Deserialize;

use super::dot_questions::asker;
use super::{conflict, invalid};

/// 作業セッションへの最初の指示に足す節の見出し。
const DECIDED_HEADING: &str = "## 作業の前に決めたこと";
/// 足した節の終わりの区切り。
const DECIDED_END: &str = "---";

/// `asked` に渡せる問いの数の上限（spec-kit の clarify と同じ5問）。
pub(super) const CLARIFY_ASKS_MAX: usize = 5;
/// `none` の理由の長さの上限（文字）。
const NONE_MAX_CHARS: usize = 300;

/// `start_track_session` の `clarify`。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClarifyArgs {
    #[serde(default)]
    pub asked: Vec<AttentionId>,
    pub none: Option<String>,
}

/// 作業の前の確認の結果。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Clarified {
    /// 聞いた問いと答え（「作業の前に決めたこと」の行）。
    Decided(Vec<String>),
    /// 聞くことがなかった（確かめた理由）。
    Nothing(String),
}

impl Clarified {
    /// 作業セッションへの最初の指示に足す。聞かなかったときは足さない。
    pub(super) fn append_to(&self, prompt: &str) -> String {
        match self {
            Clarified::Decided(lines) => {
                let list: Vec<String> = lines.iter().map(|line| format!("- {line}")).collect();
                // 後ろに続く Deck の進め方の文と分けるため、区切りの線で閉じる。
                format!(
                    "{}\n\n{DECIDED_HEADING}\n\n作業を始める前に、bot が曖昧な点を確かめて決めました。\
                     これに沿って作ってください。\n\n{}\n\n{DECIDED_END}",
                    prompt.trim_end(),
                    list.join("\n")
                )
            }
            Clarified::Nothing(_) => prompt.to_owned(),
        }
    }

    /// 承認の判断待ちの文に添える短い説明。
    pub(super) fn note(&self) -> String {
        match self {
            Clarified::Decided(lines) => format!("（作業の前に決めたこと {} 件）", lines.len()),
            Clarified::Nothing(reason) => format!("（確かめて、聞くことなし：{reason}）"),
        }
    }
}

/// 指示に足した「作業の前に決めたこと」の行（[`Clarified::append_to`] の逆）。足していなければ空。
/// 作業が終わったときの確かめ（converge）の知らせに添える。
pub(super) fn decided_in(prompt: &str) -> Vec<String> {
    // 前の指示を写した指示もあるので、最後の節を読む。
    let Some((_, rest)) = prompt.rsplit_once(&format!("\n\n{DECIDED_HEADING}\n\n")) else {
        return Vec::new();
    };
    rest.lines()
        .take_while(|line| line.trim() != DECIDED_END)
        .filter_map(|line| line.strip_prefix("- "))
        .map(str::to_owned)
        .collect()
}

/// `clarify` を確かめて、作業の前に決めたことにする。`attention` は ID から判断待ちを引く
/// （ないときは `None`）。
pub(super) fn clarify(
    args: ClarifyArgs,
    coordinator: &CoordinatorId,
    attention: &dyn Fn(&AttentionId) -> Result<Option<AttentionItem>, ApiError>,
    overnight: &dyn Fn(&AttentionId) -> bool,
) -> Result<Clarified, ApiError> {
    if !args.asked.is_empty() && args.none.is_some() {
        return Err(invalid("clarify の asked と none は片方だけ渡す"));
    }
    let none = args.none.as_deref().map(one_line).filter(|s| !s.is_empty());
    match (args.asked.is_empty(), none) {
        (true, None) => Err(invalid(
            "clarify には、聞いた問いの asked か、聞くことがなかった理由の none を渡す",
        )),
        (false, Some(_)) => unreachable!("asked と none の両方は先に断っている"),
        (true, Some(reason)) => {
            if reason.chars().count() > NONE_MAX_CHARS {
                return Err(invalid(format!(
                    "clarify の none は {NONE_MAX_CHARS} 文字までにする"
                )));
            }
            Ok(Clarified::Nothing(reason))
        }
        (false, None) => {
            if args.asked.len() > CLARIFY_ASKS_MAX {
                return Err(invalid(format!(
                    "clarify の asked は {CLARIFY_ASKS_MAX} 問までにする（作るものが変わる点だけ聞く）"
                )));
            }
            let mut lines = Vec::new();
            for (index, id) in args.asked.iter().enumerate() {
                if args.asked[..index].contains(id) {
                    continue;
                }
                if asker(id).as_ref() != Some(coordinator) {
                    return Err(invalid(format!(
                        "{} はあなたが ask_user で出した問いではない",
                        id.0
                    )));
                }
                let item =
                    attention(id)?.ok_or_else(|| invalid(format!("{} という問いはない", id.0)))?;
                lines.push(decided_line(&item, overnight(id))?);
            }
            Ok(Clarified::Decided(lines))
        }
    }
}

/// 空白と改行を1つの空白にまとめて、箇条書きの1行に収める。
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 問いの本文（`ask_user` が後ろに足す選択肢ごとの影響の一覧は除く）。
fn question(item: &AttentionItem) -> String {
    let ask = item
        .ask
        .split_once(IMPACTS_HEADING)
        .map_or(item.ask.as_str(), |(ask, _)| ask);
    one_line(ask)
}

/// `ask_user` が問いの後ろに足す、選択肢ごとの影響の一覧の見出し（`dot_questions.rs`）。
const IMPACTS_HEADING: &str = "\n\n選択肢ごとの影響:";

/// 答えの出た問い1つを「問い → 答え（誰が決めたか）」の1行にする。
fn decided_line(item: &AttentionItem, overnight: bool) -> Result<String, ApiError> {
    let ask = question(item);
    if item.status == AttentionStatus::Open {
        return Err(conflict(format!(
            "問い「{ask}」にまだ答えがない。答えが届いてから始める。待たずに始めるなら、その問いを \
             supersede_asks で取り下げ、推す案を prompt に書いて、clarify を省いて始める"
        )));
    }
    let answer = match &item.answer {
        Some(AttentionAnswer::Choice(choice)) => {
            let picked: Vec<String> = choice
                .indexes
                .iter()
                .filter_map(|&index| item.options.get(index as usize))
                .map(|option| one_line(option))
                .collect();
            if picked.is_empty() || picked.len() != choice.indexes.len() {
                return Err(conflict(format!("問い「{ask}」の答えが読めない")));
            }
            let mut answer = picked.join("、");
            let edits = choice.edits.as_deref().map(one_line).unwrap_or_default();
            if !edits.is_empty() {
                answer = format!("{answer}（直してほしいこと：{edits}）");
            }
            answer
        }
        Some(AttentionAnswer::Text(text)) if !text.text.trim().is_empty() => one_line(&text.text),
        _ => {
            return Err(conflict(format!(
                "問い「{ask}」は答えずに閉じた。決まっていないので、聞き直すか、自分で決めた案を \
                 prompt に書き、その問いを asked から外して始める"
            )));
        }
    };
    let by = match (&item.resolution, &item.answer) {
        (Some(AttentionResolution::Expired), _) => "期限までに答えがなく、推す案",
        _ if overnight => "おやすみモードで、推す案",
        (_, Some(AttentionAnswer::Text(_))) => "利用者が答えた",
        _ => "利用者が選んだ",
    };
    Ok(format!("{ask} → {answer}（{by}）"))
}

#[cfg(test)]
mod tests {
    use deck_api::*;

    use super::super::dot_questions::ask_id_head;
    use super::*;

    fn coordinator() -> CoordinatorId {
        CoordinatorId("project-p".into())
    }

    fn ask(id: &str, status: AttentionStatus, answer: Option<AttentionAnswer>) -> AttentionItem {
        let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": "decision",
            "status": "open",
            "ask": "一覧の並びはどうする？",
            "options": ["新しい順", "名前順"],
            "recommended": 0,
            "created_at": "2026-12-13T00:00:00Z",
        }))
        .unwrap();
        item.status = status;
        item.answer = answer;
        item
    }

    fn mine(n: u32) -> AttentionId {
        AttentionId(format!("{}{n}", ask_id_head(&coordinator())))
    }

    fn choice(index: u32) -> AttentionAnswer {
        AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![index],
            edits: None,
        })
    }

    fn run(args: serde_json::Value, items: Vec<AttentionItem>) -> Result<Clarified, ApiError> {
        let args: ClarifyArgs = serde_json::from_value(args).unwrap();
        clarify(
            args,
            &coordinator(),
            &|id| Ok(items.iter().find(|i| &i.id == id).cloned()),
            &|_| false,
        )
    }

    #[test]
    fn answered_asks_become_what_was_decided_before_the_work() {
        let answered = ask(&mine(1).0, AttentionStatus::Answered, Some(choice(1)));
        let decided = run(serde_json::json!({"asked": [mine(1)]}), vec![answered]).unwrap();
        assert_eq!(
            decided,
            Clarified::Decided(vec![
                "一覧の並びはどうする？ → 名前順（利用者が選んだ）".into()
            ])
        );
        let prompt = decided.append_to("#12 を直してください。\n");
        assert!(
            prompt.starts_with("#12 を直してください。\n\n## 作業の前に決めたこと"),
            "{prompt}"
        );
        assert!(
            prompt.ends_with("- 一覧の並びはどうする？ → 名前順（利用者が選んだ）\n\n---"),
            "{prompt}"
        );
        assert_eq!(decided.note(), "（作業の前に決めたこと 1 件）");
        // 作業の終わりの確かめのために、足した指示から決めたことを読み戻せる。
        let with_guide = format!("{prompt}\n\n［Deck での進め方］- 箇条ではない");
        assert_eq!(
            decided_in(&with_guide),
            vec!["一覧の並びはどうする？ → 名前順（利用者が選んだ）".to_string()]
        );
        assert!(decided_in("#12 を直してください。").is_empty());
    }

    #[test]
    fn a_question_taken_by_its_deadline_or_overnight_says_so() {
        let mut expired = ask(&mine(1).0, AttentionStatus::Answered, Some(choice(0)));
        expired.resolution = Some(AttentionResolution::Expired);
        let decided = run(serde_json::json!({"asked": [mine(1)]}), vec![expired]).unwrap();
        assert_eq!(
            decided,
            Clarified::Decided(vec![
                "一覧の並びはどうする？ → 新しい順（期限までに答えがなく、推す案）".into()
            ])
        );
        let night = ask(&mine(2).0, AttentionStatus::Answered, Some(choice(0)));
        let args: ClarifyArgs =
            serde_json::from_value(serde_json::json!({"asked": [mine(2)]})).unwrap();
        let decided = clarify(args, &coordinator(), &|_| Ok(Some(night.clone())), &|_| {
            true
        })
        .unwrap();
        assert!(
            matches!(&decided, Clarified::Decided(lines) if lines[0].ends_with("（おやすみモードで、推す案）"))
        );
    }

    #[test]
    fn nothing_to_ask_adds_nothing() {
        let decided = run(
            serde_json::json!({"none": "Issue に手順と完了の条件が書いてある"}),
            vec![],
        )
        .unwrap();
        assert_eq!(
            decided,
            Clarified::Nothing("Issue に手順と完了の条件が書いてある".into())
        );
        assert_eq!(decided.append_to("指示"), "指示");
        assert_eq!(
            decided.note(),
            "（確かめて、聞くことなし：Issue に手順と完了の条件が書いてある）"
        );
    }

    #[test]
    fn each_decision_stays_on_one_line() {
        // 問いの改行と、ask_user が足す選択肢ごとの影響の一覧は、1行に入れない。
        let mut item = ask(
            &mine(1).0,
            AttentionStatus::Answered,
            Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0, 1],
                edits: Some("名前は\n大文字で".into()),
            })),
        );
        item.ask = "一覧の\n並びは？\n\n選択肢ごとの影響:\n- 「新しい順」: a.rs".into();
        let text = ask(
            &mine(2).0,
            AttentionStatus::Answered,
            Some(AttentionAnswer::Text(TextAnswer {
                text: " 青と\n白 ".into(),
            })),
        );
        let decided = run(
            serde_json::json!({"asked": [mine(1), mine(2), mine(1)]}),
            vec![item, text],
        )
        .unwrap();
        assert_eq!(
            decided,
            Clarified::Decided(vec![
                "一覧の 並びは？ → 新しい順、名前順（直してほしいこと：名前は 大文字で）（利用者が選んだ）"
                    .into(),
                "一覧の並びはどうする？ → 青と 白（利用者が答えた）".into(),
            ])
        );
    }

    #[test]
    fn a_choice_outside_the_options_is_refused() {
        let item = ask(
            &mine(1).0,
            AttentionStatus::Answered,
            Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0, 7],
                edits: None,
            })),
        );
        assert!(run(serde_json::json!({"asked": [mine(1)]}), vec![item]).is_err());
    }

    #[test]
    fn unanswered_foreign_or_malformed_clarify_is_refused() {
        // 何も渡さない、両方渡す。
        assert!(run(serde_json::json!({}), vec![]).is_err());
        assert!(run(serde_json::json!({"none": "  "}), vec![]).is_err());
        assert!(run(serde_json::json!({"asked": [mine(1)], "none": "x"}), vec![]).is_err());
        assert!(run(serde_json::json!({"asked": [mine(1)], "none": " "}), vec![]).is_err());
        // まだ開いている問い。
        let open = ask(&mine(1).0, AttentionStatus::Open, None);
        let error = run(serde_json::json!({"asked": [mine(1)]}), vec![open]).unwrap_err();
        assert!(
            error.message.contains("まだ答えがない"),
            "{}",
            error.message
        );
        // 答えずに閉じた問い。
        let dismissed = ask(
            &mine(1).0,
            AttentionStatus::Dismissed,
            Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None })),
        );
        assert!(run(serde_json::json!({"asked": [mine(1)]}), vec![dismissed]).is_err());
        // ほかの dot の問い、ない問い、多すぎる問い。
        let other = AttentionId(format!("{}1", ask_id_head(&CoordinatorId("other".into()))));
        assert!(run(serde_json::json!({"asked": [other]}), vec![]).is_err());
        assert!(run(serde_json::json!({"asked": [mine(9)]}), vec![]).is_err());
        let many: Vec<AttentionId> = (0..=CLARIFY_ASKS_MAX as u32).map(mine).collect();
        assert!(run(serde_json::json!({"asked": many}), vec![]).is_err());
        // 長すぎる理由。
        let long = "あ".repeat(301);
        assert!(run(serde_json::json!({"none": long}), vec![]).is_err());
    }
}
