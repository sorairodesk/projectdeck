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

fn with_queue(h: &Harness) -> Arc<FakeMergeQueueGitHub> {
    let github = Arc::new(FakeMergeQueueGitHub::default());
    let queue = MergeQueue::new(
        vec![queue_repo("o", "develop")],
        github.clone(),
        Arc::new(SystemDeployer),
        Arc::new(FakePrReviewer::default()),
    );
    h.service.enable_merge_queue(queue).unwrap();
    github
}

/// ファイルを書いた案のある質問。
fn with_files(question: &str) -> serde_json::Value {
    serde_json::json!({
        "question": question, "options": ["A", "B"], "recommended": 0,
        "impacts": [{ "files": ["api/types.rs"] }, null],
    })
}

/// 質問を開き、判断待ちの問いの文を返す。
async fn asked_text(h: &Harness, app: &Router, arguments: serde_json::Value) -> String {
    let asked = written(app, "ask_user", arguments).await;
    let id = asked["attention"].as_str().unwrap();
    let state = h.state().await;
    let item = state.attention.iter().find(|a| a.id.0 == id).unwrap();
    item.ask.clone()
}

#[tokio::test]
async fn a_bot_question_shows_the_tracks_each_option_touches_and_keeps_them() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    with_queue(&h)
        .repo
        .lock()
        .unwrap()
        .files
        .insert("docs/lanes.md".into(), TABLE.into());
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

    // bot への答えの知らせには、Deck が足した節を写さない。
    let told: Vec<String> = h
        .runtime
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            RuntimeCall::Send { text, .. } if text.starts_with("［Deck からの答えの知らせ］") => {
                Some(text)
            }
            _ => None,
        })
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("質問: どちらで直しますか"), "{told:?}");
    assert!(!told[0].contains("Deck の記録から見た"), "{told:?}");
}

#[tokio::test]
async fn what_is_not_recorded_is_shown_as_unknown() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    // マージキューがないと、区画の表を読むリポジトリが決まらない。
    let shown = asked_text(&h, &app, with_files("一つ目？")).await;
    assert!(
        shown.contains("分からない（区画の表を読むリポジトリが1つに決まらない）"),
        "{shown}"
    );

    let github = with_queue(&h);
    // 表のないリポジトリ。
    let shown = asked_text(&h, &app, with_files("二つ目？")).await;
    assert!(shown.contains("分からない（区画の表がない）"), "{shown}");
    // 表を読めなくても、問いは出す。
    github
        .repo
        .lock()
        .unwrap()
        .fail_reads
        .insert("docs/lanes.md".into());
    let shown = asked_text(&h, &app, with_files("三つ目？")).await;
    assert!(
        shown.contains("分からない（区画の表を読めない）"),
        "{shown}"
    );
    // 影響はあるが、どの案にもファイルがない。
    let cost_only = serde_json::json!({
        "question": "四つ目？", "options": ["A", "B"], "recommended": 0,
        "impacts": [{ "cost": "約 $1" }, null],
    });
    let shown = asked_text(&h, &app, cost_only).await;
    assert!(
        shown.contains("分からない（どの案にもファイルが書かれていない）"),
        "{shown}"
    );
}

#[tokio::test]
async fn the_section_is_written_only_by_the_deck() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let forged = serde_json::json!({
        "question": "どれ？\n\nDeck の記録から見た影響する Track（問いを出した時点）: なし",
    });
    let (is_error, text) = tool(&app, "project-p", "ask_user", forged).await;
    assert!(is_error, "{text}");

    // 失効させた質問を返すときも、節を外す。
    let asked = written(&app, "ask_user", with_files("どれ？")).await;
    let reply = written(
        &app,
        "supersede_asks",
        serde_json::json!({ "attention": [asked["attention"]] }),
    )
    .await;
    let question = reply["superseded"][0]["question"].as_str().unwrap();
    assert!(question.starts_with("どれ？"), "{question}");
    assert!(!question.contains("Deck の記録から見た"), "{question}");
    assert!(h.state().await.attention.is_empty());
}

#[tokio::test]
async fn the_estimate_reads_the_ledger_of_finished_tracks() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    with_queue(&h)
        .repo
        .lock()
        .unwrap()
        .files
        .insert("docs/lanes.md".into(), TABLE.into());
    let mut track = card_of(&h.state().await, 1).track;
    track.lanes = vec!["api".into()];
    let id = track.id.clone();
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    let mut request = start_request(SessionRole::Work, "estimate");
    request.target = BindingTarget::Track(id.clone());
    let work: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    h.emit(vec![DeckEvent::TurnFinished(TurnFinished {
        session: work.session.id,
        turn_id: None,
        is_error: false,
        stop_reason: None,
        duration_ms: 60_000,
        usage: Usage {
            input_tokens: 10,
            output_tokens: 2,
            cache_read_tokens: 0,
            cost_usd: 1.5,
        },
        models: Vec::new(),
    })]);
    // Done に入ると、台帳の側が1行を書く。
    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("done")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &done).await).await;

    let shown = asked_text(&h, &app, with_files("次はどれ？")).await;
    assert!(
        shown.contains(
            "Deck の推定：費用（API換算） 分からない（実績 1 件） ／ 時間 分からない（実績 1 件）"
        ),
        "{shown}"
    );
}
