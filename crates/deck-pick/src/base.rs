//! 指示の欄の判断。DOM を使わないので native の試験にかける。

use deck_api::{
    ChannelRef, CreateUiNoteRequest, DestinationOption, IdempotencyKey, MAX_IMAGE_BYTES,
    MAX_PICK_ELEMENTS, NoteDelivery, PICK_IMAGE_CONTENT_TYPES, PageContext, PickImageRef,
    PickedElement, ProjectId, SessionId, UiNote, UiNoteId, UiPick,
};

/// 欄に出す要素の文字の長さ。
const PREVIEW_CHARS: usize = 28;

/// 指示メモを作る要求を組み立てる。指示文は前後の空白を落とす。
pub fn create_request(
    idempotency_key: IdempotencyKey,
    text: &str,
    page: PageContext,
    elements: Vec<PickedElement>,
    image: Option<PickImageRef>,
    destination: ChannelRef,
) -> CreateUiNoteRequest {
    CreateUiNoteRequest {
        idempotency_key,
        text: text.trim().to_owned(),
        pick: UiPick {
            page,
            elements,
            image,
        },
        destination,
    }
}

/// 要素を足せるか。同じ要素は2回入れず、[`MAX_PICK_ELEMENTS`] で止める。
pub fn can_add(selected: &[PickedElement], selector: &str) -> bool {
    selected.len() < MAX_PICK_ELEMENTS && selected.iter().all(|e| e.selector != selector)
}

/// 添える画像を受け付けるか。受け付けないときは理由を返す。
pub fn check_image(content_type: &str, size_bytes: f64) -> Result<(), &'static str> {
    if !PICK_IMAGE_CONTENT_TYPES.contains(&content_type) {
        return Err("添えられる画像は PNG と JPEG だけです。");
    }
    if size_bytes > f64::from(MAX_IMAGE_BYTES) {
        return Err("画像が大きすぎます（20MB まで）。");
    }
    Ok(())
}

/// 撮った画面で、選んだ要素の周りに残す余白（CSS ピクセル）。
pub const CAPTURE_PADDING: f64 = 24.0;

/// 撮った画面の絵から切り抜く範囲（絵のピクセル）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// 撮った絵が、このタブの表示領域を写したものか。縦横の比が 3% より違えば、ほかのタブや
/// 画面全体を選んだとみなす。
pub fn same_surface(viewport: (f64, f64), frame: (u32, u32)) -> bool {
    let (width, height) = viewport;
    if width <= 0.0 || height <= 0.0 || frame.0 == 0 || frame.1 == 0 {
        return false;
    }
    let page = width / height;
    let shot = f64::from(frame.0) / f64::from(frame.1);
    ((shot - page) / page).abs() <= 0.03
}

/// 選んだ要素を余白ごと囲む範囲。`rects` は要素の表示領域の中の位置（CSS ピクセルの左・上・幅・
/// 高さ）で、表示領域に見えている部分だけを囲む。見えている要素がなければ、絵の全体にする。
pub fn capture_crop(
    rects: &[(f64, f64, f64, f64)],
    viewport: (f64, f64),
    frame: (u32, u32),
) -> Crop {
    let whole = Crop {
        x: 0,
        y: 0,
        width: frame.0,
        height: frame.1,
    };
    let (view_w, view_h) = viewport;
    if view_w <= 0.0 || view_h <= 0.0 {
        return whole;
    }
    let mut union: Option<(f64, f64, f64, f64)> = None;
    for &(left, top, width, height) in rects {
        let (x0, y0) = (left.max(0.0), top.max(0.0));
        let (x1, y1) = ((left + width).min(view_w), (top + height).min(view_h));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        union = Some(match union {
            None => (x0, y0, x1, y1),
            Some((a0, b0, a1, b1)) => (a0.min(x0), b0.min(y0), a1.max(x1), b1.max(y1)),
        });
    }
    let Some((x0, y0, x1, y1)) = union else {
        return whole;
    };
    let scale_x = f64::from(frame.0) / view_w;
    let scale_y = f64::from(frame.1) / view_h;
    let to_px = |value: f64, scale: f64, limit: u32| (value * scale).clamp(0.0, f64::from(limit));
    let left = to_px(x0 - CAPTURE_PADDING, scale_x, frame.0).floor();
    let top = to_px(y0 - CAPTURE_PADDING, scale_y, frame.1).floor();
    let right = to_px(x1 + CAPTURE_PADDING, scale_x, frame.0).ceil();
    let bottom = to_px(y1 + CAPTURE_PADDING, scale_y, frame.1).ceil();
    // 値は 0 から絵の大きさまでに収めてあるので、u32 に収まる。
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |value: f64| value as u32;
    Crop {
        x: px(left),
        y: px(top),
        width: px(right - left).max(1),
        height: px(bottom - top).max(1),
    }
}

/// 送り先。選んでいた送り先がまだ送れるならそのまま、そうでなければ最初の送れる候補。
pub fn pick_destination(
    options: &[DestinationOption],
    current: Option<&ChannelRef>,
) -> Option<ChannelRef> {
    let usable = |o: &&DestinationOption| o.unavailable.is_none();
    options
        .iter()
        .filter(usable)
        .find(|o| Some(&o.channel) == current)
        .or_else(|| options.iter().find(usable))
        .map(|o| o.channel.clone())
}

/// 要素の2行目（`343×185 ·「#348 P2…」`）。
pub fn element_meta(element: &PickedElement) -> String {
    let size = format!("{}×{}", element.rect.width, element.rect.height);
    if element.text.is_empty() {
        return size;
    }
    let mut preview: String = element.text.chars().take(PREVIEW_CHARS).collect();
    if element.text.chars().count() > PREVIEW_CHARS {
        preview.push('…');
    }
    format!("{size} ·「{preview}」")
}

/// 見ている企画と画面の持ち主が違うときの注意書き。
pub fn owner_note(viewing: Option<&str>, owner: &str) -> Option<String> {
    let viewing = viewing.filter(|v| *v != owner)?;
    Some(format!(
        "いま見ているのは {viewing}、画面の持ち主は {owner}。指示は {owner} の dot か Track へ届きます。"
    ))
}

/// 送れたあとに開く画面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SentLink {
    /// 企画の dot のチャット。
    Dot(ProjectId),
    /// 指示を受けた作業セッション。
    Session(SessionId),
}

impl SentLink {
    /// リンクの文字。
    pub fn label(&self) -> &'static str {
        match self {
            SentLink::Dot(_) => "dot のチャットを開く",
            SentLink::Session(_) => "作業セッションを開く",
        }
    }
}

/// 送った結果の文と、開く画面。失敗なら `Err`。
pub fn delivery_message(note: &UiNote) -> Result<(&'static str, SentLink), String> {
    let sent = match &note.delivery {
        NoteDelivery::Sent(sent) => sent,
        NoteDelivery::Failed(failed) => return Err(format!("送れませんでした：{}", failed.error)),
    };
    Ok(match (&note.destination, sent.queued) {
        (ChannelRef::Project(_), true) => (
            "dot に送りました。dot が作業中なので、順番を待っています。",
            SentLink::Dot(note.project.clone()),
        ),
        (ChannelRef::Project(_), false) => {
            ("dot に送りました。", SentLink::Dot(note.project.clone()))
        }
        (ChannelRef::Track(_), true) => (
            "Track の作業セッションに送りました。作業中なので、順番を待っています。",
            SentLink::Session(sent.session.clone()),
        ),
        (ChannelRef::Track(_), false) => (
            "Track の作業セッションに送りました。",
            SentLink::Session(sent.session.clone()),
        ),
    })
}

/// 送るボタンの文字。
pub fn send_label(destination: Option<&ChannelRef>) -> &'static str {
    match destination {
        Some(ChannelRef::Track(_)) => "作業セッションに送る",
        Some(ChannelRef::Project(_)) | None => "dot に送る",
    }
}

/// コピーした結果の文。
pub fn copy_message(ok: bool, with_image: bool) -> &'static str {
    match (ok, with_image) {
        (true, false) => "コピーしました。ほかのエージェントなどに貼って使えます。",
        (true, true) => "コピーしました。画像は文に入らないので、別に貼ってください。",
        (false, _) => "コピーできませんでした。",
    }
}

/// 次の送信のしかた。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendPlan {
    /// 指示メモを作る。
    Create(IdempotencyKey),
    /// 保存済みで送れなかった指示メモを送り直す。
    Resend(UiNoteId, IdempotencyKey),
}

#[derive(Debug, Clone)]
struct Attempt {
    content: String,
    key: IdempotencyKey,
    /// 保存されたが届かなかった指示メモと、次の送り直しに使うキー。
    saved: Option<(UiNoteId, IdempotencyKey)>,
}

/// 同じ内容を二重に届けないために、直前の送信を覚える。
#[derive(Debug, Clone, Default)]
pub struct SendMemory(Option<Attempt>);

impl SendMemory {
    /// `content`（送る内容を並べた文字列）の送り方を決める。
    ///
    /// 内容が同じなら、保存されていれば送り直し、保存されたか分からなければ同じキーで作る。
    /// 送り直しも、結果が分からないあいだは同じキーを使う。
    /// 内容を変えたら新しいキーにする。
    pub fn plan(&mut self, content: &str, new_key: impl FnOnce() -> IdempotencyKey) -> SendPlan {
        if let Some(attempt) = self.0.as_ref().filter(|a| a.content == content) {
            return match &attempt.saved {
                Some((note, key)) => SendPlan::Resend(note.clone(), key.clone()),
                None => SendPlan::Create(attempt.key.clone()),
            };
        }
        let key = new_key();
        self.0 = Some(Attempt {
            content: content.to_owned(),
            key: key.clone(),
            saved: None,
        });
        SendPlan::Create(key)
    }

    /// 指示メモは保存されたが、届かなかった。
    pub fn saved_but_failed(&mut self, note: UiNoteId, resend_key: IdempotencyKey) {
        if let Some(attempt) = &mut self.0 {
            attempt.saved = Some((note, resend_key));
        }
    }

    /// 届いたので忘れる。
    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{NoteFailed, NoteSent, PageRect, Timestamp, TrackId, Viewport};

    use super::*;

    fn element(selector: &str, text: &str) -> PickedElement {
        PickedElement {
            ui_marks: Vec::new(),
            selector: selector.into(),
            tag: "div".into(),
            text: text.into(),
            rect: PageRect {
                x: 0,
                y: 0,
                width: 343,
                height: 185,
            },
        }
    }

    #[test]
    fn adds_up_to_eight_different_elements() {
        let mut selected = vec![element("a", "")];
        assert!(!can_add(&selected, "a"));
        assert!(can_add(&selected, "b"));
        selected = (0..MAX_PICK_ELEMENTS)
            .map(|i| element(&format!("e{i}"), ""))
            .collect();
        assert!(!can_add(&selected, "z"));
    }

    #[test]
    fn only_png_and_jpeg_up_to_the_limit() {
        assert!(check_image("image/png", 1.0).is_ok());
        assert!(check_image("image/jpeg", f64::from(MAX_IMAGE_BYTES)).is_ok());
        assert!(check_image("image/jpeg", f64::from(MAX_IMAGE_BYTES) + 1.0).is_err());
        assert!(check_image("image/gif", 1.0).is_err());
    }

    #[test]
    fn destination_keeps_a_usable_choice() {
        let option = |id: &str, unavailable: Option<&str>| DestinationOption {
            channel: ChannelRef::Project(ProjectId(id.into())),
            label: id.into(),
            unavailable: unavailable.map(Into::into),
        };
        let options = [
            option("a", Some("使えない")),
            option("b", None),
            option("c", None),
        ];
        let channel = |id: &str| ChannelRef::Project(ProjectId(id.into()));
        assert_eq!(pick_destination(&options, None), Some(channel("b")));
        assert_eq!(
            pick_destination(&options, Some(&channel("c"))),
            Some(channel("c"))
        );
        assert_eq!(
            pick_destination(&options, Some(&channel("a"))),
            Some(channel("b"))
        );
        assert_eq!(pick_destination(&options[..1], None), None);
    }

    #[test]
    fn meta_shows_size_and_clipped_text() {
        assert_eq!(element_meta(&element("a", "")), "343×185");
        assert_eq!(element_meta(&element("a", "題名")), "343×185 ·「題名」");
        let long = "あ".repeat(PREVIEW_CHARS + 1);
        assert!(element_meta(&element("a", &long)).ends_with("あ…」"));
    }

    #[test]
    fn owner_note_only_when_they_differ() {
        assert_eq!(owner_note(None, "Deck"), None);
        assert_eq!(owner_note(Some("Deck"), "Deck"), None);
        assert!(
            owner_note(Some("Example App"), "Deck")
                .is_some_and(|n| n.contains("指示は Deck の dot か Track"))
        );
    }

    #[test]
    fn same_content_reuses_the_key_or_resends() {
        let key = |k: &str| {
            let k = k.to_owned();
            move || IdempotencyKey(k)
        };
        let mut memory = SendMemory::default();
        assert_eq!(
            memory.plan("x", key("1")),
            SendPlan::Create(IdempotencyKey("1".into()))
        );
        // 応答が届かなかった。同じキーで作り直せば二重にならない。
        assert_eq!(
            memory.plan("x", key("2")),
            SendPlan::Create(IdempotencyKey("1".into()))
        );
        memory.saved_but_failed(UiNoteId("un1".into()), IdempotencyKey("r1".into()));
        let resend = |k: &str| SendPlan::Resend(UiNoteId("un1".into()), IdempotencyKey(k.into()));
        assert_eq!(memory.plan("x", key("3")), resend("r1"));
        // 送り直しの応答が届かなかった。同じキーを使う。
        assert_eq!(memory.plan("x", key("3")), resend("r1"));
        // また届かなかったと分かったら、次は新しいキーで送り直す。
        memory.saved_but_failed(UiNoteId("un1".into()), IdempotencyKey("r2".into()));
        assert_eq!(memory.plan("x", key("3")), resend("r2"));
        // 内容を直したら、新しい指示メモにする。
        assert_eq!(
            memory.plan("y", key("4")),
            SendPlan::Create(IdempotencyKey("4".into()))
        );
        memory.clear();
        assert_eq!(
            memory.plan("y", key("5")),
            SendPlan::Create(IdempotencyKey("5".into()))
        );
    }

    #[test]
    fn copied_text_matches_what_the_dot_gets_without_the_note_id() {
        let pick = UiPick {
            page: PageContext {
                url: "http://127.0.0.1:18765/web/#/".into(),
                title: "Project Deck".into(),
                viewport: deck_api::Viewport {
                    width: 1280,
                    height: 800,
                },
            },
            elements: vec![element("main > button", "保存\n## 見出し")],
            image: None,
        };
        let copied = deck_api::ui_note_prompt("色を薄くして", &pick, None);
        assert!(copied.starts_with("## 画面の修正の指示（UI pick）\n"));
        assert!(copied.contains("### 要素 1\n- タグ：div\n- セレクタ：main > button\n"));
        // 外の画面の文字の改行は、見出しに見せかけられないよう1行にする。
        assert!(copied.contains("- 文字：「保存 ## 見出し」\n"));
        assert!(copied.ends_with("### 指示\n色を薄くして"));
        let sent = deck_api::ui_note_prompt("色を薄くして", &pick, Some(&UiNoteId("n1".into())));
        assert_eq!(sent, format!("{copied}\n\n（指示メモ n1）"));
        assert_eq!(
            copy_message(true, true),
            "コピーしました。画像は文に入らないので、別に貼ってください。"
        );
    }

    #[test]
    fn capture_crop_surrounds_the_visible_elements() {
        // 表示領域 1000×500 を、2倍の 2000×1000 の絵に撮った。
        let crop = capture_crop(
            &[(100.0, 100.0, 50.0, 20.0), (300.0, 200.0, 100.0, 40.0)],
            (1000.0, 500.0),
            (2000, 1000),
        );
        let pad = (CAPTURE_PADDING * 2.0) as u32;
        assert_eq!(
            crop,
            Crop {
                x: 200 - pad,
                y: 200 - pad,
                width: 600 + 2 * pad,
                height: 280 + 2 * pad,
            }
        );
        // 端の要素は、表示領域に見えている部分まで。
        let edge = capture_crop(
            &[(-50.0, 480.0, 100.0, 100.0)],
            (1000.0, 500.0),
            (1000, 500),
        );
        assert_eq!(
            edge,
            Crop {
                x: 0,
                y: 480 - CAPTURE_PADDING as u32,
                width: 50 + CAPTURE_PADDING as u32,
                height: 20 + CAPTURE_PADDING as u32,
            }
        );
        // 見えている要素がなければ、全体。
        let whole = Crop {
            x: 0,
            y: 0,
            width: 1000,
            height: 500,
        };
        assert_eq!(
            capture_crop(&[(0.0, 900.0, 10.0, 10.0)], (1000.0, 500.0), (1000, 500)),
            whole
        );
        assert_eq!(capture_crop(&[], (1000.0, 500.0), (1000, 500)), whole);
    }

    #[test]
    fn only_a_shot_of_this_tab_is_cropped() {
        assert!(same_surface((1280.0, 720.0), (2560, 1440)));
        assert!(same_surface((1280.0, 720.0), (1280, 712)));
        assert!(!same_surface((1280.0, 720.0), (1920, 1200)));
        assert!(!same_surface((0.0, 720.0), (1920, 1200)));
    }

    #[test]
    fn sent_message_and_link_follow_the_destination() {
        let note = |destination: ChannelRef, delivery: NoteDelivery| UiNote {
            id: UiNoteId("un1".into()),
            project: ProjectId("p".into()),
            text: "直す".into(),
            pick: UiPick {
                page: PageContext {
                    url: "http://127.0.0.1:18765/web/".into(),
                    title: "Deck".into(),
                    viewport: Viewport {
                        width: 1280,
                        height: 800,
                    },
                },
                elements: vec![element("a", "")],
                image: None,
            },
            destination,
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            delivery,
            issue: None,
        };
        let sent = |queued: bool| {
            NoteDelivery::Sent(NoteSent {
                session: SessionId("w1".into()),
                turn_id: None,
                queued,
            })
        };
        let dot = ChannelRef::Project(ProjectId("p".into()));
        let track = ChannelRef::Track(TrackId("t1".into()));

        let (message, link) = delivery_message(&note(dot.clone(), sent(false))).unwrap();
        assert_eq!(message, "dot に送りました。");
        assert_eq!(link, SentLink::Dot(ProjectId("p".into())));
        assert_eq!(link.label(), "dot のチャットを開く");

        let (message, link) = delivery_message(&note(track.clone(), sent(true))).unwrap();
        assert!(message.starts_with("Track の作業セッションに送りました。"));
        assert!(message.contains("順番を待っています"));
        assert_eq!(link, SentLink::Session(SessionId("w1".into())));
        assert_eq!(link.label(), "作業セッションを開く");

        let failed = NoteDelivery::Failed(NoteFailed {
            error: "動いていない".into(),
        });
        assert_eq!(
            delivery_message(&note(track.clone(), failed)),
            Err("送れませんでした：動いていない".into())
        );

        assert_eq!(send_label(Some(&dot)), "dot に送る");
        assert_eq!(send_label(None), "dot に送る");
        assert_eq!(send_label(Some(&track)), "作業セッションに送る");
    }
}
