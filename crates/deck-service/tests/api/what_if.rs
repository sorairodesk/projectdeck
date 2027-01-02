//! 判断の事前シミュレーション（#258）：bot の質問の下に、案ごとの影響する Track を足す。

use std::sync::Arc;

use deck_agent::fake::FakePrReviewer;
use deck_service::{MergeQueue, SystemDeployer};
use deck_sources::fake::FakeMergeQueueGitHub;

use crate::common::*;
use crate::dot::{dot_harness, written};
use crate::external_prs::queue_repo;

const TABLE: &str = "\
| 区画 | 範囲 |
|---|---|
| `api` | `api/**` |
| `tracks` | `tracks.rs` |
";

#[tokio::test]
async fn a_bot_question_shows_the_tracks_each_option_touches_and_keeps_them() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let github = Arc::new(FakeMergeQueueGitHub::default());
    github
        .repo
        .lock()
        .unwrap()
        .files
        .insert("docs/lanes.md".into(), TABLE.into());
    let queue = MergeQueue::new(
        vec![queue_repo("o", "develop")],
        github,
        Arc::new(SystemDeployer),
        Arc::new(FakePrReviewer::default()),
    );
    h.service.enable_merge_queue(queue).unwrap();
    let mut track = card_of(&h.state().await, 1).track;
    track.lanes = vec!["api".into()];
    let title = track.title.clone();
    h.emit(vec![DeckEvent::TrackUpdated(track.clone())]);

    let arguments = serde_json::json!({
        "question": "どちらで直しますか", "options": ["型を変える", "順番を変える"], "recommended": 0,
        "impacts": [{ "files": ["api/types.rs"] }, { "files": ["tracks.rs"] }],
    });
    let asked = written(&app, "ask_user", arguments.clone()).await;
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let ask_of = |state: &StateSnapshot| {
        let item = state.attention.iter().find(|a| a.id == id).unwrap();
        item.ask.clone()
    };
    let shown = ask_of(&h.state().await);
    assert!(
        shown.contains(&format!("- 「型を変える」 区画 api → 1 件：「{title}」")),
        "{shown}"
    );
    assert!(
        shown.contains("- 「順番を変える」 区画 tracks → 確定の区画が重なる Track はない"),
        "{shown}"
    );

    // Track の区画が変わっても、同じ質問は増やさず、問いを出した時点の内容を残す。
    track.lanes = vec!["tracks".into()];
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    let again = written(&app, "ask_user", arguments).await;
    assert_eq!(again["attention"], asked["attention"]);
    assert_eq!(ask_of(&h.state().await), shown);

    let pick = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let closed: AttentionItem = read(answer(&h, &id, pick, "c").await).await;
    assert_eq!(closed.ask, shown, "判断の記録に残る");
}
