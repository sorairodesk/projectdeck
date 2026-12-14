//! 判断の答え合わせ（#216①）。週に1回、採用して終えた Track と見送った Idea をまとめて聞く。

use crate::common::*;

const DAY: i64 = 24 * 60 * 60;

fn track(id: &str, column: Column, updated: i64) -> Track {
    let mut track: Track = serde_json::from_value(serde_json::json!({
        "id": id,
        "project": "p",
        "title": format!("題 {id}"),
        "column": "idea",
        "created_at": at(T0 - 30 * DAY),
        "updated_at": at(updated),
    }))
    .unwrap();
    track.column = column;
    track
}

/// 見送った Idea：「見送り」のラベルが付いた Issue（見送った Track はしまわれて状態に残らない）。
fn declined(issue: u32, updated: i64) -> DeckEvent {
    let mut work = work_summary(issue, Column::Idea);
    work.title = format!("案 {issue}");
    work.tags = vec![Tag(IDEA_DECLINED_LABEL.into())];
    work.updated_at = Some(at(updated));
    DeckEvent::WorkUpdated(work)
}

fn calibrations(state: &StateSnapshot) -> Vec<AttentionItem> {
    state
        .attention
        .iter()
        .filter(|a| a.id.0.starts_with("calibration:"))
        .cloned()
        .collect()
}

fn choice(indexes: Vec<u32>) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes,
        edits: None,
    })
}

#[tokio::test]
async fn done_and_declined_decisions_are_asked_together_once_a_week() {
    let h = harness();
    h.emit(vec![
        DeckEvent::TrackUpdated(track("done", Column::Done, T0 - DAY)),
        DeckEvent::TrackUpdated(track("going", Column::InProgress, T0 - DAY)),
        DeckEvent::TrackUpdated(track("long-ago", Column::Done, T0 - 9 * DAY)),
        declined(5, T0 - 2 * DAY),
    ]);

    h.service.ask_calibration().unwrap();
    let asks = calibrations(&h.state().await);
    let [ask] = asks.as_slice() else {
        panic!("答え合わせは1つ: {asks:?}");
    };
    assert_eq!(ask.kind, AttentionKind::Decision);
    assert!(ask.multi_select);
    assert_eq!(ask.risk, Some(RiskTier::Read));
    assert_eq!(ask.on_timeout, TimeoutDefault::Cancel);
    assert_eq!(ask.deadline, Some(at(T0 + 7 * DAY)));
    assert_eq!(
        ask.options,
        [
            "採用：題 done（やってよかった）",
            "見送り：案 5（見送ってよかった）",
            "どれも当たりではなかった",
        ]
    );
    // 週に1回だけ。開いている間は次を開かない。
    h.service.ask_calibration().unwrap();
    assert_eq!(calibrations(&h.state().await).len(), 1);

    // 「どれも当たりではなかった」はほかと一緒に選べない。当たりを選べば答えとして残る。
    let mixed = answer(&h, &ask.id, choice(vec![0, 2]), "c1").await;
    assert_eq!(mixed.status(), StatusCode::BAD_REQUEST);
    let hit = answer(&h, &ask.id, choice(vec![0, 1]), "c2").await;
    assert_eq!(hit.status(), StatusCode::OK);
    assert!(calibrations(&h.state().await).is_empty());

    // 1週間たつと見直す。前に聞いた Track は聞き直さず、新しく Done に入ったものだけを聞く。
    h.advance(7 * DAY);
    h.emit(vec![DeckEvent::TrackUpdated(track(
        "done-later",
        Column::Done,
        T0 + 7 * DAY - 60,
    ))]);
    h.service.ask_calibration().unwrap();
    let asks = calibrations(&h.state().await);
    assert_eq!(asks.len(), 1);
    assert_eq!(
        asks[0].options,
        [
            "採用：題 done-later（やってよかった）",
            "どれも当たりではなかった"
        ]
    );

    // 答えなければ7日で取り下げ、結果は残さない（答えずに閉じる）。
    h.advance(7 * DAY);
    assert!(calibrations(&h.state().await).is_empty());
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let withdrawn = closed
        .items
        .iter()
        .find(|a| a.id == asks[0].id)
        .expect("取り下げた答え合わせ");
    assert_eq!(withdrawn.status, AttentionStatus::Dismissed);
    assert_eq!(withdrawn.resolution, Some(AttentionResolution::Expired));
}

#[tokio::test]
async fn nothing_is_opened_when_there_is_nothing_to_look_back_on() {
    let h = harness();
    h.emit(vec![DeckEvent::TrackUpdated(track(
        "going",
        Column::InProgress,
        T0 - DAY,
    ))]);
    h.service.ask_calibration().unwrap();
    assert!(calibrations(&h.state().await).is_empty());
    // 見た時刻は進むので、次に見るのは1週間後。その間に Done に入った Track があっても、すぐには開かない。
    h.emit(vec![DeckEvent::TrackUpdated(track(
        "done",
        Column::Done,
        T0,
    ))]);
    h.service.ask_calibration().unwrap();
    assert!(calibrations(&h.state().await).is_empty());
    h.advance(7 * DAY);
    h.service.ask_calibration().unwrap();
    assert_eq!(calibrations(&h.state().await).len(), 1);
}
