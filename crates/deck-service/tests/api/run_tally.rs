//! 実績表の口（`GET /v2/run-tally`、#247 の③）。

use crate::common::*;

fn finished(session: &SessionId, cost_usd: f64) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: session.clone(),
        turn_id: None,
        is_error: false,
        stop_reason: None,
        duration_ms: 4_000,
        usage: Usage {
            input_tokens: 10,
            output_tokens: 2,
            cache_read_tokens: 100,
            cost_usd,
        },
        models: Vec::new(),
    })
}

#[tokio::test]
async fn the_run_tally_lists_thin_rows_and_follows_the_filters() {
    let h = harness();
    // 台帳にまだ行がなくても、記録はしているので `recording` は true で行は空。
    let empty: RunTallyTable = read(h.get(RUN_TALLY_PATH).await).await;
    assert!(empty.recording);
    assert!(empty.rows.is_empty());

    // 作業セッションを1つ動かした Track を、PR の merge で決着させる。
    let track = card_of(&h.state().await, 1).track.id;
    let mut request = start_request(SessionRole::Work, "w1");
    request.target = BindingTarget::Track(track.clone());
    let work: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    h.emit(vec![finished(&work.session.id, 0.25)]);
    let links = format!("/v2/tracks/{track}/links");
    let _: Track = read(
        h.post(&links, &link_request(TrackItem::Pr(item(7)), "l1"))
            .await,
    )
    .await;
    let mut summary = work_summary(1, Column::Todo);
    summary.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(summary)]);
    let change = UpdateTrackRequest {
        tags: Some(vec![Tag("kind:implement".into())]),
        column: Some(Column::Done),
        ..track_change("t1")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &change).await).await;

    // 1件だけの行も省かずに返し、薄い行の印を付ける。
    let table: RunTallyTable = read(h.get(RUN_TALLY_PATH).await).await;
    assert!(table.recording);
    assert_eq!(table.rows.len(), 1, "{table:?}");
    let row = &table.rows[0];
    assert_eq!(row.kind, "implement");
    assert_eq!(row.executor.as_deref(), Some("claude_code"));
    assert_eq!((row.runs, row.adopted, row.reverted), (1, 1, 0));
    assert_eq!((row.abandoned, row.failed), (0, 0));
    assert_eq!(row.median_cost_micro_usd, 250_000);
    assert!(row.median_active_ms > 0);
    assert!(row.thin);

    // 絞り込み：企画と期間。
    let mine: RunTallyTable = read(h.get(&format!("{RUN_TALLY_PATH}?project=p")).await).await;
    assert_eq!(mine.rows.len(), 1);
    let other: RunTallyTable = read(h.get(&format!("{RUN_TALLY_PATH}?project=other")).await).await;
    assert!(other.rows.is_empty());
    let later: RunTallyTable = read(
        h.get(&format!("{RUN_TALLY_PATH}?since=2999-01-01T00:00:00Z"))
            .await,
    )
    .await;
    assert!(later.rows.is_empty());
    let before: RunTallyTable = read(
        h.get(&format!("{RUN_TALLY_PATH}?until=2000-01-01T00:00:00Z"))
            .await,
    )
    .await;
    assert!(before.rows.is_empty());

    // 読めない時刻は断る。
    let bad = h.get(&format!("{RUN_TALLY_PATH}?since=yesterday")).await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_track_card_carries_the_running_total_of_its_work() {
    let h = harness();
    let track = card_of(&h.state().await, 1).track.id;
    let mut request = start_request(SessionRole::Work, "w1");
    request.target = BindingTarget::Track(track);
    let work: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    assert_eq!(card_of(&h.state().await, 1).display.run, None);

    h.emit(vec![finished(&work.session.id, 0.25)]);
    let run = card_of(&h.state().await, 1).display.run.expect("累計");
    assert_eq!(run.cost_state, CardCostState::Complete);
    assert_eq!(run.cost_micro_usd, Some(250_000));

    h.emit(vec![finished(&work.session.id, 0.0)]);
    let run = card_of(&h.state().await, 1).display.run.expect("累計");
    assert_eq!(run.cost_state, CardCostState::Partial);
    assert_eq!(run.cost_label, "API換算 $0.25以上");
}
