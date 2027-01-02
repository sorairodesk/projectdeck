//! 実績の台帳（`run-outcomes.jsonl`、#247 の①）。

use crate::common::*;

fn lines(h: &Harness) -> Vec<serde_json::Value> {
    std::fs::read_to_string(h.home.path().join("run-outcomes.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn of_type<'a>(lines: &'a [serde_json::Value], kind: &str) -> Vec<&'a serde_json::Value> {
    lines.iter().filter(|line| line["type"] == kind).collect()
}

fn finished(session: &SessionId, cost_usd: f64, is_error: bool) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: session.clone(),
        turn_id: None,
        is_error,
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

fn waited(session: &SessionId, id: &str, offset_ms: i64, ms: u32) -> TraceSpan {
    TraceSpan {
        session: session.clone(),
        span_id: id.into(),
        parent_id: None,
        turn_id: None,
        kind: SpanKind::Tool,
        name: "Bash".into(),
        status: SpanStatus::Ok,
        started_at: at(T0),
        started_ms: T0 * 1000 + offset_ms,
        duration_ms: Some(ms + 100),
        tokens: None,
        waited_ms: Some(ms),
        error: None,
        detail: None,
    }
}

async fn move_to(h: &Harness, track: &TrackId, column: Column, k: &str) {
    let change = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &change).await).await;
}

#[tokio::test]
async fn a_settled_track_writes_one_line_per_work_session_and_a_reopen_is_kept() {
    let h = harness();
    // 台帳を入れた最初の起動では、決着済みの一覧だけを書く。
    let start = lines(&h);
    assert_eq!(start.len(), 1);
    assert_eq!(start[0]["type"], "kept");

    let track = card_of(&h.state().await, 1).track.id;
    let mut request = start_request(SessionRole::Work, "w1");
    request.target = BindingTarget::Track(track.clone());
    let work: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    let session = work.session.id.clone();
    let launched_at = work.launches.last().unwrap().at;
    // CLI が `init` で知らせた版は、セッションの記録に入る（#225 の③）。
    let mut told = work.session.clone();
    told.cli_version = Some("2.1.40".into());
    h.emit(vec![DeckEvent::SessionUpdated(told)]);
    // Track に紐づかない作業セッションは数えない。
    let other = h.start(SessionRole::Work, "w2").await.session.id;
    h.emit(vec![
        finished(&session, 0.25, false),
        finished(&session, 0.5, true),
        finished(&other, 9.0, false),
    ]);
    // 並んだツールの待ちが重なった分（500 ミリ秒）は1回だけ数える。
    h.emit_spans(vec![
        waited(&session, "toolu_1", 0, 1_500),
        waited(&session, "toolu_2", 1_000, 1_000),
    ]);

    // PR をつないで merge し、Done にする。
    let links = format!("/v2/tracks/{track}/links");
    let _: Track = read(
        h.post(&links, &link_request(TrackItem::Pr(item(7)), "l1"))
            .await,
    )
    .await;
    let mut summary = work_summary(1, Column::Todo);
    summary.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(summary)]);
    let tagged = UpdateTrackRequest {
        tags: Some(vec![Tag("kind:implement".into())]),
        ..track_change("t1")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &tagged).await).await;
    assert_eq!(of_type(&lines(&h), "run").len(), 0, "まだ決着していない");
    move_to(&h, &track, Column::Done, "m1").await;

    let all = lines(&h);
    let runs = of_type(&all, "run");
    assert_eq!(runs.len(), 1, "{all:?}");
    let run = runs[0];
    assert_eq!(run["v"], 1);
    assert_eq!(run["track"], track.0.as_str());
    assert_eq!(run["project"], "p");
    assert_eq!(run["session"], session.0.as_str());
    assert_eq!(run["kind"], "implement");
    assert_eq!(run["outcome"], "adopted");
    assert_eq!(run["track_outcome"], "adopted");
    assert_eq!(run["merged_prs"], 1);
    assert_eq!(run["executor"], "claude_code");
    assert_eq!(run["launches"], 1);
    // 要求にも Track にも企画にもモデルがなかったので、役割の既定で決まった（#613）。
    assert_eq!(run["model_source"], "role_default");
    // 行から Track の起動の記録を辿れるよう、最後の起動の時刻と CLI の版を残す（#225 の③）。
    assert_eq!(
        run["launched_at"],
        serde_json::to_value(launched_at).unwrap()
    );
    assert_eq!(run["harness_version"], "2.1.40");
    assert!(run["settings_hash"].as_str().is_some_and(|h| h.len() == 16));
    assert_eq!(run["cost_micro_usd"], 750_000);
    assert_eq!(run["turns"], 2);
    assert_eq!(run["error_turns"], 1);
    assert_eq!(run["turn_ms"], 8_000);
    assert_eq!(run["waited_ms"], 2_000);
    assert_eq!(run["active_ms"], 6_000);
    assert_eq!(run["linked_prs"], 1);
    assert_eq!(run["tracks_bound"], 1);

    // Done のまま書き換えても、もう一度は書かない。
    let retitle = UpdateTrackRequest {
        title: Some("新しい題".into()),
        ..track_change("t2")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &retitle).await).await;
    assert_eq!(lines(&h).len(), all.len());

    // Done から出すと戻しを書き、また Done に入れると決着をもう一度書く。
    move_to(&h, &track, Column::InProgress, "m2").await;
    let reopened = lines(&h);
    assert_eq!(of_type(&reopened, "reopened").len(), 1);
    assert_eq!(reopened.last().unwrap()["track"], track.0.as_str());
    move_to(&h, &track, Column::Done, "m3").await;
    assert_eq!(of_type(&lines(&h), "run").len(), 2);

    // 実績表では、同じ（Track, セッション）は1件で、戻されたあとの採用は差し戻し。
    let report = h
        .service
        .run_outcome_tally(&RunTallyQuery::default())
        .unwrap();
    assert!(report.recording);
    let rows = report.rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.kind, "implement");
    assert_eq!(row.executor.as_deref(), Some("claude_code"));
    assert_eq!((row.runs, row.adopted, row.reverted), (1, 0, 1));
    assert_eq!(row.median_cost_micro_usd, 750_000);
    assert!(row.thin);
    let elsewhere = RunTallyQuery {
        project: Some(ProjectId("other".into())),
        ..RunTallyQuery::default()
    };
    assert!(
        h.service
            .run_outcome_tally(&elsewhere)
            .unwrap()
            .rows
            .is_empty()
    );
}

#[tokio::test]
async fn a_track_without_work_sessions_writes_nothing() {
    let h = harness();
    let track = card_of(&h.state().await, 1).track.id;
    move_to(&h, &track, Column::Done, "m1").await;
    move_to(&h, &track, Column::Todo, "m2").await;
    assert_eq!(lines(&h).len(), 1, "決着済みの一覧だけ");
}

#[tokio::test]
async fn a_session_on_the_issue_counts_and_an_open_pr_is_not_adopted() {
    let h = harness();
    let track = card_of(&h.state().await, 1).track.id;
    // Track ではなく、つないだ Issue の作業にだけ紐づけたセッションも、その Track の作業。
    let work = h.start(SessionRole::Work, "w1").await;
    h.emit(vec![
        DeckEvent::BindingAdded(WorkBinding {
            session: work.session.id.clone(),
            target: BindingTarget::Work(work_ref(1)),
        }),
        finished(&work.session.id, 0.1, false),
    ]);

    // PR を開いたまま手で Done にしたものは採用としない。
    let links = format!("/v2/tracks/{track}/links");
    let _: Track = read(
        h.post(&links, &link_request(TrackItem::Pr(item(7)), "l1"))
            .await,
    )
    .await;
    let mut summary = work_summary(1, Column::Todo);
    summary.pr = Some(pr(PrState::Open));
    h.emit(vec![DeckEvent::WorkUpdated(summary)]);
    move_to(&h, &track, Column::Done, "m1").await;

    let all = lines(&h);
    let runs = of_type(&all, "run");
    assert_eq!(runs.len(), 1, "{all:?}");
    assert_eq!(runs[0]["session"], work.session.id.0.as_str());
    assert_eq!(runs[0]["outcome"], "abandoned");
    assert_eq!(runs[0]["linked_prs"], 1);
    assert_eq!(runs[0]["merged_prs"], 0);
    assert_eq!(runs[0]["cost_micro_usd"], 100_000);
}

/// 再起動で終わった Codex は、作業の失敗と数えない。ほかの失敗は数える（#90）。
#[tokio::test]
async fn codex_ended_by_a_restart_is_not_a_failed_run() {
    for (why, outcome) in [
        (
            "Deck の再起動で終わった。Codex の会話は起こし直せない",
            "adopted",
        ),
        (
            "終わらせている途中に Deck が止まった。Codex の会話は起こし直せない",
            "adopted",
        ),
        ("ほかのわけ", "failed"),
    ] {
        let h = harness();
        let track = card_of(&h.state().await, 1).track.id;
        let mut work = h.start(SessionRole::Work, "w1").await.session;
        work.provider = Provider::Codex;
        work.state = SessionState::Failed;
        work.restart_handling = Some(RestartHandling {
            at: Timestamp::from_unix_secs(1).unwrap(),
            action: RestartAction::Left,
            reason: why.into(),
        });
        h.emit(vec![
            DeckEvent::BindingAdded(WorkBinding {
                session: work.id.clone(),
                target: BindingTarget::Track(track.clone()),
            }),
            DeckEvent::SessionUpdated(work),
        ]);
        move_to(&h, &track, Column::Done, "m1").await;
        let all = lines(&h);
        assert_eq!(of_type(&all, "run")[0]["outcome"], outcome, "{all:?}");
    }
}
