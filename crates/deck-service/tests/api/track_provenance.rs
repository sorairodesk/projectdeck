//! Track の出所（`GET /v2/track-provenance`・`GET /v2/pr-provenance`）：作った人と採用の記録（#319）と、
//! 作業セッションの起動の記録（#225）。

use crate::common::*;
use deck_store::AgentConfigStore;

async fn provenance(h: &Harness, track: &str) -> TrackProvenance {
    read(
        h.get(&format!("{TRACK_PROVENANCE_PATH}?track={track}"))
            .await,
    )
    .await
}

fn by_user(at: Timestamp) -> TrackAdoption {
    TrackAdoption {
        at,
        by: TrackActor::User,
        approval: None,
    }
}

/// GitHub から取り込んだ Track は「取り込み」。利用者が画面で Idea から上げると、採用の記録が付く。
#[tokio::test]
async fn imported_tracks_get_an_adoption_when_the_user_moves_them_out_of_idea() {
    let h = harness();
    let track = card_of(&h.state().await, 1).track;
    assert_eq!(track.column, Column::Idea);
    let before = provenance(&h, &track.id.0).await;
    assert_eq!(before.created_by, TrackActor::Imported);
    assert_eq!(before.created_at, None);
    assert!(before.adoptions.is_empty());

    adopt(&h, &track.id.0, "a1").await;
    let adopted = provenance(&h, &track.id.0).await;
    assert_eq!(
        adopted.created_by,
        TrackActor::Imported,
        "作った人は変えない"
    );
    assert_eq!(adopted.adoptions, [by_user(at(T0))]);

    // 同じ要求の送り直し、採用の列の中の移動、Done への移動では増えない。
    adopt(&h, &track.id.0, "a1").await;
    for (column, k) in [
        (Column::InProgress, "m1"),
        (Column::Preview, "m2"),
        (Column::Done, "m3"),
        (Column::Todo, "m4"),
    ] {
        let update = UpdateTrackRequest {
            column: Some(column),
            ..track_change(k)
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{}", track.id.0), &update).await).await;
    }
    assert_eq!(provenance(&h, &track.id.0).await, adopted);
}

/// 画面・HTTP で作った Track は利用者が作った。採用の列に直接作れば、作ったときに採用の記録も付く。
#[tokio::test]
async fn tracks_made_over_http_are_the_users() {
    let h = harness();
    let idea: Track = read(h.post("/v2/tracks", &new_track("案", vec![], "c1")).await).await;
    let made = provenance(&h, &idea.id.0).await;
    assert_eq!(made.created_by, TrackActor::User);
    assert_eq!(made.created_at, Some(at(T0)));
    assert!(made.adoptions.is_empty());

    let todo = CreateTrackRequest {
        column: Column::Todo,
        ..new_track("すぐやる", vec![], "c2")
    };
    let todo: Track = read(h.post("/v2/tracks", &todo).await).await;
    let made = provenance(&h, &todo.id.0).await;
    assert_eq!(made.created_by, TrackActor::User);
    assert_eq!(made.adoptions, [by_user(at(T0))]);

    // ない Track は 404。
    error(
        h.get(&format!("{TRACK_PROVENANCE_PATH}?track=nope")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

fn stamp(model: &str, secs: i64) -> LaunchStamp {
    LaunchStamp {
        executor: "claude_code".into(),
        model: Some(model.into()),
        effort: Some(Effort::High),
        permission_mode: Some("bypassPermissions".into()),
        settings_hash: format!("hash-{model}"),
        at: at(secs),
        model_source: None,
        role_model_saved: false,
        budget_downgraded_from: None,
        cli_version: Some("2.1.354".into()),
        claude_account: Some("lab".into()),
        claude_default_login: false,
    }
}

async fn detail(h: &Harness, track: &TrackId) -> TrackProvenanceDetail {
    read(
        h.get(&format!("{TRACK_PROVENANCE_PATH}?track={track}"))
            .await,
    )
    .await
}

async fn of_pr(h: &Harness, repo: &str, number: u32) -> PrProvenance {
    let path = format!("{PR_PROVENANCE_PATH}?repo={repo}&number={number}");
    read(h.get(&path).await).await
}

/// 起動の記録を置いた保存で始め、#3（PR #7）の作業にセッションを1分ずつずらして紐づける。
async fn with_sessions(sessions: Vec<AgentSession>, stamps: &[(&str, LaunchStamp)]) -> Harness {
    let mut store = MemoryStore::default();
    let mut reviewed = work_summary(3, Column::Preview);
    reviewed.pr = Some(pr(PrState::Open));
    store
        .commit(at(T0), vec![DeckEvent::WorkUpdated(reviewed)])
        .unwrap();
    for (id, stamp) in stamps {
        store
            .add_launch_stamp(&SessionId((*id).into()), stamp)
            .unwrap();
    }
    let h = harness_built(store, None, true, None);
    h.service.poll_works().unwrap();
    let ids: Vec<SessionId> = sessions.iter().map(|s| s.id.clone()).collect();
    h.observe_external(sessions);
    for id in ids {
        h.advance(60);
        let request = BindingRequest {
            idempotency_key: key(&format!("bind-{id}")),
            binding: WorkBinding {
                target: BindingTarget::Work(work_ref(3)),
                session: id,
            },
        };
        read::<WorkBinding>(h.post("/v2/bindings", &request).await).await;
    }
    h
}

/// Track からも PR からも、作業セッションの起動の記録が1回で読める。途中で変えた設定は古い順に並び、
/// 記録のないセッションは空の配列で分かる。会話用のセッションは入れない。
#[tokio::test]
async fn launches_are_read_from_the_track_and_from_its_pr() {
    let mut changed = session("z-changed", SessionState::Done);
    changed.model = Some("claude-resolved-2".into());
    let old = session("a-old", SessionState::Done);
    let mut chat = session("chat", SessionState::Done);
    chat.role = Some(SessionRole::Chat);
    let (first, second) = (stamp("sonnet", T0), stamp("opus", T0 + 30));
    let h = with_sessions(
        vec![changed, old, chat],
        &[
            ("z-changed", first.clone()),
            ("z-changed", second.clone()),
            ("chat", stamp("haiku", T0)),
        ],
    )
    .await;
    // Deck が起こしたセッションの記録も、同じ所で読める。
    h.advance(60);
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(3)),
        ..start_request(SessionRole::Work, "w")
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    assert_eq!(started.launches.len(), 1);

    let track = card_of(&h.state().await, 3).track.id;
    let made = detail(&h, &track).await;
    assert_eq!(made.provenance, provenance(&h, &track.0).await);
    assert_eq!(
        made.sessions,
        [
            SessionProvenance {
                session: SessionId("z-changed".into()),
                started_at: Some(at(T0 + 60)),
                last_model: Some("claude-resolved-2".into()),
                launches: vec![first, second],
            },
            SessionProvenance {
                session: SessionId("a-old".into()),
                started_at: Some(at(T0 + 120)),
                last_model: None,
                launches: vec![],
            },
            SessionProvenance {
                session: started.session.id.clone(),
                started_at: Some(at(T0 + 240)),
                last_model: started.session.model.clone(),
                launches: started.launches,
            },
        ]
    );

    // リポジトリの名前は大文字と小文字を区別しない。
    let by_pr = of_pr(&h, "O/R", 7).await;
    assert_eq!(by_pr.pr, item(7));
    assert_eq!(by_pr.tracks, [made]);

    // 作業フォルダの道のりは出さず、記録なしは空の配列で出す。
    let path = format!("{PR_PROVENANCE_PATH}?repo=o/r&number=7");
    let body = String::from_utf8(bytes(h.get(&path).await).await).unwrap();
    assert!(!body.contains("/tmp"), "{body}");
    assert!(!body.contains("cwd"), "{body}");
    assert!(body.contains(r#""launches":[]"#), "{body}");
}

/// PR を手で別の Track につなぎ直すと、PR が対応する Issue の Track と合わせて2つとも返す。
#[tokio::test]
async fn every_track_of_the_pr_is_returned() {
    let h = with_sessions(
        vec![session("s", SessionState::Done)],
        &[("s", stamp("opus", T0))],
    )
    .await;
    let state = h.state().await;
    let (of_issue, other) = (card_of(&state, 3).track.id, card_of(&state, 1).track.id);
    let pr = TrackItem::Pr(item(7));
    let _: Track = read(
        h.post(
            &format!("/v2/tracks/{of_issue}/links/remove"),
            &link_request(pr.clone(), "off"),
        )
        .await,
    )
    .await;
    let _: Track = read(
        h.post(
            &format!("/v2/tracks/{other}/links"),
            &link_request(pr, "on"),
        )
        .await,
    )
    .await;

    let found = of_pr(&h, "o/r", 7).await;
    let mut ids: Vec<&TrackId> = found.tracks.iter().map(|t| &t.provenance.track).collect();
    ids.sort_by(|a, b| a.0.cmp(&b.0));
    let mut wanted = [&of_issue, &other];
    wanted.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(ids, wanted);
    let sessions_of = |id: &TrackId| {
        let track = found.tracks.iter().find(|t| &t.provenance.track == id);
        track.unwrap().sessions.len()
    };
    assert_eq!((sessions_of(&of_issue), sessions_of(&other)), (1, 0));

    // つながる Track のない PR は空。リポジトリの形がおかしければ断る。
    assert!(of_pr(&h, "o/r", 999).await.tracks.is_empty());
    assert!(of_pr(&h, "o/other", 7).await.tracks.is_empty());
    for repo in ["r", "o/", "/r", "o/r/x"] {
        let path = format!("{PR_PROVENANCE_PATH}?repo={repo}&number=7");
        error(h.get(&path).await, ApiErrorKind::Invalid).await;
    }
}

/// 1つの PR が2つの Issue を閉じるとき、PR の link は片方の Track にだけ付くが、2つとも返す。
#[tokio::test]
async fn a_pr_that_closes_two_issues_returns_both_tracks() {
    let mut store = MemoryStore::default();
    let works = [3, 4].map(|issue| {
        let mut work = work_summary(issue, Column::Preview);
        work.pr = Some(pr(PrState::Open));
        DeckEvent::WorkUpdated(work)
    });
    store.commit(at(T0), works.to_vec()).unwrap();
    let h = harness_with(store);
    h.service.poll_works().unwrap();
    let state = h.state().await;
    let cards = [card_of(&state, 3), card_of(&state, 4)];
    let linked = |card: &TrackCard| {
        let wanted = TrackItem::Pr(item(7));
        card.track.links.iter().any(|link| link.item == wanted)
    };
    assert_eq!(cards.iter().filter(|card| linked(card)).count(), 1);
    let found = of_pr(&h, "o/r", 7).await;
    let ids: std::collections::HashSet<&TrackId> =
        found.tracks.iter().map(|t| &t.provenance.track).collect();
    assert_eq!(ids, cards.iter().map(|card| &card.track.id).collect());
    assert_eq!(found.tracks.len(), 2);
}
