//! 作業を始めるのを待たせているわけの集計（`GET /v2/start-stats`、#484）。上限で待たせることは `start_cap.rs` が見る。

use serde_json::json;

use crate::common::*;

fn open(dir: &std::path::Path) -> Harness {
    let h = harness_in_data_dir(dir);
    h.service.poll_works().unwrap();
    h
}

async fn stats(h: &Harness) -> StartStats {
    read(h.get(START_STATS_PATH).await).await
}

async fn start(h: &Harness, issue: u32) -> SessionId {
    let track = card_of(&h.state().await, issue).track.id;
    let mut request = start_request(SessionRole::Work, &format!("w{issue}"));
    request.target = BindingTarget::Track(track);
    let started = h.post("/v2/sessions", &request).await;
    assert!(started.status().is_success(), "{:?}", started.status());
    read::<SessionResponse>(started).await.session.id
}

#[tokio::test]
async fn it_shows_the_caps_and_what_runs_now() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path());
    let empty = stats(&h).await;
    assert_eq!(empty.days, START_STATS_DEFAULT_DAYS);
    assert_eq!(empty.since.secs_until(empty.until), 7 * 24 * 60 * 60);
    assert!(empty.projects.is_empty() && empty.waiting.is_empty());
    assert!(empty.oldest.is_none() && empty.policy_problems.is_empty());

    // 設定は使うたびに読む。
    let policy = dir.path().join("start-policy.json");
    let text =
        r#"{"projects": [{"project": "p", "max_running": 1}, {"project": "x", "max_running": 0}]}"#;
    std::fs::write(&policy, text).unwrap();
    let first = start(&h, 1).await;
    let shown = stats(&h).await;
    let [project, other] = shown.projects.as_slice() else {
        panic!("{shown:?}");
    };
    assert_eq!(project.project, ProjectId("p".into()));
    assert_eq!((project.max_running, project.running), (Some(1), 1));
    assert_eq!((project.started, project.waited), (0, 0));
    // 登録のない企画の上限は、書き間違いかもしれないので知らせる。
    assert_eq!((&*other.project.0, other.max_running), ("x", Some(0)));
    let problems = &shown.policy_problems;
    assert!(
        problems.len() == 1 && problems[0].contains("企画 x"),
        "{problems:?}"
    );

    // 手が空けば、数えない。読めない設定に替わっても、最後に読めた上限を使う。
    h.owned_state(&first, SessionState::Idle, SessionRole::Work);
    h.advance(120);
    assert_eq!(stats(&h).await.projects[0].running, 0);
    std::fs::write(&policy, "{").unwrap();
    let broken = stats(&h).await;
    assert_eq!(broken.projects[0].max_running, Some(1));
    assert_eq!(broken.policy_problems.len(), 2);
}

/// 前に残した記録と控えを読む。
#[tokio::test]
async fn it_counts_the_log_and_lists_the_waits() {
    let dir = tempfile::tempdir().unwrap();
    let h = open(dir.path());
    let mut waiting = card_of(&h.state().await, 1).track;
    waiting.lanes = vec!["tracks".into()];
    waiting.auto_start = Some(AutoStart {
        prompt: None,
        started: None,
    });
    let track = waiting.id.clone();
    h.emit(vec![DeckEvent::TrackUpdated(waiting)]);
    let now = stats(&h).await.until;
    let at = serde_json::to_value(now).unwrap();
    let log = json!({
        "v": 1, "at": at, "project": "p", "track": track, "kind": "started", "via": "auto",
        "session": "s", "waited": { "project_cap": 90 },
    });
    std::fs::write(dir.path().join("start-log.jsonl"), format!("{log}\n")).unwrap();
    let wait = |reason| json!({ "wait": { "project": "p", "since": at, "reason": reason, "reason_since": at } });
    let waits = json!({
        "version": 1, "tracks": { track.0.clone(): wait("project_cap"), "gone": wait("host") },
    });
    std::fs::write(dir.path().join("start-waits.json"), waits.to_string()).unwrap();
    drop(h);

    let h = open(dir.path());
    let shown = stats(&h).await;
    assert_eq!(shown.oldest, Some(now));
    let project = &shown.projects[0];
    assert_eq!((project.started, project.waited), (1, 1));
    let reasons = &project.reasons;
    assert_eq!(reasons.len(), 1);
    assert_eq!(
        (reasons[0].reason, reasons[0].count, reasons[0].secs),
        (StartWait::ProjectCap, 1, 90)
    );
    let [waiting] = shown.waiting.as_slice() else {
        panic!("{shown:?}");
    };
    assert_eq!((&waiting.track, waiting.place), (&track, Some(1)));
    assert_eq!(waiting.reason, StartWait::ProjectCap);
}

#[tokio::test]
async fn the_number_of_days_is_checked() {
    let h = harness();
    for (days, status) in [
        ("0", StatusCode::BAD_REQUEST),
        ("91", StatusCode::BAD_REQUEST),
        ("90", StatusCode::OK),
    ] {
        let path = format!("{START_STATS_PATH}?days={days}");
        assert_eq!(h.get(&path).await.status(), status, "{days}");
    }
}
