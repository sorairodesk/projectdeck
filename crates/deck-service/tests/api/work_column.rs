//! 画面と bot に出す作業の列は、GitHub の看板の Status ではなく Track の列（#775）。

use crate::common::*;

const DETAIL: &str = "/v2/projects/p/works/o/r/1";

fn column_of(state: &StateSnapshot, issue: u32) -> Column {
    let found = state.works.iter().find(|w| w.work == work_ref(issue));
    found.expect("作業がある").column
}

/// 取得元の #1 の看板の列を変えて、取り込み直す。
fn fetch_with(h: &Harness, column: Column) {
    {
        let mut source = h.works.lock().unwrap();
        source.works[0].column = column;
        for detail in &mut source.details {
            detail.summary.column = column;
        }
    }
    h.service.poll_works().unwrap();
}

async fn move_track(h: &Harness, issue: u32, column: Column, k: &str) {
    let id = card_of(&h.state().await, issue).track.id;
    let change = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &change).await).await;
}

async fn detail_column(h: &Harness) -> Column {
    read::<WorkDetail>(h.get(DETAIL).await).await.summary.column
}

#[tokio::test]
async fn shows_the_track_column_while_the_board_still_says_idea() {
    let h = harness();
    fetch_with(&h, Column::Idea);
    assert_eq!(column_of(&h.state().await, 1), Column::Idea);
    // 詳細は取得した値を持ったまま、Track だけを動かす。
    assert_eq!(detail_column(&h).await, Column::Idea);
    let fetched = h.detail_fetches.load(Ordering::SeqCst);

    move_track(&h, 1, Column::Todo, "todo").await;
    assert_eq!(column_of(&h.state().await, 1), Column::Todo);
    assert_eq!(column_of(&h.state().await, 2), Column::Idea);
    assert_eq!(detail_column(&h).await, Column::Todo);
    assert_eq!(h.detail_fetches.load(Ordering::SeqCst), fetched);

    // 看板の Status が Track と違っても、出すのは Track の列。
    fetch_with(&h, Column::Preview);
    assert_eq!(column_of(&h.state().await, 1), Column::Todo);
    assert_eq!(detail_column(&h).await, Column::Todo);
}

#[tokio::test]
async fn bots_read_the_track_column() {
    let h = harness();
    fetch_with(&h, Column::Idea);
    move_track(&h, 1, Column::InProgress, "wip").await;
    let app = mcp_router(h.service.clone());
    let (failed, text) = tool(&app, "global", "deck_state", serde_json::json!({})).await;
    assert!(!failed, "{text}");
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    let work = state["works"].as_array().unwrap().iter();
    let columns: Vec<_> = work
        .map(|w| (w["work"]["issue"].as_u64().unwrap(), w["column"].clone()))
        .collect();
    assert!(columns.contains(&(1, "in_progress".into())), "{columns:?}");
    assert!(columns.contains(&(2, "idea".into())), "{columns:?}");

    // Track を Done にすると、Issue が開いていても、Done を省く一覧には Track と一緒に出ない。
    move_track(&h, 1, Column::Done, "done").await;
    let issues = async |arguments| {
        let (_, text) = tool(&app, "global", "deck_state", arguments).await;
        let state: serde_json::Value = serde_json::from_str(&text).unwrap();
        let works = state["works"].as_array().unwrap().iter();
        works
            .map(|w| w["work"]["issue"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(issues(serde_json::json!({})).await, [2]);
    let all = issues(serde_json::json!({ "include_done": true })).await;
    assert!(all.contains(&1), "{all:?}");
}

#[tokio::test]
async fn closed_issues_stay_done_wherever_the_track_is() {
    let h = harness();
    fetch_with(&h, Column::Done);
    assert_eq!(column_of(&h.state().await, 1), Column::Done);
    for column in [Column::Idea, Column::Todo, Column::Preview] {
        move_track(&h, 1, column, &format!("{column:?}")).await;
        let state = h.state().await;
        assert_eq!(card_of(&state, 1).track.column, column);
        assert_eq!(column_of(&state, 1), Column::Done, "{column:?}");
        assert_eq!(detail_column(&h).await, Column::Done, "{column:?}");
    }
}

#[tokio::test]
async fn issues_without_an_open_track_are_ideas() {
    let h = harness();
    // 外の人が書いた Issue には Track ができない。看板で Todo にされていても Idea で出す。
    let mut outside = work_summary(3, Column::Todo);
    outside.outside_author = Some("someone".into());
    h.emit(vec![DeckEvent::WorkUpdated(outside)]);
    assert_eq!(column_of(&h.state().await, 3), Column::Idea);

    move_track(&h, 1, Column::Preview, "preview").await;
    assert_eq!(column_of(&h.state().await, 1), Column::Preview);
    let mut archived = card_of(&h.state().await, 1).track;
    archived.archived_at = Some(at(T0));
    h.emit(vec![DeckEvent::TrackUpdated(archived)]);
    assert_eq!(column_of(&h.state().await, 1), Column::Idea);
}

#[tokio::test(flavor = "multi_thread")]
async fn work_events_carry_the_track_column() {
    let h = harness();
    move_track(&h, 1, Column::Todo, "todo").await;
    let since = h.service.rev();
    let next = async |body: &mut Body| loop {
        if let DeckEvent::WorkUpdated(work) = envelope(&chunk(body).await).event {
            break (work.work.issue.0, work.column);
        }
    };
    let update = |issue, column, secs| {
        let mut work = work_summary(issue, column);
        work.updated_at = Some(at(T0 + secs));
        h.emit(vec![DeckEvent::WorkUpdated(work)]);
    };
    update(1, Column::Idea, 1);
    // 送り直しの分も、続きの分も同じ。
    let path = format!("/v2/events?since={since}");
    let mut body = h.get(&path).await.into_body();
    assert_eq!(next(&mut body).await, (1, Column::Todo));
    // 同じ接続のまま Track が動いたら、次の出来事は動いたあとの列で届く。
    move_track(&h, 1, Column::Preview, "preview").await;
    update(1, Column::Idea, 2);
    assert_eq!(next(&mut body).await, (1, Column::Preview));
    update(2, Column::Todo, 3);
    assert_eq!(next(&mut body).await, (2, Column::Idea));
    update(1, Column::Done, 4);
    assert_eq!(next(&mut body).await, (1, Column::Done));
}

#[tokio::test]
async fn progress_shows_the_track_column_and_still_sorts_by_closed() {
    let h = harness();
    move_track(&h, 1, Column::Done, "done").await;
    let mut open = work_summary(1, Column::Idea);
    open.pr = Some(pr(PrState::Open));
    open.updated_at = Some(at(T0));
    let mut closed = work_summary(2, Column::Done);
    closed.updated_at = Some(at(T0));
    h.emit(vec![
        DeckEvent::WorkUpdated(open),
        DeckEvent::WorkUpdated(closed),
    ]);
    let page: ProgressPage = read(h.get("/v2/projects/p/progress").await).await;
    let mut shown: Vec<_> = page
        .items
        .into_iter()
        .filter_map(|item| match item.content {
            ProgressContent::Done(w) => Some((w.work.issue.0, "done", w.column)),
            ProgressContent::PullRequest(w) => Some((w.work.issue.0, "pull", w.column)),
            _ => None,
        })
        .collect();
    shown.sort_by_key(|(issue, _, _)| *issue);
    // 開いた Issue は、Track が Done でも「終わった作業」には入れない。
    assert_eq!(
        shown,
        [(1, "pull", Column::Done), (2, "done", Column::Done)]
    );
}
