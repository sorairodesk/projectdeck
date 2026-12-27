use crate::common::*;
use crate::project_registry::removal::{register, register_p_as};

const DECK_PAGE: &str = "http://127.0.0.1:18765/web/p";

const OTHER_PAGE: &str = "http://app.example:3000/works";

fn url_page(origin: &str, path_prefix: &str) -> PageMatch {
    PageMatch::Url(UrlPageMatch {
        origin: origin.into(),
        path_prefix: path_prefix.into(),
    })
}

fn pick_mod(enabled: bool, pages: Vec<PageMatch>) -> SetProjectModRequest {
    SetProjectModRequest {
        enabled,
        config: ModConfig::UiPick(UiPickConfig { pages }),
    }
}

impl Harness {
    async fn set_pick_mod(&self, project: &str, request: &SetProjectModRequest) -> Response {
        self.post(&format!("/v2/projects/{project}/mods"), request)
            .await
    }

    async fn pick_context(&self, url: &str) -> PickContext {
        read(self.get(&format!("/v2/ui-pick/context?url={url}")).await).await
    }

    async fn ui_notes(&self) -> Vec<UiNote> {
        let page: UiNotePage = read(self.get("/v2/projects/p/ui-notes").await).await;
        page.notes
    }

    /// エージェントに届いた発言（本文と画像）。
    fn delivered(&self) -> Vec<(String, Vec<ImageInput>)> {
        self.runtime
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                RuntimeCall::Send { text, .. } => Some((text, Vec::new())),
                RuntimeCall::SendImages { text, images, .. } => Some((text, images)),
                _ => None,
            })
            .collect()
    }
}

/// 企画 p の画面を、Deck の Web にした状態。
async fn pick_harness() -> Harness {
    let h = harness();
    pick_in_deck(&h).await;
    h
}

/// Deck の Web で指示メモを書けるようにする。
pub(crate) async fn pick_in_deck(h: &Harness) {
    let request = pick_mod(true, vec![PageMatch::DeckWeb]);
    let _: ProjectMod = read(h.set_pick_mod("p", &request).await).await;
}

/// 企画 p と q を持つ状態。p は Deck の Web。
async fn two_project_harness() -> Harness {
    let mut other = project();
    other.id = ProjectId("q".into());
    other.name = "Q".into();
    let mut store = MemoryStore::default();
    let events = vec![
        DeckEvent::ProjectUpdated(project()),
        DeckEvent::ProjectUpdated(other),
    ];
    store.commit(at(T0), events).unwrap();
    let h = harness_with(store);
    let request = pick_mod(true, vec![PageMatch::DeckWeb]);
    let _: ProjectMod = read(h.set_pick_mod("p", &request).await).await;
    h
}

fn element() -> PickedElement {
    let mark = |name: &str, key: Option<&str>| UiMark {
        name: name.into(),
        key: key.map(Into::into),
    };
    PickedElement {
        ui_marks: vec![
            mark("works-board", None),
            mark("column", Some("in_progress")),
            mark("work-card", Some("o/r#1")),
        ],
        selector: r#"[data-ui="work-card"]"#.into(),
        tag: "div".into(),
        // 改行は、指示の文の見出しに見せかけられないように空白にする。
        text: "題名\nの行".into(),
        rect: PageRect {
            x: 727,
            y: 378,
            width: 343,
            height: 202,
        },
    }
}

fn note_request(k: &str) -> CreateUiNoteRequest {
    CreateUiNoteRequest {
        idempotency_key: key(k),
        text: "余白を詰める".into(),
        pick: UiPick {
            page: PageContext {
                url: DECK_PAGE.into(),
                title: "Project Deck".into(),
                viewport: Viewport {
                    width: 1440,
                    height: 900,
                },
            },
            elements: vec![element()],
            image: None,
        },
        destination: ChannelRef::Project(ProjectId("p".into())),
    }
}

fn resend(k: &str) -> ResendUiNoteRequest {
    ResendUiNoteRequest {
        idempotency_key: key(k),
    }
}

/// ほかのオリジンや `Content-Type` を指定して送る。
fn pick_post(path: &str, origin: Option<&str>, content_type: &str, body: Vec<u8>) -> Request<Body> {
    let mut request = Request::post(path)
        .header(header::HOST, "127.0.0.1:18765")
        .header(header::CONTENT_TYPE, content_type);
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    request.body(Body::from(body)).unwrap()
}

fn image_upload(k: &str, content_type: &str, bytes: Vec<u8>) -> Request<Body> {
    let path = format!("/v2/projects/p/ui-pick-images?idempotency_key={k}");
    pick_post(&path, None, content_type, bytes)
}

#[tokio::test]
async fn ui_note_is_saved_and_delivered_once_to_a_new_dot() {
    let h = pick_harness().await;
    error(
        h.get("/v2/coordinators/project-p").await,
        ApiErrorKind::NotFound,
    )
    .await;

    let request = note_request("n1");
    let note: UiNote = read(h.post("/v2/projects/p/ui-notes", &request).await).await;
    let NoteDelivery::Sent(sent) = &note.delivery else {
        panic!("{:?}", note.delivery);
    };
    assert!(!sent.queued);
    let dot: CoordinatorDetail = read(h.get("/v2/coordinators/project-p").await).await;
    assert_eq!(dot.coordinator.session.as_ref(), Some(&sent.session));
    let expected = format!(
        "## 画面の修正の指示（UI pick）\n\
         \n\
         {DECK_PAGE}\n\
         ページ：Project Deck ／ 表示領域：1440×900\n\
         \n\
         ### 要素 1\n\
         - 部品：works-board › column[in_progress] › work-card[o/r#1]\n\
         - セレクタ：[data-ui=\"work-card\"]\n\
         - 文字：「題名 の行」\n\
         - 位置：x 727, y 378, 幅 343, 高さ 202\n\
         \n\
         ### 指示\n\
         余白を詰める\n\
         \n\
         （指示メモ {}）",
        note.id.0
    );
    assert_eq!(h.delivered(), [(expected, Vec::new())]);

    // 同じ鍵の再送は同じ指示メモを返し、2回目は届かない。
    let again: UiNote = read(h.post("/v2/projects/p/ui-notes", &request).await).await;
    assert_eq!(again, note);
    assert_eq!(h.delivered().len(), 1);
    assert_eq!(h.ui_notes().await, std::slice::from_ref(&note));

    // 送れた指示メモは送り直さない。
    let path = format!("/v2/ui-notes/{}/resend", note.id.0);
    error(h.post(&path, &resend("r1")).await, ApiErrorKind::Conflict).await;
    error(
        h.post("/v2/ui-notes/un-none/resend", &resend("r2")).await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert_eq!(h.delivered().len(), 1);
}

#[tokio::test]
async fn ui_note_requests_are_checked_before_saving() {
    let h = two_project_harness().await;
    let q_pages = pick_mod(true, vec![url_page("http://app.example:3000", "/")]);
    let _: ProjectMod = read(h.set_pick_mod("q", &q_pages).await).await;

    type Break = fn(&mut CreateUiNoteRequest);
    let broken: [Break; 10] = [
        |r| r.pick.elements.clear(),
        |r| r.pick.elements = vec![element(); MAX_PICK_ELEMENTS + 1],
        |r| r.pick.elements[0].text = "あ".repeat(MAX_PICK_TEXT_CHARS + 1),
        |r| r.pick.elements[0].selector = "a".repeat(MAX_PICK_SELECTOR_CHARS + 1),
        |r| r.text = " \n".into(),
        |r| r.text = "あ".repeat(MAX_UI_NOTE_TEXT_CHARS + 1),
        // 画面の持ち主が、ルートの企画と違う。
        |r| r.pick.page.url = OTHER_PAGE.into(),
        |r| r.destination = ChannelRef::Track(TrackId("t1".into())),
        |r| r.destination = ChannelRef::Project(ProjectId("q".into())),
        |r| {
            r.pick.image = Some(PickImageRef {
                id: PickImageId("pi-none".into()),
                media: ReportMedia {
                    kind: ReportMediaKind::Image,
                    content_type: "image/png".into(),
                    size_bytes: 1,
                    width: 1,
                    height: 1,
                },
            });
        },
    ];
    for (index, change) in broken.into_iter().enumerate() {
        let mut request = note_request(&format!("bad{index}"));
        change(&mut request);
        let response = h.post("/v2/projects/p/ui-notes", &request).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{index}");
        error(response, ApiErrorKind::Invalid).await;
    }
    error(
        h.post("/v2/projects/none/ui-notes", &note_request("k"))
            .await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert_eq!(h.ui_notes().await, []);
    assert_eq!(h.delivered(), []);

    // 上限ちょうどは受ける。
    let mut request = note_request("limit");
    request.pick.elements = vec![element(); MAX_PICK_ELEMENTS];
    request.pick.elements[0].text = "あ".repeat(MAX_PICK_TEXT_CHARS);
    request.text = "あ".repeat(MAX_UI_NOTE_TEXT_CHARS);
    let _: UiNote = read(h.post("/v2/projects/p/ui-notes", &request).await).await;
    assert_eq!(h.delivered().len(), 1);
}

#[tokio::test]
async fn ui_pick_writes_check_the_origin_and_the_content_type() {
    let h = harness();
    let pages = vec![
        PageMatch::DeckWeb,
        url_page("http://App.example:3000/", "/"),
    ];
    // 末尾の / は付けない。
    error(
        h.set_pick_mod("p", &pick_mod(true, pages)).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let pages = vec![
        PageMatch::DeckWeb,
        url_page("http://App.example:3000", "/works"),
    ];
    let saved: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, pages.clone())).await).await;
    let ModConfig::UiPick(config) = &saved.config;
    // オリジンは、ブラウザの `Origin` と同じ形で保存する。
    assert_eq!(
        config.pages[1],
        url_page("http://app.example:3000", "/works")
    );

    let notes = "/v2/projects/p/ui-notes";
    let json_body = serde_json::to_vec(&note_request("o1")).unwrap();
    let post = |origin, content_type| pick_post(notes, origin, content_type, json_body.clone());
    for origin in ["http://evil.example", "null"] {
        error(
            h.raw(post(Some(origin), "application/json")).await,
            ApiErrorKind::Forbidden,
        )
        .await;
        let upload = pick_post(
            "/v2/projects/p/ui-pick-images?idempotency_key=i",
            Some(origin),
            "image/png",
            small_png(0),
        );
        error(h.raw(upload).await, ApiErrorKind::Forbidden).await;
        let again = pick_post(
            "/v2/ui-notes/un-none/resend",
            Some(origin),
            "application/json",
            serde_json::to_vec(&resend("r")).unwrap(),
        );
        error(h.raw(again).await, ApiErrorKind::Forbidden).await;
    }

    for request in [
        post(None, "text/plain"),
        post(Some("http://app.example:3000"), "text/plain;charset=UTF-8"),
        pick_post(
            "/v2/ui-notes/un-none/resend",
            None,
            "text/plain",
            Vec::new(),
        ),
        image_upload("t", "text/plain", small_png(0)),
        image_upload("g", "image/gif", small_png(0)),
    ] {
        let response = h.raw(request).await;
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let body: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
        assert_eq!(body.kind, ApiErrorKind::Invalid);
    }
    assert_eq!(h.delivered(), []);

    // mod の画面の指定にあるオリジンと、同じオリジンは受ける。
    for (key_text, origin, page) in [
        ("o1", "http://app.example:3000", OTHER_PAGE),
        ("o2", "http://127.0.0.1:18765", DECK_PAGE),
    ] {
        let mut note = note_request(key_text);
        note.pick.page.url = page.into();
        let body = serde_json::to_vec(&note).unwrap();
        let request = pick_post(notes, Some(origin), "application/json; charset=utf-8", body);
        let _: UiNote = read(h.raw(request).await).await;
    }
    assert_eq!(h.delivered().len(), 2);

    // 設定の変更は、同じオリジンからだけ受ける。
    let request = pick_post(
        "/v2/projects/p/mods",
        Some("http://app.example:3000"),
        "application/json",
        serde_json::to_vec(&pick_mod(false, pages.clone())).unwrap(),
    );
    error(h.raw(request).await, ApiErrorKind::Forbidden).await;

    // 無効にした mod のオリジンは受けない。
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(false, pages)).await).await;
    error(
        h.raw(post(Some("http://app.example:3000"), "application/json"))
            .await,
        ApiErrorKind::Forbidden,
    )
    .await;
}

/// 別のオリジンから書けるのは、ルートの企画の mod にあるオリジンが、自分の画面の指示を出すときだけ。
#[tokio::test]
async fn ui_pick_writes_from_another_origin_stay_within_the_project() {
    let h = two_project_harness().await;
    let app = "http://app.example:3000";
    let q_origin = "http://q.example";
    let p_pages = vec![PageMatch::DeckWeb, url_page(app, "/works")];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, p_pages)).await).await;
    let q_pages = pick_mod(true, vec![url_page(q_origin, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("q", &q_pages).await).await;

    let create = |k: &str, origin: &str, page: &str| {
        let mut note = note_request(k);
        note.pick.page.url = page.into();
        let body = serde_json::to_vec(&note).unwrap();
        pick_post(
            "/v2/projects/p/ui-notes",
            Some(origin),
            "application/json",
            body,
        )
    };
    let upload = |origin| {
        let path = "/v2/projects/p/ui-pick-images?idempotency_key=i";
        pick_post(path, Some(origin), "image/png", small_png(0))
    };
    let resend_from = |note: &UiNote, k: &str, origin| {
        let path = format!("/v2/ui-notes/{}/resend", note.id.0);
        let body = serde_json::to_vec(&resend(k)).unwrap();
        pick_post(&path, Some(origin), "application/json", body)
    };

    // 別の企画の mod にあるオリジンは、画面の URL を偽っても受けない。
    for request in [
        create("a", q_origin, OTHER_PAGE),
        create("b", q_origin, "http://q.example/web/p"),
        upload(q_origin),
        // 画面の URL が、送ってきたページのオリジンと違う。
        create("c", app, DECK_PAGE),
    ] {
        error(h.raw(request).await, ApiErrorKind::Forbidden).await;
    }
    assert_eq!(h.ui_notes().await, []);

    let _: PickImageRef = read(h.raw(upload(app)).await).await;
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let own: UiNote = read(h.raw(create("d", app, OTHER_PAGE)).await).await;
    let deck: UiNote = read(h.post("/v2/projects/p/ui-notes", &note_request("e")).await).await;
    h.runtime.0.lock().unwrap().fake.fail_start = false;
    assert_eq!(h.delivered(), []);

    // 送り直しも、指示メモの企画の mod にあって、指示を出した画面と同じオリジンだけ。
    for request in [
        resend_from(&own, "r1", q_origin),
        resend_from(&deck, "r2", app),
    ] {
        error(h.raw(request).await, ApiErrorKind::Forbidden).await;
    }
    let sent: UiNote = read(h.raw(resend_from(&own, "r3", app)).await).await;
    assert!(
        matches!(sent.delivery, NoteDelivery::Sent(_)),
        "{:?}",
        sent.delivery
    );
    assert_eq!(h.delivered().len(), 1);
}

#[tokio::test]
async fn ui_pick_images_are_checked_and_reach_the_agent() {
    let h = pick_harness().await;
    let png = small_png(7);
    let image: PickImageRef = read(h.raw(image_upload("i1", "image/png", png.clone())).await).await;
    assert_eq!(image.media.content_type, "image/png");
    assert_eq!((image.media.width, image.media.height), (16, 16));
    assert_eq!(image.media.size_bytes as usize, png.len());
    let again: PickImageRef = read(h.raw(image_upload("i1", "image/png", png.clone())).await).await;
    assert_eq!(again, image);
    // 同じ鍵で別の画像は送れない。
    error(
        h.raw(image_upload("i1", "image/png", small_png(8))).await,
        ApiErrorKind::Conflict,
    )
    .await;
    for (content_type, body) in [
        ("image/png", b"not an image".to_vec()),
        ("image/jpeg", png.clone()),
    ] {
        error(
            h.raw(image_upload("bad", content_type, body)).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    too_large(
        h.raw(image_upload(
            "bad",
            "image/png",
            vec![0; MAX_IMAGE_BYTES as usize + 1],
        ))
        .await,
    )
    .await;

    let response = h.get(&format!("/v2/ui-pick-images/{}", image.id.0)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(bytes(response).await, png);
    error(
        h.get("/v2/ui-pick-images/pi-none").await,
        ApiErrorKind::NotFound,
    )
    .await;

    let mut request = note_request("n1");
    let mut claimed = image.clone();
    // 種類と大きさは、要求の値ではなく保存した画像から入れる。
    claimed.media.width = 9_999;
    claimed.media.content_type = "text/html".into();
    request.pick.image = Some(claimed);
    let note: UiNote = read(h.post("/v2/projects/p/ui-notes", &request).await).await;
    assert_eq!(note.pick.image, Some(image));
    let delivered = h.delivered();
    assert_eq!(delivered.len(), 1);
    assert!(
        delivered[0]
            .0
            .ends_with(&format!("（指示メモ {}。画像 1 枚つき）", note.id.0))
    );
    assert_eq!(
        delivered[0].1,
        [ImageInput {
            media_type: "image/png".into(),
            bytes: png,
        }]
    );
}

#[tokio::test]
async fn ui_pick_context_follows_the_enabled_mods() {
    let h = two_project_harness().await;
    let none = PickContext {
        project: None,
        project_name: None,
        destinations: vec![],
    };
    let owner = |id: &str, name: &str| PickContext {
        project: Some(ProjectId(id.into())),
        project_name: Some(name.into()),
        destinations: vec![DestinationOption {
            channel: ChannelRef::Project(ProjectId(id.into())),
            label: format!("{name} の bot"),
            unavailable: None,
        }],
    };
    assert_eq!(h.pick_context(DECK_PAGE).await, owner("p", "P"));
    assert_eq!(h.pick_context(OTHER_PAGE).await, none);
    assert_eq!(h.pick_context("file:///web/p").await, none);

    // 同じ画面の指定は、2つの企画で有効にできない。
    let deck = pick_mod(true, vec![PageMatch::DeckWeb]);
    error(h.set_pick_mod("q", &deck).await, ApiErrorKind::Conflict).await;
    let off = pick_mod(false, vec![PageMatch::DeckWeb]);
    let _: ProjectMod = read(h.set_pick_mod("p", &off).await).await;
    assert_eq!(h.pick_context(DECK_PAGE).await, none);
    let _: ProjectMod = read(h.set_pick_mod("q", &deck).await).await;
    assert_eq!(h.pick_context(DECK_PAGE).await, owner("q", "Q"));

    // オリジンが一致する `Url` は、パスの先頭の長さによらず `DeckWeb` より先になる。
    for prefix in ["/", "/web", "/web/", "/web/p"] {
        let url = pick_mod(true, vec![url_page("http://127.0.0.1:18765", prefix)]);
        let _: ProjectMod = read(h.set_pick_mod("p", &url).await).await;
        assert_eq!(h.pick_context(DECK_PAGE).await, owner("p", "P"), "{prefix}");
        // `Url` はオリジンが違えば当てはまらず、`DeckWeb` はどのオリジンでも当てはまる。
        let elsewhere = "http://localhost:8080/web/p";
        assert_eq!(h.pick_context(elsewhere).await, owner("q", "Q"));
    }
    // パスの先頭は区切りの単位で比べるので、`/we` は `/web/p` に当てはまらない。
    let url = pick_mod(true, vec![url_page("http://127.0.0.1:18765", "/we")]);
    let _: ProjectMod = read(h.set_pick_mod("p", &url).await).await;
    assert_eq!(h.pick_context(DECK_PAGE).await, owner("q", "Q"));

    let listed: ProjectModList = read(h.get("/v2/projects/p/mods").await).await;
    assert_eq!(listed.mods.len(), 1);
    error(
        h.get("/v2/projects/none/mods").await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(h.set_pick_mod("none", &deck).await, ApiErrorKind::NotFound).await;
    error(
        h.set_pick_mod(
            "p",
            &pick_mod(true, vec![url_page("http://a.example", "x")]),
        )
        .await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.set_pick_mod("p", &pick_mod(true, vec![url_page("a.example", "/")]))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
}

#[tokio::test]
async fn failed_ui_notes_stay_and_can_be_resent() {
    let h = pick_harness().await;
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let note: UiNote = read(h.post("/v2/projects/p/ui-notes", &note_request("n1")).await).await;
    let NoteDelivery::Failed(failed) = &note.delivery else {
        panic!("{:?}", note.delivery);
    };
    assert!(failed.error.contains("台本の失敗"), "{}", failed.error);
    assert_eq!(h.ui_notes().await, std::slice::from_ref(&note));
    assert_eq!(h.delivered(), []);

    h.runtime.0.lock().unwrap().fake.fail_start = false;
    let path = format!("/v2/ui-notes/{}/resend", note.id.0);
    let sent: UiNote = read(h.post(&path, &resend("r1")).await).await;
    assert!(
        matches!(sent.delivery, NoteDelivery::Sent(_)),
        "{:?}",
        sent.delivery
    );
    assert_eq!(h.delivered().len(), 1);
    // 同じ鍵の再送では、もう一度は届かない。
    let again: UiNote = read(h.post(&path, &resend("r1")).await).await;
    assert_eq!(again, sent);
    assert_eq!(h.delivered().len(), 1);
    assert_eq!(h.ui_notes().await, [sent]);
}

fn make_issue(k: &str) -> CreateUiNoteIssueRequest {
    CreateUiNoteIssueRequest {
        idempotency_key: key(k),
    }
}

#[tokio::test]
async fn ui_note_becomes_one_issue_without_going_through_the_dot() {
    let h = pick_harness().await;
    // 届かなかった指示メモからも作れる。
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let note: UiNote = read(h.post("/v2/projects/p/ui-notes", &note_request("n1")).await).await;
    assert!(matches!(note.delivery, NoteDelivery::Failed(_)));
    assert_eq!(note.issue, None);
    let path = format!("/v2/ui-notes/{}/issue", note.id.0);

    let made: UiNote = read(h.post(&path, &make_issue("i1")).await).await;
    let issue = made.issue.clone().expect("Issue ができる");
    assert_eq!(issue.number, IssueNumber(FIRST_NUMBER as u32));
    assert_eq!(made.delivery, note.delivery);
    {
        let github = h.github.state();
        assert_eq!(github.issues.len(), 1);
        let body = &github.issues[0];
        assert!(body.contains("### 指示\n余白を詰める"), "{body}");
        assert!(
            body.contains(&format!("<!-- project-deck-ui-note: {} -->", note.id.0)),
            "{body}"
        );
        let title = github
            .calls
            .iter()
            .flatten()
            .find_map(|arg| arg.strip_prefix("title="))
            .expect("題を付けて作る");
        assert_eq!(title, "UI pick：余白を詰める");
    }
    // dot には何も送らない。
    assert_eq!(h.delivered(), []);
    assert_eq!(h.ui_notes().await, std::slice::from_ref(&made));

    // 作ってあれば、別の鍵でももう1つは作らない。
    let again: UiNote = read(h.post(&path, &make_issue("i2")).await).await;
    assert_eq!(again, made);
    assert_eq!(h.github.state().issues.len(), 1);

    let missing = "/v2/ui-notes/un-none/issue";
    error(
        h.post(missing, &make_issue("i3")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn ui_note_issue_is_found_again_after_a_lost_response() {
    let h = pick_harness().await;
    let note: UiNote = read(h.post("/v2/projects/p/ui-notes", &note_request("n1")).await).await;
    let path = format!("/v2/ui-notes/{}/issue", note.id.0);
    {
        let mut github = h.github.state();
        github.fail_create = true;
        github.created_anyway = true;
    }
    error(
        h.post(&path, &make_issue("i1")).await,
        ApiErrorKind::Upstream,
    )
    .await;
    assert_eq!(h.ui_notes().await[0].issue, None);

    h.github.state().fail_create = false;
    // 同じ鍵で押し直しても、できていた Issue を引き取る。
    let made: UiNote = read(h.post(&path, &make_issue("i1")).await).await;
    assert_eq!(made.issue.unwrap().number, IssueNumber(FIRST_NUMBER as u32));
    assert_eq!(h.github.state().issues.len(), 1);

    // 書き込みの決まりは指示メモの作成と同じ。
    let body = serde_json::to_vec(&make_issue("i4")).unwrap();
    let plain = pick_post(&path, None, "text/plain", body.clone());
    assert_eq!(
        h.raw(plain).await.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let other = pick_post(&path, Some("https://example.com"), "application/json", body);
    error(h.raw(other).await, ApiErrorKind::Forbidden).await;
}

fn session_on_track(role: SessionRole, track: &TrackId, k: &str) -> StartSessionRequest {
    StartSessionRequest {
        target: BindingTarget::Track(track.clone()),
        ..start_request(role, k)
    }
}

pub(crate) fn to_track(k: &str, track: &TrackId) -> CreateUiNoteRequest {
    CreateUiNoteRequest {
        destination: ChannelRef::Track(track.clone()),
        ..note_request(k)
    }
}

#[tokio::test]
async fn ui_note_goes_to_the_latest_work_session_of_the_track() {
    let h = pick_harness().await;
    let track: Track = read(h.post("/v2/tracks", &new_track("余白", vec![], "t1")).await).await;
    let idle: Track = read(h.post("/v2/tracks", &new_track("別", vec![], "t2")).await).await;
    // 会話用のセッションは、Track に紐づいていても送り先にしない。
    let chat = session_on_track(SessionRole::Chat, &track.id, "c");
    read::<SessionResponse>(h.post("/v2/sessions", &chat).await).await;

    let unavailable = Some("この Track で動いている作業セッションがない".to_owned());
    let context = h.pick_context(DECK_PAGE).await;
    // 先頭は企画の dot。どの Track にも作業セッションがない。
    assert_eq!(
        context.destinations[0].channel,
        ChannelRef::Project(ProjectId("p".into()))
    );
    assert!(context.destinations.len() >= 3);
    assert!(
        context.destinations[1..]
            .iter()
            .all(|d| d.unavailable == unavailable)
    );

    // 作業セッションがなければ、新しく起動せずに送れなかったことを残す。
    let starts = h.runtime.calls().len();
    let note: UiNote = read(
        h.post("/v2/projects/p/ui-notes", &to_track("n1", &track.id))
            .await,
    )
    .await;
    assert_eq!(note.destination, ChannelRef::Track(track.id.clone()));
    let NoteDelivery::Failed(failed) = &note.delivery else {
        panic!("{:?}", note.delivery);
    };
    assert_eq!(Some(&failed.error), unavailable.as_ref());
    assert_eq!(h.runtime.calls().len(), starts);

    // 作業セッションが2つあれば、最後の観測が新しいほうへ送る。
    let first = h
        .post(
            "/v2/sessions",
            &session_on_track(SessionRole::Work, &track.id, "w1"),
        )
        .await;
    let first = read::<SessionResponse>(first).await.session.id;
    h.clock.0.store(T0 + 10, Ordering::SeqCst);
    let second = h
        .post(
            "/v2/sessions",
            &session_on_track(SessionRole::Work, &track.id, "w2"),
        )
        .await;
    let second = read::<SessionResponse>(second).await.session.id;

    let context = h.pick_context(DECK_PAGE).await;
    let option = |channel: &ChannelRef| {
        context
            .destinations
            .iter()
            .find(|d| &d.channel == channel)
            .cloned()
            .unwrap()
    };
    // 送れる Track を、送れない Track より先に並べる。
    assert_eq!(
        context.destinations[1].channel,
        ChannelRef::Track(track.id.clone())
    );
    let ready = option(&ChannelRef::Track(track.id.clone()));
    assert_eq!(ready.label, "Track「余白」の作業セッション");
    assert_eq!(ready.unavailable, None);
    assert_eq!(
        option(&ChannelRef::Track(idle.id.clone())).unavailable,
        unavailable
    );

    // 送り直しでは、そのときの作業セッションを選び直す。
    let path = format!("/v2/ui-notes/{}/resend", note.id.0);
    let sent: UiNote = read(h.post(&path, &resend("r1")).await).await;
    let NoteSent { session, .. } = match &sent.delivery {
        NoteDelivery::Sent(sent) => sent.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(session, second);
    let delivered = h.delivered();
    assert_eq!(delivered.len(), 1);
    assert!(
        delivered[0]
            .0
            .ends_with(&format!("（指示メモ {}）", note.id.0))
    );
    // dot は作らない。
    error(
        h.get("/v2/coordinators/project-p").await,
        ApiErrorKind::NotFound,
    )
    .await;

    // 新しいほうを閉じると、残った作業セッションへ送る。
    read::<SessionResponse>(
        h.post(&format!("/v2/sessions/{}/close", second.0), &())
            .await,
    )
    .await;
    let note: UiNote = read(
        h.post("/v2/projects/p/ui-notes", &to_track("n2", &track.id))
            .await,
    )
    .await;
    assert!(
        matches!(&note.delivery, NoteDelivery::Sent(sent) if sent.session == first),
        "{:?}",
        note.delivery
    );
}

/// 指示メモは、作業しているのが Codex でも、その順番待ちに入れる。渡せない画像は、わけを言って断る。版の切り替えの準備中は
/// 断り、もう終わる Codex は選ばない。どれも、行を残さない（#90）。
#[tokio::test]
async fn ui_note_reaches_a_codex_that_goes_on() {
    let h = pick_harness().await;
    let app = "http://app.example:3000";
    let pages = pick_mod(true, vec![PageMatch::DeckWeb, url_page(app, "/works")]);
    let _: ProjectMod = read(h.set_pick_mod("p", &pages).await).await;
    let track: Track = read(h.post("/v2/tracks", &new_track("余白", vec![], "t1")).await).await;
    let mut ids = Vec::new();
    for k in ["claude", "codex"] {
        h.advance(10);
        let start = session_on_track(SessionRole::Work, &track.id, k);
        let started: SessionResponse = read(h.post("/v2/sessions", &start).await).await;
        ids.push(started.session.id);
    }
    let become_codex = |state| h.emit(vec![crate::codex_messages::as_codex(&ids[1], state)]);
    become_codex(SessionState::Idle);
    let post = async |k: &str, image: Option<&PickImageRef>| {
        let mut request = to_track(k, &track.id);
        request.pick.page.url = format!("{app}/works/1");
        request.pick.image = image.cloned();
        let note: UiNote = read(h.post("/v2/projects/p/ui-notes", &request).await).await;
        note
    };
    let why = |note: &UiNote| match &note.delivery {
        NoteDelivery::Failed(failed) => failed.error.clone(),
        NoteDelivery::Sent(sent) => panic!("{sent:?}"),
    };
    let sent_to = |note: UiNote| match note.delivery {
        NoteDelivery::Sent(sent) => sent.session,
        NoteDelivery::Failed(failed) => panic!("{failed:?}"),
    };

    let upload = image_upload("i1", "image/png", small_png(7));
    let image: PickImageRef = read(h.raw(upload).await).await;
    let refused = post("image", Some(&image)).await;
    assert!(why(&refused).contains("画像を外して送り直す"));
    h.service.start_drain(600, false).unwrap();
    let error = why(&post("drain", None).await);
    assert!(error.contains("版の切り替え"), "{error}");
    read::<serde_json::Value>(h.delete(deck_service::DRAIN_PATH).await).await;
    assert!(h.session_queue(&ids[1]).await.is_empty());

    assert_eq!(sent_to(post("text", None).await), ids[1]);
    let queued = h.session_queue(&ids[1]).await;
    assert!(queued.len() == 1 && queued[0].contains("余白を詰める"));

    become_codex(SessionState::Interrupted);
    assert_eq!(sent_to(post("other", None).await), ids[0]);
    h.service.close_session(&ids[0]).unwrap();
    let place = ChannelRef::Track(track.id.clone());
    let context = h.pick_context(DECK_PAGE).await;
    let mut shown = context.destinations.iter();
    let shown = shown.find(|d| d.channel == place).unwrap();
    assert!(shown.unavailable.is_some());
    assert_eq!(h.session_queue(&ids[1]).await.len(), 1);

    // 画像のわけは、トークンのない画面にも見せる。
    become_codex(SessionState::Idle);
    let token = deck_service::ApiToken::new(&api_token()).unwrap();
    h.service.enable_api_token(token).unwrap();
    let calls = PickCalls { app: app.into() };
    let again = calls.resend(&refused.id.0, "again", app);
    let again: UiNote = read(h.raw(again).await).await;
    assert_eq!(why(&again), why(&refused));
}

#[tokio::test]
async fn ui_note_to_a_track_must_be_an_open_track_of_the_owner() {
    let h = two_project_harness().await;
    let mut elsewhere = new_track("Q の Track", vec![], "tq");
    elsewhere.project = ProjectId("q".into());
    let elsewhere: Track = read(h.post("/v2/tracks", &elsewhere).await).await;
    let mut archived: Track = read(
        h.post("/v2/tracks", &new_track("しまった", vec![], "ta"))
            .await,
    )
    .await;
    archived.archived_at = Some(at(T0));
    h.emit(vec![DeckEvent::TrackUpdated(archived.clone())]);

    for (k, track) in [
        ("n1", elsewhere.id.clone()),
        ("n2", archived.id.clone()),
        ("n3", TrackId("none".into())),
    ] {
        let response = h
            .post("/v2/projects/p/ui-notes", &to_track(k, &track))
            .await;
        error(response, ApiErrorKind::Invalid).await;
    }
    assert_eq!(h.ui_notes().await, []);
    // しまった Track と、ほかの企画の Track は候補に出さない。
    let context = h.pick_context(DECK_PAGE).await;
    for track in [&elsewhere.id, &archived.id] {
        let channel = ChannelRef::Track(track.clone());
        assert!(context.destinations.iter().all(|d| d.channel != channel));
    }
}

/// 別のオリジンのページから送る要求（`Host` はこのサービス）。
fn cross(method: &str, path: &str, origin: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1:18765")
        .header(header::ORIGIN, origin)
}

fn allowed_origin(response: &Response) -> Option<&str> {
    response
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .map(|v| v.to_str().unwrap())
}

/// 別のオリジンの画面には、mod にあるオリジンにだけ、画面が使うルートの CORS を開ける。
#[tokio::test]
async fn ui_pick_opens_cors_only_to_the_mod_origins() {
    let h = two_project_harness().await;
    let app = "http://app.example:3000";
    let q_origin = "http://q.example";
    let evil = "http://evil.example";
    let p_pages = vec![PageMatch::DeckWeb, url_page(app, "/works")];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, p_pages)).await).await;
    let q_pages = pick_mod(true, vec![url_page(q_origin, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("q", &q_pages).await).await;

    // 事前の確認。手元のネットワークへの確認（Private Network Access）にも答える。
    let preflight = |origin: &str| {
        cross("OPTIONS", "/v2/projects/p/ui-notes", origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
            .header("access-control-request-private-network", "true")
            .body(Body::empty())
            .unwrap()
    };
    let ok = h.raw(preflight(app)).await;
    assert_eq!(ok.status(), StatusCode::NO_CONTENT);
    assert_eq!(allowed_origin(&ok), Some(app));
    let headers = ok.headers();
    assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_METHODS], "GET, POST");
    assert_eq!(
        headers[header::ACCESS_CONTROL_ALLOW_HEADERS],
        "content-type"
    );
    assert_eq!(headers["access-control-allow-private-network"], "true");
    assert_eq!(headers[header::VARY], "origin");
    assert_eq!(allowed_origin(&h.raw(preflight(evil)).await), None);

    // 画面の持ち主を聞く。名前も返す（別のオリジンの画面は企画の一覧を持たない）。
    let context = |origin: &str| {
        let path = format!("/v2/ui-pick/context?url={app}/works/1");
        cross("GET", &path, origin).body(Body::empty()).unwrap()
    };
    let response = h.raw(context(app)).await;
    assert_eq!(allowed_origin(&response), Some(app));
    let read_context: PickContext = read(response).await;
    assert_eq!(read_context.project, Some(ProjectId("p".into())));
    assert_eq!(read_context.project_name.as_deref(), Some("P"));
    assert_eq!(allowed_origin(&h.raw(context(evil)).await), None);

    // 書き込みを断ったときも、ページが理由を読めるよう許しを付ける。
    let mut note = note_request("a");
    note.pick.page.url = format!("{app}/works/1");
    let body = serde_json::to_vec(&note).unwrap();
    let create = |origin: &str| {
        cross("POST", "/v2/projects/p/ui-notes", origin)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.clone()))
            .unwrap()
    };
    let refused = h.raw(create(q_origin)).await;
    assert_eq!(allowed_origin(&refused), Some(q_origin));
    error(refused, ApiErrorKind::Forbidden).await;
    let made = h.raw(create(app)).await;
    assert_eq!(allowed_origin(&made), Some(app));
    let note: UiNote = read(made).await;

    // Issue を作るボタンも、指示を出した画面のオリジンから押せる。
    let issue = |origin: &str| {
        let path = format!("/v2/ui-notes/{}/issue", note.id.0);
        cross("POST", &path, origin)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&make_issue("i")).unwrap()))
            .unwrap()
    };
    error(h.raw(issue(q_origin)).await, ApiErrorKind::Forbidden).await;
    let with_issue: UiNote = read(h.raw(issue(app)).await).await;
    assert!(with_issue.issue.is_some());

    // UI pick の外のルートには開けない。
    let state = h
        .raw(cross("GET", "/v2/state", app).body(Body::empty()).unwrap())
        .await;
    assert_eq!(allowed_origin(&state), None);
    let notes = cross("GET", "/v2/projects/p/ui-notes", app);
    let notes = h.raw(notes.body(Body::empty()).unwrap()).await;
    assert_eq!(allowed_origin(&notes), None);
    let list = cross("OPTIONS", "/v2/projects/p/ui-notes", app)
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
        .body(Body::empty())
        .unwrap();
    assert_eq!(allowed_origin(&h.raw(list).await), None);
}

/// 配り物は `/web/pick/` の下だけを、mod にあるオリジンに開ける。
#[tokio::test]
async fn ui_pick_bundle_is_shared_only_with_the_mod_origins() {
    let h = pick_harness().await;
    let app = "http://app.example:3000";
    let pages = pick_mod(true, vec![PageMatch::DeckWeb, url_page(app, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("p", &pages).await).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("web/pick")).unwrap();
    std::fs::write(dir.path().join("web/pick/loader.js"), "start()").unwrap();
    std::fs::write(dir.path().join("web/index.html"), "deck").unwrap();
    let web = router_with_web(h.service.clone(), Some(dir.path().into()));
    let call = |path: &str, origin: &str| {
        let request = cross("GET", path, origin).body(Body::empty()).unwrap();
        let web = web.clone();
        async move { web.oneshot(request).await.unwrap() }
    };

    let loader = call("/web/pick/loader.js", app).await;
    assert_eq!(loader.status(), StatusCode::OK);
    assert_eq!(allowed_origin(&loader), Some(app));
    let evil = call("/web/pick/loader.js", "http://evil.example").await;
    assert_eq!(allowed_origin(&evil), None);
    assert_eq!(allowed_origin(&call("/web/index.html", app).await), None);
}

fn api_token() -> String {
    "0123456789abcdef".repeat(4)
}

/// 作っているアプリを中継する入口のオリジンは、企画の mod に書いてあっても、例外に入れない（#102）。
#[tokio::test]
async fn the_preview_entry_is_never_a_mod_origin() {
    let h = harness();
    let entry = "http://127.0.0.1:28767";
    let pages = vec![url_page(entry, "/")];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, pages)).await).await;
    let upload = || {
        let path = "/v2/projects/p/ui-pick-images?idempotency_key=i";
        pick_post(path, Some(entry), "image/png", small_png(0))
    };
    let before = h.raw(upload()).await;
    assert_eq!(before.status(), StatusCode::OK);
    h.service
        .enable_preview_proxy(deck_service::PreviewConfig {
            bind: "127.0.0.1:28767".parse().unwrap(),
            public_port: None,
            public_origin: None,
        })
        .unwrap();
    let after = h.raw(upload()).await;
    assert_eq!(after.status(), StatusCode::FORBIDDEN);
    assert_eq!(allowed_origin(&after), None);
}

/// トークンを設定しても、UI pick の4つの POST だけは、そのルートの企画の mod にあるオリジンから
/// なら、トークンなしで受ける（#108）。ほかはこれまでどおりトークンが要る。
#[tokio::test]
async fn ui_pick_writes_from_a_mod_origin_need_no_token() {
    let h = two_project_harness().await;
    let app = "http://app.example:3000";
    let q_origin = "http://q.example";
    let p_pages = vec![PageMatch::DeckWeb, url_page(app, "/works")];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, p_pages)).await).await;
    let q_pages = pick_mod(true, vec![url_page(q_origin, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("q", &q_pages).await).await;
    h.service
        .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let bearer = format!("Bearer {}", api_token());

    let upload = |origin: Option<&str>| {
        let path = "/v2/projects/p/ui-pick-images?idempotency_key=i";
        pick_post(path, origin, "image/png", small_png(0))
    };
    let create = |k: &str, origin: Option<&str>| {
        let mut note = note_request(k);
        note.pick.page.url = format!("{app}/works/1");
        let body = serde_json::to_vec(&note).unwrap();
        pick_post("/v2/projects/p/ui-notes", origin, "application/json", body)
    };
    let resend_from = |note: &UiNoteId, k: &str, origin: Option<&str>| {
        let path = format!("/v2/ui-notes/{}/resend", note.0);
        let body = serde_json::to_vec(&resend(k)).unwrap();
        pick_post(&path, origin, "application/json", body)
    };
    let issue_from = |note: &UiNoteId, k: &str, origin: Option<&str>| {
        let path = format!("/v2/ui-notes/{}/issue", note.0);
        let body = serde_json::to_vec(&make_issue(k)).unwrap();
        pick_post(&path, origin, "application/json", body)
    };
    let unauthorized = |response: Response| {
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
        assert!(!response.headers().contains_key(REV_HEADER));
    };

    // 事前の確認は、トークンなしで mod のオリジンに開ける。
    let preflight = cross("OPTIONS", "/v2/projects/p/ui-notes", app)
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
        .body(Body::empty())
        .unwrap();
    let preflight = h.raw(preflight).await;
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(allowed_origin(&preflight), Some(app));
    assert!(!preflight.headers().contains_key(REV_HEADER));

    // mod のオリジンからは、4つともトークンなしで通る。応答に版番号は付けない。
    let response = h.raw(upload(Some(app))).await;
    assert_eq!(allowed_origin(&response), Some(app));
    assert!(!response.headers().contains_key(REV_HEADER));
    let _: PickImageRef = read(response).await;
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let response = h.raw(create("a", Some(app))).await;
    assert_eq!(allowed_origin(&response), Some(app));
    assert!(!response.headers().contains_key(REV_HEADER));
    let note: UiNote = read(response).await;
    assert!(matches!(note.delivery, NoteDelivery::Failed(_)));
    h.runtime.0.lock().unwrap().fake.fail_start = false;
    let response = h.raw(resend_from(&note.id, "r1", Some(app))).await;
    assert!(!response.headers().contains_key(REV_HEADER));
    let sent: UiNote = read(response).await;
    assert!(
        matches!(sent.delivery, NoteDelivery::Sent(_)),
        "{:?}",
        sent.delivery
    );
    let response = h.raw(issue_from(&note.id, "i1", Some(app))).await;
    assert!(!response.headers().contains_key(REV_HEADER));
    let with_issue: UiNote = read(response).await;
    assert!(with_issue.issue.is_some());

    // ほかのオリジン（別の企画の mod、前や後ろだけ合うもの、`null`、同じオリジン）と、
    // `Origin` のない要求は、トークンがなければ 401。
    let refused: [Option<&str>; 8] = [
        None,
        Some("null"),
        Some("http://evil.example"),
        Some(q_origin),
        Some("http://app.example"),
        Some("http://app.example:30000"),
        Some("https://app.example:3000"),
        Some("http://127.0.0.1:18765"),
    ];
    for origin in refused {
        unauthorized(h.raw(upload(origin)).await);
        unauthorized(h.raw(create("b", origin)).await);
        unauthorized(h.raw(resend_from(&note.id, "r2", origin)).await);
        unauthorized(h.raw(issue_from(&note.id, "i2", origin)).await);
    }
    // 知らない指示メモは、mod のオリジンからでも 401（あるかどうかを見せない）。
    let missing = UiNoteId("un-none".into());
    unauthorized(h.raw(resend_from(&missing, "r3", Some(app))).await);
    unauthorized(h.raw(issue_from(&missing, "i3", Some(app))).await);

    // 断るのは本文を読む前。
    let read_bytes = Arc::new(AtomicUsize::new(0));
    let request = Request::post("/v2/projects/p/ui-pick-images?idempotency_key=c")
        .header(header::HOST, "127.0.0.1:18765")
        .header(header::ORIGIN, "http://evil.example")
        .header(header::CONTENT_TYPE, "image/png")
        .header(header::TRANSFER_ENCODING, "chunked")
        .body(chunked_body(1024 * 1024, read_bytes.clone()))
        .unwrap();
    unauthorized(h.raw(request).await);
    assert_eq!(read_bytes.load(Ordering::SeqCst), 0);

    // 通したあとも、本文の種類と上限はこれまでどおり確かめる。
    let plain = pick_post(
        "/v2/projects/p/ui-notes",
        Some(app),
        "text/plain",
        Vec::new(),
    );
    unsupported(h.raw(plain).await).await;
    let huge = pick_post(
        "/v2/projects/p/ui-pick-images?idempotency_key=h",
        Some(app),
        "image/png",
        vec![0; MAX_IMAGE_BYTES as usize + 1],
    );
    too_large(h.raw(huge).await).await;

    // ほかのルートとメソッドは、mod のオリジンからでもトークンが要る（文脈の GET は、ほかの
    // オリジンのページを聞いたとき）。
    for (method, path) in [
        ("GET", "/v2/ui-pick/context?url=http://q.example/x"),
        (
            "HEAD",
            "/v2/ui-pick/context?url=http://app.example:3000/works/1",
        ),
        ("GET", "/v2/projects/p/ui-notes"),
        ("GET", "/v2/state"),
        ("GET", "/v2/ui-pick-images/pi-none"),
    ] {
        let request = cross(method, path, app).body(Body::empty()).unwrap();
        unauthorized(h.raw(request).await);
    }
    for (path, body) in [
        (
            "/v2/projects/p/mods".to_string(),
            serde_json::to_vec(&pick_mod(false, vec![PageMatch::DeckWeb])).unwrap(),
        ),
        (
            "/v2/projects/q/ui-notes".to_string(),
            serde_json::to_vec(&note_request("q")).unwrap(),
        ),
        ("/v2/ideas".to_string(), br#"{"text":"x"}"#.to_vec()),
    ] {
        unauthorized(
            h.raw(pick_post(&path, Some(app), "application/json", body))
                .await,
        );
    }
    assert_eq!(h.github.state().issues.len(), 1);
    assert_eq!(h.delivered().len(), 1);

    // トークンを付ければ、これまでどおり通り、版番号も付く。
    let mut request = create("c", Some(app));
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, bearer.parse().unwrap());
    let response = h.raw(request).await;
    assert!(response.headers().contains_key(REV_HEADER));
    let _: UiNote = read(response).await;
    let mut request = create("d", Some("http://evil.example"));
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, bearer.parse().unwrap());
    // トークンがあっても、別のサイトのページからの書き込みは `check_origin` が断る。
    error(h.raw(request).await, ApiErrorKind::Forbidden).await;
    let state = Request::get("/v2/state")
        .header(header::AUTHORIZATION, bearer)
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.raw(state).await.status(), StatusCode::OK);
}

/// トークンのない要求への 401（版番号を付けない）。
fn assert_unauthorized(response: Response) {
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
    assert!(!response.headers().contains_key(REV_HEADER));
}

/// 要求にトークンを付ける。
fn with_token(mut request: Request<Body>) -> Request<Body> {
    let bearer = format!("Bearer {}", api_token());
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, bearer.parse().unwrap());
    request
}

/// 失敗の応答の本文を読む。
async fn failure(response: Response, kind: ApiErrorKind) -> ApiError {
    assert_eq!(response.status().as_u16(), kind.http_status());
    let error: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
    assert_eq!(error.kind, kind, "{}", error.message);
    error
}

/// UI pick の4つの POST を、トークンを付けずに組み立てる。
struct PickCalls {
    app: String,
}

impl PickCalls {
    fn upload(&self, project: &str, k: &str, origin: &str) -> Request<Body> {
        let path = format!("/v2/projects/{project}/ui-pick-images?idempotency_key={k}");
        pick_post(&path, Some(origin), "image/png", small_png(0))
    }

    fn create(&self, project: &str, k: &str, origin: &str, page: &str) -> Request<Body> {
        let mut note = note_request(k);
        note.pick.page.url = page.into();
        note.destination = ChannelRef::Project(ProjectId(project.into()));
        let body = serde_json::to_vec(&note).unwrap();
        let path = format!("/v2/projects/{project}/ui-notes");
        pick_post(&path, Some(origin), "application/json", body)
    }

    fn create_on_app(&self, k: &str) -> Request<Body> {
        self.create("p", k, &self.app, &format!("{}/works/1", self.app))
    }

    fn resend(&self, note: &str, k: &str, origin: &str) -> Request<Body> {
        let path = format!("/v2/ui-notes/{note}/resend");
        let body = serde_json::to_vec(&resend(k)).unwrap();
        pick_post(&path, Some(origin), "application/json", body)
    }

    fn issue(&self, note: &str, k: &str, origin: &str) -> Request<Body> {
        let path = format!("/v2/ui-notes/{note}/issue");
        let body = serde_json::to_vec(&make_issue(k)).unwrap();
        pick_post(&path, Some(origin), "application/json", body)
    }
}

/// トークンを付けて、企画の mod を書き換える。
async fn set_mod_with_token(h: &Harness, project: &str, request: &SetProjectModRequest) {
    let path = format!("/v2/projects/{project}/mods");
    let body = serde_json::to_vec(request).unwrap();
    let request = with_token(pick_post(&path, None, "application/json", body));
    let _: ProjectMod = read(h.raw(request).await).await;
}

/// トークンなしで通すのは、指示メモを作った画面のオリジンが、今も企画の有効な mod にあるときだけ
/// （#108）。同じ企画の mod にある別のオリジンからの送り直しと Issue、無効にした mod、mod から
/// 外したオリジンは 401。
#[tokio::test]
async fn ui_pick_without_a_token_needs_the_creating_origin_in_an_enabled_mod() {
    let h = two_project_harness().await;
    let app = "http://app.example:3000";
    let two = "http://two.example:4000";
    let both = vec![
        PageMatch::DeckWeb,
        url_page(app, "/works"),
        url_page(two, "/"),
    ];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, both.clone())).await).await;
    h.service
        .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let calls = PickCalls { app: app.into() };

    // 送れなかった指示メモを、2つのオリジンから1つずつ作る。
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let on_app: UiNote = read(h.raw(calls.create_on_app("a")).await).await;
    let on_two: UiNote = read(
        h.raw(calls.create("p", "b", two, &format!("{two}/x")))
            .await,
    )
    .await;
    assert!(matches!(on_app.delivery, NoteDelivery::Failed(_)));
    h.runtime.0.lock().unwrap().fake.fail_start = false;

    // 同じ企画の mod にあっても、作った画面と別のオリジンからは、送り直しも Issue も 401。
    assert_unauthorized(h.raw(calls.resend(&on_app.id.0, "r1", two)).await);
    assert_unauthorized(h.raw(calls.issue(&on_app.id.0, "i1", two)).await);
    assert_unauthorized(h.raw(calls.resend(&on_two.id.0, "r2", app)).await);
    assert_unauthorized(h.raw(calls.issue(&on_two.id.0, "i2", app)).await);
    assert_eq!(h.delivered().len(), 0);
    assert_eq!(h.github.state().issues.len(), 0);

    // mod を無効にすると、どのオリジンからも4つとも 401。
    set_mod_with_token(&h, "p", &pick_mod(false, both)).await;
    for origin in [app, two] {
        assert_unauthorized(h.raw(calls.upload("p", "u1", origin)).await);
        let page = format!("{origin}/works/1");
        assert_unauthorized(h.raw(calls.create("p", "c1", origin, &page)).await);
    }
    assert_unauthorized(h.raw(calls.resend(&on_app.id.0, "r3", app)).await);
    assert_unauthorized(h.raw(calls.issue(&on_app.id.0, "i3", app)).await);
    assert_unauthorized(h.raw(calls.resend(&on_two.id.0, "r4", two)).await);
    assert_unauthorized(h.raw(calls.issue(&on_two.id.0, "i4", two)).await);

    // 有効に戻しても、mod から外したオリジンは 401。残したオリジンは通る。
    let only_two = vec![PageMatch::DeckWeb, url_page(two, "/")];
    set_mod_with_token(&h, "p", &pick_mod(true, only_two)).await;
    assert_unauthorized(h.raw(calls.upload("p", "u2", app)).await);
    assert_unauthorized(h.raw(calls.create_on_app("c2")).await);
    assert_unauthorized(h.raw(calls.resend(&on_app.id.0, "r5", app)).await);
    assert_unauthorized(h.raw(calls.issue(&on_app.id.0, "i5", app)).await);
    assert_eq!(h.delivered().len(), 0);
    assert_eq!(h.github.state().issues.len(), 0);
    let sent: UiNote = read(h.raw(calls.resend(&on_two.id.0, "r6", two)).await).await;
    assert!(matches!(sent.delivery, NoteDelivery::Sent(_)));
    let _: PickImageRef = read(h.raw(calls.upload("p", "u3", two)).await).await;
}

/// 外した企画の mod の画面からは、トークンなしでは何もできず、企画の名前も Track の題も返さない。足し直すと、前の設定で
/// そのまま使える（#2166）。
#[tokio::test]
async fn a_page_of_a_removed_project_is_a_stranger_until_the_project_is_back() {
    let h = pick_harness().await;
    let app = "http://app.example:3000";
    let calls = PickCalls { app: app.into() };
    let pages = pick_mod(true, vec![url_page(app, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("p", &pages).await).await;
    // 始まったばかりの会話は、動いているものとして数えられる。
    h.advance(120);
    let dir = tempfile::tempdir().unwrap();
    register_p_as(&h, dir.path(), None);
    h.service
        .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let context = || {
        let path = format!("/v2/ui-pick/context?url={app}/works/1");
        cross("GET", &path, app).body(Body::empty()).unwrap()
    };
    let owner = async || {
        let response = h.raw(context()).await;
        assert_eq!(allowed_origin(&response), Some(app));
        read::<PickContext>(response).await.project
    };
    let p = ProjectId("p".into());
    assert_eq!(owner().await.as_ref(), Some(&p));
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let note: UiNote = read(h.raw(calls.create_on_app("a")).await).await;
    h.runtime.0.lock().unwrap().fake.fail_start = false;

    let request = RemoveProjectRequest { id: p.clone() };
    h.service.remove_project(request).unwrap();
    let launched = h.launched().len();
    for request in [
        context(),
        calls.upload("p", "u1", app),
        calls.create_on_app("b"),
        calls.resend(&note.id.0, "r1", app),
        calls.issue(&note.id.0, "i1", app),
    ] {
        let response = h.raw(request).await;
        assert_eq!(allowed_origin(&response), None);
        assert_unauthorized(response);
    }
    assert_eq!((h.launched().len(), h.delivered().len()), (launched, 0));
    assert_eq!(h.github.state().issues.len(), 0);
    // トークンのある画面から見ても、持ち主はいない。
    let seen: PickContext = read(h.raw(with_token(context())).await).await;
    assert_eq!((seen.project, seen.project_name), (None, None));

    let request = AddProjectRequest {
        id: p.clone(),
        name: "P".into(),
        repo: "o/r".into(),
        expected_login: "Deck".into(),
        clone: false,
        base: None,
    };
    h.service.add_project(request).unwrap();
    assert_eq!(owner().await, Some(p));
    let sent: UiNote = read(h.raw(calls.resend(&note.id.0, "r2", app)).await).await;
    assert!(matches!(sent.delivery, NoteDelivery::Sent(_)));
}

/// 企画の画面から来た要求は、本文を待つ間に企画を外していれば、bot も Issue も動かさない。トークンを設定していない Deck でも
/// 同じ。Deck の画面からの送り直しは通る（#2394）。
#[tokio::test]
async fn a_request_waiting_for_its_body_is_refused_once_the_project_is_removed() {
    let app = "http://app.example:3000";
    let calls = PickCalls { app: app.into() };
    let kinds = ["upload", "create", "resend", "issue", "from_deck"];
    for (kind, guarded) in kinds.iter().flat_map(|k| [(*k, true), (*k, false)]) {
        let h = pick_harness().await;
        let pages = pick_mod(true, vec![url_page(app, "/")]);
        let _: ProjectMod = read(h.set_pick_mod("p", &pages).await).await;
        h.advance(120);
        let dir = tempfile::tempdir().unwrap();
        register_p_as(&h, dir.path(), None);
        if guarded {
            h.service
                .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
                .unwrap();
        }
        h.runtime.0.lock().unwrap().fake.fail_start = true;
        let note: UiNote = read(h.raw(calls.create_on_app("a")).await).await;
        h.runtime.0.lock().unwrap().fake.fail_start = false;
        let request = match kind {
            "upload" => calls.upload("p", "u", app),
            "create" => calls.create_on_app("b"),
            "resend" => calls.resend(&note.id.0, "r", app),
            "issue" => calls.issue(&note.id.0, "i", app),
            _ => {
                let path = format!("/v2/ui-notes/{}/resend", note.id.0);
                let body = serde_json::to_vec(&resend("r")).unwrap();
                with_token(pick_post(&path, None, "application/json", body))
            }
        };
        let launched = h.launched().len();
        // 認証のあと、本文を読み始めたところで企画を外す。
        let (head, body) = request.into_parts();
        let body = bytes(Response::new(body)).await;
        let service = h.service.clone();
        let late = std::iter::once_with(move || {
            let id = ProjectId("p".into());
            service.remove_project(RemoveProjectRequest { id }).unwrap();
            Ok::<_, std::io::Error>(body)
        });
        let body = Body::from_stream(tokio_stream::iter(late));
        let response = h.raw(Request::from_parts(head, body)).await;
        let status = response.status();
        let moved = h.launched().len() - launched + h.github.state().issues.len();
        if kind == "from_deck" {
            assert_eq!((status, moved), (StatusCode::OK, 1), "{kind} {guarded}");
        } else {
            assert!(status.is_client_error(), "{kind} {guarded}: {status}");
            assert_eq!(moved, 0, "{kind} {guarded}");
        }
    }
}

/// 設定のファイルから消した企画の mod も、DB に残っていても効かない（#2166）。
#[tokio::test]
async fn a_page_of_a_project_gone_from_the_config_is_a_stranger() {
    let h = pick_harness().await;
    let app = "http://app.example:3000";
    let pages = pick_mod(true, vec![url_page(app, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("p", &pages).await).await;
    let dir = tempfile::tempdir().unwrap();
    register(&h, dir.path(), &[]);
    h.service
        .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let calls = PickCalls { app: app.into() };
    let response = h.raw(calls.create_on_app("a")).await;
    assert_eq!(allowed_origin(&response), None);
    assert_unauthorized(response);
    assert_eq!(h.launched().len(), 0);
}

/// トークンなしで通すのは、4つのルートを書いたとおりのパスに POST したときだけ。HEAD、末尾の `/`、
/// `%` で書いた ID は、mod のオリジンからでも 401（#108）。
#[tokio::test]
async fn ui_pick_without_a_token_takes_only_the_exact_paths() {
    let h = two_project_harness().await;
    let app = "http://app.example:3000";
    let pages = vec![PageMatch::DeckWeb, url_page(app, "/works")];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, pages)).await).await;
    h.service
        .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let calls = PickCalls { app: app.into() };
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let note: UiNote = read(h.raw(calls.create_on_app("a")).await).await;
    h.runtime.0.lock().unwrap().fake.fail_start = false;
    let id = &note.id.0;

    // HEAD。
    for path in [
        "/v2/projects/p/ui-pick-images?idempotency_key=h".to_string(),
        "/v2/projects/p/ui-notes".to_string(),
        format!("/v2/ui-notes/{id}/resend"),
        format!("/v2/ui-notes/{id}/issue"),
    ] {
        let request = cross("HEAD", &path, app).body(Body::empty()).unwrap();
        assert_unauthorized(h.raw(request).await);
    }

    let note_body = || {
        let mut request = note_request("t");
        request.pick.page.url = format!("{app}/works/1");
        serde_json::to_vec(&request).unwrap()
    };
    let resend_body = || serde_json::to_vec(&resend("t")).unwrap();
    let issue_body = || serde_json::to_vec(&make_issue("t")).unwrap();
    // `p` は `%70`、指示メモの ID の頭の `u` は `%75`。
    let encoded_id = format!("%75{}", &id[1..]);
    let refused = [
        // 末尾の `/`。
        (
            "/v2/projects/p/ui-pick-images/?idempotency_key=s".to_string(),
            "image/png",
            small_png(0),
        ),
        (
            "/v2/projects/p/ui-notes/".to_string(),
            "application/json",
            note_body(),
        ),
        (
            format!("/v2/ui-notes/{id}/resend/"),
            "application/json",
            resend_body(),
        ),
        (
            format!("/v2/ui-notes/{id}/issue/"),
            "application/json",
            issue_body(),
        ),
        // `%` で書いた ID。
        (
            "/v2/projects/%70/ui-pick-images?idempotency_key=e".to_string(),
            "image/png",
            small_png(0),
        ),
        (
            "/v2/projects/%70/ui-notes".to_string(),
            "application/json",
            note_body(),
        ),
        (
            format!("/v2/ui-notes/{encoded_id}/resend"),
            "application/json",
            resend_body(),
        ),
        (
            format!("/v2/ui-notes/{encoded_id}/issue"),
            "application/json",
            issue_body(),
        ),
    ];
    for (path, content_type, body) in refused {
        let response = h.raw(pick_post(&path, Some(app), content_type, body)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_unauthorized(response);
    }
    assert_eq!(h.delivered().len(), 0);
    assert_eq!(h.github.state().issues.len(), 0);
    assert_eq!(
        h.service
            .ui_notes(&ProjectId("p".into()))
            .unwrap()
            .notes
            .len(),
        1
    );

    // 書いたとおりのパスなら通る。
    let sent: UiNote = read(h.raw(calls.resend(id, "r", app)).await).await;
    assert!(matches!(sent.delivery, NoteDelivery::Sent(_)));
}

/// トークンなしで通した要求には、取得元と内部の失敗の文（`gh` の標準エラー、企画とリポジトリの
/// 設定、エージェントの起動の失敗の文）を見せず、決まった文を返す。トークンのある要求には、
/// これまでどおり元の文を返す（#108）。
#[tokio::test]
async fn ui_pick_without_a_token_gets_no_internal_error_text() {
    let h = two_project_harness().await;
    let app = "http://app.example:3000";
    let q_origin = "http://q.example";
    let p_pages = vec![PageMatch::DeckWeb, url_page(app, "/works")];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, p_pages)).await).await;
    let q_pages = pick_mod(true, vec![url_page(q_origin, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("q", &q_pages).await).await;
    h.service
        .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let calls = PickCalls { app: app.into() };
    let failed_text = |note: &UiNote| match &note.delivery {
        NoteDelivery::Failed(failed) => failed.error.clone(),
        other => panic!("送れなかったはず: {other:?}"),
    };

    // エージェントを起動できなかった理由（偽の runtime の「台本の失敗」）は、トークンのない
    // 応答では決まった文にする。
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let response = h.raw(calls.create_on_app("a")).await;
    assert!(!response.headers().contains_key(REV_HEADER));
    let note: UiNote = read(response).await;
    let hidden = failed_text(&note);
    assert!(!hidden.contains("台本の失敗"), "{hidden}");
    let resent: UiNote = read(h.raw(calls.resend(&note.id.0, "r1", app)).await).await;
    assert_eq!(failed_text(&resent), hidden);
    // 同じ鍵で送り直した応答（記録した応答の再送）も伏せる。
    let again: UiNote = read(h.raw(calls.create_on_app("a")).await).await;
    assert_eq!(failed_text(&again), hidden);

    // トークンのある要求には、元の理由を返す。保存した指示メモも元の理由のまま。
    let resent: UiNote = read(h.raw(with_token(calls.resend(&note.id.0, "r2", app))).await).await;
    assert!(failed_text(&resent).contains("台本の失敗"), "{resent:?}");
    let list = with_token(
        Request::get("/v2/projects/p/ui-notes")
            .body(Body::empty())
            .unwrap(),
    );
    let page: UiNotePage = read(h.raw(list).await).await;
    assert!(failed_text(&page.notes[0]).contains("台本の失敗"));
    h.runtime.0.lock().unwrap().fake.fail_start = false;

    // Issue の作成で `gh` が失敗した（取得元の失敗）ときは、標準エラーを見せない。
    h.github.state().fail_create = true;
    let response = h.raw(calls.issue(&note.id.0, "i1", app)).await;
    assert!(!response.headers().contains_key(REV_HEADER));
    let error = failure(response, ApiErrorKind::Upstream).await;
    assert!(!error.message.contains("boom"), "{}", error.message);
    assert!(!error.message.contains("o/r"), "{}", error.message);
    let error = failure(
        h.raw(with_token(calls.issue(&note.id.0, "i2", app))).await,
        ApiErrorKind::Upstream,
    )
    .await;
    assert!(error.message.contains("boom"), "{}", error.message);
    h.github.state().fail_create = false;
    assert_eq!(h.github.state().issues.len(), 0);

    // 企画 q はリポジトリの設定にないので、Issue を作る先が決まらない。トークンのない応答には
    // 理由（企画とリポジトリの設定）を見せない。
    let q_page = format!("{q_origin}/x");
    let q_note: UiNote = read(h.raw(calls.create("q", "q1", q_origin, &q_page)).await).await;
    let error = failure(
        h.raw(calls.issue(&q_note.id.0, "i3", q_origin)).await,
        ApiErrorKind::Invalid,
    )
    .await;
    assert_eq!(error.message, "Issue を作る先のリポジトリが決まらない");
    let error = failure(
        h.raw(with_token(calls.issue(&q_note.id.0, "i4", q_origin)))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
    assert!(
        error.message.contains("企画 q は設定にない"),
        "{}",
        error.message
    );

    // 要求の誤り（呼んだ側の値）は、トークンがなくてもそのまま返す。
    let mut empty = note_request("e");
    empty.text = " ".into();
    empty.pick.page.url = format!("{app}/works/1");
    let body = serde_json::to_vec(&empty).unwrap();
    let response = h
        .raw(pick_post(
            "/v2/projects/p/ui-notes",
            Some(app),
            "application/json",
            body,
        ))
        .await;
    assert_eq!(
        failure(response, ApiErrorKind::Invalid).await.message,
        "指示が空"
    );
}

/// 文脈を読むトークンなしの GET を組み立てる。
fn context_get(method: &str, query: &str, origin: Option<&str>) -> Request<Body> {
    let path = format!("/v2/ui-pick/context{query}");
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1:18765");
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    request.body(Body::empty()).unwrap()
}

/// mod の画面は、自分のページの文脈（企画、その名前、送り先）だけをトークンなしで読める（#108）。
/// `Origin` がどれかの企画の有効な mod にあり、`url` のオリジンがその `Origin` と同じときだけ。
#[tokio::test]
async fn ui_pick_context_from_a_mod_origin_needs_no_token_for_its_own_page() {
    let h = two_project_harness().await;
    let app = "http://app.example:3000";
    let q_origin = "http://q.example";
    let p_pages = vec![PageMatch::DeckWeb, url_page(app, "/works")];
    let _: ProjectMod = read(h.set_pick_mod("p", &pick_mod(true, p_pages)).await).await;
    let q_pages = pick_mod(true, vec![url_page(q_origin, "/")]);
    let _: ProjectMod = read(h.set_pick_mod("q", &q_pages).await).await;
    h.service
        .enable_api_token(deck_service::ApiToken::new(&api_token()).unwrap())
        .unwrap();
    let own_page = format!("?url={app}/works/1");

    // mod のオリジンから、そのオリジンのページを聞くと、トークンなしで通る。CORS の許しを付け、
    // 版番号は付けない。
    let response = h.raw(context_get("GET", &own_page, Some(app))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(allowed_origin(&response), Some(app));
    assert!(!response.headers().contains_key(REV_HEADER));
    let context: PickContext = read(response).await;
    assert_eq!(context.project, Some(ProjectId("p".into())));
    assert_eq!(context.project_name.as_deref(), Some("P"));
    assert_eq!(
        context.destinations[0].channel,
        ChannelRef::Project(ProjectId("p".into()))
    );
    // `%` で書いた `url` も、読めば同じページ。
    let encoded = "?url=http%3A%2F%2Fapp.example%3A3000%2Fworks%2F1";
    let context: PickContext = read(h.raw(context_get("GET", encoded, Some(app))).await).await;
    assert_eq!(context.project, Some(ProjectId("p".into())));
    // 別の企画の mod のオリジンも、自分のページなら通る。
    let q_page = format!("?url={q_origin}/x");
    let context: PickContext = read(h.raw(context_get("GET", &q_page, Some(q_origin))).await).await;
    assert_eq!(context.project, Some(ProjectId("q".into())));

    // ほかのオリジンのページ（Deck の Web、別の mod、ポートやスキームの違うもの）は 401。
    for url in [
        DECK_PAGE.to_string(),
        format!("{q_origin}/x"),
        "http://app.example/works/1".to_string(),
        "http://app.example:30000/works/1".to_string(),
        "https://app.example:3000/works/1".to_string(),
        "http://evil.example/works/1".to_string(),
    ] {
        let query = format!("?url={url}");
        assert_unauthorized(h.raw(context_get("GET", &query, Some(app))).await);
    }
    // `Origin` がない、`null`、mod にないオリジンは 401（`url` を合わせても）。
    assert_unauthorized(h.raw(context_get("GET", &own_page, None)).await);
    for origin in ["null", "http://evil.example"] {
        let query = format!("?url={origin}/works/1");
        assert_unauthorized(h.raw(context_get("GET", &query, Some(origin))).await);
        assert_unauthorized(h.raw(context_get("GET", &own_page, Some(origin))).await);
    }
    // `url` がない、読めない、`http`・`https` でないときも 401。
    for query in [
        "",
        "?",
        "?url=",
        "?page=http://app.example:3000/works/1",
        "?url=not%20a%20url",
        "?url=app.example:3000/works/1",
        "?url=/works/1",
        "?url=file:///works/1",
        "?url=ftp://app.example:3000/works/1",
    ] {
        assert_unauthorized(h.raw(context_get("GET", query, Some(app))).await);
    }
    // HEAD は通さない。画像の GET も、mod のオリジンからでもトークンが要る。
    assert_unauthorized(h.raw(context_get("HEAD", &own_page, Some(app))).await);
    let image = cross("GET", "/v2/ui-pick-images/pi-none", app)
        .body(Body::empty())
        .unwrap();
    assert_unauthorized(h.raw(image).await);

    // mod のオリジンのページでも、その `Origin` を mod に持たない企画（Deck の Web の指定だけで
    // 当てはまった企画）は見せない。トークンがあれば、これまでどおり持ち主を返す。
    let narrow = pick_mod(true, vec![url_page(q_origin, "/only")]);
    set_mod_with_token(&h, "q", &narrow).await;
    let deck_path = format!("?url={q_origin}/web/p");
    let response = h.raw(context_get("GET", &deck_path, Some(q_origin))).await;
    assert_eq!(allowed_origin(&response), Some(q_origin));
    let hidden: PickContext = read(response).await;
    assert_eq!(hidden.project, None);
    assert_eq!(hidden.project_name, None);
    assert!(hidden.destinations.is_empty());
    let shown: PickContext = read(
        h.raw(with_token(context_get("GET", &deck_path, Some(q_origin))))
            .await,
    )
    .await;
    assert_eq!(shown.project, Some(ProjectId("p".into())));

    // mod を無効にすると、そのオリジンからは 401。
    let p_off = pick_mod(false, vec![PageMatch::DeckWeb, url_page(app, "/works")]);
    set_mod_with_token(&h, "p", &p_off).await;
    assert_unauthorized(h.raw(context_get("GET", &own_page, Some(app))).await);

    // トークンを付ければ、これまでどおりどのページも聞け、版番号も付く。
    let deck = format!("?url={DECK_PAGE}");
    let response = h.raw(with_token(context_get("GET", &deck, None))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().contains_key(REV_HEADER));
    let response = h
        .raw(with_token(context_get(
            "GET",
            &deck,
            Some("http://evil.example"),
        )))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().contains_key(REV_HEADER));
    assert_eq!(allowed_origin(&response), None);
    let response = h
        .raw(with_token(context_get("HEAD", &own_page, Some(app))))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}
