use crate::common::*;

#[tokio::test]
async fn every_route_is_served() {
    let h = harness();
    for route in Route::all() {
        let path = route
            .path()
            .replace("{issue}", "1")
            .replace("{project}", "p")
            .replace("{owner}", "o")
            .replace("{repo}", "r")
            .replace("{session}", "none")
            .replace("{block}", "none")
            .replace("{attention}", "none")
            .replace("{coordinator}", "none")
            .replace("{idea}", "none")
            .replace("{track}", "none")
            .replace("{image}", "none")
            .replace("{note}", "none")
            .replace("{device}", "none");
        let method = match route.method() {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
        };
        let request = Request::builder()
            .method(method)
            .uri(&path)
            .body(Body::empty())
            .unwrap();
        let response = h.raw(request).await;
        assert_ne!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{route:?}"
        );
        assert!(response.headers().contains_key(REV_HEADER), "{route:?}");
        if route != Route::State(StateRoute::StreamEvents) && !response.status().is_success() {
            let error: ApiError = serde_json::from_slice(&bytes(response).await)
                .unwrap_or_else(|e| panic!("{route:?} の失敗が ApiError でない: {e}"));
            assert_ne!(error.message, "そのパスはない", "{route:?}");
        }
    }
    error(h.get("/v2/nothing").await, ApiErrorKind::NotFound).await;
}

#[tokio::test]
async fn snapshot_has_etag_and_answers_304() {
    let h = harness();
    let response = h.get("/v2/state").await;
    let etag = response.headers()[header::ETAG].clone();
    let rev = response.headers()[REV_HEADER].to_str().unwrap().to_string();
    let snapshot: StateSnapshot = read(response).await;
    assert_eq!(etag.to_str().unwrap(), snapshot.rev.etag());
    assert_eq!(rev, snapshot.rev.to_string());
    assert_eq!(snapshot.generated_at, at(T0));
    assert_eq!(snapshot.projects, vec![project()]);

    let again = Request::get("/v2/state")
        .header(header::IF_NONE_MATCH, &etag)
        .body(Body::empty())
        .unwrap();
    let response = h.raw(again).await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[header::ETAG], etag);
    assert!(bytes(response).await.is_empty());

    // 同じ内容の再取得では版番号が進まない。
    h.service.poll_works().unwrap();
    assert_eq!(h.state().await.rev, snapshot.rev);
}

#[tokio::test]
async fn gzip_when_the_client_accepts_it() {
    let h = harness();
    let request = Request::get("/v2/state")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap();
    let response = h.raw(request).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    let mut text = String::new();
    flate2::read::GzDecoder::new(&bytes(response).await[..])
        .read_to_string(&mut text)
        .unwrap();
    serde_json::from_str::<StateSnapshot>(&text).unwrap();
}

#[tokio::test]
async fn freshness_turns_stale_at_300_seconds_and_bumps_rev() {
    let h = harness();
    h.observe_external(vec![session("ext", SessionState::Working)]);
    let before = h.state().await;
    h.clock.0.store(T0 + 299, Ordering::SeqCst);
    let still = h.state().await;
    assert_eq!(
        (still.rev, still.sessions[0].freshness),
        (before.rev, Freshness::Fresh)
    );
    h.clock.0.store(T0 + 300, Ordering::SeqCst);
    let stale = h.state().await;
    assert_eq!(stale.sessions[0].freshness, Freshness::Stale);
    assert!(stale.rev > before.rev);
    assert_eq!(stale.generated_at, at(T0 + 300));
}

#[tokio::test]
async fn web_files_are_gzipped_and_versioned_urls_are_kept() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let body = "deck ".repeat(1000);
    std::fs::write(dir.path().join("deck_ui.js"), &body).unwrap();
    let app = router_with_web(h.service.clone(), Some(dir.path().into()));
    let call = |path: &str, encoding: &str| {
        let app = app.clone();
        let request = Request::get(path)
            .header(header::ACCEPT_ENCODING, encoding)
            .body(Body::empty())
            .unwrap();
        async move { app.oneshot(request).await.unwrap() }
    };

    // 版の付いた URL は確かめ直さずに使わせる。圧縮は1回で、2度目も同じ本文になる。
    for _ in 0..2 {
        let packed = call("/deck_ui.js?v=0123", "gzip, deflate").await;
        assert_eq!(packed.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(packed.headers()[header::VARY], "accept-encoding");
        assert_eq!(
            packed.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        let mut text = String::new();
        flate2::read::GzDecoder::new(bytes(packed).await.as_slice())
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, body);
    }
    let plain = call("/deck_ui.js", "gzip;q=0").await;
    assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(plain.headers()[header::CACHE_CONTROL], "no-cache");
    assert_eq!(bytes(plain).await, body.as_bytes());

    // 配り直したら、圧縮し直した本文を返す。
    std::fs::write(dir.path().join("deck_ui.js"), "new ".repeat(2000)).unwrap();
    let packed = call("/deck_ui.js", "gzip").await;
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes(packed).await.as_slice())
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "new ".repeat(2000));
}

#[tokio::test]
async fn leptos_web_is_served_under_web_next_to_the_egui_one() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("web")).unwrap();
    std::fs::write(dir.path().join("index.html"), "egui").unwrap();
    std::fs::write(dir.path().join("web/index.html"), "leptos").unwrap();
    std::fs::write(dir.path().join("web/style.css"), "body{}").unwrap();
    let app = router_with_web(h.service.clone(), Some(dir.path().into()));
    let call = |path: &'static str| {
        let app = app.clone();
        async move {
            app.oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap()
        }
    };

    // 末尾の `/` がなければ、相対 URL が崩れないよう `/web/` へ移す。
    let redirect = call("/web").await;
    assert_eq!(redirect.status(), 308);
    assert_eq!(redirect.headers()[header::LOCATION], "/web/");
    let index = call("/web/").await;
    assert_eq!(
        index.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    assert_eq!(bytes(index).await, b"leptos");
    let css = call("/web/style.css?v=1").await;
    assert_eq!(
        css.headers()[header::CONTENT_TYPE],
        "text/css; charset=utf-8"
    );
    // egui の `/` はそのまま。
    assert_eq!(bytes(call("/").await).await, b"egui");
    assert_eq!(call("/web/nothing").await.status(), 404);
}

#[tokio::test]
async fn root_redirects_to_web_when_only_the_leptos_web_is_served() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("web")).unwrap();
    std::fs::write(dir.path().join("web/index.html"), "leptos").unwrap();
    let app = router_with_web(h.service.clone(), Some(dir.path().into()));
    let call = |method: &'static str, path: &'static str| {
        let app = app.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    };

    // 根に画面がなければ、`https://<名前>/` だけで開けるよう `/web/` へ移す（#627）。
    for method in ["GET", "HEAD"] {
        let root = call(method, "/").await;
        assert_eq!(root.status(), 307, "{method}");
        assert_eq!(root.headers()[header::LOCATION], "/web/", "{method}");
    }
    assert_eq!(bytes(call("GET", "/web/").await).await, b"leptos");
    // `/` 以外の見つからないパスは今までどおり 404。
    assert_eq!(call("GET", "/nothing").await.status(), 404);
    assert_eq!(call("POST", "/").await.status(), 404);
}

#[tokio::test]
async fn root_is_not_redirected_without_a_web_folder() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let app = router_with_web(h.service.clone(), Some(dir.path().into()));
    let root = app
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(root.status(), 404);
}

#[tokio::test]
async fn web_files_are_served_next_to_the_api() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<!doctype html>deck").unwrap();
    std::fs::write(dir.path().join("deck_ui_bg.wasm"), b"\0asm").unwrap();
    let app = router_with_web(h.service.clone(), Some(dir.path().into()));
    let call = |request: Request<Body>| {
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap() }
    };
    let get = |path: &str| Request::get(path).body(Body::empty()).unwrap();

    let index = call(get("/")).await;
    assert_eq!(
        index.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    assert!(
        !index
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
    );
    let etag = index.headers()[header::ETAG].clone();
    assert_eq!(bytes(index).await, b"<!doctype html>deck");
    let wasm = call(get("/deck_ui_bg.wasm")).await;
    assert_eq!(wasm.headers()[header::CONTENT_TYPE], "application/wasm");
    let cached = Request::get("/")
        .header(header::IF_NONE_MATCH, etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(cached).await.status(), 304);

    for path in ["/nothing", "/%2e%2e/index.html", "/v2/nothing"] {
        assert_eq!(call(get(path)).await.status(), 404, "{path}");
    }
    let post = Request::post("/index.html").body(Body::empty()).unwrap();
    assert_eq!(call(post).await.status(), 404);
    // API はそのまま答え、別の名前の Host はファイルにも断る。
    assert_eq!(call(get("/v2/state")).await.status(), 200);
    let foreign = Request::get("/")
        .header(header::HOST, "evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(foreign).await.status(), 403);
}

#[tokio::test]
async fn reobservation_does_not_bump_rev_and_failures_are_reported_once() {
    let h = harness();
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let before = h.state().await;

    h.clock.0.store(T0 + 60, Ordering::SeqCst);
    let mut again = session("ext", SessionState::Idle);
    again.observed = Some(SessionObservation {
        at: at(T0 + 60),
        source: ObservationSource::AgentsCli,
    });
    h.observe_external(vec![again]);
    let after = h.state().await;
    assert_eq!(after.rev, before.rev);
    assert_eq!(after.sessions[0].observed.as_ref().unwrap().at, at(T0 + 60));
    // 開始時刻は保存先が埋め、見つけた一覧に開始時刻がなくても記録し直さない。
    assert_eq!(after.sessions[0].started_at, Some(at(T0)));

    h.agents.0.lock().unwrap().fail_with = Some(SourceError::Unauthorized("切れた".into()));
    h.service.poll_agents().unwrap();
    let failed = h.state().await;
    assert_eq!(failed.rev, Rev(after.rev.0 + 1));
    assert_eq!(failed.sources[1].state, FetchState::Failed);
    assert_eq!(failed.sources[1].last_success_at, Some(at(T0 + 60)));
    assert_eq!(failed.sessions.len(), 1, "前回の値は残す");
    h.service.poll_agents().unwrap();
    assert_eq!(h.state().await.rev, failed.rev);
}

#[tokio::test]
async fn the_first_fetch_is_a_baseline_without_timeline_lines() {
    // 移行しただけの作業（`updated_at` も PR もない）を、GitHub から初めて取得した値で置き換える。
    let h = harness();
    let mut fetched = work_summary(1, Column::Done);
    fetched.updated_at = Some(at(T0));
    fetched.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(fetched.clone())]);
    let page: TimelinePage = read(h.get("/v2/timeline?limit=10").await).await;
    assert!(page.entries.is_empty(), "{:?}", page.entries);
    let state = h.state().await;
    let stored = state.works.iter().find(|w| w.work == work_ref(1)).unwrap();
    assert_eq!(stored.column, Column::Done);

    // 2回目からは前回との差分を出す。
    let mut opened = pr(PrState::Open);
    opened.number += 1;
    fetched.pr = Some(opened);
    h.emit(vec![DeckEvent::WorkUpdated(fetched)]);
    let page: TimelinePage = read(h.get("/v2/timeline?limit=10").await).await;
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].kind, TimelineKind::PrOpened);
}

#[tokio::test]
async fn writes_from_other_sites_and_non_json_bodies_are_refused() {
    let h = harness();
    let body = serde_json::to_vec(&start_request(SessionRole::Chat, "k")).unwrap();
    let plain = Request::post("/v2/sessions")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(body.clone()))
        .unwrap();
    unsupported(h.raw(plain).await).await;
    let request = |origin: &str| {
        Request::post("/v2/sessions")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::HOST, "127.0.0.1:18767")
            .header(header::ORIGIN, origin)
            .body(Body::from(body.clone()))
            .unwrap()
    };
    error(
        h.raw(request("http://evil.invalid")).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    assert!(h.runtime.calls().is_empty());
    read::<SessionResponse>(h.raw(request("http://127.0.0.1:18767")).await).await;
}

#[tokio::test]
async fn every_write_route_refuses_other_sites() {
    let h = harness();
    let writes = Route::all().filter(|route| route.method() != Method::Get);
    for route in writes {
        let method = match route.method() {
            Method::Get => unreachable!(),
            Method::Post => "POST",
            Method::Put => "PUT",
        };
        // パスの `{…}` は、どれも `p` にする。
        let path: Vec<&str> = route
            .path()
            .split('/')
            .map(|part| if part.starts_with('{') { "p" } else { part })
            .collect();
        let request = Request::builder()
            .method(method)
            .uri(path.join("/"))
            .header(header::HOST, "127.0.0.1:18767")
            .header(header::ORIGIN, "http://evil.invalid")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = h.raw(request).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{}", route.name());
        error(response, ApiErrorKind::Forbidden).await;
    }
    assert!(h.runtime.calls().is_empty());
}

/// 別のサイトのページが事前の確認なしに送れる形（フォーム、text/plain、種類のない本文）の書き込みは、
/// `Origin` がなくても（検査が抜けても）すべてのルートで断る。
#[tokio::test]
async fn every_write_route_refuses_bodies_a_form_can_send() {
    let h = harness();
    let writes = Route::all().filter(|route| route.method() != Method::Get);
    for route in writes {
        let method = match route.method() {
            Method::Get => unreachable!(),
            Method::Post => "POST",
            Method::Put => "PUT",
        };
        let path: Vec<&str> = route
            .path()
            .split('/')
            .map(|part| if part.starts_with('{') { "p" } else { part })
            .collect();
        let path = path.join("/");
        for content_type in [
            Some("application/x-www-form-urlencoded"),
            Some("multipart/form-data; boundary=x"),
            Some("text/plain;charset=UTF-8"),
            Some("Text/Plain"),
            None,
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri(&path)
                .header(header::CONTENT_LENGTH, "2");
            if let Some(content_type) = content_type {
                request = request.header(header::CONTENT_TYPE, content_type);
            }
            let response = h.raw(request.body(Body::from("{}")).unwrap()).await;
            assert_eq!(
                response.status(),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "{} {content_type:?}",
                route.name()
            );
        }
    }
    assert!(h.runtime.calls().is_empty());
}

#[tokio::test]
async fn writes_without_a_body_still_pass_the_content_type_check() {
    let h = harness();
    // 本文のない操作（アイコンの削除）は、Content-Type がなくても種類の検査では断らない。
    let request = Request::post("/v2/projects/p/icon/remove")
        .body(Body::empty())
        .unwrap();
    let response = h.raw(request).await;
    assert_ne!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn other_host_names_are_refused() {
    let h = harness();
    let get = |host: &str| {
        Request::get("/v2/state")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap()
    };
    for ok in [
        "127.0.0.1:18767",
        "100.64.1.2",
        "[::1]:18767",
        "[::1]",
        "localhost:18767",
        "deck-server:18767",
    ] {
        assert_eq!(h.raw(get(ok)).await.status(), StatusCode::OK, "{ok}");
    }
    for ng in [
        "evil.invalid:18767",
        "127.0.0.1.evil.invalid",
        "localhost.invalid",
    ] {
        error(h.raw(get(ng)).await, ApiErrorKind::Forbidden).await;
    }
}

#[tokio::test]
async fn work_detail_comes_from_the_source() {
    let path = "/v2/projects/p/works/o/r/1";
    let h = harness();
    let summary: WorkDetail = read(h.get(path).await).await;
    assert_eq!(summary.pr.unwrap().files[0].patch, None);
    let full: WorkDetail = read(h.get(&format!("{path}?detail=full")).await).await;
    assert_eq!(full.pr.unwrap().files[0].patch.as_deref(), Some("+x"));
    error(
        h.get("/v2/projects/p/works/o/r/2").await,
        ApiErrorKind::Upstream,
    )
    .await;
    error(
        h.get("/v2/projects/p/works/o/r/3").await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.get("/v2/projects/p/works/o/r/x").await,
        ApiErrorKind::Invalid,
    )
    .await;
}

#[tokio::test]
async fn work_detail_is_held_until_it_gets_old_or_the_work_changes() {
    let path = "/v2/projects/p/works/o/r/1";
    let h = harness();
    let fetches = || h.detail_fetches.load(Ordering::SeqCst);
    let first: WorkDetail = read(h.get(path).await).await;
    // 持っている値は、詳細度を変えても使う。
    let full: WorkDetail = read(h.get(&format!("{path}?detail=full")).await).await;
    assert_eq!(full.fetched_at, first.fetched_at);
    assert_eq!(full.pr.unwrap().files[0].patch.as_deref(), Some("+x"));
    assert_eq!(fetches(), 1);

    // 60秒を超えたら、持っている値を返して裏で取り直す。
    h.clock.0.store(T0 + 61, Ordering::SeqCst);
    let _: WorkDetail = read(h.get(path).await).await;
    for _ in 0..200 {
        if fetches() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fetches(), 2);

    // 保存している作業が変わったら、取り直してから返す。
    let mut work = work_summary(1, Column::Preview);
    work.updated_at = Some(at(T0 + 62));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    let _: WorkDetail = read(h.get(path).await).await;
    assert_eq!(fetches(), 3);

    // 300秒を超えたら返さない。
    h.clock.0.store(T0 + 61 + 301, Ordering::SeqCst);
    let _: WorkDetail = read(h.get(path).await).await;
    assert_eq!(fetches(), 4);

    // 画面の更新操作のあとは取り直す。
    h.service.refresh_works().unwrap();
    let _: WorkDetail = read(h.get(path).await).await;
    assert_eq!(fetches(), 5);
}

#[tokio::test]
async fn timeline_records_column_and_pr_changes() {
    let h = harness();
    // 一度取得した作業（`updated_at` あり）の変化を全体の流れに出す。
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    let mut track = card_of(&h.state().await, 1).track;
    track.column = Column::Preview;
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    // 看板の Status の変化は、列の移動として出さない。
    work.column = Column::Preview;
    work.pr = Some(pr(PrState::Open));
    h.emit(vec![DeckEvent::WorkUpdated(work.clone())]);
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    let page: TimelinePage = read(h.get("/v2/timeline?limit=10").await).await;
    let kinds: Vec<_> = page.entries.iter().rev().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        [
            TimelineKind::ColumnChanged,
            TimelineKind::PrOpened,
            TimelineKind::PrMerged
        ]
    );
    let older: TimelinePage = read(
        h.get(&format!(
            "/v2/timeline?limit=10&before={}",
            page.entries[0].rev
        ))
        .await,
    )
    .await;
    assert_eq!(older.entries.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn events_replay_then_follow_live() {
    let h = harness();
    let rev = h.service.rev();
    let response = h.get("/v2/events?since=0").await;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let mut body = response.into_body();
    let mut seen = Vec::new();
    while seen.last() != Some(&rev) {
        let text = chunk(&mut body).await;
        let envelope = envelope(&text);
        assert!(text.contains(&format!("id: {}\n", envelope.rev)), "{text}");
        seen.push(envelope.rev);
    }
    assert_eq!(seen, (1..=rev.0).map(Rev).collect::<Vec<_>>());

    // detail=summary では途中経過を送らない。
    let delta = |text: &str| {
        DeckEvent::MessageDelta(MessageDelta {
            session: SessionId("s".into()),
            turn_id: None,
            text: text.into(),
        })
    };
    h.emit(vec![delta("x")]);
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let next = envelope(&chunk(&mut body).await);
    assert!(matches!(next.event, DeckEvent::SessionUpdated(_)));
    assert_eq!(next.rev, Rev(rev.0 + 1));

    // detail=full では、続けて届いた途中経過をまとめて id なしで送る。
    let mut full = h.get("/v2/events?detail=full").await.into_body();
    // 購読が始まるのを待つ。
    tokio::time::sleep(Duration::from_millis(100)).await;
    h.emit(vec![delta("こん"), delta("にちは")]);
    let text = chunk(&mut full).await;
    assert!(!text.contains("id:"), "{text}");
    assert!(matches!(envelope(&text).event, DeckEvent::MessageDelta(d) if d.text == "こんにちは"));
}

#[tokio::test]
async fn last_event_id_wins_over_since_and_unknown_rev_is_a_gap() {
    let h = harness();
    let rev = h.service.rev();
    let request = Request::get("/v2/events?since=0")
        .header("Last-Event-ID", (rev.0 - 1).to_string())
        .body(Body::empty())
        .unwrap();
    let mut body = h.raw(request).await.into_body();
    assert_eq!(envelope(&chunk(&mut body).await).rev, rev);

    let mut body = h.get("/v2/events?since=999").await.into_body();
    let text = chunk(&mut body).await;
    assert!(!text.contains("id:"), "{text}");
    assert!(matches!(envelope(&text).event, DeckEvent::Gap(g) if g.since == Rev(999)));

    for bad in ["x", "-1", "9223372036854775807"] {
        let response = h.get(&format!("/v2/events?since={bad}")).await;
        error(response, ApiErrorKind::Invalid).await;
    }
}

#[tokio::test(start_paused = true)]
async fn idle_stream_sends_a_comment_every_30_seconds() {
    let h = harness();
    let mut body = h.get("/v2/events").await.into_body();
    let start = tokio::time::Instant::now();
    for n in 1..=2 {
        assert_eq!(chunk(&mut body).await, ": keep-alive\n\n");
        let secs = start.elapsed().as_secs();
        assert!((30 * n..30 * n + 2).contains(&secs), "{secs}");
    }
}

#[tokio::test(start_paused = true)]
async fn ping_stream_sends_a_named_event_every_15_seconds() {
    let h = harness();
    let mut body = h.get("/v2/events?ping=true").await.into_body();
    let start = tokio::time::Instant::now();
    for n in 1..=2 {
        let text = chunk(&mut body).await;
        assert!(text.contains("event: ping\n"), "{text}");
        // データが空だとブラウザは出来事にしないので、中身のある data を送る。
        assert!(text.contains("data: 1\n"), "{text}");
        let secs = start.elapsed().as_secs();
        assert!((15 * n..15 * n + 2).contains(&secs), "{secs}");
    }
}

#[tokio::test]
async fn runs_on_the_sqlite_store() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let h = harness_with(SqliteStore::open(location.clone()).unwrap());
    h.service.poll_works().unwrap();
    h.observe_external(vec![session("ext", SessionState::Idle)]);
    let binding = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Work(work_ref(1)),
            session: SessionId("ext".into()),
        },
        idempotency_key: key("b"),
    };
    read::<WorkBinding>(h.post("/v2/bindings", &binding).await).await;
    read::<WorkBinding>(h.post("/v2/bindings", &binding).await).await;
    h.emit(vec![DeckEvent::AttentionOpened(attention(
        "q",
        AttentionKind::Question,
    ))]);
    let answer = AnswerRequest {
        answer: AttentionAnswer::Text(TextAnswer {
            text: "はい".into(),
        }),
        idempotency_key: key("a"),
        approval: None,
    };
    let item: AttentionItem = read(h.post("/v2/attention/q/answer", &answer).await).await;
    assert_eq!(item.status, AttentionStatus::Answered);
    let before = h.state().await;
    assert_eq!(before.bindings.len(), 1);
    assert!(before.attention.is_empty());

    let mut body = h.get("/v2/events?since=0").await.into_body();
    let mut kinds_seen_source = false;
    loop {
        let envelope = envelope(&chunk(&mut body).await);
        kinds_seen_source |= matches!(envelope.event, DeckEvent::SourceUpdated(_));
        if envelope.rev == before.rev {
            break;
        }
    }
    assert!(kinds_seen_source);
    drop(body);
    drop(h);

    // 開き直しても、状態と再送の鍵が残る。
    let h = harness_with(SqliteStore::open(location).unwrap());
    assert_eq!(h.state().await.rev, before.rev);
    read::<WorkBinding>(h.post("/v2/bindings", &binding).await).await;
    assert_eq!(h.state().await.rev, before.rev);
}

#[tokio::test]
async fn refresh_sources_fetches_only_after_a_minute() {
    let h = harness_with(MemoryStore::default());
    let refresh = || async {
        let request = Request::post("/v2/sources/refresh")
            .body(Body::empty())
            .unwrap();
        read::<SourceStatus>(h.raw(request).await).await
    };
    let works = || async { read::<StateSnapshot>(h.get("/v2/state").await).await.works };

    assert!(works().await.is_empty());
    let first = refresh().await;
    assert_eq!(first.state, FetchState::Ok);
    assert_eq!(works().await.len(), 2);

    // 60秒以内は取り直さず、前回の状態にそのことを書き添えて返す。保存した状態は変えない。
    h.clock.0.store(T0 + 59, Ordering::SeqCst);
    let skipped = refresh().await;
    assert_eq!(
        skipped,
        SourceStatus {
            message: Some("前回の取得から60秒たっていないので、取り直していません".into()),
            ..first.clone()
        }
    );
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), 1);
    let stored = read::<StateSnapshot>(h.get("/v2/state").await)
        .await
        .sources;
    assert_eq!(stored[0], first);

    // 60秒たてば取り直す。
    h.clock.0.store(T0 + 60, Ordering::SeqCst);
    assert_eq!(refresh().await.message, None);
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), 2);

    // 別のサイトのページからは起こせない。
    let request = Request::post("/v2/sources/refresh")
        .header(header::ORIGIN, "http://evil.example")
        .header(header::HOST, "127.0.0.1:18767")
        .body(Body::empty())
        .unwrap();
    error(h.raw(request).await, ApiErrorKind::Forbidden).await;
}

#[tokio::test]
async fn projects_from_config_appear_even_when_fetching_works_fails() {
    // gh が応答しない（未認証・オフライン）ときの形。企画は設定から作れるが、作業は取れない。
    let h = harness_with(MemoryStore::default());
    h.works.lock().unwrap().fail_works = Some(SourceError::Failed("gh が応答しない".into()));
    h.service.poll_works().unwrap();
    let failed = h.state().await;
    assert_eq!(failed.projects.len(), 1);
    assert_eq!(failed.projects[0].id, project().id);
    assert!(failed.works.is_empty());
    assert_eq!(failed.sources[0].state, FetchState::Failed);
    assert!(
        failed.sources[0]
            .message
            .as_deref()
            .is_some_and(|m| m.contains("gh が応答しない")),
        "{:?}",
        failed.sources[0].message
    );
    // 企画に結びつく API も 404 にならない。
    let list: ThreadListPage = read(h.get("/v2/projects/p/threads").await).await;
    assert!(list.threads.is_empty());

    // 失敗が続いても、変わっていない企画は記録し直さない。
    h.service.poll_works().unwrap();
    assert_eq!(h.state().await.rev, failed.rev);

    // gh が戻れば作業も取れて、取得元は Ok に戻る。
    h.works.lock().unwrap().fail_works = None;
    h.service.poll_works().unwrap();
    let recovered = h.state().await;
    assert_eq!(recovered.projects.len(), 1);
    assert_eq!(recovered.works.len(), 2);
    assert_eq!(recovered.sources[0].state, FetchState::Ok);
}

#[tokio::test]
async fn works_fetched_in_part_are_recorded_and_the_source_reports_the_rest() {
    // 1つの看板やリポジトリだけ取れなかったときの形。取れた作業は記録し、取れなかった作業は前の値の
    // まま残して、取得元は失敗として伝える。
    let h = harness_with(MemoryStore::default());
    h.service.poll_works().unwrap();
    let before = h.state().await;
    assert_eq!(before.works.len(), 2);
    {
        let mut works = h.works.lock().unwrap();
        // #1 は取れて題名が変わり、#2 は取れなかった（出す列は Track の列なので、題名で見分ける）。
        works.works = vec![WorkSummary {
            title: "W（新）".into(),
            ..work_summary(1, Column::InProgress)
        }];
        works.works_problem = Some(SourceError::Failed("企画「Side」: HTTP 502".into()));
    }
    h.service.poll_works().unwrap();
    let partial = h.state().await;
    let title = |number: u32| {
        partial
            .works
            .iter()
            .find(|w| w.work.issue.0 == number)
            .map(|w| w.title.as_str())
    };
    assert_eq!(title(1), Some("W（新）"));
    assert_eq!(title(2), Some("W"));
    assert_eq!(partial.sources[0].state, FetchState::Failed);
    assert_eq!(
        partial.sources[0].last_success_at,
        before.sources[0].last_success_at
    );
    assert!(
        partial.sources[0]
            .message
            .as_deref()
            .is_some_and(|m| m.contains("企画「Side」")),
        "{:?}",
        partial.sources[0].message
    );

    // 全部取れれば Ok に戻る。
    h.works.lock().unwrap().works_problem = None;
    h.service.poll_works().unwrap();
    assert_eq!(h.state().await.sources[0].state, FetchState::Ok);
}
