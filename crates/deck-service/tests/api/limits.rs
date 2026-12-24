//! 本文の大きさの上限と、認証の外に出す情報（#19）。

use deck_service::ApiToken;

use crate::common::*;

/// 受け取りながら数えたときに、上限を超えてから読んでよい量（1回に届く分）。
const SLACK: usize = 64 * 1024;

fn token() -> String {
    "0123456789abcdef".repeat(4)
}

fn guarded() -> Harness {
    let h = harness();
    h.service
        .enable_api_token(ApiToken::new(&token()).unwrap())
        .unwrap();
    h
}

/// `Content-Length` のない本文で送る。
fn post_chunked(
    path: &str,
    content_type: &str,
    size: usize,
    read: &Arc<AtomicUsize>,
) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, content_type)
        .body(chunked_body(size, read.clone()))
        .unwrap()
}

/// 上限を超えた本文を断り、その先を読んでいないこと。
async fn refused_while_reading(
    h: &Harness,
    request: impl FnOnce(&Arc<AtomicUsize>) -> Request<Body>,
    limit: usize,
) {
    let read = Arc::new(AtomicUsize::new(0));
    too_large(h.raw(request(&read)).await).await;
    let read = read.load(Ordering::SeqCst);
    assert!(read <= limit + SLACK, "{read} バイト読んだ（上限 {limit}）");
}

#[tokio::test]
async fn image_and_video_uploads_over_the_limit_are_refused_while_reading() {
    let h = harness();
    let image = MAX_IMAGE_BYTES as usize;
    for path in [
        "/v2/attachments?idempotency_key=a".to_string(),
        "/v2/projects/p/ui-pick-images?idempotency_key=a".to_string(),
        "/v2/projects/p/threads?idempotency_key=a&title=t".to_string(),
        "/v2/projects/p/reports?idempotency_key=a&title=t".to_string(),
    ] {
        refused_while_reading(
            &h,
            |read| post_chunked(&path, "image/png", image + 1, read),
            image,
        )
        .await;
    }
    refused_while_reading(
        &h,
        |read| {
            post_chunked(
                "/v2/projects/p/icon",
                "image/png",
                PROJECT_ICON_MAX_BYTES + 1,
                read,
            )
        },
        PROJECT_ICON_MAX_BYTES,
    )
    .await;

    // 既にあるスレッドへの画像の投稿も同じ。
    let create = CreateTextThreadRequest {
        idempotency_key: key("t1"),
        title: "題".into(),
        body: "本文".into(),
        author: None,
        anchor: None,
    };
    let thread: NewThread = read(h.post("/v2/projects/p/threads", &create).await).await;
    let path = format!("/v2/threads/{}/posts?idempotency_key=a", thread.thread.0);
    refused_while_reading(
        &h,
        |read| post_chunked(&path, "image/png", image + 1, read),
        image,
    )
    .await;

    // 何も残らない（書きかけのファイルも）。
    assert_eq!(stored_thread_post_files(&h).len(), 0);
    assert!(!h.home.path().join("icons").exists());
    let page: ThreadPage = read(h.get(&format!("/v2/threads/{}", thread.thread.0)).await).await;
    assert_eq!(page.posts.len(), 1);
}

#[tokio::test]
async fn video_uploads_over_the_limit_are_refused() {
    let h = harness();
    let video = MAX_VIDEO_BYTES as usize;
    for path in [
        "/v2/projects/p/threads?idempotency_key=a&title=t",
        "/v2/projects/p/reports?idempotency_key=a&title=t",
    ] {
        // 申告が上限を超えていれば、読む前に断る。
        let read = Arc::new(AtomicUsize::new(0));
        let announced = Request::post(path)
            .header(header::CONTENT_TYPE, "video/mp4")
            .header(header::CONTENT_LENGTH, video as u64 + 1)
            .body(chunked_body(video + 1, read.clone()))
            .unwrap();
        too_large(h.raw(announced).await).await;
        assert_eq!(read.load(Ordering::SeqCst), 0, "{path}");
        // 申告のない本文は、上限を超えたところで読むのをやめる（64 KiB ずつ作るので、
        // 200 MiB をまとめて持つことはない）。
        refused_while_reading(
            &h,
            |read| post_chunked(path, "video/mp4", video + 1, read),
            video,
        )
        .await;
    }
    assert_eq!(stored_thread_post_files(&h).len(), 0);
}

/// 雑音の PNG。圧縮が効かないので、ほぼ `side`×`side` バイトになる。
fn noisy_png(side: u32) -> Vec<u8> {
    let mut seed: u32 = 0x1234_5678;
    let image = image::GrayImage::from_fn(side, side, |_, _| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        image::Luma([seed as u8])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(image)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

/// 全体の既定の上限（`DefaultBodyLimit` の 1 MiB）より大きくても、ルートの上限に入る本文は通る。
#[tokio::test]
async fn large_uploads_within_their_own_limits_still_succeed() {
    let h = harness();
    let over_default = 1 << 20;

    // 約 2 MiB の写真の添付。
    let png = noisy_png(1448);
    assert!(png.len() > 2 * over_default - 64 * 1024, "{}", png.len());
    let request = Request::post("/v2/attachments?idempotency_key=big")
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(png.clone()))
        .unwrap();
    let attached: AttachmentRef = read(h.raw(request).await).await;
    assert_eq!(attached.size_bytes as usize, png.len());
    assert_eq!((attached.width, attached.height), (1448, 1448));

    // 約 2 MiB のスレッドの画像（申告のない本文でも）。
    let mut image = PNG.to_vec();
    image.resize(2 * over_default, 0);
    for (key, announced) in [("t1", true), ("t2", false)] {
        let mut request = Request::post(format!(
            "/v2/projects/p/threads?idempotency_key={key}&title=t"
        ))
        .header(header::CONTENT_TYPE, "image/png");
        let body = if announced {
            request = request.header(header::CONTENT_LENGTH, image.len());
            Body::from(image.clone())
        } else {
            let chunks: Vec<_> = image
                .chunks(64 * 1024)
                .map(|chunk| Ok::<_, std::io::Error>(axum::body::Bytes::copy_from_slice(chunk)))
                .collect();
            Body::from_stream(tokio_stream::iter(chunks))
        };
        let made: NewThread = read(h.raw(request.body(body).unwrap()).await).await;
        let post = &made.first_post.id.0;
        let media = bytes(h.get(&format!("/v2/thread-posts/{post}/media")).await).await;
        assert_eq!(media.len(), image.len(), "{key}");
    }

    // JSON にすると約 1.5 MiB になる Vault の書類（改行が `\n` の 2 バイトになる）。
    let request = CreateVaultDocRequest {
        path: "big.md".into(),
        text: "ab\n".repeat(VAULT_TEXT_MAX_BYTES / 3),
        track: None,
        idempotency_key: key("big"),
    };
    let body = serde_json::to_vec(&request).unwrap();
    assert!(
        body.len() > over_default + over_default / 3,
        "{}",
        body.len()
    );
    let created: VaultDoc = read(h.post("/v2/projects/p/vault/docs", &request).await).await;
    assert_eq!(created.path, "big.md");
}

#[tokio::test]
async fn unaccepted_image_types_are_refused_before_reading() {
    let h = harness();
    for path in [
        "/v2/attachments?idempotency_key=a",
        "/v2/projects/p/ui-pick-images?idempotency_key=a",
    ] {
        let read = Arc::new(AtomicUsize::new(0));
        let response = h
            .raw(post_chunked(path, "image/gif", 30 * 1024 * 1024, &read))
            .await;
        unsupported(response).await;
        assert_eq!(read.load(Ordering::SeqCst), 0, "{path}");
    }
}

#[tokio::test]
async fn json_bodies_over_the_limit_are_refused_while_reading() {
    let h = harness();
    let json = "application/json";
    // 既定の上限（1 MiB）。
    for path in ["/v2/ideas", "/v2/sessions", "/v2/projects/p/mods"] {
        refused_while_reading(
            &h,
            |read| post_chunked(path, json, (1 << 20) + 1, read),
            1 << 20,
        )
        .await;
    }
    assert!(h.service.ideas().unwrap().ideas.is_empty());
    // 送る欄の順番待ちと、クラウドの Track の印（`Route` の外のルート）。
    for path in ["/v2/queued-messages/q1", "/v2/cloud/tracks/t1"] {
        refused_while_reading(
            &h,
            |read| {
                Request::put(path)
                    .header(header::CONTENT_TYPE, json)
                    .body(chunked_body((1 << 20) + 1, read.clone()))
                    .unwrap()
            },
            1 << 20,
        )
        .await;
    }
    // スレッドの文字だけの投稿（64 KiB）。
    refused_while_reading(
        &h,
        |read| post_chunked("/v2/projects/p/threads", json, 64 * 1024 + 1, read),
        64 * 1024,
    )
    .await;
    // Vault の書類（本文の 1 MiB を JSON にした分まで受ける。制御文字は 6 バイトになる）。
    let vault = 6 * VAULT_TEXT_MAX_BYTES + 64 * 1024;
    for path in ["/v2/projects/p/vault/doc", "/v2/projects/p/vault/docs"] {
        refused_while_reading(&h, |read| post_chunked(path, json, vault + 1, read), vault).await;
    }
    // 申告が上限を超えていれば、読む前に断る。
    let announced = Request::post("/v2/ideas")
        .header(header::CONTENT_TYPE, json)
        .header(header::CONTENT_LENGTH, (1u64 << 20) + 1)
        .body(Body::empty())
        .unwrap();
    too_large(h.raw(announced).await).await;
}

#[tokio::test]
async fn a_vault_doc_of_the_maximum_size_still_fits() {
    let h = harness();
    // 改行の多い書類も、JSON にした本文が上限に入る。
    let request = CreateVaultDocRequest {
        path: "a.md".into(),
        text: "a\n".repeat(VAULT_TEXT_MAX_BYTES / 2),
        track: None,
        idempotency_key: key("v1"),
    };
    let created: VaultDoc = read(h.post("/v2/projects/p/vault/docs", &request).await).await;
    assert_eq!(created.path, "a.md");
    // 制御文字だけの書類は、JSON にすると 6 倍（`\u0001`）になるが、それでも入る。
    let request = CreateVaultDocRequest {
        path: "c.md".into(),
        text: "\u{1}".repeat(VAULT_TEXT_MAX_BYTES),
        track: None,
        idempotency_key: key("v2"),
    };
    assert!(serde_json::to_vec(&request).unwrap().len() > 6 * VAULT_TEXT_MAX_BYTES);
    let created: VaultDoc = read(h.post("/v2/projects/p/vault/docs", &request).await).await;
    assert_eq!(created.path, "c.md");
}

#[tokio::test]
async fn the_login_reads_only_a_small_body() {
    let h = guarded();
    refused_while_reading(
        &h,
        |read| {
            post_chunked(
                deck_api::AUTH_SESSION_PATH,
                "application/json",
                4 * 1024 + 1,
                read,
            )
        },
        4 * 1024,
    )
    .await;
}

#[tokio::test]
async fn requests_without_the_token_are_refused_before_reading_the_body() {
    let h = guarded();
    for path in [
        "/v2/ideas",
        "/v2/attachments?idempotency_key=a",
        "/v2/projects/p/threads?idempotency_key=a&title=t",
        "/v2/projects/p/vault/doc",
        "/upload",
    ] {
        let read = Arc::new(AtomicUsize::new(0));
        let response = h
            .raw(post_chunked(path, "image/png", 30 * 1024 * 1024, &read))
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(read.load(Ordering::SeqCst), 0, "{path}");
    }
}

#[tokio::test]
async fn requests_without_the_token_learn_nothing_about_the_host() {
    let h = guarded();
    h.observe_external(vec![session("s1", SessionState::Working)]);
    for path in [
        "/v2/state",
        "/v2/host-status",
        "/v2/host-capacity",
        "/v2/sessions/s1",
        "/v2/events?since=0",
        "/v2/cloud",
        "/v2/mcp-usage",
        "/v2/attention-stats",
        "/v2/renotify-log",
        "/v2/run-tally",
        "/v2/calibration-stats",
        "/v2/track-provenance?track=t",
        "/v2/pr-provenance?repo=o/r&number=1",
        "/v2/track-places",
        "/v2/external-prs",
        "/v2/time-use",
        "/v2/agent-defaults",
        "/v2/role-models",
        "/v2/harnesses",
    ] {
        let response = h.get(path).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        // 版番号の進み方も見せない。
        assert!(!response.headers().contains_key(REV_HEADER), "{path}");
        let error: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
        assert_eq!(error.kind, ApiErrorKind::Forbidden);
        assert!(
            error.message.starts_with("トークンが要る"),
            "{}",
            error.message
        );
    }
    // トークンなしで開ける画面にも、版番号は付けない。
    let login = h.get(deck_api::LOGIN_PATH).await;
    assert_eq!(login.status(), StatusCode::OK);
    assert!(!login.headers().contains_key(REV_HEADER));
    // トークンがあれば付ける。
    let state = Request::get("/v2/state")
        .header(header::AUTHORIZATION, format!("Bearer {}", token()))
        .body(Body::empty())
        .unwrap();
    let state = h.raw(state).await;
    assert_eq!(state.status(), StatusCode::OK);
    assert!(state.headers().contains_key(REV_HEADER));
}

#[tokio::test]
async fn session_working_folders_are_not_returned() {
    let h = harness();
    let mut body = h.get("/v2/events?since=0").await.into_body();
    h.observe_external(vec![session("s1", SessionState::Working)]);
    let cwd = session("s1", SessionState::Working).cwd.unwrap();

    let state = h.state().await;
    assert_eq!(state.sessions.len(), 1);
    assert_eq!(state.sessions[0].cwd, None);
    let detail: SessionResponse = read(h.get("/v2/sessions/s1").await).await;
    assert_eq!(detail.session.cwd, None);

    // 出来事でも送らない。
    loop {
        let event = envelope(&chunk(&mut body).await);
        if let DeckEvent::SessionUpdated(updated) = &event.event
            && updated.id.0 == "s1"
        {
            assert_eq!(updated.cwd, None);
            break;
        }
    }
    // 保存と内部の処理には残す。
    let stored = h.service.snapshot().unwrap();
    assert_eq!(stored.sessions[0].cwd.as_deref(), Some(cwd.as_str()));
}

#[tokio::test]
async fn the_cloud_mcp_reads_the_body_only_after_the_token_and_up_to_the_limit() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    let made: serde_json::Value =
        read(h.post("/v2/cloud/token", &serde_json::json!({})).await).await;
    let cloud_token = made["token"].as_str().unwrap().to_string();
    let app = cloud_router(h.service.clone());
    let request = |bearer: Option<&str>, read: &Arc<AtomicUsize>| {
        let mut request = Request::post(CLOUD_MCP_PATH)
            .header(header::HOST, "deck-server.example.ts.net")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(bearer) = bearer {
            request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
        }
        request
            .body(chunked_body(3 * 1024 * 1024, read.clone()))
            .unwrap()
    };

    for wrong in [None, Some("pdc_wrong")] {
        let read = Arc::new(AtomicUsize::new(0));
        let reply = app.clone().oneshot(request(wrong, &read)).await.unwrap();
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(read.load(Ordering::SeqCst), 0);
    }
    let read = Arc::new(AtomicUsize::new(0));
    let reply = app
        .clone()
        .oneshot(request(Some(&cloud_token), &read))
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(read.load(Ordering::SeqCst) <= 2 * 1024 * 1024 + SLACK);
}

#[tokio::test]
async fn the_local_mcp_checks_the_host_before_reading_and_limits_the_body() {
    let h = harness();
    let app = mcp_router(h.service.clone());
    let request = |host: &str, read: &Arc<AtomicUsize>| {
        Request::post(DUET_MCP_PATH)
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .body(chunked_body(3 * 1024 * 1024, read.clone()))
            .unwrap()
    };
    let read = Arc::new(AtomicUsize::new(0));
    let reply = app
        .clone()
        .oneshot(request("evil.example", &read))
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    assert_eq!(read.load(Ordering::SeqCst), 0);
    let read = Arc::new(AtomicUsize::new(0));
    let reply = app
        .clone()
        .oneshot(request("127.0.0.1:5000", &read))
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(read.load(Ordering::SeqCst) <= 2 * 1024 * 1024 + SLACK);
}
