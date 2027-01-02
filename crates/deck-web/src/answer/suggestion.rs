//! Idea の提案の判断待ち（[`AttentionItem::suggestion`]、#203）の、ブラウザなしで試せる部分。
//!
//! まとめて判断する専用のルートはないので、1件ずつの答えのルートを順に呼ぶ。件ごとの鍵は、確かめを出した
//! ときに決め、やり直しでも同じものを使う（届いていた答えは、二重に記録されない）。

use std::collections::HashSet;

use deck_api::{
    AttentionAnswer, AttentionId, AttentionItem, ChoiceAnswer, IdeaRecommendation, IdeaSuggestion,
    IdempotencyKey,
};

/// 「精査済みにする」の添字（サービスの選択肢の並び）。
pub const APPROVE: u32 = 0;
/// 「精査済みにしない」の添字。
pub const REJECT: u32 = 1;

/// 確度の読み方。提案を答える欄に添える。
pub const NOTE: &str = "確度は AI の自己申告の目安で、権限の境界ではありません。「精査済みにする」は印を付けるだけで、採用はしません。";

/// 精査の勧めの文言。
pub fn recommend_label(recommend: IdeaRecommendation) -> &'static str {
    match recommend {
        IdeaRecommendation::Adopt => "採用を勧める",
        IdeaRecommendation::Hold => "保留を勧める",
        IdeaRecommendation::Decline => "見送りを勧める",
    }
}

/// 提案の欄の見出し（確度と勧め）。
pub fn head(found: &IdeaSuggestion) -> String {
    format!(
        "確度 {}%・勧め：{}",
        found.confidence,
        recommend_label(found.recommend)
    )
}

/// 提案への答え。理由は前後の空白を落とし、空なら付けない。
pub fn answer(index: u32, reason: &str) -> AttentionAnswer {
    let reason = reason.trim();
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: (!reason.is_empty()).then(|| reason.to_owned()),
    })
}

/// まとめての判断で出す、答えの名前。
pub fn decision_label(index: u32) -> &'static str {
    if index == APPROVE {
        "精査済みにする"
    } else {
        "精査済みにしない"
    }
}

/// まとめて判断するうちの1件。
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// 確かめで見せた判断待ち。答えはこの中身に対して送る。
    pub item: AttentionItem,
    /// 確かめで見せた題。
    pub title: String,
    pub key: IdempotencyKey,
    /// 送った結果。まだ返っていなければ `None`。失敗は理由。
    pub result: Option<Result<(), String>>,
}

/// 確かめた1回分のまとめての判断。
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub index: u32,
    pub reason: String,
    pub targets: Vec<Target>,
}

impl Batch {
    /// 選んだ件だけを、画面の並びのまま確かめに載せる。1件も選んでいなければ `None`。
    pub fn pick(
        items: &[AttentionItem],
        selected: &HashSet<AttentionId>,
        index: u32,
        reason: String,
        title: impl Fn(&AttentionItem) -> String,
        mut key: impl FnMut() -> IdempotencyKey,
    ) -> Option<Self> {
        let targets: Vec<Target> = items
            .iter()
            .filter(|item| selected.contains(&item.id))
            .map(|item| Target {
                title: title(item),
                item: item.clone(),
                key: key(),
                result: None,
            })
            .collect();
        (!targets.is_empty()).then_some(Batch {
            index,
            reason,
            targets,
        })
    }

    /// 送る前の確かめの1行目。
    pub fn confirm_head(&self) -> String {
        format!(
            "次の {} 件を「{}」で答えます。",
            self.targets.len(),
            decision_label(self.index)
        )
    }

    /// 送る答え。全部の件で同じ。
    pub fn answer(&self) -> AttentionAnswer {
        answer(self.index, &self.reason)
    }

    /// 結果ごとの題と理由。成功した分と失敗した分を分けて出す。
    pub fn outcome(&self) -> (Vec<String>, Vec<(String, String)>) {
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for target in &self.targets {
            match &target.result {
                Some(Ok(())) => done.push(target.title.clone()),
                Some(Err(why)) => failed.push((target.title.clone(), why.clone())),
                None => {}
            }
        }
        (done, failed)
    }
}

/// まとめての判断の段。
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Stage {
    /// 選んでいる。
    #[default]
    Pick,
    /// 件数と題を見せて、送る前に確かめている。
    Confirm(Batch),
    Sending(Batch),
    /// 送り終えた。
    Done(Batch),
}

impl Stage {
    pub fn is_pick(&self) -> bool {
        matches!(self, Stage::Pick)
    }

    /// 送り始める。送るのは、確かめた分（初回）か、失敗した分（やり直し）だけ。送っている間にもう一度
    /// 呼んでも `None`。
    pub fn start(&mut self) -> Option<Vec<Target>> {
        let mut batch = match self {
            Stage::Confirm(batch) | Stage::Done(batch) => batch.clone(),
            Stage::Pick | Stage::Sending(_) => return None,
        };
        let mut send = Vec::new();
        for target in &mut batch.targets {
            if !matches!(target.result, Some(Ok(()))) {
                target.result = None;
                send.push(target.clone());
            }
        }
        if send.is_empty() {
            return None;
        }
        *self = Stage::Sending(batch);
        Some(send)
    }

    /// 1件の結果を記録する。全部返ったら送り終える。
    pub fn record(&mut self, id: &AttentionId, result: Result<(), String>) {
        let Stage::Sending(batch) = self else {
            return;
        };
        if let Some(target) = batch.targets.iter_mut().find(|t| &t.item.id == id) {
            target.result = Some(result);
        }
        if batch.targets.iter().all(|t| t.result.is_some()) {
            *self = Stage::Done(std::mem::replace(
                batch,
                Batch {
                    index: APPROVE,
                    reason: String::new(),
                    targets: Vec::new(),
                },
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{AttentionKind, IdeaSuggestion, Timestamp, TrackId};

    use super::*;

    fn item(id: &str) -> AttentionItem {
        let mut item: AttentionItem = serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": AttentionKind::Decision,
            "status": "open",
            "ask": "精査済みにしますか",
            "options": ["精査済みにする", "精査済みにしない"],
            "created_at": Timestamp::parse_rfc3339("2027-01-01T00:00:00Z").unwrap(),
        }))
        .unwrap();
        item.suggestion = Some(IdeaSuggestion {
            track: TrackId(id.to_owned()),
            confidence: 40,
            recommend: IdeaRecommendation::Hold,
            rationale_markdown: "根拠".to_owned(),
        });
        item
    }

    fn confirm(ids: &[&str]) -> Stage {
        Stage::Confirm(Batch {
            index: APPROVE,
            reason: "まとめて確かめた".to_owned(),
            targets: ids
                .iter()
                .map(|id| Target {
                    item: item(id),
                    title: (*id).to_owned(),
                    key: IdempotencyKey(format!("key-{id}")),
                    result: None,
                })
                .collect(),
        })
    }

    #[test]
    fn only_the_chosen_ones_are_confirmed_with_their_count_and_titles() {
        let items = [item("a"), item("b"), item("c")];
        let pick = |ids: &[&str]| {
            let selected = ids.iter().map(|id| AttentionId((*id).to_owned())).collect();
            Batch::pick(
                &items,
                &selected,
                REJECT,
                String::new(),
                |item| format!("題 {}", item.id.0),
                || IdempotencyKey("key".to_owned()),
            )
        };
        // 何も選ばないうちは、確かめも出ない。
        assert_eq!(pick(&[]), None);
        let batch = pick(&["c", "a", "消えた件"]).unwrap();
        assert_eq!(
            batch.confirm_head(),
            "次の 2 件を「精査済みにしない」で答えます。"
        );
        let titles: Vec<&str> = batch.targets.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["題 a", "題 c"]);
    }

    #[test]
    fn the_head_shows_the_confidence_and_the_recommendation() {
        let found = item("a").suggestion.unwrap();
        assert_eq!(head(&found), "確度 40%・勧め：保留を勧める");
    }

    #[test]
    fn a_reason_is_trimmed_and_left_out_when_blank() {
        let AttentionAnswer::Choice(choice) = answer(REJECT, "  重複している \n") else {
            panic!("選択の答えでない");
        };
        assert_eq!(choice.indexes, [1]);
        assert_eq!(choice.reason.as_deref(), Some("重複している"));
        let AttentionAnswer::Choice(choice) = answer(APPROVE, "  \n ") else {
            panic!("選択の答えでない");
        };
        assert_eq!(choice.reason, None);
    }

    #[test]
    fn a_suggestion_is_not_answered_in_one_tap() {
        let mut item = item("a");
        item.display = serde_json::from_value(serde_json::json!({
            "kind_label": "判断", "title": "問い", "can_remember": false, "one_tap": true,
        }))
        .unwrap();
        assert!(!crate::answer::answers_in_one_tap(&item));
        item.suggestion = None;
        assert!(crate::answer::answers_in_one_tap(&item));
    }

    #[test]
    fn starting_twice_sends_once() {
        let mut stage = confirm(&["a", "b"]);
        assert_eq!(stage.start().map(|send| send.len()), Some(2));
        assert_eq!(stage.start(), None);
    }

    #[test]
    fn only_failed_targets_are_sent_again_with_the_same_key() {
        let mut stage = confirm(&["a", "b"]);
        stage.start();
        stage.record(&AttentionId("a".to_owned()), Ok(()));
        assert!(matches!(stage, Stage::Sending(_)));
        stage.record(&AttentionId("b".to_owned()), Err("届かない".to_owned()));
        let Stage::Done(batch) = &stage else {
            panic!("送り終えていない");
        };
        assert_eq!(
            batch.outcome(),
            (
                vec!["a".to_owned()],
                vec![("b".to_owned(), "届かない".to_owned())]
            )
        );

        let again = stage.start().unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].key, IdempotencyKey("key-b".to_owned()));
        stage.record(&AttentionId("b".to_owned()), Ok(()));
        // 全部届いたあとは、押しても送らない。
        assert_eq!(stage.start(), None);
    }

    #[test]
    fn nothing_is_sent_before_confirming() {
        assert_eq!(Stage::Pick.start(), None);
        assert_eq!(confirm(&[]).start(), None);
    }
}
