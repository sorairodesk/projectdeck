//! 判断の答え合わせ（#216①）。週に1回、採用して終えた Track と見送った Idea をまとめて聞く。
//! その集計（#216②、`GET /v2/calibration-stats`）。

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
        reason: None,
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

#[tokio::test]
async fn the_stats_count_answered_and_withdrawn_rounds_per_week() {
    let h = harness();
    h.emit(vec![
        DeckEvent::TrackUpdated(track("a", Column::Done, T0 - DAY)),
        DeckEvent::TrackUpdated(track("b", Column::Done, T0 - DAY)),
        declined(5, T0 - 2 * DAY),
    ]);
    // 1週目：採用 a を当たり、b を外れ、見送り #5 を当たりにする。
    h.service.ask_calibration().unwrap();
    let first = calibrations(&h.state().await).remove(0);
    let ok = answer(&h, &first.id, choice(vec![0, 2]), "c1").await;
    assert_eq!(ok.status(), StatusCode::OK);
    // 2週目：答えずに期限で取り下げる（答えなし）。
    h.advance(7 * DAY);
    h.emit(vec![DeckEvent::TrackUpdated(track(
        "c",
        Column::Done,
        T0 + 7 * DAY - 60,
    ))]);
    h.service.ask_calibration().unwrap();
    assert_eq!(calibrations(&h.state().await).len(), 1);
    h.advance(7 * DAY);
    assert!(calibrations(&h.state().await).is_empty());
    // 3週目：開いたまま（待ち）。
    h.emit(vec![DeckEvent::TrackUpdated(track(
        "d",
        Column::Done,
        T0 + 14 * DAY - 60,
    ))]);
    h.service.ask_calibration().unwrap();

    let stats: CalibrationStats = read(h.get(CALIBRATION_STATS_PATH).await).await;
    assert_eq!(stats.weeks, CALIBRATION_STATS_DEFAULT_WEEKS);
    let adopted = &stats.total.adopted;
    assert_eq!(
        (
            adopted.asked,
            adopted.hits,
            adopted.misses,
            adopted.unanswered,
            adopted.open
        ),
        (4, 1, 1, 1, 1)
    );
    let declined = &stats.total.declined;
    assert_eq!((declined.asked, declined.hits, declined.misses), (1, 1, 0));
    assert_eq!(stats.total.adopted_hit_percent, Some(50));
    assert_eq!(stats.total.declined_miss_percent, Some(0));
    let asked: Vec<u32> = stats
        .by_week
        .iter()
        .map(|w| w.tally.adopted.asked + w.tally.declined.asked)
        .collect();
    // 週は今から7日ずつ区切る。2回目（7日前）と3回目（今ちょうど）は最後の週に入る。
    assert_eq!(asked, [0, 0, 3, 2]);
    assert_eq!(stats.by_project.len(), 1);

    // 企画で絞る・週の数を変える。
    let other: CalibrationStats = read(
        h.get(&format!("{CALIBRATION_STATS_PATH}?project=other"))
            .await,
    )
    .await;
    assert_eq!(other.total.adopted.asked + other.total.declined.asked, 0);
    assert!(other.by_project.is_empty());
    let one: CalibrationStats =
        read(h.get(&format!("{CALIBRATION_STATS_PATH}?weeks=1")).await).await;
    assert_eq!(one.by_week.len(), 1);
    assert_eq!(one.total.adopted.open, 1);
    for bad in ["weeks=0", "weeks=105", "weeks=x"] {
        let response = h.get(&format!("{CALIBRATION_STATS_PATH}?{bad}")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
}
