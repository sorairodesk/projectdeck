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
//! 文の似かたは、記号と空白を除いた文字の2文字ずつの組（日本語でも分かち書きなしで比べられる）の
//! 重なり（Jaccard 係数）で測る。

use std::collections::{BTreeSet, HashSet};

use deck_api::{
    AllowAnswer, AttentionAnswer, AttentionId, AttentionItem, AttentionKind, AttentionStatus,
    ChoiceAnswer, Timestamp,
};

use crate::answer;
use crate::sort::SmallSort;

/// 問いの文だけで候補にする似かたの下限。
const ASK_ALONE: f64 = 0.7;
/// 選択肢が同じときに候補にする、問いの文の似かたの下限。
const ASK_WITH_OPTIONS: f64 = 0.4;
/// 比べる問いの文の長さの上限（文字）。
const ASK_CHARS: usize = 400;
/// 食い違いを見る、閉じた判断待ちの古さの上限（秒）。
const EARLIER_SECS: i64 = 24 * 60 * 60;
/// 食い違いの注意に出す、前の答えの数の上限。
const EARLIER_MAX: usize = 2;
/// 食い違いの注意に出す、似た問いの題の長さの上限（文字）。
const EARLIER_TITLE_CHARS: usize = 40;

/// 合流の候補1つ（2件以上の判断待ち）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeGroup {
    /// 古い順。
    pub ids: Vec<AttentionId>,
    /// 似ていると見た理由。
    pub reason: &'static str,
}

impl MergeGroup {
    /// この組の、`id` 以外の判断待ち。
    pub fn others(&self, id: &AttentionId) -> Vec<AttentionId> {
        self.ids
            .iter()
            .filter(|other| *other != id)
            .cloned()
            .collect()
    }
}

/// 2件が似ているか。似ていれば、その理由。
fn similar(a: &Prepared, b: &Prepared) -> Option<&'static str> {
    if a.kind != b.kind {
        return None;
    }
    if a.kind == AttentionKind::Permission {
        return (a.operation.is_some() && a.operation == b.operation)
            .then_some("同じ操作の権限の確認");
    }
    let ask = jaccard(&a.grams, &b.grams);
    let same_options = a.options.len() >= 2 && a.options == b.options;
    if same_options && ask >= ASK_WITH_OPTIONS {
        Some("問いが似ていて、選択肢が同じ")
    } else if ask >= ASK_ALONE {
        Some("問いがよく似ている")
    } else {
        None
    }
}

/// 比べるために整えた判断待ち。
struct Prepared<'a> {
    id: &'a AttentionId,
    kind: AttentionKind,
    grams: HashSet<(char, char)>,
    options: BTreeSet<String>,
    /// 権限の確認の、ツールと対象（止められたパス、なければ入力）。
    operation: Option<(String, String)>,
}

impl<'a> Prepared<'a> {
    fn of(item: &'a AttentionItem) -> Self {
        Self {
            id: &item.id,
            kind: item.kind,
            grams: grams(&normalize(&item.ask)),
            options: item
                .options
                .iter()
                .map(|option| normalize(option))
                .filter(|option| !option.is_empty())
                .collect(),
            operation: item.permission.as_ref().map(|permission| {
                let target = permission
                    .blocked_path
                    .clone()
                    .unwrap_or_else(|| permission.input_preview.trim().to_string());
                (permission.tool_name.clone(), target)
            }),
        }
    }
}

/// 開いている判断待ちから、合流の候補を作る。似ている組をつないだまとまりごとに1つ。
/// 古い判断待ちを含むまとまりが先。
pub fn groups(items: &[&AttentionItem]) -> Vec<MergeGroup> {
    let mut sorted: Vec<&AttentionItem> = items.to_vec();
    sorted.small_sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.0.cmp(&b.id.0))
    });
    let prepared: Vec<Prepared> = sorted.iter().map(|item| Prepared::of(item)).collect();
    let mut parent: Vec<usize> = (0..prepared.len()).collect();
    let mut reasons: Vec<Option<&'static str>> = vec![None; prepared.len()];
    for i in 0..prepared.len() {
        for j in i + 1..prepared.len() {
            if prepared[i].id == prepared[j].id {
                continue;
            }
            if let Some(reason) = similar(&prepared[i], &prepared[j]) {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                if a != b {
                    let (root, child) = (a.min(b), a.max(b));
                    parent[child] = root;
                    reasons[root] = reasons[root].or(reasons[child]).or(Some(reason));
                }
            }
        }
    }
    let mut groups: Vec<(usize, MergeGroup)> = Vec::new();
    for (i, item) in prepared.iter().enumerate() {
        let root = find(&mut parent, i);
        match groups.iter_mut().find(|(r, _)| *r == root) {
            Some((_, group)) => group.ids.push(item.id.clone()),
            None => groups.push((
                root,
                MergeGroup {
                    ids: vec![item.id.clone()],
                    reason: reasons[root].unwrap_or_default(),
                },
            )),
        }
    }
    groups
        .into_iter()
        .map(|(_, group)| group)
        .filter(|group| group.ids.len() >= 2)
        .collect()
}

/// `from` への答えを、`to` にも同じ答えとして送れるか。送れないときは、その理由。
/// 送れるのは、同じ種類で、選択肢が同じ（並びは問わない）問いと、ツールと対象が同じ権限の確認だけ。
pub fn can_send_together(from: &AttentionItem, to: &AttentionItem) -> Result<(), &'static str> {
    if from.kind != to.kind {
        return Err("種類が違う");
    }
    let (a, b) = (Prepared::of(from), Prepared::of(to));
    if from.kind == AttentionKind::Permission {
        return if a.operation.is_some() && a.operation == b.operation {
            Ok(())
        } else {
            Err("ツールか対象が違う")
        };
    }
    if from.options.is_empty() {
        return Err("選択肢のない問い");
    }
    if a.options.len() != from.options.len()
        || a.options != b.options
        || b.options.len() != to.options.len()
        || from.multi_select != to.multi_select
    {
        return Err("選択肢が違う");
    }
    Ok(())
}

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
    let open = Prepared::of(item);
    let mut closed: Vec<&AttentionItem> = resolved
        .iter()
        .filter(|r| r.id != item.id && r.status == AttentionStatus::Answered && !r.is_by_policy())
        // 正式パックの対象（`display.explained`）の閉じた判断待ちは、ライブの問いと答えを出さない。
        .filter(|r| crate::answer::shows_live_question(r))
        .filter(|r| {
            r.resolved_at
                .is_some_and(|at| (0..=EARLIER_SECS).contains(&at.secs_until(now)))
        })
        .filter(|r| similar(&open, &Prepared::of(r)).is_some())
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

/// `id` を含む候補。
pub fn group_of<'a>(groups: &'a [MergeGroup], id: &AttentionId) -> Option<&'a MergeGroup> {
    groups.iter().find(|group| group.ids.contains(id))
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Markdown の記法・記号・空白を除き、英字を小文字にする。
fn normalize(text: &str) -> String {
    answer::plain_line(text, ASK_CHARS)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn grams(text: &str) -> HashSet<(char, char)> {
    let chars: Vec<char> = text.chars().collect();
    match chars.as_slice() {
        [] => HashSet::new(),
        [only] => HashSet::from([(*only, ' ')]),
        _ => chars.windows(2).map(|pair| (pair[0], pair[1])).collect(),
    }
}

fn jaccard(a: &HashSet<(char, char)>, b: &HashSet<(char, char)>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count();
    shared as f64 / (a.len() + b.len() - shared) as f64
}

#[cfg(test)]
mod tests {
    use deck_api::{AttentionDisplay, DenyAnswer, PermissionRequest, TextAnswer, TimeoutDefault};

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

    fn ids(group: &MergeGroup) -> Vec<&str> {
        group.ids.iter().map(|id| id.0.as_str()).collect()
    }

    #[test]
    fn the_same_question_from_two_sessions_is_a_candidate() {
        let a = item(
            "a",
            10,
            AttentionKind::Decision,
            "設定ファイルは **YAML** と TOML のどちらにしますか？",
            &["YAML", "TOML"],
        );
        let b = item(
            "b",
            5,
            AttentionKind::Decision,
            "設定ファイルは YAML と TOML のどちらにしますか",
            &["toml", "yaml"],
        );
        let c = item(
            "c",
            1,
            AttentionKind::Decision,
            "ログの保存期間は何日にしますか？",
            &["7日", "30日"],
        );
        let found = groups(&[&a, &b, &c]);
        assert_eq!(found.len(), 1);
        assert_eq!(ids(&found[0]), ["b", "a"]);
        assert_eq!(found[0].reason, "問いが似ていて、選択肢が同じ");
        assert_eq!(
            found[0].others(&AttentionId("a".into())),
            [AttentionId("b".into())]
        );
    }

    #[test]
    fn same_options_alone_are_not_enough() {
        let a = item(
            "a",
            1,
            AttentionKind::Decision,
            "この PR をマージしますか？",
            &["はい", "いいえ"],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Decision,
            "古いブランチを消しますか？",
            &["はい", "いいえ"],
        );
        assert!(groups(&[&a, &b]).is_empty());
    }

    #[test]
    fn a_closely_worded_question_needs_no_options() {
        let a = item(
            "a",
            1,
            AttentionKind::Question,
            "API のベース URL は何にしますか？",
            &[],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Question,
            "API のベース URL を何にしますか",
            &[],
        );
        let found = groups(&[&a, &b]);
        assert_eq!(found[0].reason, "問いがよく似ている");
    }

    #[test]
    fn different_kinds_never_merge() {
        let a = item(
            "a",
            1,
            AttentionKind::Question,
            "API のベース URL は何にしますか？",
            &[],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Decision,
            "API のベース URL は何にしますか？",
            &[],
        );
        assert!(groups(&[&a, &b]).is_empty());
    }

    #[test]
    fn permissions_merge_only_on_the_same_operation() {
        let a = permission("a", 1, "Bash", "cargo test -p deck-web");
        let b = permission("b", 2, "Bash", " cargo test -p deck-web ");
        let c = permission("c", 3, "Bash", "cargo test -p deck-api");
        let d = permission("d", 4, "Write", "cargo test -p deck-web");
        let found = groups(&[&a, &b, &c, &d]);
        assert_eq!(found.len(), 1);
        assert_eq!(ids(&found[0]), ["a", "b"]);
        assert_eq!(found[0].reason, "同じ操作の権限の確認");
    }

    #[test]
    fn chains_of_similar_questions_become_one_group() {
        let a = item(
            "a",
            1,
            AttentionKind::Question,
            "デプロイ先のポート番号は何番にしますか？",
            &[],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Question,
            "デプロイ先のポート番号は何番にしますか",
            &[],
        );
        let c = item(
            "c",
            3,
            AttentionKind::Question,
            "本番のデプロイ先のポート番号は何番にしますか",
            &[],
        );
        let found = groups(&[&c, &a, &b]);
        assert_eq!(found.len(), 1);
        assert_eq!(ids(&found[0]), ["a", "b", "c"]);
        assert!(group_of(&found, &AttentionId("c".into())).is_some());
        assert!(group_of(&found, &AttentionId("x".into())).is_none());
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
            closed("old", ask, "YAML", 100_000 - EARLIER_SECS - 1),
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
}
