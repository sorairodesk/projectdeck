use crate::common::*;

const MP4: &[u8] = b"\0\0\0\x18ftypisom0123456789";

fn stored_files(harness: &Harness) -> Vec<String> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, found);
            } else {
                found.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let root = harness.home.path().join("reports");
    let mut found = Vec::new();
    walk(&root, &root, &mut found);
    found.sort();
    found
}

#[tokio::test]
async fn a_report_is_posted_stored_and_served() {
    let harness = harness();
    let query = "idempotency_key=k1&title=%20%E7%AF%80%E7%9B%AE%20&summary=s&author=agent\
                 &issues=o%2Fr%231&pulls=o%2Fr%237,o%2Fr%238";
    // POST /reports はスレッド作成にリダイレクトされ、NewThread を返す。
    let new_thread: NewThread = read(harness.raw(upload(query, "image/png", PNG)).await).await;
    assert_eq!(new_thread.title, "節目");
    let post = &new_thread.first_post;
    assert_eq!(post.author.as_deref(), Some("agent"));
    let media_meta = post.media.as_ref().unwrap();
    assert_eq!(media_meta.kind, ReportMediaKind::Image);
    assert_eq!(media_meta.size_bytes as usize, PNG.len());
    assert_eq!((media_meta.width, media_meta.height), (800, 600));
    let post_id = &post.id.0;
    assert_eq!(
        stored_thread_post_files(&harness),
        vec![
            format!("{post_id}/media.png"),
            format!("{post_id}/thumbnail.jpg")
        ]
    );

    let page: ProgressPage = read(harness.get("/v2/projects/p/progress").await).await;
    assert!(
        matches!(&page.items[0].content, ProgressContent::Thread(t)
            if t.id == new_thread.thread && t.title == new_thread.title),
        "進捗にスレッドが出る: {:?}",
        page.items[0].content
    );

    let media = format!("/v2/thread-posts/{post_id}/media");
    let response = harness.get(&media).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(bytes(response).await, PNG);

    let ranged = |range: &str| {
        Request::get(&media)
            .header(header::RANGE, range)
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap()
    };
    let length = PNG.len();
    for (range, expected) in [
        ("bytes=1-3", &PNG[1..4]),
        ("bytes=8-", &PNG[8..]),
        ("bytes=-4", &PNG[length - 4..]),
        ("bytes=0-9999", PNG),
    ] {
        let response = harness.raw(ranged(range)).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        assert!(response.headers().contains_key(header::CONTENT_RANGE));
        assert_eq!(bytes(response).await, expected, "{range}");
    }
    let response = harness.raw(ranged("bytes=999-")).await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        response.headers()[header::CONTENT_RANGE],
        format!("bytes */{length}")
    );

    let response = harness
        .get(&format!("/v2/thread-posts/{post_id}/thumbnail"))
        .await;
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(bytes(response).await, b"thumbnail");

    error(
        harness.get("/v2/thread-posts/none/media").await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        harness
            .get("/v2/thread-posts/..%2F..%2Fetc/thumbnail")
            .await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn a_report_whose_file_is_gone_is_not_found() {
    let harness = harness();
    let query = "idempotency_key=k&title=t";
    let new_thread: NewThread = read(harness.raw(upload(query, "image/png", PNG)).await).await;
    let post_id = &new_thread.first_post.id.0;
    std::fs::remove_dir_all(harness.home.path().join("thread-posts").join(post_id)).unwrap();
    for part in ["media", "thumbnail"] {
        let path = format!("/v2/thread-posts/{post_id}/{part}");
        error(harness.get(&path).await, ApiErrorKind::NotFound).await;
    }
}

#[tokio::test]
async fn resending_a_report_does_not_duplicate_it() {
    let harness = harness();
    harness.media.0.lock().unwrap().codec = "h264";
    let query = "idempotency_key=k1&title=t";
    let first: NewThread = read(harness.raw(upload(query, "video/mp4", MP4)).await).await;
    assert_eq!(
        first.first_post.media.as_ref().unwrap().kind,
        ReportMediaKind::Video
    );
    let again: NewThread = read(harness.raw(upload(query, "video/mp4", MP4)).await).await;
    assert_eq!(first, again);
    // スレッドの冪等はメタデータで判定する（ファイルの中身は含まない）ため、
    // 中身が違う再送もキャッシュ済みの応答を返す。
    let mut other = MP4.to_vec();
    other[20] ^= 1;
    let cached: NewThread = read(harness.raw(upload(query, "video/mp4", other)).await).await;
    assert_eq!(first, cached);
    assert_eq!(harness.state().await.projects.len(), 1);
    assert_eq!(stored_thread_post_files(&harness).len(), 2);
}

#[tokio::test]
async fn only_two_uploads_are_received_at_once() {
    let harness = harness();
    // 本文を送り終えない投稿を2つ作り、枠を埋める。
    let mut open = Vec::new();
    for key in ["a", "b"] {
        let (sender, receiver) =
            tokio::sync::mpsc::channel::<Result<Vec<u8>, std::convert::Infallible>>(1);
        let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver));
        let request = upload(&format!("idempotency_key={key}&title=t"), "image/png", body);
        open.push((sender, tokio::spawn(harness.app.clone().oneshot(request))));
    }
    // 2つとも受け取りを始めると、書きかけのファイルが2つできる。
    while stored_files(&harness).len() < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let third = harness
        .app
        .clone()
        .oneshot(upload("idempotency_key=c&title=t", "image/png", PNG));
    let mut third = tokio::spawn(third);
    let waited = tokio::time::timeout(Duration::from_millis(200), &mut third).await;
    assert!(waited.is_err(), "3つ目は、枠が空くまで待つ");
    assert_eq!(stored_files(&harness).len(), 2);
    // 本文を閉じると、中身が空の投稿は断られて枠が空く。
    for (sender, task) in open {
        drop(sender);
        error(task.await.unwrap().unwrap(), ApiErrorKind::Invalid).await;
    }
    let new_thread: NewThread = read(third.await.unwrap().unwrap()).await;
    assert_eq!(new_thread.title, "t");
}

#[tokio::test]
async fn unacceptable_uploads_leave_nothing_behind() {
    let harness = harness();
    let query = "idempotency_key=k&title=t";
    // 受けない形式、中身が形式と違う、QuickTime、大きすぎる申告。
    let quicktime = b"\0\0\0\x14ftypqt  0123".as_slice();
    for (content_type, body) in [
        ("image/gif", PNG),
        ("image/jpeg", PNG),
        ("video/mp4", PNG),
        ("video/mp4", quicktime),
        ("image/png", b"".as_slice()),
    ] {
        error(
            harness.raw(upload(query, content_type, body)).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    // フォームと text/plain は、本文を見る前に断る。
    for content_type in ["multipart/form-data; boundary=x", "text/plain"] {
        unsupported(harness.raw(upload(query, content_type, PNG)).await).await;
    }
    let mut announced = upload(query, "image/png", PNG);
    announced.headers_mut().insert(
        header::CONTENT_LENGTH,
        (u64::from(MAX_IMAGE_BYTES) + 1).into(),
    );
    too_large(harness.raw(announced).await).await;
    // 申告のない本文も、受け取りながら大きさを確かめる。
    let huge = Body::from(vec![0u8; MAX_IMAGE_BYTES as usize + 1]);
    too_large(harness.raw(upload(query, "image/png", huge)).await).await;
    // H.264 でない映像。
    harness.media.0.lock().unwrap().codec = "hevc";
    error(
        harness.raw(upload(query, "video/mp4", MP4)).await,
        ApiErrorKind::Invalid,
    )
    .await;
    // 縮小版を作れない。
    {
        let mut probe = harness.media.0.lock().unwrap();
        probe.codec = "png";
        probe.thumbnail_fails = true;
    }
    error(
        harness.raw(upload(query, "image/png", PNG)).await,
        ApiErrorKind::Invalid,
    )
    .await;
    harness.media.0.lock().unwrap().thumbnail_fails = false;
    // issues・pulls はスレッドに対応するフィールドがなく捨てられるため、ここでは確かめない。
    for query in [
        "title=t",
        "idempotency_key=k",
        "idempotency_key=k&title=%20",
    ] {
        error(
            harness.raw(upload(query, "image/png", PNG)).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    let unknown = Request::post("/v2/projects/none/reports?idempotency_key=k&title=t")
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(PNG))
        .unwrap();
    error(harness.raw(unknown).await, ApiErrorKind::NotFound).await;
    let mut cross = upload(query, "image/png", PNG);
    cross
        .headers_mut()
        .insert(header::ORIGIN, "https://example.invalid".parse().unwrap());
    assert!(harness.raw(cross).await.status().is_client_error());

    assert_eq!(stored_files(&harness), Vec::<String>::new());
    assert_eq!(stored_thread_post_files(&harness), Vec::<String>::new());
    let page: ProgressPage = read(harness.get("/v2/projects/p/progress").await).await;
    assert!(page.items.is_empty());
}

#[tokio::test]
async fn progress_lists_recent_work_and_open_attention_newest_first() {
    let harness = harness();
    let work = |issue, column, pr_state: Option<PrState>, updated| {
        let mut work = work_summary(issue, column);
        work.pr = pr_state.map(pr);
        work.updated_at = Some(at(updated));
        work
    };
    let day = 24 * 60 * 60;
    let mut waiting = attention("a1", AttentionKind::Question);
    waiting.work = Some(work_ref(1));
    waiting.created_at = at(T0 - 20 * day);
    harness.emit(vec![
        DeckEvent::WorkUpdated(work(1, Column::Done, None, T0 - 10)),
        DeckEvent::WorkUpdated(work(2, Column::InProgress, Some(PrState::Draft), T0 - 5)),
        // 古い、PR が閉じた、PR がない作業は出さない。
        DeckEvent::WorkUpdated(work(3, Column::Done, None, T0 - 15 * day)),
        DeckEvent::WorkUpdated(work(4, Column::Todo, Some(PrState::Closed), T0)),
        DeckEvent::WorkUpdated(work(5, Column::Todo, None, T0)),
        DeckEvent::AttentionOpened(waiting),
    ]);
    let page: ProgressPage = read(harness.get("/v2/projects/p/progress").await).await;
    let kinds: Vec<_> = page
        .items
        .iter()
        .map(|item| match &item.content {
            ProgressContent::Report(_) => "report".to_string(),
            ProgressContent::Done(w) => format!("done {}", w.work.issue.0),
            ProgressContent::PullRequest(w) => format!("pr {}", w.work.issue.0),
            ProgressContent::Attention(a) => format!("attention {}", a.id.0),
            ProgressContent::Thread(t) => format!("thread {}", t.id.0),
        })
        .collect();
    assert_eq!(kinds, ["pr 2", "done 1", "attention a1"]);
    error(
        harness.get("/v2/projects/none/progress").await,
        ApiErrorKind::NotFound,
    )
    .await;
}

fn bind_to_project(session: &str, k: &str) -> BindingRequest {
    BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Project(ProjectId("p".into())),
            session: SessionId(session.into()),
        },
        idempotency_key: key(k),
    }
}

#[tokio::test]
async fn project_activity_groups_entries_under_tracks_and_items() {
    let h = harness();
    // #1 の列の移動と PR。#1 は自動の Track「W」に入っている。
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    let mut track = card_of(&h.state().await, 1).track;
    track.column = Column::Preview;
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    work.pr = Some(pr(PrState::Open));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    // 企画に紐づけていないセッションの判断待ちは入れない。
    h.observe_external(vec![
        session("ext", SessionState::Idle),
        session("stray", SessionState::Idle),
    ]);
    h.emit(vec![DeckEvent::AttentionOpened(permission("y", "stray"))]);
    read::<WorkBinding>(h.post("/v2/bindings", &bind_to_project("ext", "b")).await).await;
    h.emit(vec![DeckEvent::AttentionOpened(permission("x", "ext"))]);

    let path = "/v2/projects/p/activity";
    let activity: ProjectActivity = read(h.get(path).await).await;
    assert_eq!(activity.project, ProjectId("p".into()));
    assert_eq!(activity.name, "P");
    assert!(!activity.has_more);
    assert_eq!(activity.next_before, None);
    let shape: Vec<_> = activity
        .branches
        .iter()
        .map(|branch| {
            let items: Vec<_> = branch
                .items
                .iter()
                .map(|item| {
                    let kinds: Vec<_> = item.entries.iter().map(|e| e.kind).collect();
                    (item.kind, item.label.as_str(), kinds)
                })
                .collect();
            (branch.kind, branch.label.as_str(), items)
        })
        .collect();
    assert_eq!(
        shape,
        [
            (
                ActivityBranchKind::Project,
                "企画に直接",
                vec![(
                    ActivityItemKind::Session,
                    "ext",
                    vec![TimelineKind::AttentionOpened]
                )]
            ),
            (
                ActivityBranchKind::Track,
                "W",
                vec![
                    (
                        ActivityItemKind::Pr,
                        "PR #7（#1）",
                        vec![TimelineKind::PrOpened]
                    ),
                    (
                        ActivityItemKind::Issue,
                        "#1 W",
                        vec![TimelineKind::ColumnChanged]
                    ),
                ]
            ),
        ]
    );
    let track = card_of(&h.state().await, 1).track.id;
    assert_eq!(activity.branches[1].track, Some(track));
    assert_eq!(activity.branches[1].items[0].work, Some(work_ref(1)));
    assert_eq!(
        activity.branches[0].items[0].session,
        Some(SessionId("ext".into()))
    );

    // 件数で切ったときは、続きの `before` を返す。
    let first: ProjectActivity = read(h.get(&format!("{path}?limit=2")).await).await;
    assert!(first.has_more);
    let pr_opened = &first.branches[1].items[0].entries[0];
    assert_eq!(first.next_before, Some(pr_opened.rev));
    let rest: ProjectActivity = read(
        h.get(&format!("{path}?limit=2&before={}", pr_opened.rev))
            .await,
    )
    .await;
    assert!(!rest.has_more);
    assert_eq!(rest.next_before, None);
    assert_eq!(rest.branches.len(), 1);
    assert_eq!(
        rest.branches[0].items[0].entries[0].kind,
        TimelineKind::ColumnChanged
    );

    error(
        h.get(&format!("{path}?limit=0")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.get("/v2/projects/none/activity").await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn project_history_mixes_timeline_and_posts_and_pages_to_the_oldest() {
    let h = harness();
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    // 初めて取得した作業は基準になるだけで、履歴に出ない。
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.advance(10);
    let mut track = card_of(&h.state().await, 1).track;
    track.column = Column::InProgress;
    h.emit(vec![DeckEvent::TrackUpdated(track.clone())]);
    h.advance(10);
    let text = CreateTextThreadRequest {
        idempotency_key: key("t1"),
        title: "文字の報告".into(),
        body: "\n一行目\n二行目".into(),
        author: Some("dev".into()),
        anchor: None,
    };
    let text: NewThread = read(h.post("/v2/projects/p/threads", &text).await).await;
    h.advance(10);
    track.column = Column::Preview;
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    work.pr = Some(pr(PrState::Open));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    h.advance(10);
    let image: NewThread = read(
        h.raw(upload(
            "idempotency_key=i1&title=%E7%94%BB%E5%83%8F",
            "image/png",
            PNG,
        ))
        .await,
    )
    .await;
    h.advance(10);
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);

    let describe = |history: &ProjectHistory| -> Vec<String> {
        history
            .items
            .iter()
            .map(|item| match &item.content {
                HistoryContent::Post(post) => format!("post {}", post.thread.0),
                HistoryContent::Line(line) => format!("{:?} {}", line.kind, line.text),
            })
            .collect()
    };

    let path = "/v2/projects/p/history";
    let all: ProjectHistory = read(h.get(path).await).await;
    assert!(!all.has_more);
    assert_eq!(all.next_before, None);
    assert_eq!(
        describe(&all),
        [
            "PrMerged 「W」の PR #7 が merge された".to_string(),
            format!("post {}", image.thread.0),
            "PrOpened 「W」の PR #7 が作られた".to_string(),
            "Column 「W」が Preview に移った".to_string(),
            "Post 「文字の報告」一行目".to_string(),
            "Column 「W」が WIP に移った".to_string(),
        ]
    );
    let line = |i: usize| match &all.items[i].content {
        HistoryContent::Line(line) => line.clone(),
        other => panic!("1行でない: {other:?}"),
    };
    assert_eq!(line(0).url.as_deref(), Some("https://example.invalid/7"));
    assert_eq!(line(0).work, Some(work_ref(1)));
    assert_eq!(line(4).thread, Some(text.thread.clone()));
    assert_eq!(line(4).url, None);
    // 投稿の行は書いた人の名乗りを持つ（#373）。投稿でない行は持たない。
    assert_eq!(line(4).author.as_deref(), Some("dev"));
    assert_eq!(line(0).author, None);
    assert!(
        line(5)
            .url
            .as_deref()
            .is_some_and(|url| url.starts_with("https://github.com/") && url.ends_with("/issues/1")),
        "{:?}",
        line(5).url
    );
    let mut threads: Vec<_> = all.threads.iter().map(|t| t.id.clone()).collect();
    threads.sort();
    let mut expected = vec![text.thread.clone(), image.thread.clone()];
    expected.sort();
    assert_eq!(threads, expected);

    // 2件ずつ読み進めると、同じ並びを最後まで取れる。
    let mut paged = Vec::new();
    let mut before: Option<HistoryCursor> = None;
    for _ in 0..10 {
        let url = match &before {
            Some(cursor) => format!("{path}?limit=2&before={}", cursor.0.replace('~', "%7E")),
            None => format!("{path}?limit=2"),
        };
        let page: ProjectHistory = read(h.get(&url).await).await;
        assert!(page.items.len() <= 2);
        paged.extend(describe(&page));
        if !page.has_more {
            break;
        }
        before = page.next_before;
        assert!(before.is_some());
    }
    assert_eq!(paged, describe(&all));

    error(
        h.get(&format!("{path}?before=nonsense")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.get(&format!("{path}?limit=0")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.get("/v2/projects/none/history").await,
        ApiErrorKind::NotFound,
    )
    .await;
}
