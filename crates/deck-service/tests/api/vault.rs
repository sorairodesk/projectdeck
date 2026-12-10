use std::fs;

use crate::common::*;

/// 企画 `p` の書類の置き場所（`<data_dir>/docs/p`）。
fn vault_dir(h: &Harness) -> std::path::PathBuf {
    h.home.path().join("docs").join("p")
}

fn put_file(h: &Harness, path: &str, bytes: &[u8]) {
    let file = vault_dir(h).join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}

fn create(path: &str, text: &str, track: Option<&TrackId>, k: &str) -> CreateVaultDocRequest {
    CreateVaultDocRequest {
        path: path.into(),
        text: text.into(),
        track: track.cloned(),
        idempotency_key: key(k),
    }
}

fn save(path: &str, text: &str, version: &str) -> SaveVaultDocRequest {
    SaveVaultDocRequest {
        path: path.into(),
        text: text.into(),
        version: version.into(),
    }
}

async fn doc(h: &Harness, path: &str) -> VaultDoc {
    read(
        h.get(&format!("/v2/projects/p/vault/doc?path={path}"))
            .await,
    )
    .await
}

#[tokio::test]
async fn documents_are_listed_read_created_and_saved() {
    let h = harness();
    // まだ置き場所がなくても、空の一覧を返す。
    let empty: VaultList = read(h.get("/v2/projects/p/vault").await).await;
    assert!(empty.entries.is_empty());
    error(
        h.get("/v2/projects/nope/vault").await,
        ApiErrorKind::NotFound,
    )
    .await;

    put_file(&h, "notes/plan.md", b"# plan\n");
    put_file(&h, "figure.png", b"\x89PNG\r\n\x1a\nfake");
    put_file(&h, "paper.pdf", b"%PDF-1.4 fake");
    put_file(&h, ".hidden.md", b"x");
    put_file(&h, "company/secret.md", b"x");
    let list: VaultList = read(h.get("/v2/projects/p/vault").await).await;
    let paths: Vec<_> = list
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.kind))
        .collect();
    assert_eq!(
        paths,
        [
            ("figure.png", VaultFileKind::Image),
            ("notes/plan.md", VaultFileKind::Markdown),
            ("paper.pdf", VaultFileKind::Pdf),
        ],
        "隠しファイルと除く名前のフォルダは出さない"
    );
    assert_eq!(list.entries[1].size, 7);

    let plan = doc(&h, "notes/plan.md").await;
    assert_eq!(plan.text.as_deref(), Some("# plan\n"));
    let png = doc(&h, "figure.png").await;
    assert_eq!(png.text, None, "画像は本文を返さない");
    assert_eq!(png.kind, VaultFileKind::Image);
    error(
        h.get("/v2/projects/p/vault/doc?path=none.md").await,
        ApiErrorKind::NotFound,
    )
    .await;

    // 画像と PDF はそのまま読める。
    let response = h.get("/v2/projects/p/vault/file?path=figure.png").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(bytes(response).await, b"\x89PNG\r\n\x1a\nfake");
    let response = h.get("/v2/projects/p/vault/file?path=paper.pdf").await;
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/pdf");
    assert_eq!(bytes(response).await, b"%PDF-1.4 fake");

    // 作る。同じ中身の再送は成功、違う中身は断る。
    let created: VaultDoc = read(
        h.post(
            "/v2/projects/p/vault/docs",
            &create("new/idea.md", "a", None, "c1"),
        )
        .await,
    )
    .await;
    assert_eq!(created.text.as_deref(), Some("a"));
    assert_eq!(fs::read(vault_dir(&h).join("new/idea.md")).unwrap(), b"a");
    let again: VaultDoc = read(
        h.post(
            "/v2/projects/p/vault/docs",
            &create("new/idea.md", "a", None, "c1"),
        )
        .await,
    )
    .await;
    assert_eq!(again.version, created.version);
    error(
        h.post(
            "/v2/projects/p/vault/docs",
            &create("new/idea.md", "b", None, "c2"),
        )
        .await,
        ApiErrorKind::Conflict,
    )
    .await;
    error(
        h.post(
            "/v2/projects/p/vault/docs",
            &create("x.png", "b", None, "c3"),
        )
        .await,
        ApiErrorKind::Invalid,
    )
    .await;

    // 保存する。前の中身は .history に残る。
    let saved: VaultDoc = read(
        h.post(
            "/v2/projects/p/vault/doc",
            &save("new/idea.md", "a2", &created.version),
        )
        .await,
    )
    .await;
    assert_eq!(saved.text.as_deref(), Some("a2"));
    assert_ne!(saved.version, created.version);
    let history = h.home.path().join("docs/.history/p/new");
    let kept: Vec<_> = fs::read_dir(&history).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read(kept[0].path()).unwrap(), b"a");
    // 同じ中身の再送は、古い版でも成功にする。
    let resent: VaultDoc = read(
        h.post(
            "/v2/projects/p/vault/doc",
            &save("new/idea.md", "a2", &created.version),
        )
        .await,
    )
    .await;
    assert_eq!(resent.version, saved.version);
}

#[tokio::test]
async fn a_document_changed_elsewhere_is_not_overwritten() {
    let h = harness();
    put_file(&h, "plan.md", b"one");
    let opened = doc(&h, "plan.md").await;
    // SMB などで他の端末が書き換えた。
    put_file(&h, "plan.md", b"two (SMB)");
    error(
        h.post(
            "/v2/projects/p/vault/doc",
            &save("plan.md", "mine", &opened.version),
        )
        .await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(
        fs::read(vault_dir(&h).join("plan.md")).unwrap(),
        b"two (SMB)"
    );

    // 消されたら not_found。新しく作るよう促す。
    fs::remove_file(vault_dir(&h).join("plan.md")).unwrap();
    error(
        h.post(
            "/v2/projects/p/vault/doc",
            &save("plan.md", "mine", &opened.version),
        )
        .await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert!(!vault_dir(&h).join("plan.md").exists());
}

#[tokio::test]
async fn paths_cannot_leave_the_project_folder() {
    let h = harness();
    fs::write(h.home.path().join("outside.md"), "secret").unwrap();
    for bad in [
        "../outside.md",
        "/etc/passwd",
        "a/../../outside.md",
        "%2e%2e/outside.md",
    ] {
        let encoded = bad.replace('%', "%25").replace('/', "%2F");
        let response = h
            .get(&format!("/v2/projects/p/vault/doc?path={encoded}"))
            .await;
        assert!(response.status().is_client_error(), "{bad}");
        let response = h
            .post("/v2/projects/p/vault/docs", &create(bad, "x", None, bad))
            .await;
        assert!(response.status().is_client_error(), "{bad}");
    }
    assert_eq!(
        fs::read(h.home.path().join("outside.md")).unwrap(),
        b"secret"
    );
    #[cfg(unix)]
    {
        fs::create_dir_all(vault_dir(&h)).unwrap();
        std::os::unix::fs::symlink(h.home.path().join("outside.md"), vault_dir(&h).join("l.md"))
            .unwrap();
        error(
            h.get("/v2/projects/p/vault/doc?path=l.md").await,
            ApiErrorKind::Forbidden,
        )
        .await;
        error(
            h.get("/v2/projects/p/vault/file?path=l.md").await,
            ApiErrorKind::Forbidden,
        )
        .await;
        let list: VaultList = read(h.get("/v2/projects/p/vault").await).await;
        assert!(list.entries.is_empty(), "symlink は一覧に出さない");

        // 途中のフォルダが外への symlink でも、書類としてもファイルとしても読めない。
        let outside = h.home.path().join("outside-dir");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.md"), "secret").unwrap();
        fs::write(outside.join("secret.svg"), "<svg/>").unwrap();
        std::os::unix::fs::symlink(&outside, vault_dir(&h).join("dir")).unwrap();
        for path in ["dir/secret.md", "dir/secret.svg"] {
            error(
                h.get(&format!("/v2/projects/p/vault/doc?path={path}"))
                    .await,
                ApiErrorKind::Forbidden,
            )
            .await;
            error(
                h.get(&format!("/v2/projects/p/vault/file?path={path}"))
                    .await,
                ApiErrorKind::Forbidden,
            )
            .await;
        }
        let found = search(&h, "secret").await;
        assert!(found.hits.is_empty(), "symlink の先は検索に出さない");
    }
}

#[tokio::test]
async fn svg_files_are_served_with_a_sandbox_csp() {
    let h = harness();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    put_file(&h, "figures/chart.svg", svg);
    let response = h
        .get("/v2/projects/p/vault/file?path=figures/chart.svg")
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/svg+xml");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .to_string();
    let directives: Vec<&str> = csp.split(';').map(str::trim).collect();
    assert!(directives.contains(&"default-src 'none'"), "{csp}");
    assert!(directives.contains(&"sandbox"), "{csp}");
    assert!(
        !directives.iter().any(|d| d.starts_with("script-src")),
        "スクリプトを許さない: {csp}"
    );
    assert_eq!(bytes(response).await, svg);
}

#[tokio::test]
async fn track_links_point_at_files_and_missing_ones_are_reported() {
    let h = harness();
    let linked = TrackItem::Doc(DocItem {
        path: "plan.md".into(),
    });
    let gone = TrackItem::Doc(DocItem {
        path: "old/name.md".into(),
    });
    let track: Track = read(
        h.post("/v2/tracks", &new_track("調査", vec![linked, gone], "t"))
            .await,
    )
    .await;
    let other: Track = read(h.post("/v2/tracks", &new_track("別", vec![], "t2")).await).await;
    put_file(&h, "plan.md", b"x");
    // frontmatter の `track:` でも結べる。知らない Track は無視する。
    let marked = format!("---\ntrack: [{}, unknown]\n---\nbody", other.id);
    put_file(&h, "marked.md", marked.as_bytes());
    // 名前を変えた（SMB で移した）ファイルは追いかけない。
    put_file(&h, "new/name.md", b"moved");

    let list: VaultList = read(h.get("/v2/projects/p/vault").await).await;
    let tracks_of = |path: &str| {
        list.entries
            .iter()
            .find(|e| e.path == path)
            .unwrap()
            .tracks
            .clone()
    };
    assert_eq!(tracks_of("plan.md"), std::slice::from_ref(&track.id));
    assert_eq!(tracks_of("marked.md"), std::slice::from_ref(&other.id));
    assert!(
        tracks_of("new/name.md").is_empty(),
        "移したファイルにつなぎ直さない"
    );
    assert_eq!(
        list.missing,
        [VaultMissingLink {
            track: track.id.clone(),
            path: "old/name.md".into(),
        }]
    );

    // Track を指定して作ると、その Track の link に足す。
    let created: VaultDoc = read(
        h.post(
            "/v2/projects/p/vault/docs",
            &create("memo.md", "m", Some(&other.id), "c"),
        )
        .await,
    )
    .await;
    assert_eq!(created.tracks, std::slice::from_ref(&other.id));
    let state = h.state().await;
    let card = state
        .tracks
        .iter()
        .find(|c| c.track.id == other.id)
        .unwrap();
    assert!(card.track.links.contains(&manual(TrackItem::Doc(DocItem {
        path: "memo.md".into()
    }))));
    error(
        h.post(
            "/v2/projects/p/vault/docs",
            &create("x.md", "m", Some(&TrackId("nope".into())), "c2"),
        )
        .await,
        ApiErrorKind::Invalid,
    )
    .await;
    assert!(!vault_dir(&h).join("x.md").exists());
}

/// 問い合わせの値を URL エンコードする。
fn enc(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn search(h: &Harness, q: &str) -> VaultSearchResult {
    read(
        h.get(&format!("/v2/projects/p/vault/search?q={}", enc(q)))
            .await,
    )
    .await
}

fn hit_paths(result: &VaultSearchResult) -> Vec<&str> {
    result.hits.iter().map(|hit| hit.path.as_str()).collect()
}

async fn links(h: &Harness, path: &str) -> VaultDocLinks {
    read(
        h.get(&format!("/v2/projects/p/vault/links?path={}", enc(path)))
            .await,
    )
    .await
}

#[tokio::test]
async fn documents_are_searched_even_by_short_japanese_words() {
    let h = harness();
    put_file(
        &h,
        "notes/計画.md",
        "# マージキューの計画\n検索は日本語でも当たる。\n".as_bytes(),
    );
    put_file(&h, "notes/memo.txt", "Rust と SQLite の索引\n".as_bytes());
    put_file(&h, "図/検索の図.png", b"\x89PNG fake");
    put_file(&h, "company/検索.md", "業務".as_bytes());

    let found = search(&h, "検索").await;
    assert_eq!(found.query, "検索");
    let mut paths = hit_paths(&found);
    paths.sort();
    assert_eq!(
        paths,
        ["notes/計画.md", "図/検索の図.png"],
        "本文とパスで当たる"
    );
    let plan = found
        .hits
        .iter()
        .find(|h| h.path == "notes/計画.md")
        .unwrap();
    assert!(plan.snippet.as_deref().unwrap().contains("検索は日本語"));
    assert_eq!(
        hit_paths(&search(&h, "索").await).len(),
        3,
        "1文字でも当たる"
    );
    assert_eq!(
        hit_paths(&search(&h, "sqlite 索引").await),
        ["notes/memo.txt"]
    );
    assert!(
        search(&h, "計画 sqlite").await.hits.is_empty(),
        "語はすべて含む"
    );
    assert!(
        search(&h, "100%").await.hits.is_empty(),
        "% はそのままの文字"
    );
    error(
        h.get("/v2/projects/p/vault/search?q=%20").await,
        ApiErrorKind::Invalid,
    )
    .await;

    for i in 0..3 {
        put_file(&h, &format!("many/{i}.md"), "共通の語".as_bytes());
    }
    // Deck の中で作ると、すぐに索引に入る。
    let created: VaultDoc = read(
        h.post(
            "/v2/projects/p/vault/docs",
            &create("many/new.md", "共通の語", None, "k-search"),
        )
        .await,
    )
    .await;
    assert_eq!(created.path, "many/new.md");
    let limited: VaultSearchResult = read(
        h.get(&format!(
            "/v2/projects/p/vault/search?q={}&limit=2",
            enc("共通")
        ))
        .await,
    )
    .await;
    assert_eq!(limited.hits.len(), 2);
    assert!(limited.truncated);
}

#[tokio::test]
async fn links_backlinks_and_tags() {
    let h = harness();
    put_file(
        &h,
        "notes/day.md",
        "---\ntags: [日報]\n---\n[[計画]] と [仕様](../spec/a.md) と [[ない]]\n#vault の作業 #進捗/週\n```\n[[コードの中]] #コード\n```\n"
            .as_bytes(),
    );
    put_file(&h, "notes/計画.md", "#vault\n[[day]] を見る\n".as_bytes());
    put_file(&h, "spec/a.md", "仕様\n".as_bytes());

    let day = links(&h, "notes/day.md").await;
    let targets: Vec<_> = day
        .links
        .iter()
        .map(|l| (l.raw.as_str(), l.target.as_deref(), l.line))
        .collect();
    assert_eq!(
        targets,
        [
            ("計画", Some("notes/計画.md"), 4),
            ("../spec/a.md", Some("spec/a.md"), 4),
            ("ない", None, 4),
        ]
    );
    assert_eq!(day.tags, ["vault", "日報", "進捗/週"]);
    assert_eq!(day.backlinks.len(), 1);
    assert_eq!(day.backlinks[0].path, "notes/計画.md");
    assert_eq!(day.backlinks[0].context, "[[day]] を見る");

    let spec = links(&h, "spec/a.md").await;
    assert!(spec.links.is_empty());
    let back: Vec<_> = spec
        .backlinks
        .iter()
        .map(|b| (b.path.as_str(), b.line))
        .collect();
    assert_eq!(back, [("notes/day.md", 4)]);
    error(
        h.get(&format!(
            "/v2/projects/p/vault/links?path={}",
            enc("ない.md")
        ))
        .await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.get("/v2/projects/p/vault/links?path=..%2Fx.md").await,
        ApiErrorKind::Invalid,
    )
    .await;

    let tags: VaultTags = read(h.get("/v2/projects/p/vault/tags").await).await;
    let counts: Vec<_> = tags
        .tags
        .iter()
        .map(|t| (t.name.as_str(), t.count))
        .collect();
    assert_eq!(counts, [("vault", 2), ("日報", 1), ("進捗/週", 1)]);
    let docs: VaultTagDocs = read(
        h.get(&format!("/v2/projects/p/vault/tag?name={}", enc("#vault")))
            .await,
    )
    .await;
    assert_eq!(docs.tag, "vault");
    let paths: Vec<_> = docs.hits.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(paths, ["notes/day.md", "notes/計画.md"]);
}

#[tokio::test]
async fn files_changed_outside_are_picked_up() {
    let h = harness();
    put_file(&h, "a.md", "古い本文 #旧\n".as_bytes());
    put_file(&h, "b.md", "[[a]]\n".as_bytes());
    assert_eq!(hit_paths(&search(&h, "古い").await), ["a.md"]);
    assert_eq!(links(&h, "a.md").await.backlinks.len(), 1);

    // SMB で書き換え・作成・削除したつもりで、ファイルを直に変える。
    put_file(&h, "a.md", "新しい本文 #新\n".as_bytes());
    put_file(&h, "c.md", "新しいファイル\n".as_bytes());
    fs::remove_file(vault_dir(&h).join("b.md")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2_100));

    assert!(search(&h, "古い").await.hits.is_empty());
    let fresh = search(&h, "新しい").await;
    let mut paths = hit_paths(&fresh);
    paths.sort();
    assert_eq!(paths, ["a.md", "c.md"]);
    assert!(
        links(&h, "a.md").await.backlinks.is_empty(),
        "消した書類のリンクは消える"
    );
    let tags: VaultTags = read(h.get("/v2/projects/p/vault/tags").await).await;
    let names: Vec<_> = tags.tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["新"]);
}

#[tokio::test]
async fn project_ids_that_climb_out_are_refused() {
    let h = harness();
    // URL の中で戻せば `..` になる ID でも、書類の置き場所の外には届かない。
    for project in ["%2e%2e", "..", "%2E%2E%2Fdocs", "-x"] {
        let response = h.get(&format!("/v2/projects/{project}/vault")).await;
        assert!(
            response.status().is_client_error(),
            "{project}: {}",
            response.status()
        );
    }
}
