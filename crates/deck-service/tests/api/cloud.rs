use crate::common::*;

/// クラウドの MCP の1件の要求。`token` が `None` なら `Authorization` を付けない。
async fn cloud_request(
    app: &Router,
    token: Option<&str>,
    method: &str,
    params: serde_json::Value,
) -> Response {
    let body = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut request = Request::post(CLOUD_MCP_PATH)
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    app.clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

pub(crate) async fn cloud_tool(
    app: &Router,
    token: &str,
    name: &str,
    arguments: serde_json::Value,
) -> (bool, serde_json::Value) {
    let params = serde_json::json!({ "name": name, "arguments": arguments });
    let reply: serde_json::Value =
        read(cloud_request(app, Some(token), "tools/call", params).await).await;
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap();
    (
        result["isError"].as_bool().unwrap(),
        serde_json::from_str(text).unwrap_or_else(|_| serde_json::json!(text)),
    )
}

fn enable_cloud(h: &Harness) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    dir
}

#[tokio::test]
async fn cloud_mcp_is_off_without_the_setting() {
    let h = harness();
    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    assert_eq!(status["enabled"], false);
    error(
        h.post("/v2/cloud/token", &serde_json::json!({})).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let app = cloud_router(h.service.clone());
    let reply = cloud_request(&app, Some("x"), "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn cloud_mcp_serves_only_its_path_and_needs_the_token() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());

    // トンネルの先からは、画面の API と dot・Duet の MCP に届かない。
    for path in ["/v2/state", "/v2/cloud", "/mcp/global", DUET_MCP_PATH, "/"] {
        let request = Request::post(path)
            .header(header::HOST, "deck-server.example.ts.net")
            .body(Body::from("{}"))
            .unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::NOT_FOUND, "{path}");
    }

    // トークンを作る前は、何を送っても 401。
    let reply = cloud_request(&app, Some("pdc_x"), "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);

    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap().to_string();
    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    assert_eq!(status["enabled"], true);
    assert_eq!(status["token"]["set"], true);
    assert!(!status.to_string().contains(&token), "値は二度と出さない");

    for wrong in [None, Some("pdc_wrong")] {
        let reply = cloud_request(&app, wrong, "tools/list", serde_json::json!({})).await;
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    }
    // ブラウザのページからの要求は断る。
    let request = Request::post(CLOUD_MCP_PATH)
        .header(header::ORIGIN, "https://evil.example")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let listed: serde_json::Value =
        read(cloud_request(&app, Some(&token), "tools/list", serde_json::json!({})).await).await;
    let names: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "deck_state",
            "host_status",
            "deck_work",
            "list_docs",
            "read_doc",
            "doc_write",
            "report_progress",
            "ask_user",
            "get_answers",
        ]
    );

    // 作り直すと、前のトークンは使えない。取り消すと、どれも使えない。
    let again: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let newer = again["token"].as_str().unwrap().to_string();
    let reply = cloud_request(&app, Some(&token), "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    let reply = cloud_request(&app, Some(&newer), "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let request = Request::delete("/v2/cloud/token")
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(request).await.status(), StatusCode::OK);
    let reply = cloud_request(&app, Some(&newer), "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn cloud_agents_see_and_write_only_cloud_tracks() {
    let h = harness();
    let dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap().to_string();

    let issue = TrackItem::Issue(GitHubItem::new(work_ref(1).repo, IssueNumber(1)));
    let plan = TrackItem::Doc(DocItem {
        path: "notes/plan.md".into(),
    });
    // 取り込んだ Issue 1 は、もう Track に入っている。その Track に書類をつなぐ。
    let track = h
        .state()
        .await
        .tracks
        .into_iter()
        .map(|card| card.track)
        .find(|t| t.links.iter().any(|l| l.item == issue))
        .unwrap();
    let track: Track = read(
        h.post(
            &format!("/v2/tracks/{}/links", track.id.0),
            &link_request(plan, "c1"),
        )
        .await,
    )
    .await;
    let other: Track = read(h.post("/v2/tracks", &new_track("地", vec![], "c2")).await).await;
    let id = track.id.0.clone();

    // 印のない Track は見えず、使えない。
    let (failed, state) = cloud_tool(&app, &token, "deck_state", serde_json::json!({})).await;
    assert!(!failed);
    assert_eq!(state["tracks"], serde_json::json!([]));
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "report_progress",
        serde_json::json!({ "track": id, "text": "x" }),
    )
    .await;
    assert!(failed);

    let marked = h
        .put(&format!("/v2/cloud/tracks/{id}"), &serde_json::json!({}))
        .await;
    assert_eq!(marked.status(), StatusCode::OK);
    let (_, state) = cloud_tool(&app, &token, "deck_state", serde_json::json!({})).await;
    let tracks = state["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0]["id"], id.as_str());
    assert_eq!(tracks[0]["items"][0]["number"], 1);
    assert_eq!(tracks[0]["docs"], serde_json::json!(["notes/plan.md"]));
    assert!(!state.to_string().contains(&other.id.0));

    // サービスの PC の様子は読めるが、ほかのセッションの名前やコマンドは出さない（鍵は渡さず、見せる）。
    let (failed, host) = cloud_tool(&app, &token, "host_status", serde_json::json!({})).await;
    assert!(!failed, "{host}");
    assert!(host["cpu"]["cores"].is_u64(), "{host}");
    assert!(host["ci"]["runners"].is_u64());
    assert_eq!(host["merge_queue"], serde_json::json!([]));
    assert!(host.get("jobs").is_none());

    // Issue は1つなので、repo と issue を省ける。
    let (failed, work) = cloud_tool(
        &app,
        &token,
        "deck_work",
        serde_json::json!({ "track": id }),
    )
    .await;
    assert!(!failed, "{work}");
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "deck_work",
        serde_json::json!({ "track": id, "repo": "o/r", "issue": 2 }),
    )
    .await;
    assert!(failed, "つないでいない Issue は読めない");

    // ほかの書くツールは呼べない。
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "move_track",
        serde_json::json!({ "track": id, "column": "done" }),
    )
    .await;
    assert!(failed);

    // 進み具合の報告は、Track のスレッドに積む。
    let (failed, first) = cloud_tool(
        &app,
        &token,
        "report_progress",
        serde_json::json!({ "track": id, "text": "始めました" }),
    )
    .await;
    assert!(!failed, "{first}");
    let (_, second) = cloud_tool(
        &app,
        &token,
        "report_progress",
        serde_json::json!({ "track": id, "text": "PR を作りました" }),
    )
    .await;
    assert_eq!(first["thread"], second["thread"]);
    let thread: ThreadPage = read(
        h.get(&format!(
            "/v2/threads/{}",
            first["thread"].as_str().unwrap()
        ))
        .await,
    )
    .await;
    assert_eq!(thread.posts.len(), 2);
    assert_eq!(thread.anchor.channel, ChannelRef::Track(track.id.clone()));
    assert_eq!(thread.posts[1].body, "PR を作りました");

    // 推す選択肢のない選択肢の問いは、人に出す前に差し戻す（#226）。
    let (failed, refused) = cloud_tool(
        &app,
        &token,
        "ask_user",
        serde_json::json!({ "track": id, "question": "どちらにしますか", "options": ["A", "B"] }),
    )
    .await;
    assert!(failed, "{refused}");
    assert!(refused.to_string().contains("recommended"), "{refused}");
    assert!(h.state().await.attention.is_empty());
    // 質問は判断待ちに出し、答えは get_answers で読む。
    let (failed, asked) = cloud_tool(
        &app,
        &token,
        "ask_user",
        serde_json::json!({ "track": id, "question": "どちらにしますか", "options": ["A", "B"], "recommended": 0 }),
    )
    .await;
    assert!(!failed, "{asked}");
    let attention = AttentionId(asked["attention"].as_str().unwrap().into());
    // 開いている間に同じ問いを繰り返しても、判断待ちは増やさない。
    let (_, again) = cloud_tool(
        &app,
        &token,
        "ask_user",
        serde_json::json!({ "track": id, "question": "どちらにしますか", "options": ["A", "B"], "recommended": 0 }),
    )
    .await;
    assert_eq!(again["attention"], asked["attention"]);
    let open = h.state().await.attention;
    assert_eq!(
        open.iter()
            .filter(|a| a.ask.ends_with("どちらにしますか"))
            .count(),
        1
    );
    let item = open.iter().find(|a| a.id == attention).unwrap();
    assert_eq!(item.work, Some(work_ref(1)));
    // 前提を付けなかったので、材料不足の印が付き、応答にも添える（#226）。
    assert_eq!(
        item.display.as_ref().unwrap().missing,
        vec![PacketGap::Premise]
    );
    assert!(
        asked["note"].as_str().unwrap().contains("premise"),
        "{asked}"
    );
    // 問いの後ろが同じでも、別の問いは重ねない（「］」を含む問いで、頭を切り違えない）。
    let ask = async |question: &str| {
        let (failed, asked) = cloud_tool(
            &app,
            &token,
            "ask_user",
            serde_json::json!({ "track": id, "question": question, "options": ["A", "B"], "recommended": 0 }),
        )
        .await;
        assert!(!failed, "{asked}");
        asked["attention"].clone()
    };
    let longer = ask("前提］いつにしますか").await;
    let shorter = ask("いつにしますか").await;
    assert_ne!(longer, shorter);
    // Track の名前が変わっても、開いている同じ問いは同じ判断待ちにする。
    let renamed = serde_json::json!({ "title": "名前を変えた", "idempotency_key": "rename" });
    let reply = h
        .post(&format!("/v2/tracks/{}", track.id.0), &renamed)
        .await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(ask("いつにしますか").await, shorter);
    assert_eq!(ask("前提］いつにしますか").await, longer);
    let (_, answers) = cloud_tool(
        &app,
        &token,
        "get_answers",
        serde_json::json!({ "track": id }),
    )
    .await;
    assert_eq!(answers["answers"][0]["status"], "open");
    let reply = answer(
        &h,
        &attention,
        AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: Some("日付は金曜にして".into()),
            reason: None,
        }),
        "ans",
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    let (_, answers) = cloud_tool(
        &app,
        &token,
        "get_answers",
        serde_json::json!({ "track": id }),
    )
    .await;
    assert_eq!(
        answers["answers"][0]["answer"]["chosen"],
        serde_json::json!(["B"])
    );
    // 修正して選んだときは、直してほしいことも渡す。
    assert_eq!(answers["answers"][0]["answer"]["edits"], "日付は金曜にして");

    // 書類：つないだ書類を作り、版を確かめて書き換える。
    let write = |path: &str, text: &str, version: Option<&str>| {
        let mut arguments = serde_json::json!({ "track": id, "path": path, "text": text });
        if let Some(version) = version {
            arguments["version"] = version.into();
        }
        arguments
    };
    let (failed, created) = cloud_tool(
        &app,
        &token,
        "doc_write",
        write("notes/plan.md", "一", None),
    )
    .await;
    assert!(!failed, "{created}");
    assert_eq!(created["created"], true);
    let (_, read_back) = cloud_tool(
        &app,
        &token,
        "read_doc",
        serde_json::json!({ "track": id, "path": "notes/plan.md" }),
    )
    .await;
    assert_eq!(read_back["text"], "一");
    let version = read_back["version"].as_str().unwrap().to_string();
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "doc_write",
        write("notes/plan.md", "二", None),
    )
    .await;
    assert!(failed, "版なしでは上書きしない");
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "doc_write",
        write("notes/plan.md", "二", Some("0000")),
    )
    .await;
    assert!(failed, "違う版では上書きしない");
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "doc_write",
        write("notes/plan.md", "二", Some(&version)),
    )
    .await;
    assert!(!failed);
    let docs = dir.path().join("docs");
    assert_eq!(
        std::fs::read_to_string(docs.join("p/notes/plan.md")).unwrap(),
        "二"
    );
    let history: Vec<_> = std::fs::read_dir(docs.join(".history/p/notes"))
        .unwrap()
        .collect();
    assert_eq!(history.len(), 1, "前の中身を残す");

    // 途中のフォルダを外への symlink へ差し替えると、読みも書きも断り、外のファイルに触れない。
    #[cfg(unix)]
    {
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("plan.md"), "そと").unwrap();
        std::fs::rename(docs.join("p/notes"), docs.join("p/notes-old")).unwrap();
        std::os::unix::fs::symlink(&outside, docs.join("p/notes")).unwrap();
        let (failed, refused) = cloud_tool(
            &app,
            &token,
            "read_doc",
            serde_json::json!({ "track": id, "path": "notes/plan.md" }),
        )
        .await;
        assert!(failed, "{refused}");
        assert!(refused.to_string().contains("symlink"), "{refused}");
        let (failed, refused) = cloud_tool(
            &app,
            &token,
            "doc_write",
            write("notes/plan.md", "三", None),
        )
        .await;
        assert!(failed, "{refused}");
        assert_eq!(
            std::fs::read_to_string(outside.join("plan.md")).unwrap(),
            "そと"
        );
        std::fs::remove_file(docs.join("p/notes")).unwrap();
        std::fs::rename(docs.join("p/notes-old"), docs.join("p/notes")).unwrap();
    }

    // 新しく作った書類は Track につなぐ。つないでいない書類は読めない。
    let (failed, made) =
        cloud_tool(&app, &token, "doc_write", write("memo.md", "メモ", None)).await;
    assert!(!failed, "{made}");
    assert_eq!(made["linked_to_track"], true);
    std::fs::write(docs.join("p/secret.md"), "ひみつ").unwrap();
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "read_doc",
        serde_json::json!({ "track": id, "path": "secret.md" }),
    )
    .await;
    assert!(failed);
    let (failed, _) = cloud_tool(&app, &token, "doc_write", write("secret.md", "x", None)).await;
    assert!(failed);
    for outside in ["../q/x.md", "/etc/passwd", "a/../../x.md"] {
        let (failed, _) = cloud_tool(&app, &token, "doc_write", write(outside, "x", None)).await;
        assert!(failed, "{outside}");
    }
    let (_, listed) = cloud_tool(
        &app,
        &token,
        "list_docs",
        serde_json::json!({ "track": id }),
    )
    .await;
    assert_eq!(listed["project_docs"], serde_json::Value::Null);
    let linked: Vec<_> = listed["track_docs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["path"].as_str().unwrap())
        .collect();
    assert_eq!(linked, ["notes/plan.md", "memo.md"]);

    // 企画の書類の全部を許すと、つないでいない書類も読める。
    let wide =
        serde_json::json!({ "reads": { "work": true, "track_docs": true, "project_docs": true } });
    read::<serde_json::Value>(h.put(&format!("/v2/cloud/tracks/{id}"), &wide).await).await;
    let (failed, secret) = cloud_tool(
        &app,
        &token,
        "read_doc",
        serde_json::json!({ "track": id, "path": "secret.md" }),
    )
    .await;
    assert!(!failed);
    assert_eq!(secret["text"], "ひみつ");

    // 設定の `exclude_names` のフォルダ（`company` と `-company` で終わる名前）は、企画の書類の全部を
    // 許しても、画面の Vault と同じく読み書きできず、一覧にも出ない。
    std::fs::create_dir_all(docs.join("p/acme-company")).unwrap();
    std::fs::write(docs.join("p/acme-company/deal.md"), "業務").unwrap();
    for path in ["acme-company/deal.md", "company/new.md"] {
        let (failed, refused) = cloud_tool(
            &app,
            &token,
            "read_doc",
            serde_json::json!({ "track": id, "path": path }),
        )
        .await;
        assert!(failed, "{path}: {refused}");
        let (failed, refused) = cloud_tool(&app, &token, "doc_write", write(path, "x", None)).await;
        assert!(failed, "{path}: {refused}");
    }
    assert!(!docs.join("p/company").exists());
    assert_eq!(
        std::fs::read_to_string(docs.join("p/acme-company/deal.md")).unwrap(),
        "業務"
    );
    let (_, listed) = cloud_tool(
        &app,
        &token,
        "list_docs",
        serde_json::json!({ "track": id }),
    )
    .await;
    let all: Vec<&str> = listed["project_docs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| path.as_str().unwrap())
        .collect();
    assert!(all.contains(&"secret.md"), "{all:?}");
    assert!(!all.iter().any(|path| path.contains("company")), "{all:?}");

    // Done にすると、すぐに見えなくなる。
    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("done")
    };
    read::<Track>(h.post(&format!("/v2/tracks/{id}"), &done).await).await;
    let (_, state) = cloud_tool(&app, &token, "deck_state", serde_json::json!({})).await;
    assert_eq!(state["tracks"], serde_json::json!([]));
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "read_doc",
        serde_json::json!({ "track": id, "path": "secret.md" }),
    )
    .await;
    assert!(failed);
}

#[tokio::test]
async fn cloud_marks_are_removed_and_refused_for_done_tracks() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap().to_string();
    let track: Track = read(h.post("/v2/tracks", &new_track("雲", vec![], "c1")).await).await;
    let id = track.id.0.clone();
    read::<serde_json::Value>(
        h.put(&format!("/v2/cloud/tracks/{id}"), &serde_json::json!({}))
            .await,
    )
    .await;
    let request = Request::delete(format!("/v2/cloud/tracks/{id}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(request).await.status(), StatusCode::OK);
    let (failed, _) = cloud_tool(
        &app,
        &token,
        "report_progress",
        serde_json::json!({ "track": id, "text": "x" }),
    )
    .await;
    assert!(failed, "印を外すと使えない");

    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("done")
    };
    read::<Track>(h.post(&format!("/v2/tracks/{id}"), &done).await).await;
    error(
        h.put(&format!("/v2/cloud/tracks/{id}"), &serde_json::json!({}))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.put("/v2/cloud/tracks/none", &serde_json::json!({})).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn cloud_agents_never_see_linked_docs_in_excluded_folders() {
    let h = harness();
    let dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap().to_string();
    let docs = dir.path().join("docs");
    std::fs::create_dir_all(docs.join("p/acme-company")).unwrap();
    std::fs::write(docs.join("p/acme-company/deal.md"), "業務").unwrap();
    std::fs::create_dir_all(docs.join("p/notes")).unwrap();
    std::fs::write(docs.join("p/notes/ok.md"), "ふつう").unwrap();

    // つなぐ側はパスの形しか確かめないので、除くフォルダの書類も Track にはつなげる。
    let doc = |path: &str| TrackItem::Doc(DocItem { path: path.into() });
    let track: Track = read(
        h.post(
            "/v2/tracks",
            &new_track(
                "雲",
                vec![doc("acme-company/deal.md"), doc("notes/ok.md")],
                "c1",
            ),
        )
        .await,
    )
    .await;
    let id = track.id.0.clone();
    read::<serde_json::Value>(
        h.put(&format!("/v2/cloud/tracks/{id}"), &serde_json::json!({}))
            .await,
    )
    .await;

    // deck_state にも list_docs にも、除くフォルダの書類のパスは出さない。
    let (failed, state) = cloud_tool(&app, &token, "deck_state", serde_json::json!({})).await;
    assert!(!failed, "{state}");
    assert_eq!(
        state["tracks"][0]["docs"],
        serde_json::json!(["notes/ok.md"])
    );
    assert!(!state.to_string().contains("company"), "{state}");
    let (failed, listed) = cloud_tool(
        &app,
        &token,
        "list_docs",
        serde_json::json!({ "track": id }),
    )
    .await;
    assert!(!failed, "{listed}");
    let linked: Vec<&str> = listed["track_docs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["path"].as_str().unwrap())
        .collect();
    assert_eq!(linked, ["notes/ok.md"]);

    // つないであっても、読めず書けない。
    let (failed, refused) = cloud_tool(
        &app,
        &token,
        "read_doc",
        serde_json::json!({ "track": id, "path": "acme-company/deal.md" }),
    )
    .await;
    assert!(failed, "{refused}");
    assert!(!refused.to_string().contains("業務"), "{refused}");
    let (failed, refused) = cloud_tool(
        &app,
        &token,
        "doc_write",
        serde_json::json!({ "track": id, "path": "acme-company/deal.md", "text": "x" }),
    )
    .await;
    assert!(failed, "{refused}");
    assert_eq!(
        std::fs::read_to_string(docs.join("p/acme-company/deal.md")).unwrap(),
        "業務"
    );
    let (failed, ok) = cloud_tool(
        &app,
        &token,
        "read_doc",
        serde_json::json!({ "track": id, "path": "notes/ok.md" }),
    )
    .await;
    assert!(!failed, "{ok}");
    assert_eq!(ok["text"], "ふつう");

    // 除くフォルダの中にあるものとないもので、断る理由を変えない（中の作りを明かさない）。途中が
    // ファイルのものと、フォルダそのものを、ないものと比べる。
    std::fs::create_dir_all(docs.join("p/company/sub")).unwrap();
    std::fs::write(docs.join("p/company/a.md"), "x").unwrap();
    let wide =
        serde_json::json!({ "reads": { "work": true, "track_docs": true, "project_docs": true } });
    read::<serde_json::Value>(h.put(&format!("/v2/cloud/tracks/{id}"), &wide).await).await;
    for (there, missing) in [
        ("company/a.md/x.md", "company/b.md/x.md"),
        ("company/sub", "company/gone"),
    ] {
        for tool in ["read_doc", "doc_write"] {
            let refusal = async |path: &str| {
                let arguments = serde_json::json!({ "track": id, "path": path, "text": "x" });
                let (failed, refused) = cloud_tool(&app, &token, tool, arguments).await;
                assert!(failed, "{tool} {path}: {refused}");
                let text = refused.to_string().replace(path, "<path>");
                assert!(text.contains("除くフォルダ"), "{tool} {path}: {text}");
                text
            };
            assert_eq!(refusal(there).await, refusal(missing).await, "{tool}");
        }
    }
    assert!(!docs.join("p/company/gone").exists());
    assert!(!docs.join("p/company/b.md").exists());
}

// ---- 掲示板 ----

/// 掲示板の偽の `gh`。作った Issue と、確認済みの一覧を持つ。
#[derive(Clone, Default)]
struct BoardGh(Arc<Mutex<BoardGhState>>);

#[derive(Default)]
struct BoardGhState {
    calls: Vec<Vec<String>>,
    created: Vec<(String, Vec<String>)>,
    /// 確認済みの Issue の番号。
    confirmed: Vec<u32>,
    /// PR の番号。
    prs: Vec<u32>,
    /// ラベルで絞らない一覧に出す Issue の数。0 なら作った数。
    listed: u32,
    /// Issue のコメントの数。0 なら1つ。
    comments: usize,
}

fn arg_value<'a>(args: &'a [&str], key: &str) -> Option<&'a str> {
    args.iter().find_map(|a| a.strip_prefix(key))
}

/// GitHub の一覧の API のように、`per_page` と `page` で切った1ページを返す。`--paginate` は使わせない。
fn page_of(args: &[&str], list: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    assert!(!args.contains(&"--paginate"), "{args:?}");
    let per_page: usize = arg_value(args, "per_page=").unwrap().parse().unwrap();
    let page: usize = arg_value(args, "page=").unwrap().parse().unwrap();
    list.into_iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .collect()
}

impl CommandRunner for BoardGh {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        assert_eq!(program, "gh");
        let mut state = self.0.lock().unwrap();
        state
            .calls
            .push(args.iter().map(|a| a.to_string()).collect());
        let path = args
            .iter()
            .find(|a| a.starts_with("repos/"))
            .expect("repos/ のパス")
            .to_string();
        assert!(path.starts_with("repos/o/board/issues"), "{path}");
        let method = args
            .windows(2)
            .find(|w| w[0] == "-X")
            .map_or("GET", |w| w[1]);
        let rest = path.trim_start_matches("repos/o/board/issues");
        let ok = |value: serde_json::Value| {
            Ok(CommandOutput {
                code: Some(0),
                stdout: value.to_string(),
                stderr: String::new(),
            })
        };
        let issue = |n: u32| {
            serde_json::json!({ "number": n, "title": format!("t{n}"), "state": "open",
                "labels": [], "html_url": format!("https://github.com/o/board/issues/{n}"),
                "user": { "login": "u" }, "comments": 0, "body": "b" })
        };
        match (method, rest) {
            ("POST", "") => {
                let title = arg_value(args, "title=").unwrap().to_string();
                let labels: Vec<String> = args
                    .iter()
                    .filter_map(|a| a.strip_prefix("labels[]="))
                    .map(str::to_string)
                    .collect();
                state.created.push((title, labels));
                let n = state.created.len() as u32;
                ok(issue(n))
            }
            ("GET", "") => {
                let wanted = arg_value(args, "labels=");
                let listed = match state.listed {
                    0 => state.created.len() as u32,
                    n => n,
                };
                let list: Vec<_> = match wanted {
                    Some("確認済み") => state.confirmed.iter().map(|n| issue(*n)).collect(),
                    _ => (1..=listed).map(issue).collect(),
                };
                ok(serde_json::json!(page_of(args, list)))
            }
            ("GET", rest) if rest.ends_with("/comments") => {
                let comment = |body: String| serde_json::json!({ "user": { "login": "u" }, "created_at": "2026-12-08T00:00:00Z", "body": body });
                let list = match state.comments {
                    0 => vec![comment("【見直し】".into())],
                    n => (1..=n).map(|i| comment(format!("c{i}"))).collect(),
                };
                ok(serde_json::json!(page_of(args, list)))
            }
            ("POST", rest) if rest.ends_with("/comments") => {
                ok(serde_json::json!({ "html_url": "https://github.com/o/board/issues/1#c" }))
            }
            (_, rest) => {
                let n: u32 = rest.trim_start_matches('/').parse().unwrap();
                let mut value = issue(n);
                if state.prs.contains(&n) {
                    value["pull_request"] = serde_json::json!({ "url": "x" });
                }
                ok(value)
            }
        }
    }
}

/// 起こした見直しの指示を覚える。
#[derive(Clone, Default)]
struct Wakes(Arc<Mutex<Vec<String>>>);

impl deck_service::BoardLauncher for Wakes {
    fn launch(&self, prompt: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(prompt.to_string());
        Ok(())
    }
}

struct Board {
    _dir: tempfile::TempDir,
    app: Router,
    gh: BoardGh,
    wakes: Wakes,
    board: String,
    track: String,
}

async fn board(h: &Harness, writes_per_hour: u32, max_per_day: u32) -> Board {
    let dir = tempfile::tempdir().unwrap();
    let config: deck_service::CloudBoardConfig = serde_json::from_value(serde_json::json!({
        "repo": "o/board",
        "labels": ["example", "候補"],
        "writes_per_hour": writes_per_hour,
        "project": "p",
        "review": { "command": ["/bin/true"], "delay_minutes": 10, "max_per_day": max_per_day },
    }))
    .unwrap();
    let gh = BoardGh::default();
    let wakes = Wakes::default();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs"))
        .unwrap()
        .with_board(
            config.check().unwrap(),
            Box::new(gh.clone()),
            Box::new(wakes.clone()),
        );
    h.service.enable_cloud(access).unwrap();
    let made: serde_json::Value = read(
        h.post("/v2/cloud/board/token", &serde_json::json!({}))
            .await,
    )
    .await;
    let board = made["token"].as_str().unwrap().to_string();
    assert!(board.starts_with("pdb_"));
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let track = made["token"].as_str().unwrap().to_string();
    Board {
        _dir: dir,
        app: cloud_router(h.service.clone()),
        gh,
        wakes,
        board,
        track,
    }
}

async fn tool_names(app: &Router, token: &str) -> Vec<String> {
    let listed: serde_json::Value =
        read(cloud_request(app, Some(token), "tools/list", serde_json::json!({})).await).await;
    listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn board_needs_the_setting() {
    let h = harness();
    let _dir = enable_cloud(&h);
    error(
        h.post("/v2/cloud/board/token", &serde_json::json!({}))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    assert_eq!(status["board"]["enabled"], false);
}

#[tokio::test]
async fn board_and_track_tokens_do_not_cross() {
    let h = harness();
    let b = board(&h, 30, 10).await;

    let board_tools = tool_names(&b.app, &b.board).await;
    assert_eq!(
        board_tools,
        [
            "board_list_issues",
            "board_read_issue",
            "board_issues_create",
            "board_issue_create",
            "board_issue_update",
            "board_issue_comment",
            "board_idea_review",
        ]
    );
    let track_tools = tool_names(&b.app, &b.track).await;
    assert!(track_tools.iter().all(|name| !name.starts_with("board_")));
    // 精査の確度は 0〜100 の整数で、省ける（#203）。
    let reply = cloud_request(&b.app, Some(&b.board), "tools/list", serde_json::json!({})).await;
    let listed: serde_json::Value = read(reply).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let review = tools
        .iter()
        .find(|t| t["name"] == "board_idea_review")
        .unwrap();
    let confidence = &review["inputSchema"]["properties"]["confidence"];
    assert_eq!(
        (
            &confidence["type"],
            &confidence["minimum"],
            &confidence["maximum"]
        ),
        (&"integer".into(), &0.into(), &100.into())
    );
    assert_eq!(
        review["inputSchema"]["required"],
        serde_json::json!(["number", "recommend", "text"])
    );

    let (failed, message) = cloud_tool(&b.app, &b.board, "deck_state", serde_json::json!({})).await;
    assert!(
        failed,
        "掲示板のトークンで Track の道具は使えない: {message}"
    );
    let (failed, _) =
        cloud_tool(&b.app, &b.track, "board_list_issues", serde_json::json!({})).await;
    assert!(failed, "Track のトークンで掲示板の道具は使えない");
    assert!(b.gh.0.lock().unwrap().calls.is_empty());

    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    assert_eq!(status["board"]["enabled"], true);
    assert_eq!(status["board"]["repo"], "o/board");
    assert_eq!(status["board"]["token"]["set"], true);
    assert!(!status.to_string().contains(&b.board));

    // 取り消すと掲示板のトークンは通らず、Track のトークンは残る。
    let request = Request::delete("/v2/cloud/board/token")
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(request).await.status(), StatusCode::OK);
    let reply = cloud_request(&b.app, Some(&b.board), "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    let reply = cloud_request(&b.app, Some(&b.track), "tools/list", serde_json::json!({})).await;
    assert_eq!(reply.status(), StatusCode::OK);
}

#[tokio::test]
async fn board_calls_are_counted_apart_from_track() {
    let h = harness();
    let b = board(&h, 30, 10).await;
    let (failed, listed) =
        cloud_tool(&b.app, &b.board, "board_list_issues", serde_json::json!({})).await;
    assert!(!failed, "{listed}");

    // 掲示板のトークンの呼び出しは cloud_board で数え、Track の cloud には入らない。
    let report: serde_json::Value = read(h.get(MCP_USAGE_PATH).await).await;
    let server = |name: &str| {
        report["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["server"] == name)
            .unwrap()
            .clone()
    };
    let board = server("cloud_board");
    assert_eq!(board["calls"], 1);
    let list = board["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "board_list_issues")
        .unwrap()
        .clone();
    assert_eq!(list["calls"], 1);
    assert_eq!(list["errors"], 0);
    assert!(list["definition_tokens"].as_u64().unwrap() > 0);
    let cloud = server("cloud");
    assert_eq!(cloud["calls"], 0);
    assert!(
        cloud["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["name"] != "board_list_issues"),
        "{cloud}"
    );
}

#[tokio::test]
async fn board_writes_stay_in_the_repo_and_limits() {
    let h = harness();
    let b = board(&h, 4, 10).await;

    let (failed, made) = cloud_tool(
        &b.app,
        &b.board,
        "board_issues_create",
        serde_json::json!({ "issues": [
            { "title": "a", "body": "x", "labels": ["example", "候補"] },
            { "title": "b", "body": "y" },
        ] }),
    )
    .await;
    assert!(!failed, "{made}");
    assert_eq!(made["created"].as_array().unwrap().len(), 2);
    assert_eq!(
        b.gh.0.lock().unwrap().created,
        [
            (
                "a".to_string(),
                vec!["example".to_string(), "候補".to_string()]
            ),
            ("b".to_string(), vec![]),
        ]
    );

    // 許可リストにないラベル、見直しと利用者のラベルは、GitHub に行く前に断る。
    for label in ["確認済み", "採用", "bug"] {
        let calls = b.gh.0.lock().unwrap().calls.len();
        let (failed, _) = cloud_tool(
            &b.app,
            &b.board,
            "board_issue_create",
            serde_json::json!({ "title": "c", "body": "z", "labels": [label] }),
        )
        .await;
        assert!(failed, "{label}");
        assert_eq!(b.gh.0.lock().unwrap().calls.len(), calls);
    }
    // 本文は 64 KiB まで。
    let (failed, _) = cloud_tool(
        &b.app,
        &b.board,
        "board_issue_comment",
        serde_json::json!({ "number": 1, "body": "あ".repeat(30_000) }),
    )
    .await;
    assert!(failed);
    // PR は扱わない。
    b.gh.0.lock().unwrap().prs.push(9);
    let (failed, _) = cloud_tool(
        &b.app,
        &b.board,
        "board_issue_update",
        serde_json::json!({ "number": 9, "body": "new" }),
    )
    .await;
    assert!(failed);

    let (failed, read_back) = cloud_tool(
        &b.app,
        &b.board,
        "board_read_issue",
        serde_json::json!({ "number": 1 }),
    )
    .await;
    assert!(!failed);
    assert_eq!(read_back["comment_list"][0]["body"], "【見直し】");
    let (failed, _) = cloud_tool(
        &b.app,
        &b.board,
        "board_issue_update",
        serde_json::json!({ "number": 1, "body": "new" }),
    )
    .await;
    assert!(!failed);
    let (failed, _) = cloud_tool(
        &b.app,
        &b.board,
        "board_issue_comment",
        serde_json::json!({ "number": 2, "body": "【掲示板】直した" }),
    )
    .await;
    assert!(!failed);
    // 4回書いたので、この1時間はもう書けない。
    let (failed, message) = cloud_tool(
        &b.app,
        &b.board,
        "board_issue_comment",
        serde_json::json!({ "number": 2, "body": "もう1回" }),
    )
    .await;
    assert!(failed, "{message}");
    let (failed, list) =
        cloud_tool(&b.app, &b.board, "board_list_issues", serde_json::json!({})).await;
    assert!(!failed, "読むのは上限に入らない");
    assert_eq!(list["issues"].as_array().unwrap().len(), 2);
    h.advance(60 * 60);
    let (failed, _) = cloud_tool(
        &b.app,
        &b.board,
        "board_issue_comment",
        serde_json::json!({ "number": 2, "body": "1時間たった" }),
    )
    .await;
    assert!(!failed);
    // どの呼び出しも設定のリポジトリだけに向かう（BoardGh が確かめている）。
}

#[tokio::test]
async fn board_wakes_a_review_after_the_cloud_agent_writes() {
    let h = harness();
    let b = board(&h, 30, 1).await;
    b.gh.0.lock().unwrap().confirmed = vec![];
    cloud_tool(
        &b.app,
        &b.board,
        "board_issues_create",
        serde_json::json!({ "issues": [{ "title": "a", "body": "x" }, { "title": "b", "body": "y" }] }),
    )
    .await;
    h.service.cloud_board_tick();
    assert!(b.wakes.0.lock().unwrap().is_empty(), "書いた直後は待つ");
    h.advance(9 * 60);
    h.service.cloud_board_tick();
    assert!(b.wakes.0.lock().unwrap().is_empty());
    h.advance(60);
    h.service.cloud_board_tick();
    {
        let wakes = b.wakes.0.lock().unwrap();
        assert_eq!(wakes.len(), 1);
        assert!(wakes[0].contains("#1、#2"), "{}", wakes[0]);
        assert!(wakes[0].contains("掲示板（o/board）"));
        assert!(wakes[0].contains("「採用」は付けない"));
    }
    h.advance(60 * 60);
    h.service.cloud_board_tick();
    assert_eq!(
        b.wakes.0.lock().unwrap().len(),
        1,
        "新しい書き込みがなければ起こさない"
    );

    // 1日1回の設定なので、24時間たつまでは起こさない。
    cloud_tool(
        &b.app,
        &b.board,
        "board_issue_comment",
        serde_json::json!({ "number": 1, "body": "【掲示板】直した" }),
    )
    .await;
    h.advance(20 * 60);
    h.service.cloud_board_tick();
    assert_eq!(b.wakes.0.lock().unwrap().len(), 1);
    h.advance(24 * 60 * 60);
    h.service.cloud_board_tick();
    let wakes = b.wakes.0.lock().unwrap();
    assert_eq!(wakes.len(), 2);
    assert!(wakes[1].contains("#1"));
}

#[tokio::test]
async fn board_tells_the_user_when_confirmed_grows() {
    let h = harness();
    let b = board(&h, 30, 10).await;
    b.gh.0.lock().unwrap().confirmed = vec![1];
    h.service.cloud_board_tick();
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert!(
        !serde_json::to_string(&list).unwrap().contains("掲示板"),
        "最初は数えるだけ"
    );
    b.gh.0.lock().unwrap().confirmed = vec![1, 2];
    h.advance(5 * 60);
    h.service.cloud_board_tick();
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert!(
        !serde_json::to_string(&list).unwrap().contains("掲示板"),
        "10分ごと"
    );
    h.advance(5 * 60);
    h.service.cloud_board_tick();
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    let text = serde_json::to_string(&list).unwrap();
    assert!(text.contains("掲示板"), "{text}");
    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    assert_eq!(status["board"]["confirmed"], 2);
}

#[tokio::test]
async fn board_reads_lists_past_the_first_page() {
    let h = harness();
    let b = board(&h, 30, 10).await;
    {
        let mut gh = b.gh.0.lock().unwrap();
        gh.listed = 250;
        gh.confirmed = (1..=230).collect();
    }
    let (failed, list) =
        cloud_tool(&b.app, &b.board, "board_list_issues", serde_json::json!({})).await;
    assert!(!failed, "{list}");
    assert_eq!(list["issues"].as_array().unwrap().len(), 250);
    assert!(list.get("truncated").is_none(), "{list}");

    h.service.cloud_board_tick();
    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    assert_eq!(status["board"]["confirmed"], 230);
}

#[tokio::test]
async fn board_says_when_comments_were_cut() {
    let h = harness();
    let b = board(&h, 30, 10).await;
    b.gh.0.lock().unwrap().comments = 5_001;
    let (failed, read_back) = cloud_tool(
        &b.app,
        &b.board,
        "board_read_issue",
        serde_json::json!({ "number": 1 }),
    )
    .await;
    assert!(!failed, "{read_back}");
    assert_eq!(read_back["comment_list"].as_array().unwrap().len(), 5_000);
    assert_eq!(read_back["comment_list"][0]["body"], "c1", "古いほうから");
    assert_eq!(read_back["truncated"], true);

    b.gh.0.lock().unwrap().comments = 3;
    let (failed, read_back) = cloud_tool(
        &b.app,
        &b.board,
        "board_read_issue",
        serde_json::json!({ "number": 1 }),
    )
    .await;
    assert!(!failed, "{read_back}");
    assert!(read_back.get("truncated").is_none(), "{read_back}");
}

#[tokio::test]
async fn board_does_not_recount_confirmed_every_tick_when_it_cannot() {
    let h = harness();
    let b = board(&h, 30, 10).await;
    b.gh.0.lock().unwrap().confirmed = (1..=5_001).collect();
    let listed = |gh: &BoardGh| {
        gh.0.lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.iter().any(|a| a == "labels=確認済み"))
            .count()
    };
    h.service.cloud_board_tick();
    let first = listed(&b.gh);
    assert_eq!(first, 50, "上限のページまで読んで断る");
    let status: serde_json::Value = read(h.get("/v2/cloud").await).await;
    assert!(status["board"]["confirmed"].is_null(), "{status}");
    // 数えられなくても確かめた時刻は残すので、10分たつまでは聞き直さない。
    h.advance(60);
    h.service.cloud_board_tick();
    assert_eq!(listed(&b.gh), first);
    h.advance(10 * 60);
    h.service.cloud_board_tick();
    assert_eq!(listed(&b.gh), first * 2);
}

#[tokio::test]
async fn cloud_asks_carry_a_deadline_and_a_premise_and_replace_only_their_own() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap().to_string();
    let mut tracks = Vec::new();
    for (title, key) in [("一", "c1"), ("二", "c2")] {
        let track: Track = read(h.post("/v2/tracks", &new_track(title, vec![], key)).await).await;
        let marked = h
            .put(
                &format!("/v2/cloud/tracks/{}", track.id.0),
                &serde_json::json!({}),
            )
            .await;
        assert_eq!(marked.status(), StatusCode::OK);
        tracks.push(track.id.0);
    }
    let ask = async |arguments: serde_json::Value| {
        let (failed, asked) = cloud_tool(&app, &token, "ask_user", arguments).await;
        assert!(!failed, "{asked}");
        asked
    };
    let question = |track: &str, premise: &str| {
        serde_json::json!({
            "track": track, "question": "この PR を merge しますか", "options": ["はい", "いいえ"],
            "recommended": 0, "deadline_minutes": 30, "on_timeout": "proceed", "premise": premise,
            "high_impact": false, "reversibility": "instant",
        })
    };
    let first = ask(question(&tracks[0], "pr/1=aaa")).await;
    let first_id = first["attention"].as_str().unwrap().to_string();
    // 同じ問いでも前提が違えば、別の問いとして開き、前の問いは残す。
    let other = ask(question(&tracks[0], "pr/2=bbb")).await;
    assert_ne!(other["attention"], first["attention"]);
    assert!(other.get("superseded").is_none(), "{other}");
    // ほかの Track の問いは replaces にできない。
    let elsewhere = ask(question(&tracks[1], "pr/1=aaa")).await;
    let mut wrong = question(&tracks[0], "pr/1=ccc");
    wrong["replaces"] = elsewhere["attention"].clone();
    let (failed, _) = cloud_tool(&app, &token, "ask_user", wrong).await;
    assert!(failed, "ほかの Track の問いは失効させない");
    // 前提が変わったので出し直す。
    let mut again = question(&tracks[0], "pr/1=ccc");
    again["replaces"] = first_id.clone().into();
    let replaced = ask(again).await;
    assert_eq!(replaced["superseded"], serde_json::json!([first_id]));
    let state = h.state().await;
    assert!(state.attention.iter().any(|a| a.id.0 == other["attention"]));
    assert!(
        state
            .attention
            .iter()
            .any(|a| a.id.0 == elsewhere["attention"])
    );
    assert!(!state.attention.iter().any(|a| a.id.0 == first_id));

    let (_, answers) = cloud_tool(
        &app,
        &token,
        "get_answers",
        serde_json::json!({ "track": tracks[0] }),
    )
    .await;
    let answers = answers["answers"].as_array().unwrap();
    let find = |id: &serde_json::Value| answers.iter().find(|a| a["attention"] == *id).unwrap();
    let old = find(&first["attention"]);
    assert_eq!(old["status"], "dismissed");
    assert_eq!(old["resolution"], "superseded");
    assert_eq!(old["premise"], "pr/1=aaa");
    let new = find(&replaced["attention"]);
    assert_eq!(new["status"], "open");
    assert_eq!(new["on_timeout"], "proceed");
    assert_eq!(new["premise"], "pr/1=ccc");
    assert_eq!(new["replaces"], first["attention"]);
    assert_eq!(new["overdue"], false);
    let deadline: Timestamp = serde_json::from_value(new["deadline"].clone()).unwrap();
    assert_eq!(deadline.unix_secs(), h.clock.now().unix_secs() + 30 * 60);

    // 期限が来ると、推す選択肢で進め、get_answers に期限切れとして出る。
    h.advance(30 * 60);
    let (_, answers) = cloud_tool(
        &app,
        &token,
        "get_answers",
        serde_json::json!({ "track": tracks[0] }),
    )
    .await;
    let new = answers["answers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["attention"] == replaced["attention"])
        .unwrap()
        .clone();
    assert_eq!(new["status"], "answered");
    assert_eq!(new["resolution"], "expired");
    assert_eq!(new["answer"]["chosen"], serde_json::json!(["はい"]));
}

/// クラウドのエージェントは、Idea の精査を専用の道具で書く。目印は Deck が作り、ふつうのコメントで
/// 目印（保留・見送りも）を書くことはできない（#163）。
#[tokio::test]
async fn board_agents_write_idea_reviews_only_through_the_review_tool() {
    let h = harness();
    let b = board(&h, 30, 10).await;
    let (failed, reviewed) = cloud_tool(
        &b.app,
        &b.board,
        "board_idea_review",
        serde_json::json!({ "number": 1, "recommend": "decline", "text": "重複。#3 にまとめる", "by": "muse" }),
    )
    .await;
    assert!(!failed, "{reviewed}");
    assert_eq!(reviewed["status"], "reviewed");
    let body = {
        let state = b.gh.0.lock().unwrap();
        let call = state.calls.last().unwrap();
        call.iter()
            .find_map(|a| a.strip_prefix("body="))
            .unwrap()
            .to_string()
    };
    assert_eq!(
        body,
        "<!-- deck-idea-review: decline by=muse -->\n\n重複。#3 にまとめる"
    );
    let calls = b.gh.0.lock().unwrap().calls.len();
    for arguments in [
        serde_json::json!({ "number": 1, "recommend": "maybe", "text": "x" }),
        serde_json::json!({ "number": 1, "recommend": "adopt", "text": " " }),
        serde_json::json!({ "number": 1, "recommend": "adopt", "text": "x", "by": "dot" }),
        serde_json::json!({ "number": 1, "recommend": "adopt", "text": "x", "by": "a b" }),
    ] {
        let (failed, _) =
            cloud_tool(&b.app, &b.board, "board_idea_review", arguments.clone()).await;
        assert!(failed, "{arguments}");
    }
    for body in [
        "<!-- deck-idea-hold: until=2027-01-01T00:00:00Z -->",
        " <!-- deck-idea-decline -->\n理由",
        "<!-- deck-idea-review: adopt -->",
        "<!--  deck-idea-hold: until=2027-01-01T00:00:00Z -->",
        "<!-- \tdeck-idea-decline -->",
        "<!-- \u{3000}deck-idea-hold: until=2027-01-01T00:00:00Z -->",
    ] {
        let (failed, message) = cloud_tool(
            &b.app,
            &b.board,
            "board_issue_comment",
            serde_json::json!({ "number": 1, "body": body }),
        )
        .await;
        assert!(failed, "{body}: {message}");
    }
    for confidence in [
        serde_json::json!(101),
        serde_json::json!(-1),
        serde_json::json!(80.5),
        serde_json::json!("80"),
    ] {
        let arguments = serde_json::json!({
            "number": 1, "recommend": "adopt", "text": "x", "confidence": confidence,
        });
        let (failed, message) =
            cloud_tool(&b.app, &b.board, "board_idea_review", arguments.clone()).await;
        assert!(failed, "{arguments}: {message}");
    }
    assert_eq!(b.gh.0.lock().unwrap().calls.len(), calls);

    let (failed, reviewed) = cloud_tool(
        &b.app,
        &b.board,
        "board_idea_review",
        serde_json::json!({ "number": 1, "recommend": "adopt", "text": "根拠", "confidence": 100 }),
    )
    .await;
    assert!(!failed, "{reviewed}");
    let state = b.gh.0.lock().unwrap();
    let call = state.calls.last().unwrap();
    assert!(call.iter().any(|a| a
        == "body=<!-- deck-idea-review: adopt by=cloud -->\n<!-- deck-idea-confidence: 100 -->\n\n根拠"));
}

#[tokio::test]
async fn at_night_a_cloud_ask_marked_reversible_is_answered_and_marked_by_overnight() {
    let h = harness();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let token = made["token"].as_str().unwrap().to_string();
    let issue = TrackItem::Issue(GitHubItem::new(work_ref(1).repo, IssueNumber(1)));
    let track = h
        .state()
        .await
        .tracks
        .into_iter()
        .map(|card| card.track)
        .find(|t| t.links.iter().any(|l| l.item == issue))
        .unwrap();
    let id = track.id.0.clone();
    let marked = h
        .put(&format!("/v2/cloud/tracks/{id}"), &serde_json::json!({}))
        .await;
    assert_eq!(marked.status(), StatusCode::OK);
    let ask = async |question: &str, reversible: Option<bool>, high_impact: Option<bool>| {
        let mut arguments = serde_json::json!({
            "track": id, "question": question, "options": ["A", "B"], "recommended": 1,
        });
        if let Some(reversible) = reversible {
            arguments["reversible"] = reversible.into();
        }
        if let Some(high_impact) = high_impact {
            arguments["high_impact"] = high_impact.into();
        }
        let (failed, asked) = cloud_tool(&app, &token, "ask_user", arguments).await;
        assert!(!failed, "{asked}");
        asked["attention"].clone()
    };
    let yes = ask("書き方はどちら", Some(true), Some(false)).await;
    let no = ask("公開はどちら", None, None).await;
    // 戻せても、main・費用・権限・公開にかかわるもの、かかわるか書いていないものは待たせる（#829）。
    let unknown = ask("main に入れるか", Some(true), None).await;
    let high = ask("本番に出すか", Some(true), Some(true)).await;

    let on = SetOvernightRequest {
        on: true,
        until: Some(at(h.clock.now().unix_secs() + 8 * 3600)),
    };
    h.service.set_overnight(on).unwrap();
    h.advance(20);
    let (_, answers) = cloud_tool(
        &app,
        &token,
        "get_answers",
        serde_json::json!({ "track": id }),
    )
    .await;
    let find = |attention: &serde_json::Value| {
        answers["answers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| &a["attention"] == attention)
            .unwrap()
            .clone()
    };
    let decided = find(&yes);
    assert_eq!(decided["status"], "answered", "{decided}");
    assert_eq!(decided["answer"]["chosen"], serde_json::json!(["B"]));
    assert_eq!(decided["by_overnight"], true);
    for waits in [&no, &unknown, &high] {
        let waits = find(waits);
        assert_eq!(waits["status"], "open", "{waits}");
        assert_eq!(waits["by_overnight"], false);
    }

    // #268：クラウドのエージェントも戻し方を付けて出せ、欠けていれば断られる。
    let (failed, refused) = cloud_tool(
        &app,
        &token,
        "ask_user",
        serde_json::json!({
            "track": id, "question": "消してよいか", "options": ["消す", "残す"], "recommended": 1,
            "reversibility": "irreversible",
        }),
    )
    .await;
    assert!(failed, "{refused}");
    let (failed, asked) = cloud_tool(
        &app,
        &token,
        "ask_user",
        serde_json::json!({
            "track": id, "question": "消してよいか", "options": ["消す", "残す"], "recommended": 1,
            "reversibility": "irreversible", "rollback": "写しから戻す", "deadline_minutes": 1440,
        }),
    )
    .await;
    assert!(!failed, "{asked}");
    let state = h.state().await;
    let item = state
        .attention
        .iter()
        .find(|a| serde_json::json!(a.id.0) == asked["attention"])
        .unwrap();
    assert_eq!(item.risk, Some(RiskTier::Irreversible));
    assert_eq!(
        item.reversal.as_ref().and_then(|r| r.how.as_deref()),
        Some("写しから戻す")
    );
}
