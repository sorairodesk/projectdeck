//! Idea の判定の確度による振り分け（#203）：しきい値に届けば精査済みの印を付け、届かなければ提案を
//! 付けた判断待ちにする。列は動かさない。

use crate::common::*;
use crate::idea_judgments::{Judged, ideas};

const SETTINGS: &str = "/v2/idea-confidence-settings";

fn setting(threshold: Option<u8>, k: &str) -> SetIdeaConfidenceSettingRequest {
    SetIdeaConfidenceSettingRequest {
        project: ProjectId("p".into()),
        threshold,
        idempotency_key: key(k),
    }
}

async fn set(j: &Judged, threshold: Option<u8>, k: &str) {
    let saved: IdeaConfidenceSetting = read(j.h.post(SETTINGS, &setting(threshold, k)).await).await;
    assert_eq!(saved.threshold, threshold);
}

async fn suggestions(j: &Judged) -> Vec<AttentionItem> {
    let mut items = j.h.state().await.attention;
    items.retain(|item| item.suggestion.is_some());
    items
}

async fn vetted(j: &Judged, issue: u32) -> bool {
    let card = card_of(&j.h.state().await, issue);
    card.display.idea.is_some_and(|idea| idea.vetted)
}

async fn choose(j: &Judged, item: &AttentionItem, index: u32, k: &str) {
    let choice = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    });
    let _: AttentionItem = read(answer(&j.h, &item.id, choice, k).await).await;
}

/// 取り込んだ作業を書き換えて、読み直させる。
fn change_work(j: &Judged, issue: u32, change: impl FnOnce(&mut WorkSummary)) {
    {
        let mut works = j.h.works.lock().unwrap();
        change(&mut works.works[issue as usize - 1]);
    }
    j.h.service.poll_works().unwrap();
}

#[tokio::test]
async fn without_a_threshold_nothing_moves_and_nothing_is_asked() {
    let j = ideas(&["案1"]);
    j.judge.confidence("案1", 100);
    j.run().await;
    assert!(suggestions(&j).await.is_empty());
    assert!(!vetted(&j, 1).await);
    let list: IdeaConfidenceSettingList = read(j.h.get(SETTINGS).await).await;
    assert!(list.settings.is_empty());
}

#[tokio::test]
async fn the_threshold_splits_vetted_ideas_from_suggestions() {
    let j = ideas(&["ちょうど", "未満", "不明"]);
    j.judge.confidence("ちょうど", 70);
    j.judge.confidence("未満", 69);
    set(&j, Some(70), "s1").await;
    j.run().await;

    assert!(vetted(&j, 1).await);
    assert!(!vetted(&j, 2).await);
    assert!(!vetted(&j, 3).await);
    let open = suggestions(&j).await;
    assert_eq!(open.len(), 1);
    let item = &open[0];
    let suggestion = item.suggestion.as_ref().unwrap();
    assert_eq!(suggestion.confidence, 69);
    assert_eq!(suggestion.recommend, IdeaRecommendation::Hold);
    assert_eq!(item.options, ["精査済みにする", "精査済みにしない"]);
    assert_eq!((item.recommended, item.high_impact), (None, None));
    // 作業もセッションも付けないので、開始を止める上限の数に入らない。
    assert!(item.work.is_none() && item.session.is_none());
    // 列は動かさない。
    assert_eq!(card_of(&j.h.state().await, 1).track.column, Column::Idea);

    // しきい値を外すと、自動で進めず、提案も閉じる。
    set(&j, None, "s2").await;
    assert!(!vetted(&j, 1).await);
    assert!(suggestions(&j).await.is_empty());
}

#[tokio::test]
async fn a_threshold_over_100_is_refused() {
    let j = ideas(&["案"]);
    let response = j.h.post(SETTINGS, &setting(Some(101), "s1")).await;
    error(response, ApiErrorKind::Invalid).await;
}

#[tokio::test]
async fn a_second_judgment_does_not_stack_and_an_answered_idea_is_not_asked_again() {
    let j = ideas(&["案1"]);
    j.judge.confidence("案1", 40);
    set(&j, Some(70), "s1").await;
    j.run().await;
    let first = suggestions(&j).await.remove(0);

    // 読み直しても同じ提案なら、そのまま。
    j.rewrite(1, "直した");
    j.run().await;
    let same = suggestions(&j).await;
    assert_eq!(same.len(), 1);
    assert_eq!(same[0].id, first.id);

    // 確度が変われば出し直し、開くのは1つのまま。
    j.judge.confidence("案1", 50);
    j.rewrite(1, "もう一度直した");
    j.run().await;
    let replaced = suggestions(&j).await;
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].replaces.as_ref(), Some(&first.id));

    choose(&j, &replaced[0], 1, "a1").await;
    j.judge.confidence("案1", 90);
    j.rewrite(1, "さらに直した");
    j.run().await;
    assert!(suggestions(&j).await.is_empty());
    // 「精査済みにしない」と答えた Idea は、確度が届いても自動で進めない。
    assert!(!vetted(&j, 1).await);
}

#[tokio::test]
async fn approving_a_suggestion_vets_the_idea_without_adopting_it() {
    let j = ideas(&["案1"]);
    j.judge.confidence("案1", 40);
    set(&j, Some(70), "s1").await;
    j.run().await;
    let item = suggestions(&j).await.remove(0);

    choose(&j, &item, 0, "a1").await;

    assert!(vetted(&j, 1).await);
    assert_eq!(card_of(&j.h.state().await, 1).track.column, Column::Idea);
    assert!(suggestions(&j).await.is_empty());
}

#[tokio::test]
async fn ideas_the_user_decided_and_outside_issues_are_left_alone() {
    let j = ideas(&["採用", "保留", "見送り", "外の人"]);
    for title in ["採用", "保留", "見送り", "外の人"] {
        j.judge.confidence(title, 40);
    }
    set(&j, Some(30), "s1").await;
    j.run().await;
    assert!(vetted(&j, 4).await);
    set(&j, Some(70), "s2").await;
    let open = suggestions(&j).await;
    assert_eq!(open.len(), 4);

    let track = card_of(&j.h.state().await, 1).track.id;
    adopt(&j.h, &track.0, "adopt").await;
    change_work(&j, 2, |work| {
        // 期限を過ぎた保留でも、利用者が決めたものとする。
        work.triage = Some(IdeaTriage {
            review: None,
            hold: Some(IdeaHold {
                until: at(T0 - 10),
                reason: None,
                at: at(T0 - 20),
                url: "https://example.com".into(),
            }),
        });
    });
    change_work(&j, 3, |work| {
        work.tags.push(Tag(IDEA_DECLINED_LABEL.into()))
    });
    change_work(&j, 4, |work| work.outside_author = Some("someone".into()));
    // 定期の整理が、要らなくなった提案を閉じる。
    j.h.service.tick_coordinators();
    assert!(suggestions(&j).await.is_empty());

    // しきい値を変えても、積み直さず、精査済みにもしない。
    set(&j, Some(30), "s3").await;
    assert!(!vetted(&j, 4).await);
    set(&j, Some(70), "s4").await;
    assert!(suggestions(&j).await.is_empty());
}

#[tokio::test]
async fn open_suggestions_stay_under_the_cap_and_the_rest_follow() {
    let titles = ["案1", "案2", "案3", "案4", "案5", "案6", "案7"];
    let j = ideas(&titles);
    j.judge.confidence("案", 10);
    set(&j, Some(70), "s1").await;
    j.run().await;
    let open = suggestions(&j).await;
    assert_eq!(open.len(), 5);
    j.run().await;
    assert_eq!(suggestions(&j).await.len(), 5);

    choose(&j, &open[0], 1, "a1").await;

    let next = suggestions(&j).await;
    assert_eq!(next.len(), 5);
    assert!(next.iter().all(|item| item.id != open[0].id));
}
