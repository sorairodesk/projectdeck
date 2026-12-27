use crate::common::*;

#[tokio::test]
async fn draft_puts_from_other_sites_are_refused_without_writing() {
    let h = harness();
    let thread = CreateTextThreadRequest {
        idempotency_key: key("k"),
        title: "題".into(),
        body: "本文".into(),
        author: None,
        anchor: None,
    };
    let created: NewThread = read(h.post("/v2/projects/p/threads", &thread).await).await;
    let path = format!("/v2/thread-posts/{}/draft", created.first_post.id.0);
    let put = |origin: Option<&str>, text: &str| {
        let body = UpdateDraftRequest { text: text.into() };
        let mut request = Request::put(&path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::HOST, "127.0.0.1:18767")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        if let Some(origin) = origin {
            let origin = origin.parse().unwrap();
            request.headers_mut().insert(header::ORIGIN, origin);
        }
        request
    };

    let rev = h.state().await.rev;
    for origin in ["http://evil.invalid", "http://127.0.0.1:5000", "null"] {
        let request = put(Some(origin), "別のサイトの文");
        error(h.raw(request).await, ApiErrorKind::Forbidden).await;
    }
    assert_eq!(h.state().await.rev, rev);
    let get = format!("/v2/threads/{}", created.thread.0);
    let page: ThreadPage = read(h.get(&get).await).await;
    assert_eq!(page.posts[0].draft, None);

    // `Origin` のない要求と、`Host` と一致する `Origin` の要求は通る。
    for (origin, text) in [
        (None, "ブラウザでないクライアント"),
        (Some("http://127.0.0.1:18767"), "同じサイト"),
    ] {
        let post: ThreadPost = read(h.raw(put(origin, text)).await).await;
        assert_eq!(post.draft.unwrap().text, text);
    }
}

#[tokio::test]
async fn a_text_thread_is_created_listed_and_fetched() {
    let h = harness();
    let req = CreateTextThreadRequest {
        idempotency_key: key("k1"),
        title: "スレッドの題".into(),
        body: "最初の投稿".into(),
        author: Some("agent".into()),
        anchor: None,
    };
    let new_thread: NewThread = read(h.post("/v2/projects/p/threads", &req).await).await;
    assert_eq!(new_thread.title, "スレッドの題");
    assert_eq!(new_thread.project, ProjectId("p".into()));
    assert_eq!(new_thread.first_post.body, "最初の投稿");
    assert_eq!(new_thread.first_post.author.as_deref(), Some("agent"));
    assert_eq!(new_thread.first_post.pos, 0);
    assert!(new_thread.first_post.media.is_none());

    // 一覧に出る。
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert_eq!(list.threads.len(), 1);
    assert_eq!(list.threads[0].id, new_thread.thread);
    assert_eq!(list.threads[0].title, "スレッドの題");
    assert_eq!(list.threads[0].post_count, 1);

    // 詳細が読める。
    let page: ThreadPage = read(h.get(&format!("/v2/threads/{}", new_thread.thread.0)).await).await;
    assert_eq!(page.id, new_thread.thread);
    assert_eq!(page.posts.len(), 1);
    assert_eq!(page.posts[0].id, new_thread.first_post.id);

    // 再送は同じ結果。
    let again: NewThread = read(h.post("/v2/projects/p/threads", &req).await).await;
    assert_eq!(new_thread, again);

    // 存在しないスレッドは 404。
    error(h.get("/v2/threads/none").await, ApiErrorKind::NotFound).await;

    // 存在しない企画のスレッド一覧は 404。
    error(
        h.get("/v2/projects/none/threads").await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn a_media_thread_post_is_served() {
    let h = harness();
    let query = "idempotency_key=k1&title=題&body=本文&author=bot";
    let request = Request::post("/v2/projects/p/threads?".to_string() + query)
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(PNG))
        .unwrap();
    let new_thread: NewThread = read(h.raw(request).await).await;
    assert_eq!(new_thread.title, "題");
    let post = &new_thread.first_post;
    assert_eq!(post.body, "本文");
    assert_eq!(post.author.as_deref(), Some("bot"));
    let media = post.media.as_ref().unwrap();
    assert_eq!(media.kind, ReportMediaKind::Image);
    let post_id = &post.id.0;
    assert_eq!(
        stored_thread_post_files(&h),
        vec![
            format!("{post_id}/media.png"),
            format!("{post_id}/thumbnail.jpg")
        ]
    );

    // メディアと縮小版が取得できる。
    let media_response = h.get(&format!("/v2/thread-posts/{post_id}/media")).await;
    assert_eq!(media_response.status(), StatusCode::OK);
    assert_eq!(bytes(media_response).await, PNG);

    let thumb_response = h
        .get(&format!("/v2/thread-posts/{post_id}/thumbnail"))
        .await;
    assert_eq!(thumb_response.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(bytes(thumb_response).await, b"thumbnail");

    // 進捗ページにスレッドが出る。
    let page: ProgressPage = read(h.get("/v2/projects/p/progress").await).await;
    assert!(matches!(
        &page.items[0].content,
        ProgressContent::Thread(t) if t.id == new_thread.thread
    ));
}

#[tokio::test]
async fn migrated_post_media_is_served_from_reports_fallback() {
    let h = harness();
    // ファイルを thread-posts/{post_id}/ に置いてスレッドを作る。
    let query = "idempotency_key=k1&title=題";
    let new_thread: NewThread = read(h.raw(upload(query, "image/png", PNG)).await).await;
    let post_id = &new_thread.first_post.id.0;

    // ファイルを thread-posts/{id}/ から reports/{id}/ に移す
    // （V9 移行では旧報告のファイルはこのパスに残る）。
    let thread_posts_dir = h.home.path().join("thread-posts").join(post_id);
    let reports_dir = h.home.path().join("reports").join(post_id);
    std::fs::create_dir_all(&reports_dir).unwrap();
    for entry in std::fs::read_dir(&thread_posts_dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap();
        std::fs::rename(&path, reports_dir.join(name)).unwrap();
    }
    std::fs::remove_dir_all(&thread_posts_dir).unwrap();

    // thread-posts/{id}/ がなくても reports/{id}/ から提供される。
    let media_response = h.get(&format!("/v2/thread-posts/{post_id}/media")).await;
    assert_eq!(media_response.status(), StatusCode::OK);
    assert_eq!(bytes(media_response).await, PNG);

    let thumb_response = h
        .get(&format!("/v2/thread-posts/{post_id}/thumbnail"))
        .await;
    assert_eq!(thumb_response.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(bytes(thumb_response).await, b"thumbnail");
}

#[tokio::test]
async fn text_post_is_added_to_a_thread() {
    let h = harness();
    let create = CreateTextThreadRequest {
        idempotency_key: key("k1"),
        title: "題".into(),
        body: "1番目".into(),
        author: None,
        anchor: None,
    };
    let new_thread: NewThread = read(h.post("/v2/projects/p/threads", &create).await).await;
    let thread_id = &new_thread.thread.0;

    let add = AddTextPostRequest {
        idempotency_key: key("k2"),
        body: "2番目".into(),
        author: Some("user".into()),
    };
    let post: ThreadPost = read(
        h.post(&format!("/v2/threads/{thread_id}/posts"), &add)
            .await,
    )
    .await;
    assert_eq!(post.thread, new_thread.thread);
    assert_eq!(post.pos, 1);
    assert_eq!(post.body, "2番目");
    assert_eq!(post.author.as_deref(), Some("user"));
    assert!(post.media.is_none());

    let page: ThreadPage = read(h.get(&format!("/v2/threads/{thread_id}")).await).await;
    assert_eq!(page.posts.len(), 2);
    assert_eq!(page.posts[1].id, post.id);

    // 一覧の latest_post_id が更新される。
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert_eq!(list.threads[0].latest_post_id, post.id);
    assert_eq!(list.threads[0].post_count, 2);
}

#[tokio::test]
async fn text_posts_accept_a_charset_in_the_content_type() {
    let h = harness();
    let send = |path: &str, content_type: &str, body: &serde_json::Value| {
        Request::post(path)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let create = serde_json::json!({ "idempotency_key": "k1", "title": "題", "body": "1番目" });
    let new_thread: NewThread = read(
        h.raw(send(
            "/v2/projects/p/threads",
            "application/json; charset=utf-8",
            &create,
        ))
        .await,
    )
    .await;
    let add = serde_json::json!({ "idempotency_key": "k2", "body": "2番目" });
    let post: ThreadPost = read(
        h.raw(send(
            &format!("/v2/threads/{}/posts", new_thread.thread.0),
            "Application/JSON;charset=UTF-8",
            &add,
        ))
        .await,
    )
    .await;
    assert_eq!(post.pos, 1);
    assert_eq!(post.body, "2番目");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_posts_sent_at_once_get_distinct_positions() {
    let h = harness();
    let create = CreateTextThreadRequest {
        idempotency_key: key("k1"),
        title: "題".into(),
        body: "1番目".into(),
        author: None,
        anchor: None,
    };
    let new_thread: NewThread = read(h.post("/v2/projects/p/threads", &create).await).await;
    let path = format!("/v2/threads/{}/posts", new_thread.thread.0);

    // 同時に送った投稿でも、pos は重ならない。
    let mut sends = tokio::task::JoinSet::new();
    for i in 0..16 {
        let add = AddTextPostRequest {
            idempotency_key: key(&format!("add-{i}")),
            body: format!("投稿 {i}"),
            author: None,
        };
        let request = Request::post(path.as_str())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&add).unwrap()))
            .unwrap();
        let app = h.app.clone();
        sends.spawn(async move { read::<ThreadPost>(app.oneshot(request).await.unwrap()).await });
    }
    let posts = sends.join_all().await;
    let mut positions: Vec<u32> = posts.iter().map(|p| p.pos).collect();
    positions.sort_unstable();
    assert_eq!(positions, (1..=16).collect::<Vec<u32>>());
}

#[tokio::test]
async fn threads_are_ordered_by_last_post_at_newest_first() {
    let h = harness();
    h.clock.0.store(T0, std::sync::atomic::Ordering::SeqCst);
    let req1 = CreateTextThreadRequest {
        idempotency_key: key("k1"),
        title: "古い".into(),
        body: String::new(),
        author: None,
        anchor: None,
    };
    let t1: NewThread = read(h.post("/v2/projects/p/threads", &req1).await).await;

    h.clock
        .0
        .store(T0 + 10, std::sync::atomic::Ordering::SeqCst);
    let req2 = CreateTextThreadRequest {
        idempotency_key: key("k2"),
        title: "新しい".into(),
        body: String::new(),
        author: None,
        anchor: None,
    };
    let t2: NewThread = read(h.post("/v2/projects/p/threads", &req2).await).await;

    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert_eq!(list.threads.len(), 2);
    assert_eq!(list.threads[0].id, t2.thread, "新しい順");
    assert_eq!(list.threads[1].id, t1.thread);

    // t1 に投稿を追加すると t1 が先頭になる。
    h.clock
        .0
        .store(T0 + 20, std::sync::atomic::Ordering::SeqCst);
    let add = AddTextPostRequest {
        idempotency_key: key("k3"),
        body: "追加の投稿".into(),
        author: None,
    };
    h.post(&format!("/v2/threads/{}/posts", t1.thread.0), &add)
        .await;
    let list2: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert_eq!(list2.threads[0].id, t1.thread, "投稿後は t1 が先頭");
}

#[tokio::test]
async fn thread_events_appear_in_events_since() {
    let h = harness();
    let initial_rev = h.service.rev();

    // 初期の出来事を流し切る。
    let mut body = h.get("/v2/events?since=0").await.into_body();
    let mut last = Rev(0);
    while last != initial_rev {
        let ev = envelope(&chunk(&mut body).await);
        last = ev.rev;
    }

    // スレッドを作る。
    let req = CreateTextThreadRequest {
        idempotency_key: key("k1"),
        title: "題".into(),
        body: "内容".into(),
        author: None,
        anchor: None,
    };
    let new_thread: NewThread = read(h.post("/v2/projects/p/threads", &req).await).await;

    // thread_created が届く。
    let created_env = envelope(&chunk(&mut body).await);
    assert!(
        matches!(&created_env.event, DeckEvent::ThreadCreated(nt) if nt.thread == new_thread.thread),
        "thread_created が届く"
    );

    // 投稿を追加すると thread_post_added が届く。
    let add = AddTextPostRequest {
        idempotency_key: key("k2"),
        body: "2番目".into(),
        author: None,
    };
    let post: ThreadPost = read(
        h.post(&format!("/v2/threads/{}/posts", new_thread.thread.0), &add)
            .await,
    )
    .await;
    let added_env = envelope(&chunk(&mut body).await);
    assert!(
        matches!(&added_env.event, DeckEvent::ThreadPostAdded(p) if p.id == post.id),
        "thread_post_added が届く"
    );
}

#[tokio::test]
async fn draft_save_confirm_and_errors() {
    let h = harness();

    // スレッドと投稿を作る。
    let req = CreateTextThreadRequest {
        idempotency_key: key("k-draft"),
        title: "下書きのテスト".into(),
        body: "最初".into(),
        author: None,
        anchor: None,
    };
    let new_thread: NewThread = read(h.post("/v2/projects/p/threads", &req).await).await;
    let post_id = &new_thread.first_post.id.0;

    // 下書きを保存する（PUT）。
    let update = UpdateDraftRequest {
        text: "下書きの文".into(),
    };
    let post: ThreadPost = read(
        h.put(&format!("/v2/thread-posts/{post_id}/draft"), &update)
            .await,
    )
    .await;
    let draft = post.draft.as_ref().expect("draft がある");
    assert_eq!(draft.text, "下書きの文");
    assert_eq!(draft.state, DraftState::Draft);

    // 空の文は 400。
    let empty = UpdateDraftRequest { text: "".into() };
    error(
        h.put(&format!("/v2/thread-posts/{post_id}/draft"), &empty)
            .await,
        ApiErrorKind::Invalid,
    )
    .await;

    // テキストが一致しない確認は 409。
    let wrong = ConfirmDraftRequest {
        text: "違う文".into(),
    };
    error(
        h.post(&format!("/v2/thread-posts/{post_id}/draft/confirm"), &wrong)
            .await,
        ApiErrorKind::Conflict,
    )
    .await;

    // テキストが一致する確認は成功。
    let confirm = ConfirmDraftRequest {
        text: "下書きの文".into(),
    };
    let confirmed: ThreadPost = read(
        h.post(
            &format!("/v2/thread-posts/{post_id}/draft/confirm"),
            &confirm,
        )
        .await,
    )
    .await;
    assert_eq!(
        confirmed.draft.as_ref().unwrap().state,
        DraftState::Confirmed
    );

    // 存在しない投稿は 404。
    error(
        h.put("/v2/thread-posts/no-such-post/draft", &update).await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.post("/v2/thread-posts/no-such-post/draft/confirm", &confirm)
            .await,
        ApiErrorKind::NotFound,
    )
    .await;

    // 下書きがない投稿に confirm すると 409（空文字で一致してしまわない）。
    let req2 = CreateTextThreadRequest {
        idempotency_key: key("k-draft-no-draft"),
        title: "下書きなしの投稿".into(),
        body: "本文".into(),
        author: None,
        anchor: None,
    };
    let new_thread2: NewThread = read(h.post("/v2/projects/p/threads", &req2).await).await;
    let post_id2 = &new_thread2.first_post.id.0;
    let empty_confirm = ConfirmDraftRequest { text: "".into() };
    error(
        h.post(
            &format!("/v2/thread-posts/{post_id2}/draft/confirm"),
            &empty_confirm,
        )
        .await,
        ApiErrorKind::Conflict,
    )
    .await;
}

fn thread_request(k: &str, body: &str, anchor: ThreadAnchor) -> CreateTextThreadRequest {
    CreateTextThreadRequest {
        idempotency_key: key(k),
        title: String::new(),
        body: body.into(),
        author: None,
        anchor: Some(anchor),
    }
}

/// スレッドの題の中のかっこでは、最初の発言に添える文の囲みを閉じられない（#1659）。
#[tokio::test]
async fn a_thread_title_stays_inside_its_quotes_in_the_first_message() {
    let h = harness();
    let anchor = ThreadAnchor {
        channel: ChannelRef::Project(ProjectId("p".into())),
        message: None,
    };
    let request = CreateTextThreadRequest {
        title: TRICKY_TITLE.into(),
        ..thread_request("t1", "投稿", anchor)
    };
    let created: NewThread = read(h.post("/v2/projects/p/threads", &request).await).await;
    let messages = format!("/v2/threads/{}/messages", created.thread.0);
    let _: ThreadSendOutcome = read(h.post(&messages, &say("続き", "m1")).await).await;
    h.assert_told_titles_inside("での会話です。");
}

#[tokio::test]
async fn a_thread_starts_from_a_message_and_talks_in_a_forked_session() {
    let h = harness();
    let parent = h.start(SessionRole::Work, "w1").await.session.id;
    h.emit(vec![DeckEvent::MessageAppended(message(
        &parent.0,
        5,
        vec![text_block("調べた結果を共有します\n詳細は下")],
    ))]);
    let anchor = |seq| ThreadAnchor {
        channel: ChannelRef::Project(ProjectId("p".into())),
        message: Some(MessageRef {
            session: parent.clone(),
            seq,
        }),
    };
    let missing = thread_request("t0", "", anchor(99));
    error(
        h.post("/v2/projects/p/threads", &missing).await,
        ApiErrorKind::NotFound,
    )
    .await;

    let request = thread_request("t1", "", anchor(5));
    let created: NewThread = read(h.post("/v2/projects/p/threads", &request).await).await;
    assert_eq!(created.title, "調べた結果を共有します");
    let path = format!("/v2/threads/{}", created.thread.0);
    let page: ThreadPage = read(h.get(&path).await).await;
    assert_eq!(page.anchor, anchor(5));
    assert_eq!(page.session, None, "話すまでセッションは作らない");
    assert_eq!(page.origin.map(|m| m.seq), Some(5));
    assert_eq!(h.launched().len(), 1, "作っただけでは起動しない");

    let messages = format!("{path}/messages");
    let first: ThreadSendOutcome = read(h.post(&messages, &say("続きを調べて", "m1")).await).await;
    assert_ne!(first.session, parent);
    let spec = h.launched().pop().unwrap();
    assert_eq!(spec.start, deck_agent::StartFrom::Fork(parent.clone()));
    assert_eq!(
        spec.role,
        SessionRole::Chat,
        "リポジトリを書き換えない会話用"
    );
    let (to, text) = h.sent().pop().unwrap();
    assert_eq!(to, first.session);
    assert!(
        text.contains("スレッド「調べた結果を共有します」"),
        "{text}"
    );
    assert!(text.contains("> 詳細は下"), "{text}");
    assert!(text.ends_with("続きを調べて"), "{text}");
    let page: ThreadPage = read(h.get(&path).await).await;
    assert_eq!(page.session, Some(first.session.clone()));
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    let item = list
        .threads
        .iter()
        .find(|t| t.id == created.thread)
        .unwrap();
    assert_eq!(
        item.session,
        Some(first.session.clone()),
        "一覧でも会話が分かる"
    );

    // 2回目は同じセッションに、本文だけを送る。同じ鍵の再送は送らない。
    for duplicate in [false, true] {
        let second: ThreadSendOutcome = read(h.post(&messages, &say("もう1つ", "m2")).await).await;
        assert_eq!(second.session, first.session);
        assert_eq!(second.outcome.duplicate, duplicate);
    }
    assert_eq!(h.launched().len(), 2);
    assert_eq!(h.sent().len(), 2);
    assert_eq!(h.sent()[1].1, "もう1つ");

    error(
        h.post(&messages, &say("  ", "m3")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.post("/v2/threads/none/messages", &say("a", "m4")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn a_track_channel_thread_starts_a_session_and_resumes_it() {
    let mut store = MemoryStore::default();
    let track = Track {
        id: TrackId("tr1".into()),
        project: ProjectId("p".into()),
        title: "保存の直し".into(),
        column: Column::Todo,
        priority: None,
        tags: vec![],
        links: vec![],
        created_at: at(T0),
        updated_at: at(T0),
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    };
    store
        .commit(at(T0), vec![DeckEvent::TrackUpdated(track)])
        .unwrap();
    let h = harness_with(store);
    h.service.poll_works().unwrap();

    let channel = |id: &str| ThreadAnchor {
        channel: ChannelRef::Track(TrackId(id.into())),
        message: None,
    };
    let missing = thread_request("t0", "本文", channel("none"));
    error(
        h.post("/v2/projects/p/threads", &missing).await,
        ApiErrorKind::NotFound,
    )
    .await;

    let mut request = thread_request("t1", "最初の投稿", channel("tr1"));
    request.title = "相談".into();
    let created: NewThread = read(h.post("/v2/projects/p/threads", &request).await).await;
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert_eq!(list.threads[0].anchor, channel("tr1"));

    let messages = format!("/v2/threads/{}/messages", created.thread.0);
    let first: ThreadSendOutcome = read(h.post(&messages, &say("どう直す", "m1")).await).await;
    let spec = h.launched().pop().unwrap();
    assert_eq!(spec.start, deck_agent::StartFrom::New);
    assert!(h.sent()[0].1.contains("> 最初の投稿"), "{}", h.sent()[0].1);

    // プロセスが終わっていたら、同じセッションを起動し直して送る。
    let close = format!("/v2/sessions/{}/close", first.session);
    let request = Request::post(close).body(Body::empty()).unwrap();
    read::<SessionResponse>(h.raw(request).await).await;
    let second: ThreadSendOutcome = read(h.post(&messages, &say("続き", "m2")).await).await;
    assert_eq!(second.session, first.session);
    let spec = h.launched().pop().unwrap();
    assert_eq!(spec.start, deck_agent::StartFrom::Resume(first.session));
    assert_eq!(h.sent().pop().unwrap().1, "続き");
}

#[tokio::test]
async fn keys_in_thread_titles_posts_and_drafts_are_hidden_before_they_are_kept() {
    // 偽の値は、マージキューの差し戻しに掛からないよう実行時に組み立てる。
    let token = format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let hidden = "[伏字: GitHub のトークン]";
    let h = harness();
    let create = CreateTextThreadRequest {
        idempotency_key: key("k-secret"),
        title: format!("題 {token}"),
        body: format!("GH_TOKEN={token}"),
        author: None,
        anchor: None,
    };
    let new_thread: NewThread = read(h.post("/v2/projects/p/threads", &create).await).await;
    assert_eq!(new_thread.title, format!("題 {hidden}"));
    assert_eq!(new_thread.first_post.body, format!("GH_TOKEN={hidden}"));
    let thread_id = &new_thread.thread.0;

    let add = AddTextPostRequest {
        idempotency_key: key("k-secret-2"),
        body: format!("もう1つ {token}"),
        author: None,
    };
    let post: ThreadPost = read(
        h.post(&format!("/v2/threads/{thread_id}/posts"), &add)
            .await,
    )
    .await;
    assert_eq!(post.body, format!("もう1つ {hidden}"));

    // 下書きも伏せて保存する。確かめるときは、元の文でも伏せた文でも通る。
    let post_id = &post.id.0;
    let update = UpdateDraftRequest {
        text: format!("送る文 {token}"),
    };
    let drafted: ThreadPost = read(
        h.put(&format!("/v2/thread-posts/{post_id}/draft"), &update)
            .await,
    )
    .await;
    assert_eq!(drafted.draft.unwrap().text, format!("送る文 {hidden}"));
    let confirm = ConfirmDraftRequest {
        text: format!("送る文 {token}"),
    };
    let confirmed: ThreadPost = read(
        h.post(
            &format!("/v2/thread-posts/{post_id}/draft/confirm"),
            &confirm,
        )
        .await,
    )
    .await;
    let draft = confirmed.draft.unwrap();
    assert_eq!(draft.state, DraftState::Confirmed);
    assert_eq!(draft.text, format!("送る文 {hidden}"));

    let page: ThreadPage = read(h.get(&format!("/v2/threads/{thread_id}")).await).await;
    let json = serde_json::to_string(&page).unwrap();
    assert!(!json.contains(&token), "どこにも元の値が残らない");
}
