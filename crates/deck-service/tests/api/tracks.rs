use crate::common::*;

#[tokio::test(flavor = "multi_thread")]
async fn every_fetched_issue_gets_a_track_in_the_snapshot_and_events() {
    let h = harness();
    let state = h.state().await;
    assert_eq!(state.tracks.len(), 2);
    for issue in [1, 2] {
        let card = card_of(&state, issue);
        assert_eq!(card.track.title, "W");
        // GitHub の Status（ここでは Todo）は使わず、候補で始まる（#299）。
        assert_eq!(card.track.column, Column::Idea);
        let auto = TrackLink {
            item: TrackItem::Issue(item(issue)),
            origin: LinkOrigin::Auto,
        };
        assert_eq!(card.track.links, [auto]);
    }

    let mut body = h.get("/v2/events?since=0").await.into_body();
    let mut tracks = 0;
    loop {
        let envelope = envelope(&chunk(&mut body).await);
        tracks += u32::from(matches!(envelope.event, DeckEvent::TrackUpdated(_)));
        if envelope.rev == state.rev {
            break;
        }
    }
    assert_eq!(tracks, 2);

    h.service.poll_works().unwrap();
    assert_eq!(
        h.state().await.rev,
        state.rev,
        "同じ取得では Track を変えない"
    );
}

#[tokio::test]
async fn tracks_are_created_and_updated_through_the_api() {
    let h = harness();
    let doc = TrackItem::Doc(DocItem {
        path: "a.md".into(),
    });
    let request = new_track(" 調査 ", vec![doc.clone(), doc.clone()], "c");
    let created: Track = read(h.post("/v2/tracks", &request).await).await;
    assert_eq!(created.title, "調査");
    assert_eq!(created.links, [manual(doc)]);

    // 同じ鍵の再送は同じ応答を返し、別の内容に使い回すと断る。
    let rev = h.state().await.rev;
    let again: Track = read(h.post("/v2/tracks", &request).await).await;
    assert_eq!(again, created);
    assert_eq!(h.state().await.rev, rev);
    let other = new_track("別", vec![], "c");
    error(h.post("/v2/tracks", &other).await, ApiErrorKind::Conflict).await;

    let path = format!("/v2/tracks/{}", created.id);
    let update = UpdateTrackRequest {
        title: Some("調査2".into()),
        column: Some(Column::Preview),
        priority: Some(Priority::P1),
        tags: Some(vec![Tag("t".into())]),
        ..track_change("u1")
    };
    let updated: Track = read(h.post(&path, &update).await).await;
    assert_eq!(updated.title, "調査2");
    assert_eq!(updated.column, Column::Preview);
    assert_eq!(updated.priority, Some(Priority::P1));
    assert_eq!(updated.tags, [Tag("t".into())]);

    let rev = h.state().await.rev;
    let same = UpdateTrackRequest {
        column: Some(Column::Preview),
        ..track_change("u2")
    };
    read::<Track>(h.post(&path, &same).await).await;
    assert_eq!(
        h.state().await.rev,
        rev,
        "変わらない更新では版番号を進めない"
    );

    let clear = UpdateTrackRequest {
        clear_priority: true,
        ..track_change("u3")
    };
    let cleared: Track = read(h.post(&path, &clear).await).await;
    assert_eq!(cleared.priority, None);
    assert_eq!(cleared.title, "調査2");

    let both = UpdateTrackRequest {
        priority: Some(Priority::P2),
        clear_priority: true,
        ..track_change("u4")
    };
    error(h.post(&path, &both).await, ApiErrorKind::Invalid).await;
    let blank = new_track("  ", vec![], "e1");
    error(h.post("/v2/tracks", &blank).await, ApiErrorKind::Invalid).await;
    let nowhere = CreateTrackRequest {
        project: ProjectId("none".into()),
        ..new_track("t", vec![], "e2")
    };
    error(h.post("/v2/tracks", &nowhere).await, ApiErrorKind::NotFound).await;
    error(
        h.post("/v2/tracks/none", &track_change("e3")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn links_are_added_and_removed_and_overlaps_are_conflicts() {
    let h = harness();
    let created: Track = read(h.post("/v2/tracks", &new_track("t", vec![], "c")).await).await;
    let links = format!("/v2/tracks/{}/links", created.id);
    let remove = format!("/v2/tracks/{}/links/remove", created.id);

    // ほかの Track が持つ Issue は、作るときも足すときも断る。
    let taken = TrackItem::Issue(item(1));
    let overlapping = new_track("重なる", vec![taken.clone()], "o1");
    error(
        h.post("/v2/tracks", &overlapping).await,
        ApiErrorKind::Conflict,
    )
    .await;
    error(
        h.post(&links, &link_request(taken.clone(), "o2")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(h.state().await.tracks.len(), 3);

    let pr = TrackItem::Pr(item(9));
    let added: Track = read(h.post(&links, &link_request(pr.clone(), "a1")).await).await;
    assert_eq!(added.links, [manual(pr.clone())]);
    let rev = h.state().await.rev;
    read::<Track>(h.post(&links, &link_request(pr.clone(), "a2")).await).await;
    assert_eq!(
        h.state().await.rev,
        rev,
        "もうある link では版番号を進めない"
    );

    let removed: Track = read(h.post(&remove, &link_request(pr.clone(), "r1")).await).await;
    assert!(removed.links.is_empty());
    error(
        h.post(&remove, &link_request(pr, "r2")).await,
        ApiErrorKind::NotFound,
    )
    .await;

    // 自動の link を指定して足すと、手で付けたものに変わる。次の取得でも残る。
    let first = card_of(&h.state().await, 1).track;
    let path = format!("/v2/tracks/{}/links", first.id);
    let kept: Track = read(h.post(&path, &link_request(taken.clone(), "a3")).await).await;
    assert_eq!(kept.links, [manual(taken.clone())]);
    h.service.poll_works().unwrap();
    assert_eq!(
        card_of(&h.state().await, 1).track.links,
        [manual(taken.clone())]
    );

    // 外した Issue は、次の取得で新しい Track に入る。
    let path = format!("/v2/tracks/{}/links/remove", first.id);
    read::<Track>(h.post(&path, &link_request(taken, "r3")).await).await;
    h.service.poll_works().unwrap();
    assert_ne!(card_of(&h.state().await, 1).track.id, first.id);
}

#[tokio::test]
async fn column_changes_are_queued_for_github() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let h = harness_with(SqliteStore::open(location.clone()).unwrap());
    h.service.poll_works().unwrap();
    let first = card_of(&h.state().await, 1).track;
    let path = format!("/v2/tracks/{}", first.id);
    let move_column = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("u1")
    };
    read::<Track>(h.post(&path, &move_column).await).await;
    let rename = UpdateTrackRequest {
        title: Some("改名".into()),
        ..track_change("u2")
    };
    read::<Track>(h.post(&path, &rename).await).await;
    let links = format!("{path}/links");
    let pr = link_request(TrackItem::Pr(item(9)), "a1");
    read::<Track>(h.post(&links, &pr).await).await;
    let create = new_track("t", vec![TrackItem::Issue(item(50))], "c");
    read::<Track>(h.post("/v2/tracks", &create).await).await;
    drop(h);

    // 取得で作った Trackは、列が GitHub から来たので積まない。
    let store = SqliteStore::open(location).unwrap();
    let mut queued: Vec<(GitHubItem, Column)> = store
        .outbox()
        .unwrap()
        .into_iter()
        .map(|entry| (entry.item, entry.column))
        .collect();
    queued.sort_by_key(|(item, _)| item.clone());
    assert_eq!(
        queued,
        [
            (item(1), Column::InProgress),
            (item(9), Column::InProgress),
            (item(50), Column::Idea),
        ]
    );
}

#[tokio::test]
async fn cards_are_computed_from_sessions_attention_and_works() {
    // 前の取得で保存した、PR のある作業。
    let mut store = MemoryStore::default();
    let mut reviewed = work_summary(3, Column::Preview);
    reviewed.pr = Some(pr(PrState::Open));
    store
        .commit(at(T0), vec![DeckEvent::WorkUpdated(reviewed)])
        .unwrap();
    let h = harness_with(store);
    h.service.poll_works().unwrap();

    let state = h.state().await;
    let with_pr = card_of(&state, 3);
    assert_eq!(with_pr.track.links.len(), 2, "Issue と PR の自動の link");
    assert_eq!(with_pr.pr, Some(pr(PrState::Open)));
    let idle = card_of(&state, 1);
    assert_eq!(idle.activity, None);
    assert_eq!(idle.freshness, Freshness::Unobserved);
    assert_eq!(idle.observed_at, None);
    assert_eq!(idle.open_attention, 0);

    h.observe_external(vec![session("ext", SessionState::Working)]);
    let binding = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Work(work_ref(2)),
            session: SessionId("ext".into()),
        },
        idempotency_key: key("b"),
    };
    read::<WorkBinding>(h.post("/v2/bindings", &binding).await).await;
    let mut ask = attention("q", AttentionKind::Question);
    ask.work = Some(work_ref(2));
    h.emit(vec![DeckEvent::AttentionOpened(ask)]);
    // #1 は優先度が高くても、判断待ちのある #2 より後に並ぶ。
    let urgent = UpdateTrackRequest {
        priority: Some(Priority::P1),
        ..track_change("u")
    };
    let path = format!("/v2/tracks/{}", idle.track.id);
    read::<Track>(h.post(&path, &urgent).await).await;

    let state = h.state().await;
    let busy = card_of(&state, 2);
    assert_eq!(busy.activity, Some(SessionState::Working));
    assert_eq!(busy.freshness, Freshness::Fresh);
    assert_eq!(busy.observed_at, Some(at(T0)));
    assert_eq!(busy.open_attention, 1);
    assert!(busy.sort_key < card_of(&state, 1).sort_key);
    assert!(card_of(&state, 1).sort_key < card_of(&state, 3).sort_key);

    h.clock.0.store(T0 + 300, Ordering::SeqCst);
    assert_eq!(card_of(&h.state().await, 2).freshness, Freshness::Stale);
}

#[tokio::test]
async fn an_in_progress_track_without_a_live_session_is_flagged() {
    let h = harness();
    h.service.poll_works().unwrap();
    let first = card_of(&h.state().await, 1).track;
    let move_column = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("u1")
    };
    read::<Track>(
        h.post(&format!("/v2/tracks/{}", first.id), &move_column)
            .await,
    )
    .await;
    let mut work = work_summary(1, Column::InProgress);
    work.updated_at = Some(at(T0));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    let agent = card_of(&h.state().await, 1).display.agent;
    assert_eq!(
        agent.label,
        "作業中だが、この作業に紐づいたセッションがない"
    );
    assert_eq!(agent.tone, CardTone::Failed);

    // 作業が済んだ（つないだ PR が merge された）なら、警告しない。
    let link = link_request(TrackItem::Pr(item(7)), "l1");
    read::<Track>(
        h.post(&format!("/v2/tracks/{}/links", first.id), &link)
            .await,
    )
    .await;
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    assert_eq!(
        card_of(&h.state().await, 1).display.agent.label,
        "Agent 未着手"
    );

    // 作業中でない列は警告しない。
    let todo = card_of(&h.state().await, 2).display.agent;
    assert_eq!(todo.label, "Agent 未着手");
}

/// Track ごとに作業のモデルを選べる（#308）。始める要求のモデル、Track のモデル、企画の設定、役割の既定の
/// 順に決め、作業だけに紐づけて始めても、その Issue の Track のモデルを使う。
#[tokio::test]
async fn a_track_chooses_the_model_of_its_work() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let track = card_of(&h.state().await, 1).track.id;
    let path = format!("/v2/tracks/{track}");
    let start = |model: Option<&str>, k: &str| StartSessionRequest {
        role: SessionRole::Work,
        target: BindingTarget::Work(work_ref(1)),
        model: model.map(str::to_owned),
        ..start_request(SessionRole::Work, k)
    };
    let started = |request: StartSessionRequest| {
        let h = &h;
        async move {
            let response: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
            // 起動の記録に、モデルを決めた層も残る（#613）。
            let source = response
                .launches
                .last()
                .and_then(|stamp| stamp.model_source);
            (launched(h).0, source)
        }
    };

    // 省けば今までどおり（企画の設定、なければ既定）。作業用のセッションは同時に4件までなので、
    // 起動は4回にする。
    h.set(project_target(), Some("opus"), None, "p1").await;
    assert_eq!(
        started(start(None, "s1")).await,
        (Some("opus".into()), Some(ModelSource::Project))
    );

    // Track のモデルは企画の設定より先。始める要求のモデルが一番先。
    let choose = UpdateTrackRequest {
        model: Some("haiku".into()),
        ..track_change("m1")
    };
    let choose_again = || UpdateTrackRequest {
        model: Some("haiku".into()),
        ..track_change("m5")
    };
    let chosen: Track = read(h.post(&path, &choose).await).await;
    assert_eq!(chosen.model.as_deref(), Some("haiku"));
    assert_eq!(
        started(start(None, "s2")).await,
        (Some("haiku".into()), Some(ModelSource::Track))
    );
    assert_eq!(
        started(start(Some("fable"), "s3")).await,
        (Some("fable".into()), Some(ModelSource::Request))
    );

    // 外すと継承に戻る。両方の指定と、渡せない値は断る。
    let clear = UpdateTrackRequest {
        clear_model: true,
        ..track_change("m2")
    };
    let cleared: Track = read(h.post(&path, &clear).await).await;
    assert_eq!(cleared.model, None);
    assert_eq!(
        started(start(None, "s4")).await,
        (Some("opus".into()), Some(ModelSource::Project))
    );
    // 会話用のセッションは Track のモデルを使わない。
    let _: Track = read(h.post(&path, &choose_again()).await).await;
    let chat = StartSessionRequest {
        role: SessionRole::Chat,
        ..start(None, "s5")
    };
    assert_eq!(
        started(chat).await,
        (Some("opus".into()), Some(ModelSource::Project))
    );
    let both = UpdateTrackRequest {
        model: Some("haiku".into()),
        clear_model: true,
        ..track_change("m3")
    };
    error(h.post(&path, &both).await, ApiErrorKind::Invalid).await;
    let flag = UpdateTrackRequest {
        model: Some("--help".into()),
        ..track_change("m4")
    };
    error(h.post(&path, &flag).await, ApiErrorKind::Invalid).await;

    // 作るときにも選べる。
    let made = CreateTrackRequest {
        model: Some("sonnet".into()),
        ..new_track("調べもの", vec![], "c1")
    };
    let created: Track = read(h.post("/v2/tracks", &made).await).await;
    assert_eq!(created.model.as_deref(), Some("sonnet"));
    let bad = CreateTrackRequest {
        model: Some("".into()),
        ..new_track("調べもの", vec![], "c2")
    };
    error(h.post("/v2/tracks", &bad).await, ApiErrorKind::Invalid).await;
}

fn set_after(
    after: Vec<TrackId>,
    auto_start: bool,
    prompt: Option<&str>,
    k: &str,
) -> SetTrackAfterRequest {
    SetTrackAfterRequest {
        after,
        auto_start,
        prompt: prompt.map(str::to_owned),
        idempotency_key: key(k),
    }
}

#[tokio::test]
async fn a_track_after_another_starts_its_work_once_the_pr_is_merged() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    let path = |id: &TrackId| format!("/v2/tracks/{id}/after");

    // 自分自身、見つからない Track、前のない自動の開始は断る。
    let own = set_after(vec![second.clone()], false, None, "a0");
    error(h.post(&path(&second), &own).await, ApiErrorKind::Invalid).await;
    let missing = set_after(vec![TrackId("tr-none".into())], false, None, "a1");
    error(
        h.post(&path(&second), &missing).await,
        ApiErrorKind::NotFound,
    )
    .await;
    let alone = set_after(vec![], true, None, "a2");
    error(h.post(&path(&second), &alone).await, ApiErrorKind::Invalid).await;

    let request = set_after(vec![first.clone()], true, Some(" テストの指示 "), "a3");
    let saved: Track = read(h.post(&path(&second), &request).await).await;
    assert_eq!(saved.after, std::slice::from_ref(&first));
    let auto = saved.auto_start.clone().unwrap();
    assert_eq!(auto.prompt.as_deref(), Some("テストの指示"));
    assert_eq!(auto.started, None);

    // 輪になる指定は断る。
    let back = set_after(vec![second.clone()], false, None, "a4");
    error(h.post(&path(&first), &back).await, ApiErrorKind::Invalid).await;

    // 始めるのは、利用者が採用した Track だけ（#845）。
    adopt(&h, &second.0, "adopt-2").await;
    // 前の Track の PR が merge されるまでは始めず、カードは待ちを出す。
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls);
    let state = h.state().await;
    let order = card_of(&state, 2).display.order.unwrap();
    assert_eq!(order.after.len(), 1);
    assert!(!order.after[0].done);
    assert_eq!(order.badge.unwrap().tone, CardTone::Idle);
    let next = card_of(&state, 1).display.order.unwrap();
    assert_eq!(next.next[0].track, second);

    // 前の Track に PR をつなぎ、開いているあいだも始めない。
    let links = format!("/v2/tracks/{first}/links");
    let link = link_request(TrackItem::Pr(item(7)), "l1");
    let _: Track = read(h.post(&links, &link).await).await;
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Open));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls);

    // 自動で始める作業も、Track のモデルを使う（#308）。
    let model = UpdateTrackRequest {
        model: Some("haiku".into()),
        ..track_change("m1")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}"), &model).await).await;

    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    let state = h.state().await;
    assert!(card_of(&state, 2).display.order.unwrap().after[0].done);
    h.service.start_ready_tracks().unwrap();
    let started: Vec<_> = h.runtime.calls().split_off(calls);
    let [RuntimeCall::Start(spec)] = started.as_slice() else {
        panic!("1回だけ始める: {started:?}");
    };
    assert_eq!(spec.model.as_deref(), Some("haiku"));
    let prompt = spec.prompt.clone().unwrap();
    assert!(prompt.contains("merge"), "{prompt}");
    assert!(
        prompt.contains("テストの指示\n\n［Deck での進め方］"),
        "{prompt}"
    );

    let state = h.state().await;
    let track = card_of(&state, 2).track;
    let result = track.auto_start.unwrap().started.unwrap();
    assert!(result.session.is_some());
    assert_eq!(result.error, None);

    // 始めた Track は、次の回にもう一度は始めない。
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls);
}

#[tokio::test]
async fn many_open_asks_hold_an_automatic_start_until_they_drop_below_the_limit() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    assert_eq!(card_of(&state, 2).track.project, ProjectId("p".into()));
    let request = set_after(vec![first.clone()], true, None, "h1");
    let _: Track = read(
        h.post(&format!("/v2/tracks/{second}/after"), &request)
            .await,
    )
    .await;
    let link = link_request(TrackItem::Pr(item(7)), "h2");
    let _: Track = read(h.post(&format!("/v2/tracks/{first}/links"), &link).await).await;
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    adopt(&h, &second.0, "h3").await;
    // 企画 p の開いている判断待ちが10件（上限）ある。
    let items: Vec<AttentionItem> = (0..10)
        .map(|i| {
            attention(
                &format!("dot-ask:project-p:held{i}"),
                AttentionKind::Question,
            )
        })
        .collect();
    let first_ask = items[0].id.clone();
    h.emit(items.into_iter().map(DeckEvent::AttentionOpened).collect());

    // 前の Track は終わっているが、判断待ちが多いあいだは始めず、結果も残さない（待つだけ）。
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls);
    let track = card_of(&h.state().await, 2).track;
    assert_eq!(track.auto_start.unwrap().started, None);

    // 1件答えて上限を下回ったら、次の回に始める。
    h.emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
        id: first_ask,
        status: AttentionStatus::Dismissed,
        answer: None,
        resolved_at: at(T0),
        resolution: None,
    })]);
    h.service.start_ready_tracks().unwrap();
    let started: Vec<_> = h.runtime.calls().split_off(calls);
    assert!(
        matches!(started.as_slice(), [RuntimeCall::Start(_)]),
        "{started:?}"
    );
}

#[tokio::test]
async fn a_session_started_in_order_belongs_to_the_project_dot() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    let _app = lane_dot(&h).await;
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    let request = set_after(vec![first.clone()], true, None, "o1");
    let _: Track = read(
        h.post(&format!("/v2/tracks/{second}/after"), &request)
            .await,
    )
    .await;
    let link = link_request(TrackItem::Pr(item(7)), "o2");
    let _: Track = read(h.post(&format!("/v2/tracks/{first}/links"), &link).await).await;
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    h.service.start_ready_tracks().unwrap();

    // 順番待ちから Deck が始めた作業のセッションも、止まったときに企画の dot へ知らせられるよう覚える。
    let session = card_of(&h.state().await, 2)
        .track
        .auto_start
        .unwrap()
        .started
        .unwrap()
        .session
        .expect("始めたセッション");
    let saved = std::fs::read_to_string(h.home.path().join("coordinators/workers.json")).unwrap();
    assert!(
        saved.contains(&session.0) && saved.contains("project-p"),
        "{saved}"
    );
}

/// 区画のロックの確かめに使う、企画の dot。作業を始める書き込みは確かめなしで通す。
async fn lane_dot(h: &Harness) -> Router {
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(
        h,
        DotWriteKind::StartSession,
        ApprovalMode::Auto,
        "auto-start",
    )
    .await;
    // 利用者が #1・#2 の Track を採用した（bot が承認なしに始めるのは、採用した Track の Issue だけ）。
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        adopt(h, &track, &format!("adopt-{issue}")).await;
    }
    mcp_router(h.service.clone())
}

async fn dot_start(app: &Router, track: &TrackId, lanes: &[&str]) -> serde_json::Value {
    let args = serde_json::json!({ "track": track.0, "prompt": "実装して", "lanes": lanes });
    let (is_error, text) = tool(app, "project-p", "start_track_session", args).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn a_track_waits_for_its_lane_and_starts_once_the_holder_enters_done() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    // 試験を動かす機械が重いと、2つ目が空きを待って始まらない（#1493）。
    crate::start_queue::monitor(&h, crate::start_queue::ROOMY);
    let app = lane_dot(&h).await;
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;

    // 区画の名前はそろえ、使えない名前は断る。
    let bad = serde_json::json!({ "track": first.0, "prompt": "x", "lanes": ["a b"] });
    let (is_error, _) = tool(&app, "project-p", "start_track_session", bad).await;
    assert!(is_error);

    // 1つ目は始まり、区画 api を持つ。
    let started = dot_start(&app, &first, &[" API ", "tracks"]).await;
    assert!(started["session"].is_string(), "{started}");
    let state = h.state().await;
    let holder = card_of(&state, 1);
    assert_eq!(holder.track.lanes, ["api", "tracks"]);
    let lock = holder.lane_lock.unwrap();
    assert_eq!(lock.held, ["api", "tracks"]);
    assert!(lock.waiting.is_empty());

    // 2つ目は同じ区画を使うので始めず、持ち主のあとに自動で始める設定にする。
    let calls = h.runtime.calls().len();
    let waiting = dot_start(&app, &second, &["api"]).await;
    assert_eq!(waiting["status"], "waiting", "{waiting}");
    assert_eq!(waiting["holders"][0]["track"], first.0);
    assert_eq!(h.runtime.calls().len(), calls, "まだ始めない");
    let state = h.state().await;
    let card = card_of(&state, 2);
    assert_eq!(card.track.after, std::slice::from_ref(&first));
    let auto = card.track.auto_start.clone().unwrap();
    assert_eq!(auto.prompt.as_deref(), Some("実装して"));
    assert_eq!(auto.started, None);
    let lock = card.lane_lock.unwrap();
    assert!(lock.held.is_empty());
    assert_eq!(lock.waiting[0].lane, "api");
    assert_eq!(lock.waiting[0].track, first);
    let (_, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(
        text.contains("\"lane_lock\""),
        "dot はロックを読める: {text}"
    );

    // 持ち主の PR が開いているあいだは始めない。
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Open));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls);

    // 契約 PR のように PR が merge か close されても、Track が Done に入るまでは区画を持つ（#50）。
    for state in [PrState::Merged, PrState::Closed] {
        work.pr = Some(pr(state));
        h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
        h.service.start_ready_tracks().unwrap();
        assert_eq!(h.runtime.calls().len(), calls, "{state:?}");
        let held = card_of(&h.state().await, 1).lane_lock.unwrap().held;
        assert_eq!(held, ["api", "tracks"], "{state:?}");
    }

    // Done に入るとロックが外れ、2つ目を1回だけ始める。
    let mut done = card_of(&h.state().await, 1).track;
    done.column = Column::Done;
    h.emit(vec![DeckEvent::TrackUpdated(done)]);
    let state = h.state().await;
    assert_eq!(card_of(&state, 1).lane_lock, None);
    h.service.start_ready_tracks().unwrap();
    let launched: Vec<_> = h.runtime.calls().split_off(calls);
    let [RuntimeCall::Start(_)] = launched.as_slice() else {
        panic!("1回だけ始める: {launched:?}");
    };
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls + 1);
    let lock = card_of(&h.state().await, 2).lane_lock.unwrap();
    assert_eq!(lock.held, ["api"]);
}

#[tokio::test]
async fn work_and_pr_states_move_the_track_forward_and_are_written_to_its_thread() {
    let h = harness();
    // 最初の回は今の状態を覚えるだけにする。
    h.service.advance_track_progress().unwrap();
    let threads: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert!(threads.threads.is_empty());
    // 取り込んだ Track は候補で始まるので、利用者が採用してから進む（#299）。
    for issue in [1, 2] {
        let id = card_of(&h.state().await, issue).track.id;
        let adopt = UpdateTrackRequest {
            column: Some(Column::Todo),
            ..track_change(&format!("adopt{issue}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &adopt).await).await;
    }

    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Draft));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.service.advance_track_progress().unwrap();
    let state = h.state().await;
    assert_eq!(card_of(&state, 1).track.column, Column::InProgress);
    assert_eq!(card_of(&state, 2).track.column, Column::Todo);

    work.pr = Some(pr(PrState::Open));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.service.advance_track_progress().unwrap();
    // 同じ状態では、次の回に何もしない。
    h.service.advance_track_progress().unwrap();
    let track = card_of(&h.state().await, 1).track;
    assert_eq!(track.column, Column::Preview);

    let threads: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    let [thread] = threads.threads.as_slice() else {
        panic!("Track のスレッドは1つ: {:?}", threads.threads);
    };
    assert_eq!(thread.title, "作業の節目：W");
    assert_eq!(thread.anchor.channel, ChannelRef::Track(track.id.clone()));
    let page: ThreadPage = read(h.get(&format!("/v2/threads/{}", thread.id.0)).await).await;
    let posts: Vec<&str> = page.posts.iter().map(|p| p.body.as_str()).collect();
    assert_eq!(
        posts,
        [
            "PR #7 を Draft で作った\n列を「WIP」に動かした",
            "PR #7 を Ready にした\n列を「Preview」に動かした",
        ]
    );
    assert!(
        page.posts
            .iter()
            .all(|p| p.author.as_deref() == Some("Deck"))
    );
}

#[tokio::test]
async fn the_sweep_finishes_a_track_whose_change_was_missed_but_not_one_moved_out_by_hand() {
    let h = harness();
    let state = h.state().await;
    let reopened = card_of(&state, 2).track.id;
    // 作業の PR を開き、取得で Track に自動でつなぐ。
    let with_pr = |issue: u32, column: Column, number: u32, state: PrState| {
        let mut work = work_summary(issue, column);
        work.pr = Some(PrRef {
            number,
            ..pr(state)
        });
        work
    };
    h.works.lock().unwrap().works = vec![
        with_pr(1, Column::Todo, 7, PrState::Open),
        with_pr(2, Column::Todo, 8, PrState::Open),
    ];
    h.service.poll_works().unwrap();
    let auto = TrackLink {
        item: TrackItem::Pr(item(7)),
        origin: LinkOrigin::Auto,
    };
    assert!(card_of(&h.state().await, 1).track.links.contains(&auto));
    // 新しい Track は Idea で始まる（#299）。見直しは Todo から先の Track だけを見るので、#1 を採用する。
    let adopted = card_of(&h.state().await, 1).track.id;
    let adopt = UpdateTrackRequest {
        column: Some(Column::Todo),
        ..track_change("m0")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{adopted}"), &adopt).await).await;

    // #2 の Track は、利用者が Done に入れてから手で出した。
    let path = format!("/v2/tracks/{reopened}");
    let to_done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("m1")
    };
    let manual = Tag("done:manual".into());
    let moved: Track = read(h.post(&path, &to_done).await).await;
    assert!(!moved.tags.contains(&manual));
    let back = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("m2")
    };
    let moved: Track = read(h.post(&path, &back).await).await;
    assert!(moved.tags.contains(&manual));

    // Issue のクローズと PR の merge はもう記録されている（Track を動かすきっかけを取りこぼした）。
    let works = vec![
        with_pr(1, Column::Done, 7, PrState::Merged),
        with_pr(2, Column::Done, 8, PrState::Merged),
    ];
    h.emit(works.iter().cloned().map(DeckEvent::WorkUpdated).collect());
    h.works.lock().unwrap().works = works;

    h.service.poll_works().unwrap();
    let state = h.state().await;
    assert_eq!(card_of(&state, 1).track.column, Column::Done);
    // もう一度取得しても、何も書かない。
    h.service.poll_works().unwrap();
    assert_eq!(h.state().await.rev, state.rev);
    let kept = card_of(&state, 2).track;
    assert_eq!(kept.column, Column::InProgress);
    assert!(kept.tags.contains(&manual));

    // 印を外せば、次の見直しで Done になる。
    let clear = UpdateTrackRequest {
        tags: Some(kept.tags.into_iter().filter(|t| *t != manual).collect()),
        ..track_change("m3")
    };
    let _: Track = read(h.post(&path, &clear).await).await;
    h.service.poll_works().unwrap();
    assert_eq!(card_of(&h.state().await, 2).track.column, Column::Done);
}

/// Idea の保留と見送り（#163）。Issue にコメントを書き、作業の写しをすぐ書き換える。見送りは Track を
/// しまい、ラベルが付いている間は作り直さない。
#[tokio::test]
async fn ideas_are_held_until_a_date_or_declined_with_a_comment() {
    let h = harness();
    let state = h.state().await;
    let first = card_of(&state, 1).track;
    let second = card_of(&state, 2).track;
    let now = at(h.clock.0.load(Ordering::SeqCst));
    let until = Timestamp::from_unix_secs(now.unix_secs() + 86_400).unwrap();

    let hold = TriageTrackRequest {
        decision: TriageDecision::Hold(TriageHold {
            until,
            reason: Some("同期のあとで".into()),
        }),
        idempotency_key: IdempotencyKey("triage-1".into()),
    };
    let path = format!("/v2/tracks/{}/triage", first.id);
    let held: Track = read(h.post(&path, &hold).await).await;
    assert_eq!(held.archived_at, None);
    {
        let github = h.github.state();
        assert_eq!(github.comments.len(), 1);
        assert_eq!(github.comments[0].0, "repos/o/r/issues/1/comments");
        assert_eq!(
            github.comments[0].1,
            format!("<!-- deck-idea-hold: until={until} -->\n\n同期のあとで")
        );
        assert!(github.labels.is_empty());
    }
    let state = h.state().await;
    let card = card_of(&state, 1);
    assert_eq!(
        card.display.idea,
        Some(CardIdea {
            recommend: None,
            held_until: Some(until),
            confidence: None,
            vetted: false,
        })
    );
    // 同じ鍵の再送は書き直さない。
    let again: Track = read(h.post(&path, &hold).await).await;
    assert_eq!(again, held);
    assert_eq!(h.github.state().comments.len(), 1);

    // 過去の期限は断る。
    let past = TriageTrackRequest {
        decision: TriageDecision::Hold(TriageHold {
            until: now,
            reason: None,
        }),
        idempotency_key: IdempotencyKey("triage-2".into()),
    };
    error(h.post(&path, &past).await, ApiErrorKind::Invalid).await;

    // 見送りは Issue を閉じずにラベルを付け、Track をしまう。
    let decline = TriageTrackRequest {
        decision: TriageDecision::Decline(TriageDecline { reason: None }),
        idempotency_key: IdempotencyKey("triage-3".into()),
    };
    let path = format!("/v2/tracks/{}/triage", second.id);
    let declined: Track = read(h.post(&path, &decline).await).await;
    assert!(declined.archived_at.is_some());
    {
        let github = h.github.state();
        assert_eq!(github.comments[1].1, "<!-- deck-idea-decline -->");
        assert_eq!(
            github.labels,
            [(
                "repos/o/r/issues/2/labels".to_string(),
                "見送り".to_string()
            )]
        );
    }
    let state = h.state().await;
    assert!(state.tracks.iter().all(|card| card.track.id != second.id));
    // GitHub が付けたラベルを読んでも、Track を作り直さない。
    {
        let mut works = h.works.lock().unwrap();
        for work in works.works.iter_mut().filter(|w| w.work.issue.0 == 2) {
            work.tags.push(Tag("見送り".into()));
            work.updated_at = Some(now);
        }
    }
    h.service.poll_works().unwrap();
    let state = h.state().await;
    assert_eq!(state.tracks.len(), 1);
    // ラベルを外すと（Issue の更新時刻が進む）、次の取得で新しい Track を Idea で作る。
    {
        let mut works = h.works.lock().unwrap();
        for work in works.works.iter_mut().filter(|w| w.work.issue.0 == 2) {
            work.tags.retain(|tag| tag.0 != "見送り");
            work.updated_at = Some(Timestamp::from_unix_secs(now.unix_secs() + 60).unwrap());
        }
    }
    h.service.poll_works().unwrap();
    let state = h.state().await;
    let back = card_of(&state, 2).track;
    assert_ne!(back.id, second.id);
    assert_eq!(back.column, Column::Idea);
    {
        let mut works = h.works.lock().unwrap();
        for work in works.works.iter_mut().filter(|w| w.work.issue.0 == 2) {
            work.tags.push(Tag("見送り".into()));
        }
    }

    // GitHub に書けなければ、記録を変えずに失敗を返す。
    h.github.state().fail_comment = true;
    let retry = TriageTrackRequest {
        decision: TriageDecision::Hold(TriageHold {
            until,
            reason: Some("別の理由".into()),
        }),
        idempotency_key: IdempotencyKey("triage-4".into()),
    };
    let rev = h.state().await.rev;
    let path = format!("/v2/tracks/{}/triage", first.id);
    error(h.post(&path, &retry).await, ApiErrorKind::Upstream).await;
    assert_eq!(h.state().await.rev, rev);

    // 同じ期限と理由の保留をもう一度選んでも、Issue には書き直さない。
    h.github.state().fail_comment = false;
    let same = TriageTrackRequest {
        idempotency_key: IdempotencyKey("triage-5".into()),
        ..hold
    };
    read::<Track>(h.post(&path, &same).await).await;
    assert_eq!(h.github.state().comments.len(), 2);
}

/// Issue が2つの Track で、2つめに書けなかったら、書けた1つめの写しだけを記録する。送り直すと残りだけを
/// 書く（#163）。
#[tokio::test]
async fn a_partly_written_triage_keeps_what_was_written_and_resumes() {
    let h = harness();
    let state = h.state().await;
    let first = card_of(&state, 1).track;
    let second = card_of(&state, 2).track;
    let issue = TrackItem::Issue(item(2));
    let remove = format!("/v2/tracks/{}/links/remove", second.id);
    read::<Track>(h.post(&remove, &link_request(issue.clone(), "r1")).await).await;
    let add = format!("/v2/tracks/{}/links", first.id);
    read::<Track>(h.post(&add, &link_request(issue, "a1")).await).await;

    h.github.state().fail_comment_on = Some(2);
    let decline = TriageTrackRequest {
        decision: TriageDecision::Decline(TriageDecline {
            reason: Some("重複".into()),
        }),
        idempotency_key: IdempotencyKey("triage-1".into()),
    };
    let path = format!("/v2/tracks/{}/triage", first.id);
    error(h.post(&path, &decline).await, ApiErrorKind::Upstream).await;
    let state = h.state().await;
    assert!(state.tracks.iter().any(|card| card.track.id == first.id));
    let declined = |state: &StateSnapshot, issue: u32| {
        state
            .works
            .iter()
            .any(|w| w.work.issue.0 == issue && w.tags.iter().any(|t| t.0 == "見送り"))
    };
    assert!(declined(&state, 1));
    assert!(!declined(&state, 2));
    assert_eq!(h.github.state().comments.len(), 1);

    h.github.state().fail_comment_on = None;
    let done: Track = read(h.post(&path, &decline).await).await;
    assert!(done.archived_at.is_some());
    let written: Vec<String> = h
        .github
        .state()
        .comments
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(
        written,
        ["repos/o/r/issues/1/comments", "repos/o/r/issues/2/comments"]
    );
    let state = h.state().await;
    assert!(declined(&state, 2));
    assert!(state.tracks.iter().all(|card| card.track.id != first.id));
}

/// `p0`・`p4` は、前の版（`p1`〜`p3` だけを読む）が保存先を読めなくなるので、この版では付けられない。
#[tokio::test]
async fn priorities_the_previous_version_cannot_read_are_refused() {
    let h = harness();
    for priority in [Priority::P0, Priority::P4] {
        let request = CreateTrackRequest {
            priority: Some(priority),
            ..new_track("優先度", vec![], &format!("c-{priority:?}"))
        };
        error(h.post("/v2/tracks", &request).await, ApiErrorKind::Invalid).await;
    }
    let request = CreateTrackRequest {
        priority: Some(Priority::P3),
        ..new_track("優先度", vec![], "c")
    };
    let track: Track = read(h.post("/v2/tracks", &request).await).await;
    let path = format!("/v2/tracks/{}", track.id);
    for priority in [Priority::P0, Priority::P4] {
        let update = UpdateTrackRequest {
            priority: Some(priority),
            ..track_change(&format!("u-{priority:?}"))
        };
        error(h.post(&path, &update).await, ApiErrorKind::Invalid).await;
    }
    let state = h.state().await;
    let kept = state
        .tracks
        .iter()
        .find(|c| c.track.id == track.id)
        .unwrap();
    assert_eq!(
        kept.track.priority,
        Some(Priority::P3),
        "断った値は残らない"
    );
    assert_eq!(
        state
            .tracks
            .iter()
            .filter(|c| c.track.title == "優先度")
            .count(),
        1,
        "断った Track は作らない"
    );
}

/// 区画待ちになった #2 の Track と、区画を持つ #1 の Track。
async fn waiting_for_a_lane(h: &Harness) -> (TrackId, TrackId) {
    // 試験を動かす機械が重いと、空いても始まらない（#1493）。
    crate::start_queue::monitor(h, crate::start_queue::ROOMY);
    let app = lane_dot(h).await;
    let state = h.state().await;
    let holder = card_of(&state, 1).track.id;
    let waiting = card_of(&state, 2).track.id;
    let started = dot_start(&app, &holder, &["api"]).await;
    assert!(started["session"].is_string(), "{started}");
    let queued = dot_start(&app, &waiting, &["api"]).await;
    assert_eq!(queued["status"], "waiting", "{queued}");
    (holder, waiting)
}

/// 利用者が画面で Track の列を変える。
async fn move_to(h: &Harness, track: &TrackId, column: Column, k: &str) {
    let update = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &update).await).await;
}

/// 採用を取り消した Track は、区画が空いても始めない。待つ設定は残り、Todo に戻すと始まる（#845）。
#[tokio::test]
async fn a_waiting_track_moved_back_to_idea_does_not_start_when_its_lane_frees() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    let (holder, waiting) = waiting_for_a_lane(&h).await;

    // 利用者が採用を取り消したあとに区画が空いても、始めない。
    move_to(&h, &waiting, Column::Idea, "back-to-idea").await;
    let badge = |state: &StateSnapshot| {
        let order = card_of(state, 2).display.order.expect("前後のつながり");
        order.badge.expect("バッジ").label
    };
    let label = badge(&h.state().await);
    assert!(label.contains("Todo にすると"), "{label}");
    move_to(&h, &holder, Column::Done, "holder-done").await;
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    let launched = h.runtime.calls().split_off(calls);
    assert!(
        !launched.iter().any(|c| matches!(c, RuntimeCall::Start(_))),
        "採用していない Track を始めた: {launched:?}"
    );
    let state = h.state().await;
    assert_eq!(card_of(&state, 2).track.auto_start.unwrap().started, None);
    assert_eq!(badge(&state), "Todo にすると自動で開始");

    // Todo に戻すと、次の回に、前と同じ指示で始める。
    move_to(&h, &waiting, Column::Todo, "todo-again").await;
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    let launched = h.runtime.calls().split_off(calls);
    let [RuntimeCall::Start(spec)] = launched.as_slice() else {
        panic!("1回だけ始める: {launched:?}");
    };
    assert!(spec.prompt.as_deref().unwrap().contains("実装して"));
}

/// 採用していない作業の開始を利用者が1件ずつ承認したら、区画待ちになっても、空けば承認した指示で始める（#484）。
#[tokio::test]
async fn an_approved_start_that_waits_for_a_lane_starts_when_the_lane_frees() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    crate::start_queue::monitor(&h, crate::start_queue::ROOMY);
    let app = lane_dot(&h).await;
    let state = h.state().await;
    let holder = card_of(&state, 1).track.id;
    let waiting = card_of(&state, 2).track.id;
    let started = dot_start(&app, &holder, &["api"]).await;
    assert!(started["session"].is_string(), "{started}");
    move_to(&h, &waiting, Column::Idea, "idea").await;
    let asked = dot_start(&app, &waiting, &["api"]).await;
    assert_eq!(asked["status"], "awaiting_approval", "{asked}");
    let ask = AttentionId(asked["attention"].as_str().unwrap().into());
    let answered: AttentionItem = read(answer(&h, &ask, allow(), "yes").await).await;
    assert_eq!(answered.status, AttentionStatus::Answered);
    let track = card_of(&h.state().await, 2).track;
    assert_eq!(track.after, std::slice::from_ref(&holder), "区画待ちになる");
    let told = format!("{:?}", h.runtime.calls());
    assert!(told.contains("この指示で自動で始める"), "{told}");

    move_to(&h, &holder, Column::Done, "done").await;
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    let launched = h.runtime.calls().split_off(calls);
    assert!(
        matches!(launched.as_slice(), [RuntimeCall::Start(_)]),
        "{launched:?}"
    );
}

/// リファクタの予約を待っていた作業は、リファクタを Idea に戻すと始まる。Todo に戻したリファクタは、その作業が
/// Done に入るまで待つ（#845）。
#[tokio::test]
async fn work_waiting_for_a_reservation_starts_once_the_refactor_is_back_in_idea() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    crate::start_queue::monitor(&h, crate::start_queue::ROOMY);
    let app = lane_dot(&h).await;
    let state = h.state().await;
    let work = card_of(&state, 2).track.id;
    // #1 は、採用したリファクタの Track。始める前から区画 api を取っておく。
    let mut refactor = card_of(&state, 1).track;
    refactor.tags.push(Tag("refactor".into()));
    refactor.lanes = vec!["api".into()];
    refactor.auto_start = Some(AutoStart {
        prompt: None,
        started: None,
    });
    let reserved = refactor.id.clone();
    h.emit(vec![DeckEvent::TrackUpdated(refactor)]);
    let queued = dot_start(&app, &work, &["api"]).await;
    assert_eq!(queued["status"], "waiting", "{queued}");
    let after = |state: &StateSnapshot| card_of(state, 2).track.after;
    assert_eq!(after(&h.state().await), std::slice::from_ref(&reserved));

    // リファクタを Idea に戻すと、待っていた作業が始まる。Deck が足した前の Track は、待たなくてよくなったので外れる。
    move_to(&h, &reserved, Column::Idea, "idea").await;
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    assert!(matches!(
        h.runtime.calls().split_off(calls).as_slice(),
        [RuntimeCall::Start(_)]
    ));
    let card = card_of(&h.state().await, 2);
    assert_eq!(card.track.after, []);
    let order = card.display.order.expect("自動で始めた札");
    assert!(order.after.is_empty(), "待たないものは出さない: {order:?}");

    // リファクタを Todo に戻しても、始まった作業が Done に入るまで待つ。
    move_to(&h, &reserved, Column::Todo, "todo").await;
    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls);
    move_to(&h, &work, Column::Done, "done").await;
    h.service.start_ready_tracks().unwrap();
    assert!(matches!(
        h.runtime.calls().split_off(calls).as_slice(),
        [RuntimeCall::Start(_)]
    ));
}

/// 自動の開始を待つ Track #1 と、手の空いた前の会話。#2 が終わると始まる。
async fn waiting_with_an_old_conversation(h: &Harness) -> (TrackId, SessionId) {
    crate::start_queue::monitor(h, crate::start_queue::ROOMY);
    let app = lane_dot(h).await;
    let state = h.state().await;
    let (track, before) = (card_of(&state, 1).track.id, card_of(&state, 2).track.id);
    let started = dot_start(&app, &track, &[]).await;
    let old = SessionId(started["session"].as_str().unwrap().into());
    h.owned_state(&old, SessionState::Idle, SessionRole::Work);
    let path = format!("/v2/tracks/{track}/after");
    let _: Track = read(
        h.post(
            &path,
            &set_after(vec![before], true, Some("続きをして"), "after"),
        )
        .await,
    )
    .await;
    h.clock.0.fetch_add(60, Ordering::SeqCst);
    (track, old)
}

/// 画面から始める。
async fn by_hand(h: &Harness, role: SessionRole, target: BindingTarget) -> SessionId {
    let request = StartSessionRequest {
        target,
        ..start_request(role, "by-hand")
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    h.owned_state(&started.session.id, SessionState::Working, role);
    started.session.id
}

/// #2 の PR が merge され、自動の開始と PR の知らせの回が来る。続きの指示が届いた会話と、新しく起こした数を返す。
async fn finish_the_track_before(h: &Harness) -> (Vec<SessionId>, usize) {
    // PR の知らせは、最初の回では今の様子を覚えるだけ。
    h.service.advance_merge_queue().unwrap();
    let mut done = work_summary(2, Column::Done);
    done.pr = Some(pr(PrState::Merged));
    h.works.lock().unwrap().works[1] = done;
    h.service.poll_works().unwrap();
    let works = || {
        let launched = h.launched().into_iter();
        launched.filter(|l| l.role == SessionRole::Work).count()
    };
    let launched = works();
    for _ in 0..2 {
        h.service.start_ready_tracks().unwrap();
        h.service.advance_merge_queue().unwrap();
        h.service.tick_coordinators();
    }
    let mut asked = Vec::new();
    for session in h.state().await.sessions {
        let sent = h.sent_to(&session.id);
        if sent.iter().any(|text| text.contains("前の Track ")) {
            asked.push(session.id);
        }
    }
    (asked, works() - launched)
}

/// 本物の保存先。セッションを、変わったのが古い順に返す。
fn sqlite(dir: &tempfile::TempDir) -> SqliteStore {
    let store = SqliteStore::open(StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    });
    store.unwrap()
}

/// 待つ間に利用者が同じ作業を画面から始めたら、続きは、その会話の手が空いてから1回だけ頼む。前の会話には何も
/// 届かず、新しくも起こさない。失敗が続いて止めた Track でも同じ（#1721）。
#[tokio::test]
async fn work_started_by_hand_gets_the_automatic_start_instead_of_the_old_conversation() {
    let hows = ["Issue", "Track", "fork"].into_iter();
    let cases = hows.flat_map(|how| [(how, false), (how, true)]);
    // 会話の一覧は、記録が変わった古い順に並ぶ。前の会話が先のときと、あとのときの両方を見る。
    let cases = cases.flat_map(|(how, stopped)| [(how, stopped, false), (how, stopped, true)]);
    for (how, stopped, old_changed_last) in cases {
        let case = format!("{how} 止めた: {stopped} 前の会話の記録があと: {old_changed_last}");
        let dir = tempfile::tempdir().unwrap();
        let h = harness_built(sqlite(&dir), None, true, None);
        let (track, old) = waiting_with_an_old_conversation(&h).await;
        if stopped {
            (0..3).for_each(|_| crate::track_attempts::fail(&h, &old));
            h.service.start_ready_tracks().unwrap();
            let asks = h.state().await.attention;
            assert!(asks.iter().any(|a| a.id.0.starts_with("track-attempts:")));
        }
        let new = match how {
            "Issue" => by_hand(&h, SessionRole::Work, BindingTarget::Work(work_ref(1))).await,
            "Track" => by_hand(&h, SessionRole::Work, BindingTarget::Track(track)).await,
            _ => {
                let fork = ForkSessionRequest {
                    prompt: Some("別の案で進めて".into()),
                    idempotency_key: key("fork"),
                };
                let path = format!("/v2/sessions/{old}/fork");
                let forked: SessionResponse = read(h.post(&path, &fork).await).await;
                forked.session.id
            }
        };
        h.owned_state(&new, SessionState::Working, SessionRole::Work);
        if old_changed_last {
            h.owned_state(&old, SessionState::Idle, SessionRole::Work);
        }
        let before = h.sent_to(&old).len();
        assert_eq!(finish_the_track_before(&h).await, (vec![], 0), "{case}");
        h.owned_state(&new, SessionState::Idle, SessionRole::Work);
        h.service.tick_coordinators();
        assert_eq!(finish_the_track_before(&h).await, (vec![new.clone()], 0));
        assert_eq!(h.sent_to(&old).len(), before, "{case}");
        let sent = h.sent_to(&new);
        let started = sent.iter().filter(|text| text.contains("前の Track "));
        assert_eq!(started.count(), 1, "{case}: {sent:?}");
    }
}

/// 同じ作業の会話がいくつもあれば、記録が変わった順によらず、動いているか新しいものへ頼む。終わった会話と、同じ
/// Track の別の Issue の作業へは頼まない（#1721）。
#[tokio::test]
async fn an_automatic_start_goes_to_the_latest_conversation_of_the_work() {
    let cases = [
        "新しい",
        "新しい（前の会話の記録があと）",
        "前のものが動いている",
        "前のものが許可待ち",
        "終わった",
        "別の Issue",
    ];
    for case in cases {
        let dir = tempfile::tempdir().unwrap();
        let h = harness_built(sqlite(&dir), None, true, None);
        let (track, old) = waiting_with_an_old_conversation(&h).await;
        let issue = if case == "別の Issue" { 3 } else { 1 };
        if issue == 3 {
            let links = format!("/v2/tracks/{track}/links");
            let link = link_request(TrackItem::Issue(item(3)), "l3");
            let _: Track = read(h.post(&links, &link).await).await;
            let more = work_summary(3, Column::Todo);
            h.works.lock().unwrap().works.push(more);
            h.service.poll_works().unwrap();
        }
        let target = BindingTarget::Work(work_ref(issue));
        let new = by_hand(&h, SessionRole::Work, target).await;
        if issue == 3 {
            // 画面は、始めたあとで Track への紐づけも足す。
            let bind = BindingRequest {
                binding: WorkBinding {
                    target: BindingTarget::Track(track),
                    session: new.clone(),
                },
                idempotency_key: key("bind"),
            };
            let _: WorkBinding = read(h.post("/v2/bindings", &bind).await).await;
        }
        let (old_now, new_now, asked) = match case {
            "前のものが許可待ち" => {
                let waiting = SessionState::WaitingPermission;
                (waiting, SessionState::Idle, vec![new.clone()])
            }
            // ターンが終わるまで、順番待ちに入る。
            "前のものが動いている" => (SessionState::Working, SessionState::Idle, vec![]),
            "終わった" => (SessionState::Idle, SessionState::Done, vec![old.clone()]),
            "別の Issue" => (SessionState::Idle, SessionState::Working, vec![old.clone()]),
            _ => (SessionState::Idle, SessionState::Idle, vec![new.clone()]),
        };
        h.owned_state(&new, new_now, SessionRole::Work);
        h.owned_state(&old, old_now, SessionRole::Work);
        if ["新しい", "前のものが動いている"].contains(&case) {
            h.owned_state(&new, new_now, SessionRole::Work);
        }
        assert_eq!(finish_the_track_before(&h).await, (asked, 0), "{case}");
    }
}
