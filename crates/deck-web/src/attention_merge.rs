//! 似た判断待ちを、合流の候補として見つける（#270 の最初の段）。ブラウザなしで試験できる。
//!
//! 並列に走るエージェントが、同じことを別々に聞いてくることがある。ここでは開いている判断待ち同士を
//! 比べ、同じ種類で、問いの文がよく似ているもの（選択肢が同じなら少し似ているだけでよい）と、
//! 似た操作の権限の確認を、組にして返す。自動では合流せず、画面に候補として並べるだけにする
//! （似ていても別の問いのことがあるため）。
//!
//! 次の段（#270 の残り）として、利用者が切り替えを入れたときだけ、1件への答えを組のほかへも1件ずつ送る。
//! 送れるのは選択肢が同じ問いと、中身が全部同じ権限の確認だけで（[`can_send_together`]）、答えは選択肢の
//! 文で突き合わせ直す（[`forwarded`]）。並びの違う選択肢でも同じ案を選ぶためである。修正を添えた答え・
//! 文章・取り下げ・「以後も許可」は、相手ごとに意味が変わるので送らない。送る前には、直近に閉じた似た問いの
//! 答え（[`earlier_answers`]）を見せ、食い違いに気づけるようにする（送るのは止めない）。
//!
//! 似ているかの見分け（[`groups`]）は、サービスも使うので [`deck_api::attention_groups`] にある。

use std::collections::HashMap;

use deck_api::attention_groups::{EARLIER_ANSWER_SECS, normalize};
use deck_api::{
    AllowAnswer, AttentionAnswer, AttentionId, AttentionItem, AttentionStatus, BindingTarget,
    ChoiceAnswer, ProjectId, StateSnapshot, Timestamp, WorkRef,
};

use crate::answer::{self, delivery};
use crate::sort::SmallSort;
use crate::{agent_list, cards};

pub use deck_api::attention_groups::{MergeGroup, can_send_together, group_of, groups, similar};

/// 食い違いの注意に出す、前の答えの数の上限。
const EARLIER_MAX: usize = 2;
/// 食い違いの注意に出す、似た問いの題の長さの上限（文字）。
const EARLIER_TITLE_CHARS: usize = 40;

/// 判断待ちの出所（`・企画 #番号`）。同じ文の操作でも、作業が違えば触る場所が違うので、行に出す。
///
/// セッションの権限の確認は作業を持たないので、セッションの紐づけ先から、作業・Track・企画の順に探す（アプリの
/// `DeckState.origin(of:)` と同じ）。Issue のない Track は題を出す。分からなければ空。
pub fn origin(state: &StateSnapshot, item: &AttentionItem) -> String {
    let own = cards::attention_origin(state, item);
    let Some(session) = item.session.as_ref().filter(|_| own.is_empty()) else {
        return own;
    };
    let targets = || {
        let bindings = state.bindings.iter();
        bindings
            .filter(|binding| &binding.session == session)
            .map(|binding| &binding.target)
    };
    let name = |id: &ProjectId| {
        let project = state.projects.iter().find(|project| &project.id == id);
        project.map_or_else(|| id.0.clone(), |project| project.name.clone())
    };
    let numbered = |work: &WorkRef| format!("・{} #{}", name(&work.project), work.issue.0);
    let of_work = targets().find_map(|target| match target {
        BindingTarget::Work(work) => Some(numbered(work)),
        _ => None,
    });
    // しまった Track は状態にないので、次の紐づけ先を見る。
    let of_track = || {
        targets().find_map(|target| {
            let BindingTarget::Track(id) = target else {
                return None;
            };
            let track = &state.tracks.iter().find(|card| &card.track.id == id)?.track;
            Some(match agent_list::work_of_track(track, &state.works) {
                Some((work, _)) => numbered(&work),
                None => {
                    let title = answer::plain_line(&track.title, EARLIER_TITLE_CHARS);
                    format!("・{}「{title}」", name(&track.project))
                }
            })
        })
    };
    let of_project = || {
        targets().find_map(|target| match target {
            BindingTarget::Project(id) => Some(format!("・{}", name(id))),
            _ => None,
        })
    };
    of_work
        .or_else(of_track)
        .or_else(of_project)
        .unwrap_or_default()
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
                reason: None,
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

/// 答えが届いたら同じ答えを送る組。
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// 同じ答えを送る相手。
    pub targets: Vec<AttentionItem>,
    /// 似ているが、選択肢などが違うので送らないもの。
    pub skipped: Vec<AttentionId>,
    /// 似ているが、利用者が組から外したもの。
    pub excluded: Vec<AttentionId>,
}

/// 「似た N 件にも同じ答えを送る」の切り替えと、送り先の覚え。
///
/// 切り替えに見せている送り先（`shown`）と、答えたときの送り先（`answered`）を分けて持ち、送るのは答えたときの分
/// だけにする。切り替えの見えない所で答えたときや、答えてから届くまでの間に来た似た判断待ちには、送らない（#1018）。
#[derive(Default)]
pub struct Forwards {
    shown: HashMap<AttentionId, Plan>,
    /// 送る待ちか、送っている途中の答えの送り先。切り替えを入れずに答えたものも、空で持つ。
    answered: HashMap<AttentionId, Plan>,
}

impl Forwards {
    /// `id` の切り替えが入っているか。
    pub fn is_on(&self, id: &AttentionId) -> bool {
        self.shown.contains_key(id)
    }

    /// `id` の切り替えに見せている送り先を `plan` にする。送り先がなければ、切り替えは入っていない。もう答えたあと
    /// なら、`plan` にない相手（ほかで閉じた、組から外した）へは送らない。足しはしない。
    pub fn show(&mut self, id: &AttentionId, plan: Plan) {
        if let Some(answered) = self.answered.get_mut(id) {
            let before = std::mem::take(&mut answered.targets);
            // 残す相手は、いまの中身にする（選択肢の並びが替わっていても、同じ案を選ぶため）。
            answered.targets = in_both(&plan.targets, &before).cloned().collect();
        }
        if plan.targets.is_empty() {
            self.shown.remove(id);
        } else {
            self.shown.insert(id.clone(), plan);
        }
    }

    /// 利用者が `id` の切り替えを入れた。答えて届くのを待っている間なら、いま見せている送り先にも送る。
    pub fn switch_on(&mut self, id: &AttentionId, plan: Plan) {
        if let Some(answered) = self.answered.get_mut(id) {
            *answered = plan.clone();
        }
        self.show(id, plan);
    }

    /// `id` の切り替えが画面から消えた。答えて届くのを待っている間は、戻ってきたときのために残す。
    pub fn put_away(&mut self, id: &AttentionId) {
        if !self.answered.contains_key(id) {
            self.shown.remove(id);
        }
    }

    /// `id` に答えた。切り替えが見えていれば（`seen`）送り先をいま見せているものに決め、見えていなければ送り先なし
    /// にする。送るのを待っている間の押し直し（`again`）では、初めに決めた送り先のままにする。
    pub fn answer(&mut self, id: &AttentionId, seen: bool, again: bool) {
        if seen && again && self.answered.contains_key(id) {
            return;
        }
        let plan = self.shown.get(id).filter(|_| seen).cloned();
        self.answered.insert(id.clone(), plan.unwrap_or_default());
    }

    /// `id` の答えを取り消したか、送れなかった。切り替えが画面になければ（`placed` が偽）、切に戻す。
    pub fn stop(&mut self, id: &AttentionId, placed: bool) {
        self.answered.remove(id);
        if !placed {
            self.shown.remove(id);
        }
    }

    /// `id` の答えが届いたら送る相手の、`shown` の中での数。届くのを待っている答えがなければ `None`。
    pub fn going(&self, id: &AttentionId, shown: &[AttentionItem]) -> Option<usize> {
        let plan = self.answered.get(id)?;
        Some(in_both(shown, &plan.targets).count())
    }

    /// `id` の答えが届いた。同じ答えを送る組があれば取り出す。
    pub fn take(&mut self, id: &AttentionId) -> Option<Plan> {
        self.shown.remove(id);
        self.answered
            .remove(id)
            .filter(|plan| !plan.targets.is_empty())
    }
}

/// `items` のうち、`others` にもあるもの。
fn in_both<'a>(
    items: &'a [AttentionItem],
    others: &'a [AttentionItem],
) -> impl Iterator<Item = &'a AttentionItem> {
    items
        .iter()
        .filter(|item| others.iter().any(|other| other.id == item.id))
}

/// 直近に閉じた似た問いへの、利用者の答え1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierAnswer {
    /// 似た問いの題（記号を外した1行）。
    pub title: String,
    /// そのときの答え（サービスが付けた要約。届いたかは除く）。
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
        // 届いたかは後から変わるので、ここでは出さない（#90）。
        let Some(answer) = delivery::answer_only(r).filter(|a| !a.trim().is_empty()) else {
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
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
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
            cwd: None,
            approval: None,
        });
        item
    }

    fn choice(indexes: &[u32]) -> AttentionAnswer {
        AttentionAnswer::Choice(ChoiceAnswer {
            indexes: indexes.to_vec(),
            edits: None,
            reason: None,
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

    fn plan(ids: &[&str]) -> Plan {
        let of = |id: &&str| item(id, 1, AttentionKind::Decision, "マージする？", &["はい"]);
        Plan {
            targets: ids.iter().map(of).collect(),
            ..Plan::default()
        }
    }

    fn sent(forwards: &mut Forwards, id: &AttentionId) -> Vec<String> {
        let plan = forwards.take(id).unwrap_or_default();
        plan.targets.into_iter().map(|t| t.id.0).collect()
    }

    #[test]
    fn only_the_ones_shown_when_answering_get_the_same_answer() {
        let a = AttentionId("a".to_owned());
        let mut f = Forwards::default();
        f.switch_on(&a, plan(&["b"]));
        f.show(&a, plan(&["b", "c"]));
        f.answer(&a, true, false);
        // 答えたあとに d が来て、b はほかで閉じた。押し直しても、送り先は増えない。
        f.show(&a, plan(&["c", "d"]));
        f.answer(&a, true, true);
        assert_eq!(f.going(&a, &plan(&["c", "d"]).targets), Some(1));
        assert_eq!(sent(&mut f, &a), ["c"]);
        assert!(!f.is_on(&a) && sent(&mut f, &a).is_empty());
    }

    #[test]
    fn answering_without_the_switch_in_sight_goes_to_that_one_only() {
        let a = AttentionId("a".to_owned());
        let mut f = Forwards::default();
        // 送り先がなくなって切り替えが消えてから答え、そのあとに似たものが来た。
        f.switch_on(&a, plan(&["b"]));
        f.show(&a, plan(&[]));
        f.answer(&a, false, false);
        f.show(&a, plan(&["c"]));
        assert!(sent(&mut f, &a).is_empty());
        // 答えて画面を移り、切り替えの見えない所で取り消して、答え直した。
        f.switch_on(&a, plan(&["b"]));
        f.answer(&a, true, false);
        f.stop(&a, false);
        assert!(!f.is_on(&a));
        f.answer(&a, false, false);
        assert!(sent(&mut f, &a).is_empty());
        // 取り消さずに、見えない所で答え直した。
        f.switch_on(&a, plan(&["b"]));
        f.answer(&a, true, false);
        f.answer(&a, false, true);
        assert!(sent(&mut f, &a).is_empty());
    }

    #[test]
    fn the_switch_can_change_until_the_answer_arrives() {
        let a = AttentionId("a".to_owned());
        let mut f = Forwards::default();
        // 切のまま答え、届く前に入れた。
        f.show(&a, plan(&[]));
        f.answer(&a, true, false);
        f.switch_on(&a, plan(&["b"]));
        assert_eq!(sent(&mut f, &a), ["b"]);
        // 入れて答え、届く前に切った。
        f.switch_on(&a, plan(&["b"]));
        f.answer(&a, true, false);
        f.show(&a, plan(&[]));
        assert!(sent(&mut f, &a).is_empty());
        // 入れて答え、画面を離れて戻った。
        f.switch_on(&a, plan(&["b"]));
        f.answer(&a, true, false);
        f.put_away(&a);
        assert!(f.is_on(&a));
        f.show(&a, plan(&["b"]));
        assert_eq!(sent(&mut f, &a), ["b"]);
    }

    #[test]
    fn a_failed_answer_starts_over() {
        let a = AttentionId("a".to_owned());
        let mut f = Forwards::default();
        // 切のまま答えて送れず、そのあとで入れて画面を離れ、見えない所で送り直した。
        f.answer(&a, true, false);
        f.stop(&a, true);
        f.switch_on(&a, plan(&["b"]));
        f.put_away(&a);
        f.answer(&a, false, false);
        assert!(sent(&mut f, &a).is_empty());
        // 入れて答えて送れず、同じ画面で送り直した。
        f.switch_on(&a, plan(&["b"]));
        f.answer(&a, true, false);
        f.stop(&a, true);
        f.answer(&a, true, false);
        assert_eq!(sent(&mut f, &a), ["b"]);
    }

    #[test]
    fn targets_are_sent_as_they_are_now() {
        let a = AttentionId("a".to_owned());
        let mut f = Forwards::default();
        f.switch_on(&a, plan(&["b"]));
        f.answer(&a, true, false);
        let mut now = plan(&["b"]);
        now.targets[0].options = vec!["いいえ".to_owned(), "はい".to_owned()];
        f.show(&a, now.clone());
        assert_eq!(f.take(&a).map(|plan| plan.targets), Some(now.targets));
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
            reason: None,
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

    /// 同じ文の操作でも、どの作業のものかが分かるように出す（#2161）。
    #[test]
    fn a_permission_is_named_by_the_work_of_its_session() {
        let track = |id: &str, title: &str, links: serde_json::Value| {
            serde_json::json!({
                "track": {
                    "id": id, "project": "p", "title": title, "column": "in_progress", "links": links,
                    "created_at": "2001-09-09T01:46:40Z", "updated_at": "2001-09-09T01:46:40Z",
                },
                "freshness": "unobserved", "open_attention": 0, "sort_key": id,
            })
        };
        let work =
            serde_json::json!({"project": "p", "repo": {"owner": "o", "name": "r"}, "issue": 44});
        let bind = |kind: &str, data: serde_json::Value, session: &str| serde_json::json!({"target": {"kind": kind, "data": data}, "session": session});
        let issue = serde_json::json!([{
            "item": {"kind": "issue", "data": {"repo": {"owner": "o", "name": "r"}, "number": 7}},
            "origin": "auto",
        }]);
        let state: StateSnapshot = serde_json::from_value(serde_json::json!({
            "rev": 1,
            "generated_at": "2001-09-09T01:46:40Z",
            "projects": [{"id": "p", "name": "企画", "column": "in_progress", "active": true}],
            "works": [], "sessions": [], "attention": [], "sources": [],
            "tracks": [track("t1", "番号のある Track", issue), track("t2", "題だけの Track", serde_json::json!([]))],
            "bindings": [
                bind("track", "t1".into(), "work"),
                bind("work", work, "work"),
                bind("track", "archived".into(), "archived"),
                bind("project", "p".into(), "archived"),
                bind("track", "t1".into(), "issue"),
                bind("project", "p".into(), "track"),
                bind("track", "t2".into(), "track"),
                bind("project", "p".into(), "chat"),
            ],
        }))
        .unwrap();
        let of = |session: Option<&str>| {
            let mut item = permission("a", 1, "Bash", "git push");
            item.session = session.map(|id| deck_api::SessionId(id.into()));
            origin(&state, &item)
        };
        assert_eq!(of(Some("work")), "・企画 #44");
        assert_eq!(of(Some("issue")), "・企画 #7");
        assert_eq!(of(Some("track")), "・企画「題だけの Track」");
        assert_eq!(of(Some("archived")), "・企画");
        assert_eq!(of(Some("chat")), "・企画");
        assert_eq!(of(Some("unknown")), "");
        assert_eq!(of(None), "");
    }

    /// 見ていない中身への許可は、送らない（#1894）。
    #[test]
    fn an_allow_does_not_reach_another_input_at_the_same_path() {
        let write = |id: &str, input: &str| {
            let mut item = permission(id, 1, "Write", input);
            item.permission.as_mut().unwrap().blocked_path = Some("/outside/note.txt".into());
            item
        };
        let allow = AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        });
        let (a, b) = (
            write("a", r#"{"content":"a"}"#),
            write("b", r#"{"content":"b"}"#),
        );
        assert_eq!(groups(&[&a, &b]).len(), 1);
        assert_eq!(forwarded(&a, &allow, &b), Err("入力が違う"));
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

    /// Codex に届いたか（#90）は後から変わるので出さず、違うだけの答えは1つにまとめる。
    #[test]
    fn earlier_answers_do_not_say_whether_codex_got_them() {
        let now = Timestamp::from_unix_secs(1_765_000_000 + 100_000).unwrap();
        let resolved = ["pending", "written"].map(|state| {
            let mut item = permission(state, 0, "commandExecution", "ls");
            let shown = closed("x", "コマンドを実行してよいですか", "許可（途中）", 95_000);
            item.status = shown.status;
            item.resolved_at = shown.resolved_at;
            item.display = shown.display;
            item.answer = Some(AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: None,
                edited_risk: None,
            }));
            item.permission.as_mut().unwrap().approval = Some(deck_api::ApprovalOffer {
                generation: "g".into(),
                fingerprint: "f".into(),
                choices: Vec::new(),
                delivery: Some(deck_api::ApprovalDelivery {
                    state: state.into(),
                    reason: None,
                }),
            });
            item
        });
        let open = permission("o", 99_000, "commandExecution", "ls");
        let found = earlier_answers(&open, &resolved, now);
        let answers: Vec<&str> = found.iter().map(|f| f.answer.as_str()).collect();
        assert_eq!(answers, ["許可"]);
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
