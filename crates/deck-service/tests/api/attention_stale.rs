//! もう答えの要らない判断待ちを、定期整理が理由を残して閉じる（#798）。

use crate::common::*;
use crate::dot::{dot_harness, new_project_dot_harness, notices, written};

const DAY: i64 = 24 * 60 * 60;

async fn closed(h: &Harness, id: &str) -> AttentionItem {
    let list: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    list.items
        .into_iter()
        .find(|a| a.id.0 == id)
        .unwrap_or_else(|| panic!("{id} が閉じた一覧にない"))
}

fn summary(item: &AttentionItem) -> String {
    item.display
        .as_ref()
        .and_then(|d| d.answer_summary.clone())
        .unwrap_or_default()
}

async fn move_to(h: &Harness, track: &TrackId, column: Column, k: &str) {
    let change = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &change).await).await;
}

/// 前の版で開いたまま残った「作業を再開するか」と、その作業セッション。
fn left_over(id: &str, track: &TrackId, created_at: Timestamp) -> Vec<DeckEvent> {
    let mut stopped = session(id, SessionState::Unknown);
    stopped.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
    stopped.role = Some(SessionRole::Work);
    let mut ask = attention(
        &format!("restart-perm:permission:{id}:1"),
        AttentionKind::Decision,
    );
    ask.options = vec!["作業を再開する".into(), "このままにする".into()];
    ask.session = Some(SessionId(id.into()));
    ask.created_at = created_at;
    vec![
        DeckEvent::SessionUpdated(stopped),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(track.clone()),
            session: SessionId(id.into()),
        }),
        DeckEvent::AttentionOpened(ask),
    ]
}

/// 看板のカードの印と件数は、作業が終わった判断待ちを数えない。まだ続けられる作業の分は残る。
#[tokio::test]
async fn the_card_mark_goes_away_with_the_finished_work_and_stays_for_the_rest() {
    let h = harness();
    let first = card_of(&h.state().await, 1).track.id;
    let second = card_of(&h.state().await, 2).track.id;
    move_to(&h, &first, Column::InProgress, "w1").await;
    move_to(&h, &second, Column::InProgress, "w2").await;
    h.emit(left_over("one", &first, at(T0)));
    h.emit(left_over("two", &second, at(T0)));
    h.service.tick_coordinators();
    let state = h.state().await;
    assert_eq!(card_of(&state, 1).open_attention, 1);
    assert_eq!(card_of(&state, 2).open_attention, 1);

    h.advance(60);
    move_to(&h, &first, Column::Done, "d1").await;
    h.service.tick_coordinators();
    let state = h.state().await;
    assert_eq!(card_of(&state, 1).open_attention, 0);
    assert_eq!(card_of(&state, 2).open_attention, 1);
    assert_eq!(state.attention.len(), 1, "{:?}", state.attention);

    let gone = closed(&h, "restart-perm:permission:one:1").await;
    assert_eq!(gone.status, AttentionStatus::Dismissed);
    assert_eq!(gone.resolution, Some(AttentionResolution::Superseded));
    assert!(gone.resolved_at.is_some());
    // もう一度回しても、同じものを閉じ直さない。
    let rev = h.state().await.rev;
    h.service.tick_coordinators();
    assert_eq!(h.state().await.rev, rev);
}

/// 前の版が残した古い再開の確認は、入れ替えたあとの最初の回で、理由を残して閉じる。セッションはそのままで、
/// 送れば再開できる。
#[tokio::test]
async fn an_old_resume_ask_from_a_previous_version_closes_on_the_first_round() {
    let h = harness();
    let first = card_of(&h.state().await, 1).track.id;
    let second = card_of(&h.state().await, 2).track.id;
    move_to(&h, &first, Column::InProgress, "w1").await;
    move_to(&h, &second, Column::InProgress, "w2").await;
    h.emit(left_over("old", &first, at(T0 - 8 * DAY)));
    h.emit(left_over("new", &second, at(T0 - DAY)));
    h.service.tick_coordinators();
    let state = h.state().await;
    let open: Vec<&str> = state.attention.iter().map(|a| a.id.0.as_str()).collect();
    assert_eq!(open, ["restart-perm:permission:new:1"]);
    let gone = closed(&h, "restart-perm:permission:old:1").await;
    assert!(summary(&gone).contains("7日答えがなかった"), "{gone:?}");
    let kept = state.sessions.iter().find(|s| s.id.0 == "old").unwrap();
    assert_eq!(kept.state, SessionState::Unknown);
    let path = "/v2/sessions/old/messages";
    let _: SendOutcome = read(h.post(path, &say("続きをお願い", "r")).await).await;
    assert_eq!(h.sent_to(&SessionId("old".into())).len(), 1);
}

/// 始める Track が終わった bot の承認待ちは閉じ、頼んだ bot に、行っていないことと理由を知らせる。
#[tokio::test]
async fn an_approval_for_a_finished_track_closes_and_tells_the_bot() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "m").await;
    let track = card_of(&h.state().await, 1).track.id;
    let start = serde_json::json!({ "track": track.0, "prompt": "実装して" });
    let reply = written(&app, "start_track_session", start).await;
    let id = reply["attention"].as_str().unwrap().to_owned();
    h.service.tick_coordinators();
    assert_eq!(h.state().await.attention.len(), 1);

    h.advance(60);
    move_to(&h, &track, Column::Done, "d").await;
    h.service.tick_coordinators();
    assert!(h.state().await.attention.is_empty());
    let gone = closed(&h, &id).await;
    assert_eq!(summary(&gone), "失効（Track が Done になった）");
    let told = notices(&h);
    assert!(
        told.iter()
            .any(|(_, text)| text.contains("何も行っていません") && text.contains("Done")),
        "{told:?}"
    );
    // あとから許可しても、もう閉じている。
    let late = answer(&h, &AttentionId(id), allow(), "late").await;
    assert_eq!(late.status(), axum::http::StatusCode::CONFLICT);
}

/// 止まりの知らせが並べた PR だけが片付いて、同じ種類の別の PR が残っていれば、閉じて出し直す。前の Track の
/// カードに印を残さず、残った PR の Track のカードに移す。
#[tokio::test]
async fn a_stall_notice_moves_to_the_work_that_is_still_stalled() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    let green = |number: u32, state: PrState| PrRef {
        number,
        url: format!("https://example.invalid/{number}"),
        state,
        head_sha: Some(format!("{number:0>9}")),
        ci: Some(CiState::Passed),
        origin: None,
    };
    let set = |h: &Harness, first: Option<PrRef>, second: Option<PrRef>| {
        let mut works = h.works.lock().unwrap();
        works.works[0].pr = first;
        works.works[1].pr = second;
        drop(works);
        h.service.poll_works().unwrap();
    };
    let stalls = |state: &StateSnapshot| -> Vec<AttentionItem> {
        let mut found = state.attention.clone();
        found.retain(|a| a.id.0.starts_with("stall:pr:"));
        found
    };
    set(&h, Some(green(11, PrState::Open)), None);
    h.service.watch_stalls().unwrap();
    h.advance(60 * 60);
    h.service.watch_stalls().unwrap();
    let state = h.state().await;
    let old = stalls(&state).remove(0);
    assert_eq!(card_of(&state, 1).open_attention, 1);

    // 2つ目も止まったが、まだ1つ目が残っている間は増やさない。
    set(
        &h,
        Some(green(11, PrState::Open)),
        Some(green(12, PrState::Open)),
    );
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    h.advance(60 * 60);
    h.service.watch_stalls().unwrap();
    let ids: Vec<_> = stalls(&h.state().await).into_iter().map(|a| a.id).collect();
    assert_eq!(ids, std::slice::from_ref(&old.id));

    // 1つ目が merge されたら、残った2つ目を指す知らせに替わる。
    set(
        &h,
        Some(green(11, PrState::Merged)),
        Some(green(12, PrState::Open)),
    );
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    let state = h.state().await;
    let now = stalls(&state);
    assert_eq!(now.len(), 1, "{now:?}");
    assert_ne!(now[0].id, old.id);
    assert!(now[0].ask.contains("o/r#12"), "{}", now[0].ask);
    assert_eq!(card_of(&state, 1).open_attention, 0);
    assert_eq!(card_of(&state, 2).open_attention, 1);
    assert_eq!(
        summary(&closed(&h, &old.id.0).await),
        "失効（並べた止まりが解けた）"
    );

    // 残りも片付けば、知らせはなくなる。
    set(
        &h,
        Some(green(11, PrState::Merged)),
        Some(green(12, PrState::Merged)),
    );
    h.advance(5 * 60);
    h.service.watch_stalls().unwrap();
    assert!(stalls(&h.state().await).is_empty());
}

/// 企画から外したリポジトリの PR は、保存に「開いたまま・CI 成功」が残っていても、止まりとして知らせない。
/// 前に知らせた分は閉じる。
#[tokio::test]
async fn a_pr_of_a_repository_the_project_dropped_is_not_a_stall() {
    let (h, _app) = new_project_dot_harness(MemoryStore::default()).await;
    {
        let mut works = h.works.lock().unwrap();
        works.works[0].pr = Some(PrRef {
            head_sha: Some("aaaaaaaaa".into()),
            ci: Some(CiState::Passed),
            ..pr(PrState::Open)
        });
    }
    h.service.poll_works().unwrap();
    h.service.watch_stalls().unwrap();
    h.advance(60 * 60);
    h.service.watch_stalls().unwrap();
    assert_eq!(card_of(&h.state().await, 1).open_attention, 1);

    {
        let mut works = h.works.lock().unwrap();
        works.works.clear();
        works.projects[0].repos = vec![RepoRef {
            owner: "o".into(),
            name: "new".into(),
        }];
    }
    h.advance(5 * 60);
    h.service.poll_works().unwrap();
    h.service.watch_stalls().unwrap();
    let state = h.state().await;
    assert_eq!(card_of(&state, 1).open_attention, 0);
    assert!(state.attention.is_empty(), "{:?}", state.attention);
}
