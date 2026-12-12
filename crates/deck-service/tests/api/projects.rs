use crate::common::*;

fn icon_upload(content_type: &str, bytes: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/v2/projects/p/icon")
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(bytes))
        .unwrap()
}

#[tokio::test]
async fn project_active_is_switched_and_survives_refetch() {
    let h = harness();
    assert!(h.state().await.projects[0].active);
    let before = h.state().await.rev;
    let body = SetProjectActiveRequest { active: false };
    let project: ProjectSummary = read(h.post("/v2/projects/p/active", &body).await).await;
    assert!(!project.active);
    let after = h.state().await.rev;
    assert!(after > before);
    // 同じ値の再送は、版を進めない。
    read::<ProjectSummary>(h.post("/v2/projects/p/active", &body).await).await;
    assert_eq!(h.state().await.rev, after);
    // 取得元は Active を返すが、利用者の値を残す。
    h.service.poll_works().unwrap();
    assert!(!h.state().await.projects[0].active);
    error(
        h.post("/v2/projects/none/active", &body).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn project_kinds_are_normalized_colored_and_survive_refetch() {
    use ProjectKind::{Hardware, Pcb, Personal};
    let h = harness();
    let project = h.state().await.projects[0].clone();
    assert_eq!((project.kinds, project.tone), (vec![], None));
    let before = h.state().await.rev;
    let body = SetProjectKindsRequest {
        kinds: vec![Pcb, Personal, Pcb],
    };
    let project: ProjectSummary = read(h.post("/v2/projects/p/kinds", &body).await).await;
    assert_eq!(project.kinds, [Personal, Hardware, Pcb]);
    assert_eq!(project.tone, project_tone(&[Personal, Hardware, Pcb]));
    let after = h.state().await.rev;
    assert!(after > before);
    // そろえた結果が同じ再送は、版を進めない。
    read::<ProjectSummary>(h.post("/v2/projects/p/kinds", &body).await).await;
    assert_eq!(h.state().await.rev, after);
    // 取得元は種類を持たないが、利用者の値を残す。
    h.service.poll_works().unwrap();
    assert_eq!(h.state().await.projects[0], project);
    // 空にすると全部外れて、色もなくなる。
    let body = SetProjectKindsRequest { kinds: vec![] };
    let project: ProjectSummary = read(h.post("/v2/projects/p/kinds", &body).await).await;
    assert_eq!((project.kinds, project.tone), (vec![], None));
    error(
        h.post("/v2/projects/none/kinds", &body).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn project_icons_are_uploaded_served_with_etag_and_removed() {
    let h = harness();
    error(h.get("/v2/projects/p/icon").await, ApiErrorKind::NotFound).await;
    let png = small_png(1);
    let project: ProjectSummary = read(h.raw(icon_upload("image/png", png.clone())).await).await;
    let version = project.icon_version.unwrap();
    h.service.poll_works().unwrap();
    assert_eq!(
        h.state().await.projects[0].icon_version,
        Some(version.clone())
    );

    let response = h.get("/v2/projects/p/icon").await;
    assert_eq!(response.status(), StatusCode::OK);
    let tag = response.headers()[header::ETAG].clone();
    assert_eq!(tag, format!("\"{version}\""));
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-cache"
    );
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(bytes(response).await, png);
    let versioned = h.get(&format!("/v2/projects/p/icon?v={version}")).await;
    assert_eq!(
        versioned.headers()[header::CACHE_CONTROL],
        "private, max-age=31536000, immutable"
    );
    let request = Request::builder()
        .uri("/v2/projects/p/icon")
        .header(header::IF_NONE_MATCH, tag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(request).await.status(), StatusCode::NOT_MODIFIED);

    let file = h.home.path().join("icons").join(&version);
    assert!(file.exists());
    // 画像がなくなったあと（復元など）に同じ画像を登録し直すと、版を進めて画面に知らせる。
    std::fs::remove_file(&file).unwrap();
    error(h.get("/v2/projects/p/icon").await, ApiErrorKind::NotFound).await;
    let rev = h.state().await.rev;
    read::<ProjectSummary>(h.raw(icon_upload("image/png", png.clone())).await).await;
    assert!(h.state().await.rev > rev);
    assert!(file.exists());
    let rev = h.state().await.rev;
    read::<ProjectSummary>(h.raw(icon_upload("image/png", png.clone())).await).await;
    assert_eq!(h.state().await.rev, rev);
    // 同じ画像を使う企画がなくなるまで残り、差し替えると消える。
    let next: ProjectSummary = read(h.raw(icon_upload("image/png", small_png(2))).await).await;
    assert_ne!(next.icon_version, Some(version));
    assert!(!file.exists());

    let request = Request::builder()
        .method("POST")
        .uri("/v2/projects/p/icon/remove")
        .body(Body::empty())
        .unwrap();
    let removed: ProjectSummary = read(h.raw(request).await).await;
    assert_eq!(removed.icon_version, None);
    error(h.get("/v2/projects/p/icon").await, ApiErrorKind::NotFound).await;
    assert_eq!(
        std::fs::read_dir(h.home.path().join("icons"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn bad_icons_and_uploads_from_other_sites_are_refused() {
    let h = harness();
    let cases = [
        icon_upload("image/svg+xml", b"<svg/>".to_vec()),
        icon_upload("image/jpeg", small_png(1)),
        icon_upload("application/json", small_png(1)),
        icon_upload("image/png", b"\x89PNG\r\n\x1a\nbroken".to_vec()),
    ];
    for request in cases {
        error(h.raw(request).await, ApiErrorKind::Invalid).await;
    }
    too_large(
        h.raw(icon_upload(
            "image/png",
            vec![0; PROJECT_ICON_MAX_BYTES + 1],
        ))
        .await,
    )
    .await;
    for uri in ["/v2/projects/p/icon", "/v2/projects/p/icon/remove"] {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::HOST, "127.0.0.1:18767")
            .header(header::ORIGIN, "http://evil.example")
            .header(header::CONTENT_TYPE, "image/png")
            .body(Body::from(small_png(1)))
            .unwrap();
        error(h.raw(request).await, ApiErrorKind::Forbidden).await;
    }
    assert_eq!(h.state().await.projects[0].icon_version, None);
    assert!(!h.home.path().join("icons").exists());
}

/// 看板のずれの一覧（細かい場合は `board_sync` の試験で見る）。試験の作業には採用のラベルが
/// 付いているので、Idea で始まった Track がずれとして出る。
#[tokio::test]
async fn board_drift_is_listed() {
    let h = harness();
    let list: BoardDriftList = read(h.get("/v2/board/drift").await).await;
    assert_eq!(list.drifts.len(), 2);
    for drift in &list.drifts {
        assert_eq!((drift.column, drift.github), (Column::Idea, Column::Todo));
        assert_eq!(drift.items[0].source, BoardDriftSource::AdoptedLabel);
    }
    assert_eq!(list.checked_at, None);
}
