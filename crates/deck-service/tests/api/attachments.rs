//! 会話に添える画像。

use crate::common::*;

pub(crate) fn upload(k: &str, content_type: &str, body: Vec<u8>) -> Request<Body> {
    Request::post(format!("/v2/attachments?idempotency_key={k}"))
        .header(header::HOST, "127.0.0.1:18765")
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap()
}

pub(crate) fn with_images(text: &str, ids: &[&AttachmentRef], k: &str) -> SendRequest {
    SendRequest {
        attachments: ids.iter().map(|r| r.id.clone()).collect(),
        ..say(text, k)
    }
}

#[tokio::test]
async fn images_are_checked_stored_and_served() {
    let h = harness();
    let png = small_png(7);
    let image: AttachmentRef = read(h.raw(upload("a1", "image/png", png.clone())).await).await;
    assert_eq!(image.content_type, "image/png");
    assert_eq!((image.width, image.height), (16, 16));
    assert_eq!(image.size_bytes as usize, png.len());
    let again: AttachmentRef = read(h.raw(upload("a1", "image/png", png.clone())).await).await;
    assert_eq!(again, image);
    error(
        h.raw(upload("a1", "image/png", small_png(8))).await,
        ApiErrorKind::Conflict,
    )
    .await;
    for (content_type, body) in [
        ("image/png", b"not an image".to_vec()),
        ("image/jpeg", png.clone()),
        ("image/heic", png.clone()),
    ] {
        error(
            h.raw(upload("bad", content_type, body)).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    too_large(
        h.raw(upload(
            "bad",
            "image/png",
            vec![0; MAX_IMAGE_BYTES as usize + 1],
        ))
        .await,
    )
    .await;
    let gif = h.raw(upload("g", "image/gif", png.clone())).await;
    assert_eq!(gif.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let response = h.get(&format!("/v2/attachments/{}", image.id.0)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(bytes(response).await, png);
    error(
        h.get("/v2/attachments/at-none").await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn a_session_message_carries_the_image_path_and_history_restores_it() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let path = format!("/v2/sessions/{id}/messages");
    let image: AttachmentRef = read(h.raw(upload("a1", "image/png", small_png(1))).await).await;
    let other: AttachmentRef = read(h.raw(upload("a2", "image/png", small_png(2))).await).await;

    // 本文も添付も空なら送れない。知らない ID・重複・5枚以上も断る。
    error(h.post(&path, &say("  ", "s0")).await, ApiErrorKind::Invalid).await;
    let unknown = SendRequest {
        attachments: vec![AttachmentId("at-none".into())],
        ..say("見て", "s1")
    };
    error(h.post(&path, &unknown).await, ApiErrorKind::Invalid).await;
    error(
        h.post(&path, &with_images("見て", &[&image, &image], "s2"))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
    let many = with_images("見て", &[&image, &other, &image, &other, &image], "s3");
    error(h.post(&path, &many).await, ApiErrorKind::Invalid).await;
    assert!(h.sent_to(&id).is_empty());

    let sent: SendOutcome = read(h.post(&path, &with_images("見て", &[&image], "s4")).await).await;
    assert!(!sent.queued);
    let texts = h.sent_to(&id);
    assert_eq!(texts.len(), 1);
    assert!(texts[0].starts_with("見て\n\n［添付した画像（Read で読める）］\n/"));
    assert!(
        texts[0].ends_with(&format!("{}.png", image.id.0)),
        "{texts:?}"
    );
    // 同じ画像は別の発言に添えられない。
    error(
        h.post(&path, &with_images("また", &[&image], "s5")).await,
        ApiErrorKind::Invalid,
    )
    .await;
    // 写真だけの発言は送れる。
    let only: SendOutcome = read(h.post(&path, &with_images("", &[&other], "s6")).await).await;
    assert!(only.turn_id.is_some() || only.queued);
    assert!(h.sent_to(&id)[1].starts_with("［添付した画像（Read で読める）］\n/"));
}

#[tokio::test]
async fn history_shows_attached_images_without_their_path() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let image: AttachmentRef = read(h.raw(upload("a1", "image/png", small_png(1))).await).await;
    let path = format!("/v2/sessions/{id}/messages");
    let _: SendOutcome = read(h.post(&path, &with_images("見て", &[&image], "s1")).await).await;
    // 実際には CLI の会話の記録から読む発言。ここでは同じ本文の利用者の発言を入れる。
    let text = h.sent_to(&id).remove(0);
    let mut said = message(&id.0, 2, vec![text_block(&text)]);
    said.role = MessageRole::User;
    h.emit(vec![DeckEvent::MessageAppended(said)]);
    let page: MessagePage = read(h.get(&format!("{path}?limit=10")).await).await;
    let message = page.messages.last().unwrap();
    assert_eq!(message.attachments, vec![image.clone()]);
    assert_eq!(message.text(), "見て");
    let chat: ChatPage = read(h.get(&format!("/v2/sessions/{id}/chat?limit=10")).await).await;
    assert_eq!(chat.lines.last().unwrap().attachments, vec![image]);
    assert_eq!(chat.lines.last().unwrap().text, "見て");
}

#[tokio::test]
async fn the_bot_route_takes_images_too() {
    let h = harness();
    let image: AttachmentRef = read(h.raw(upload("a1", "image/png", small_png(1))).await).await;
    let to_bot = with_images("これ見て", &[&image], "d1");
    let sent: CoordinatorSendOutcome =
        read(h.post("/v2/coordinators/global/messages", &to_bot).await).await;
    let text = h.sent().pop().unwrap().1;
    assert!(
        text.contains("これ見て\n\n［添付した画像（Read で読める）］\n/"),
        "{text}"
    );
    assert!(!sent.session.0.is_empty());
    // 同じ鍵の再送は、同じ画像でも二重にならずに最初の結果を返す。
    let again: CoordinatorSendOutcome =
        read(h.post("/v2/coordinators/global/messages", &to_bot).await).await;
    assert!(again.outcome.duplicate);
    // 別の経路でも、送った画像は使えない。
    error(
        h.post(
            "/v2/coordinators/global/messages",
            &with_images("もう一回", &[&image], "d2"),
        )
        .await,
        ApiErrorKind::Invalid,
    )
    .await;
}
