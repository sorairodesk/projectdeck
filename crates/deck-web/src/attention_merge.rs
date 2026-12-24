//! 似た判断待ちを、合流の候補として見つける（#270 の最初の段）。ブラウザなしで試験できる。
//!
//! 並列に走るエージェントが、同じことを別々に聞いてくることがある。ここでは開いている判断待ち同士を
//! 比べ、同じ種類で、問いの文がよく似ているもの（選択肢が同じなら少し似ているだけでよい）と、
//! 同じ操作の権限の確認を、組にして返す。自動では合流せず、画面に候補として並べるだけにする
//! （似ていても別の問いのことがあるため）。
//!
//! 次の段（#270 の残り）として、利用者が切り替えを入れたときだけ、1件への答えを組のほかへも1件ずつ送る。
//! 送れるのは選択肢が同じ問い（[`can_send_together`]）と、ツールと対象が同じ権限の確認だけで、答えは選択肢の
//! 文で突き合わせ直す（[`forwarded`]）。並びの違う選択肢でも同じ案を選ぶためである。修正を添えた答え・
//! 文章・取り下げ・「以後も許可」は、相手ごとに意味が変わるので送らない。送る前には、直近に閉じた似た問いの
//! 答え（[`earlier_answers`]）を見せ、食い違いに気づけるようにする（送るのは止めない）。
//!
//! 似ているかの見分け（[`groups`]）は、サービスも使うので [`deck_api::attention_groups`] にある。

use deck_api::attention_groups::{EARLIER_ANSWER_SECS, normalize};
use deck_api::{
    AllowAnswer, AttentionAnswer, AttentionItem, AttentionStatus, ChoiceAnswer, Timestamp,
};

use crate::answer;
use crate::sort::SmallSort;

pub use deck_api::attention_groups::{MergeGroup, can_send_together, group_of, groups, similar};

/// 食い違いの注意に出す、前の答えの数の上限。
const EARLIER_MAX: usize = 2;
/// 食い違いの注意に出す、似た問いの題の長さの上限（文字）。
const EARLIER_TITLE_CHARS: usize = 40;

/// `from` に送った `answer` を、`to` に送る答えに直す。選んだ案は選択肢の文で `to` の添字に直す。
pub fn forwarded(
    from: &AttentionItem,
    answer: &AttentionAnswer,
    to: &AttentionItem,
) -> Result<AttentionAnswer, &'static str> {
    can_send_together(from, to)?;
    match answer {
        AttentionAnswer::Choice(choice) => {
            if choice.edits.is_some() {
                return Err("修正を添えた答えは1件ずつ");
            }
            let indexes = choice
                .indexes
                .iter()
                .map(|index| {
                    let label = normalize(from.options.get(*index as usize)?);
                    let found = to
                        .options
                        .iter()
                        .position(|option| normalize(option) == label)?;
                    u32::try_from(found).ok()
                })
                .collect::<Option<Vec<u32>>>()
                .ok_or("選択肢が違う")?;
            Ok(AttentionAnswer::Choice(ChoiceAnswer {
                indexes,
                edits: None,
            }))
        }
        AttentionAnswer::Allow(allow) => {
            if allow.edited_input.is_some() {
                return Err("入力を直した許可は1件ずつ");
            }
            if allow.remember {
                return Err("「以後も許可」は1件ずつ");
            }
            Ok(AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: None,
                edited_risk: None,
            }))
        }
        AttentionAnswer::Deny(deny) => Ok(AttentionAnswer::Deny(deny.clone())),
        AttentionAnswer::Text(_) => Err("文章の答えは1件ずつ"),
        AttentionAnswer::Dismiss(_) => Err("取り下げは1件ずつ"),
    }
}

/// もう答えたあとの送り先 `targets` から、答えたときに見せた `shown` にないものを除く。答えが届くまでの間に来た
/// 似た判断待ちは、利用者が見ていないので送らない。
pub fn keep_shown(targets: &mut Vec<AttentionItem>, shown: &[AttentionItem]) {
    targets.retain(|target| shown.iter().any(|shown| shown.id == target.id));
}

/// 直近に閉じた似た問いへの、利用者の答え1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierAnswer {
    /// 似た問いの題（記号を外した1行）。
    pub title: String,
    /// そのときの答え（サービスが付けた要約）。
    pub answer: String,
}

/// `item` と同じ決まりで似ていて、直近24時間に利用者が答えて閉じた判断待ちの答え。新しい順で、同じ答えは
/// 1つにまとめ、[`EARLIER_MAX`] 件まで。Deck が設定で答えたものは入れない。
pub fn earlier_answers(
    item: &AttentionItem,
    resolved: &[AttentionItem],
    now: Timestamp,
) -> Vec<EarlierAnswer> {
    let mut closed: Vec<&AttentionItem> = resolved
        .iter()
        .filter(|r| r.id != item.id && r.status == AttentionStatus::Answered && !r.is_by_policy())
        // 正式パックの対象（`display.explained`）の閉じた判断待ちは、ライブの問いと答えを出さない。
        .filter(|r| crate::answer::shows_live_question(r))
        .filter(|r| {
            r.resolved_at
                .is_some_and(|at| (0..=EARLIER_ANSWER_SECS).contains(&at.secs_until(now)))
        })
        .filter(|r| similar(item, r).is_some())
        .collect();
    closed.small_sort_by_key(|r| std::cmp::Reverse(r.resolved_at));
    let mut found: Vec<EarlierAnswer> = Vec::new();
    for r in closed {
        let Some(answer) = r
            .display
            .as_ref()
            .and_then(|d| d.answer_summary.clone())
            .filter(|a| !a.trim().is_empty())
        else {
            continue;
        };
        if found.iter().any(|f| f.answer == answer) {
            continue;
        }
        let title = r.display.as_ref().map_or(&r.ask, |d| &d.title);
        found.push(EarlierAnswer {
            title: answer::plain_line(title, EARLIER_TITLE_CHARS),
            answer,
        });
        if found.len() == EARLIER_MAX {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionDisplay, AttentionId, AttentionKind, DenyAnswer, PermissionRequest, TextAnswer,
        TimeoutDefault,
    };

    use super::*;

    fn item(
        id: &str,
        created: i64,
        kind: AttentionKind,
        ask: &str,
        options: &[&str],
    ) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind,
            status: AttentionStatus::Open,
            ask: ask.into(),
            options: options.iter().map(|o| o.to_string()).collect(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(1_765_000_000 + created).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            by_policy: None,
            reversal: None,
            display: None,
        }
    }

    fn permission(id: &str, created: i64, tool: &str, input: &str) -> AttentionItem {
        let mut item = item(
            id,
            created,
            AttentionKind::Permission,
            &format!("{tool} を使ってよいか"),
            &[],
        );
        item.permission = Some(PermissionRequest {
            request_id: format!("r-{id}"),
            tool_name: tool.into(),
            tool_use_id: None,
            block_id: None,
            input_preview: input.into(),
            truncation: None,
            blocked_path: None,
            approval: None,
        });
        item
    }

    fn choice(indexes: &[u32]) -> AttentionAnswer {
        AttentionAnswer::Choice(ChoiceAnswer {
            indexes: indexes.to_vec(),
            edits: None,
        })
    }

    #[test]
    fn a_choice_is_sent_to_the_same_option_even_in_another_order() {
        let a = item(
            "a",
            1,
            AttentionKind::Decision,
            "設定ファイルは YAML と TOML のどちらにしますか",
            &["YAML", "TOML"],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Decision,
            "設定ファイルは **YAML** と TOML のどちらにしますか？",
            &["toml", "yaml"],
        );
        assert_eq!(can_send_together(&a, &b), Ok(()));
        assert_eq!(forwarded(&a, &choice(&[0]), &b), Ok(choice(&[1])));

        // 選択肢が違う・選択肢がない・1つ選択と複数選択は送らない。
        let other = item(
            "c",
            3,
            AttentionKind::Decision,
            "同じ問い",
            &["YAML", "JSON"],
        );
        assert_eq!(can_send_together(&a, &other), Err("選択肢が違う"));
        let mut multi = b.clone();
        multi.multi_select = true;
        assert_eq!(can_send_together(&a, &multi), Err("選択肢が違う"));
        let open = item("d", 4, AttentionKind::Question, "設定は？", &[]);
        assert_eq!(
            can_send_together(&open, &open.clone()),
            Err("選択肢のない問い")
        );
        assert_eq!(can_send_together(&a, &open), Err("種類が違う"));
    }

    #[test]
    fn ones_that_came_after_the_answer_are_not_sent() {
        let of = |id: &str| item(id, 1, AttentionKind::Decision, "マージする？", &["はい"]);
        let mut targets = vec![of("b"), of("c")];
        keep_shown(&mut targets, &[of("a"), of("b")]);
        assert_eq!(targets, [of("b")]);
        keep_shown(&mut targets, &[]);
        assert!(targets.is_empty());
    }

    #[test]
    fn answers_that_mean_something_else_elsewhere_are_not_sent() {
        let a = item(
            "a",
            1,
            AttentionKind::Decision,
            "マージする？",
            &["はい", "いいえ"],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Decision,
            "マージする？",
            &["いいえ", "はい"],
        );
        let edited = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: Some("テストを足して".into()),
        });
        assert_eq!(forwarded(&a, &edited, &b), Err("修正を添えた答えは1件ずつ"));
        let text = AttentionAnswer::Text(TextAnswer {
            text: "後で".into(),
        });
        assert_eq!(forwarded(&a, &text, &b), Err("文章の答えは1件ずつ"));
        let dismiss = AttentionAnswer::Dismiss(deck_api::DismissAnswer { reason: None });
        assert_eq!(forwarded(&a, &dismiss, &b), Err("取り下げは1件ずつ"));
    }

    #[test]
    fn a_permission_answer_goes_only_to_the_same_operation() {
        let a = permission("a", 1, "Bash", "cargo test -p deck-web");
        let b = permission("b", 2, "Bash", "cargo test -p deck-web");
        let c = permission("c", 3, "Bash", "cargo test -p deck-api");
        let allow = |remember: bool, edited: Option<&str>| {
            AttentionAnswer::Allow(AllowAnswer {
                remember,
                edited_input: edited.map(str::to_string),
                edited_risk: None,
            })
        };
        assert_eq!(
            forwarded(&a, &allow(false, None), &b),
            Ok(allow(false, None))
        );
        assert_eq!(
            forwarded(&a, &allow(false, None), &c),
            Err("ツールか対象が違う")
        );
        assert_eq!(
            forwarded(&a, &allow(true, None), &b),
            Err("「以後も許可」は1件ずつ")
        );
        assert_eq!(
            forwarded(&a, &allow(false, Some("{}")), &b),
            Err("入力を直した許可は1件ずつ")
        );
        let deny = AttentionAnswer::Deny(DenyAnswer {
            message: "今はしない".into(),
        });
        assert_eq!(forwarded(&a, &deny, &b), Ok(deny.clone()));
    }

    fn closed(id: &str, ask: &str, answered: &str, resolved: i64) -> AttentionItem {
        let mut closed = item(id, 0, AttentionKind::Decision, ask, &["YAML", "TOML"]);
        closed.status = AttentionStatus::Answered;
        closed.resolved_at = Some(Timestamp::from_unix_secs(1_765_000_000 + resolved).unwrap());
        closed.display = Some(AttentionDisplay {
            kind_label: "判断".into(),
            title: ask.into(),
            recommendation: None,
            permission_input: None,
            answer_summary: Some(answered.into()),
            can_remember: false,
            one_tap: false,
            can_edit: false,
            impact: None,
            missing: Vec::new(),
            explained: None,
        });
        closed
    }

    #[test]
    fn earlier_answers_skip_closed_rows_that_are_explained() {
        let now = Timestamp::from_unix_secs(1_765_000_000 + 100_000).unwrap();
        let open = item(
            "o",
            99_000,
            AttentionKind::Decision,
            "設定ファイルは YAML と TOML のどちらにしますか",
            &["TOML", "YAML"],
        );
        let ask = "設定ファイルは YAML と TOML のどちらにしますか？";
        let ordinary = closed("t", ask, "TOML", 95_000);
        let mut explained = closed("y", ask, "YAML", 96_000);
        explained.display.as_mut().unwrap().explained = Some(true);
        // 普通の質問の答えは出て、正式対象の答えは出ない。
        let found = earlier_answers(&open, &[ordinary, explained], now);
        let answers: Vec<&str> = found.iter().map(|f| f.answer.as_str()).collect();
        assert_eq!(answers, ["TOML"]);
    }

    #[test]
    fn earlier_answers_to_similar_questions_are_shown_newest_first() {
        let now = Timestamp::from_unix_secs(1_765_000_000 + 100_000).unwrap();
        let open = item(
            "o",
            99_000,
            AttentionKind::Decision,
            "設定ファイルは YAML と TOML のどちらにしますか",
            &["TOML", "YAML"],
        );
        let ask = "設定ファイルは YAML と TOML のどちらにしますか？";
        let mut by_policy = closed("p", ask, "TOML", 99_500);
        by_policy.by_policy = Some(true);
        let resolved = [
            closed("old", ask, "YAML", 100_000 - EARLIER_ANSWER_SECS - 1),
            closed("y", ask, "YAML", 90_000),
            closed("t", ask, "TOML", 95_000),
            closed("t2", ask, "TOML", 94_000),
            closed("far", "ログの保存期間は何日にしますか", "7日", 96_000),
            by_policy,
        ];
        let found = earlier_answers(&open, &resolved, now);
        let answers: Vec<&str> = found.iter().map(|f| f.answer.as_str()).collect();
        assert_eq!(answers, ["TOML", "YAML"]);
        assert!(found[0].title.starts_with("設定ファイルは"));
        assert!(earlier_answers(&open, &[], now).is_empty());
    }
    /// 見分けに使う1行の文（deck-api）が、画面の1行の文（[`answer::plain_line`]）とそろっている。ずれると、
    /// 画面の組と、サービスが見つける食い違いが合わなくなる。
    #[test]
    fn the_shared_key_reads_markdown_like_the_screen() {
        let screen = |text: &str| -> String {
            answer::plain_line(text, 400)
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let parts = [
            "設定は **YAML** と TOML のどちら？",
            "`git pull` を *今* 行う",
            "\n\n",
            "\n",
            "```bash\ngit pull\ncargo test\n```\n",
            "- 速い方\n- `--release` で\n  - 入れ子\n",
            "1. [x] 済み\n2. [ ] まだ\n",
            "> 引用の\n> 続き\n",
            "# 見出し\n",
            "| 案 | 費用 |\n|---|---|\n| A | 約 $2 |\n| B | ~~なし~~ |\n",
            "[資料](https://example.com/a) と [中](docs/a.md)",
            "![図](x.png) ![](https://example.com/y.png)",
            "<b>太字</b> と <div>\n囲み\n</div>\n",
            "https://example.com/a?b=1、xhttp://no",
            "---\n",
            "長い文".repeat(60).leak(),
        ];
        // 決まった順の組み合わせ（2つずつと、3つずつの飛び飛び）を全部比べる。
        let mut compared = 0;
        for a in parts {
            for b in parts {
                for c in ["", parts[compared % parts.len()]] {
                    let text = format!("{a}{b}{c}");
                    assert_eq!(normalize(&text), screen(&text), "{text}");
                    compared += 1;
                }
            }
        }
        assert_eq!(compared, parts.len() * parts.len() * 2);
    }
}
