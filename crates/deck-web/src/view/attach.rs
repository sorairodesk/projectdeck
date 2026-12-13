//! 会話の入力欄に写真を添える。
//!
//! 選ぶ（iPhone の Safari では写真ライブラリとカメラ）、貼り付ける、ドラッグして置く、のどれでも
//! 受ける。選んだらすぐ上げて（大きいものは先に縮める）、小さな見本を入力欄の上に出す。見本は外せる。
//! 送るときは、上げ済みの ID を発言に添える。

use deck_api::{AttachmentId, AttachmentRef, MAX_ATTACHMENTS_PER_SEND, SessionRoute};
use leptos::prelude::*;
use wasm_bindgen::{JsCast as _, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    Blob, CanvasRenderingContext2d, ClipboardEvent, DragEvent, File, FileList, HtmlCanvasElement,
    HtmlInputElement, ImageBitmap, Url,
};

use crate::annotate::{Mark, describe};
use crate::attach::{
    declared_type, fit, image_alt, is_accepted, load_label, needs_shrink, retry_src, shows_inline,
};
use crate::client;
use crate::route;
use crate::view::annotate::{AnnotateDialog, render};

/// 上げ済みで、まだ送っていない写真。
#[derive(Clone, PartialEq)]
struct StagedImage {
    reference: AttachmentRef,
    /// 見本に使うブラウザの中の URL（捨てるときに解放する）。
    preview: String,
    /// 注釈を付けた（#263）なら、元の画像。`reference` と `preview` は番号を描き込んだ画像になる。
    original: Option<Original>,
    /// 付けた注釈。もう一度開いたときに、元の画像の上へ描き直す。
    marks: Vec<Mark>,
    /// 入力欄へ入れた注釈の段落。描き直したら置き換える。
    note: Option<String>,
}

/// 注釈を付ける前の画像。
#[derive(Clone, PartialEq)]
struct Original {
    reference: AttachmentRef,
    preview: String,
}

impl StagedImage {
    /// 見本の URL をすべて解放する。
    fn release(&self) {
        let _ = Url::revoke_object_url(&self.preview);
        if let Some(original) = &self.original {
            let _ = Url::revoke_object_url(&original.preview);
        }
    }
}

/// 入力欄ごとの、添える写真の状態。
#[derive(Clone, Copy)]
pub struct Staged {
    items: RwSignal<Vec<StagedImage>>,
    uploading: RwSignal<u32>,
    error: RwSignal<Option<String>>,
}

impl Staged {
    pub fn new() -> Self {
        Self {
            items: RwSignal::new(Vec::new()),
            uploading: RwSignal::new(0),
            error: RwSignal::new(None),
        }
    }

    /// 上げている途中か。送れるのは上げ終わってから。
    pub fn uploading(&self) -> bool {
        self.uploading.get() > 0
    }

    /// 上げ済みの写真が1枚以上あるか（送る文に添えられるか）。
    pub fn has_ready(&self) -> bool {
        self.items.with(|items| !items.is_empty())
    }

    /// 添える写真が1枚でもあるか、上げている途中か（追う。欄が片付いていたら `false`）。
    pub fn has_any(&self) -> bool {
        self.items
            .try_with(|items| !items.is_empty())
            .unwrap_or(false)
            || self.uploading.try_get().is_some_and(|count| count > 0)
    }

    /// 上げ済みの ID。欄は空にしない（送れなかったときの送り直し用）。
    pub fn ids(&self) -> Vec<AttachmentId> {
        self.items.with_untracked(|items| {
            items
                .iter()
                .map(|image| image.reference.id.clone())
                .collect()
        })
    }

    /// 送るために、上げ済みの ID を取り出して欄を空にする。
    pub fn take(&self) -> Vec<AttachmentId> {
        let taken = self.items.try_update(std::mem::take).unwrap_or_default();
        taken
            .into_iter()
            .map(|image| {
                image.release();
                image.reference.id
            })
            .collect()
    }

    /// 送れた写真だけを欄から外す。送れたと分かるのは待ったあとなので、その間に画面を移って
    /// 欄が片付いていたら何もしない。
    pub fn remove_ids(&self, ids: &[AttachmentId]) {
        for id in ids {
            self.remove(id);
        }
    }

    fn remove(&self, id: &AttachmentId) {
        self.items.try_update(|items| {
            items.retain(|image| {
                let keep = image.reference.id != *id;
                if !keep {
                    image.release();
                }
                keep
            });
        });
    }

    /// 選んだ（貼った、置いた）ファイルのうち画像を、上限までの数だけ上げる。
    pub fn add(&self, files: Vec<File>) {
        for file in files {
            let used =
                self.items.with_untracked(Vec::len) + self.uploading.get_untracked() as usize;
            if used >= MAX_ATTACHMENTS_PER_SEND {
                self.error.set(Some(format!(
                    "写真は 1 回に {MAX_ATTACHMENTS_PER_SEND} 枚までです。"
                )));
                return;
            }
            self.error.set(None);
            self.uploading.update(|n| *n += 1);
            let staged = *self;
            spawn_local(async move {
                let result = upload(&file).await;
                staged.uploading.try_update(|n| *n = n.saturating_sub(1));
                match result {
                    Ok(image) => {
                        staged.items.try_update(|items| items.push(image));
                    }
                    Err(message) => {
                        staged.error.try_set(Some(message));
                    }
                }
            });
        }
    }
}

/// 画像のファイルだけを取り出す。
fn image_files(list: Option<FileList>) -> Vec<File> {
    let Some(list) = list else {
        return Vec::new();
    };
    (0..list.length())
        .filter_map(|index| list.get(index))
        .filter(|file| {
            file.type_().starts_with("image/")
                || is_accepted(&declared_type(&file.type_(), &file.name()))
        })
        .collect()
}

/// 入力欄への貼り付け。画像があるときだけ取り上げ、文字の貼り付けは邪魔しない。
pub fn on_paste(staged: Staged, ev: ClipboardEvent) {
    let files = image_files(ev.clipboard_data().and_then(|data| data.files()));
    if !files.is_empty() {
        ev.prevent_default();
        staged.add(files);
    }
}

/// 入力欄へドラッグして置いた画像。
pub fn on_drop(staged: Staged, ev: DragEvent) {
    let files = image_files(ev.data_transfer().and_then(|data| data.files()));
    if !files.is_empty() {
        ev.prevent_default();
        staged.add(files);
    }
}

/// 置けるようにする（`dragover` の既定の動きを止めないと、`drop` が来ない）。
pub fn on_dragover(ev: DragEvent) {
    ev.prevent_default();
}

/// ブラウザで縮めてから上げる。縮められなければ、受け取れる形式のときだけそのまま上げる。
async fn upload(file: &File) -> Result<StagedImage, String> {
    let declared = declared_type(&file.type_(), &file.name());
    let accepted = is_accepted(&declared);
    let (blob, content_type): (Blob, String) = match shrink(file).await {
        Some(blob) => (blob, "image/jpeg".into()),
        None if accepted => (file.clone().into(), declared),
        None => {
            return Err("この形式の写真は添えられません（PNG・JPEG・HEIC・WebP）。".into());
        }
    };
    let reference = client::upload_attachment(&blob, &content_type, client::new_key())
        .await
        .map_err(|failure| format!("写真を上げられませんでした：{failure}"))?;
    let preview =
        Url::create_object_url_with_blob(&blob).map_err(|_| "見本を作れません".to_owned())?;
    Ok(StagedImage {
        reference,
        preview,
        original: None,
        marks: Vec::new(),
        note: None,
    })
}

/// 大きい写真を JPEG に縮める。縮めなくてよい（そのまま上げる）、または読めない（サービスに任せる）
/// ときは `None`。
async fn shrink(file: &File) -> Option<Blob> {
    let window = web_sys::window()?;
    let bitmap: ImageBitmap = JsFuture::from(window.create_image_bitmap_with_blob(file).ok()?)
        .await
        .ok()?
        .dyn_into()
        .ok()?;
    let declared = declared_type(&file.type_(), &file.name());
    let heic = declared == "image/heic";
    let (width, height) = (bitmap.width(), bitmap.height());
    // HEIC は PC のブラウザの多くが読めず、サービスの変換にも頼れないので、読めたら必ず JPEG にする。
    if !heic && is_accepted(&declared) && !needs_shrink(width, height, file.size() as u64) {
        bitmap.close();
        return None;
    }
    let (out_w, out_h) = fit(width, height);
    let canvas: HtmlCanvasElement = window
        .document()?
        .create_element("canvas")
        .ok()?
        .dyn_into()
        .ok()?;
    canvas.set_width(out_w);
    canvas.set_height(out_h);
    let context: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    // 透明な部分が JPEG で黒くならないように、白で塗ってから描く。
    context.set_fill_style_str("white");
    context.fill_rect(0.0, 0.0, f64::from(out_w), f64::from(out_h));
    let drawn = context.draw_image_with_image_bitmap_and_dw_and_dh(
        &bitmap,
        0.0,
        0.0,
        f64::from(out_w),
        f64::from(out_h),
    );
    bitmap.close();
    drawn.ok()?;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let done = Closure::once_into_js(move |blob: wasm_bindgen::JsValue| {
            let _ = resolve.call1(&wasm_bindgen::JsValue::NULL, &blob);
        });
        let _ = canvas.to_blob_with_type_and_encoder_options(
            done.unchecked_ref(),
            "image/jpeg",
            &wasm_bindgen::JsValue::from_f64(0.85),
        );
    });
    JsFuture::from(promise).await.ok()?.dyn_into().ok()
}

/// 注釈を描き込んだ画像を作って上げる（#263）。返すのは、上げた画像と見本の URL。
async fn upload_annotated(
    base: &Original,
    marks: &[Mark],
) -> Result<(AttachmentRef, String), String> {
    let jpeg = base.reference.content_type == "image/jpeg";
    let blob = render(
        &base.preview,
        base.reference.width,
        base.reference.height,
        marks,
        jpeg,
    )
    .await
    .ok_or_else(|| "注釈を描き込んだ画像を作れませんでした。".to_owned())?;
    let kind = if jpeg { "image/jpeg" } else { "image/png" };
    let reference = client::upload_attachment(&blob, kind, client::new_key())
        .await
        .map_err(|failure| format!("注釈を付けた画像を上げられませんでした：{failure}"))?;
    let preview =
        Url::create_object_url_with_blob(&blob).map_err(|_| "見本を作れません".to_owned())?;
    Ok((reference, preview))
}

/// 写真を選ぶボタンと、添えた写真の見本。入力欄の近くに置く。
///
/// `on_annotated` があれば、見本に「注釈」のボタンを出す（#263）。注釈を決めたり外したり、写真を
/// 外したりするたびに `(前に入れた段落, 新しい段落)` で呼ぶので、入力欄の段落を置き換える。
#[component]
pub fn AttachBar(
    staged: Staged,
    #[prop(into, default = Signal::stored(false))] disabled: Signal<bool>,
    #[prop(optional)] on_annotated: Option<Callback<(Option<String>, Option<String>)>>,
) -> impl IntoView {
    // 注釈の欄を開いている写真。
    let editing = RwSignal::new(None::<AttachmentId>);
    let busy = RwSignal::new(false);
    let edit_error = RwSignal::new(None::<String>);
    let close = move || {
        if busy.get_untracked() {
            return;
        }
        editing.set(None);
        edit_error.set(None);
    };
    let tell = move |old: Option<String>, new: Option<String>| {
        if let Some(callback) = on_annotated
            && (old.is_some() || new.is_some())
        {
            callback.run((old, new));
        }
    };
    let apply = move |marks: Vec<Mark>| {
        let Some(id) = editing.get_untracked() else {
            return;
        };
        let found = staged.items.with_untracked(|items| {
            items
                .iter()
                .enumerate()
                .find(|(_, image)| image.reference.id == id)
                .map(|(index, image)| (index, image.clone()))
        });
        let Some((index, item)) = found else {
            close();
            return;
        };
        if marks.is_empty() {
            // 注釈を全部外した。元の画像へ戻す。
            if let Some(original) = item.original.clone() {
                let _ = Url::revoke_object_url(&item.preview);
                staged.items.update(|items| {
                    if let Some(image) = items.iter_mut().find(|image| image.reference.id == id) {
                        image.reference = original.reference;
                        image.preview = original.preview;
                        image.original = None;
                        image.marks.clear();
                        image.note = None;
                    }
                });
                tell(item.note.clone(), None);
            }
            close();
            return;
        }
        let base = item.original.clone().unwrap_or_else(|| Original {
            reference: item.reference.clone(),
            preview: item.preview.clone(),
        });
        busy.set(true);
        edit_error.set(None);
        spawn_local(async move {
            let result = upload_annotated(&base, &marks).await;
            busy.try_set(false);
            match result {
                Ok((reference, preview)) => {
                    let note = describe(
                        &marks,
                        base.reference.width,
                        base.reference.height,
                        index + 1,
                    );
                    let mut replaced = false;
                    staged.items.try_update(|items| {
                        if let Some(image) = items.iter_mut().find(|image| image.reference.id == id)
                        {
                            // 前に描き込んだ画像の見本は要らない（元の画像の見本は残す）。
                            if image.original.is_some() {
                                let _ = Url::revoke_object_url(&image.preview);
                            }
                            image.original = Some(base.clone());
                            image.reference = reference.clone();
                            image.preview = preview.clone();
                            image.marks = marks.clone();
                            image.note = note.clone();
                            replaced = true;
                        }
                    });
                    if !replaced {
                        // 作っている間に写真を外した。
                        let _ = Url::revoke_object_url(&preview);
                        editing.try_set(None);
                        return;
                    }
                    tell(item.note.clone(), note);
                    editing.try_set(None);
                }
                Err(message) => {
                    edit_error.try_set(Some(message));
                }
            }
        });
    };
    let on_change = move |ev: leptos::ev::Event| {
        let Some(input) = ev
            .target()
            .and_then(|target| target.dyn_into::<HtmlInputElement>().ok())
        else {
            return;
        };
        staged.add(image_files(input.files()));
        // 同じ写真をもう一度選べるように空に戻す。
        input.set_value("");
    };
    view! {
        <div class="attach-bar">
            <label class="attach-button" class:disabled=move || disabled.get() title="写真を添える">
                <input
                    type="file"
                    accept="image/*"
                    multiple
                    class="attach-input"
                    aria-label="写真を添える"
                    disabled=move || disabled.get()
                    on:change=on_change
                />
                "写真を添える"
            </label>
            <For
                each=move || staged.items.get()
                key=|image| image.reference.id.clone()
                children=move |image: StagedImage| {
                    let id = image.reference.id.clone();
                    let note = image.note.clone();
                    let annotated = image.original.is_some();
                    let can_annotate = on_annotated.is_some()
                        && shows_inline(
                            &image
                                .original
                                .as_ref()
                                .map_or(&image.reference, |o| &o.reference)
                                .content_type,
                        );
                    let open_id = id.clone();
                    view! {
                        <span class="attach-thumb" class:annotated=annotated>
                            <img
                                src=image.preview.clone()
                                alt=if annotated { "注釈を付けて添える写真" } else { "添える写真" }
                            />
                            <button
                                type="button"
                                class="attach-remove"
                                aria-label="この写真を外す"
                                on:click=move |_| {
                                    tell(note.clone(), None);
                                    staged.remove(&id);
                                }
                            >
                                "×"
                            </button>
                            {can_annotate.then(|| view! {
                                <button
                                    type="button"
                                    class="attach-annotate"
                                    title="枠・矢印・メモを付けて添えます"
                                    disabled=move || disabled.get()
                                    on:click=move |_| editing.set(Some(open_id.clone()))
                                >
                                    {if annotated { "注釈を直す" } else { "注釈" }}
                                </button>
                            })}
                        </span>
                    }
                }
            />
            {move || {
                let id = editing.get()?;
                let item = staged
                    .items
                    // 写真が増えても欄を作り直さない（描きかけの注釈が消える）ので、追わずに読む。
                    .with_untracked(|items| items.iter().find(|image| image.reference.id == id).cloned())?;
                let base = item.original.as_ref().map_or(
                    (&item.reference, &item.preview),
                    |o| (&o.reference, &o.preview),
                );
                let (src, width, height) = (base.1.clone(), base.0.width, base.0.height);
                Some(view! {
                    <leptos::portal::Portal>
                        <AnnotateDialog
                            src=src.clone()
                            width=width
                            height=height
                            marks=item.marks.clone()
                            done=Callback::new(apply)
                            cancel=Callback::new(move |()| close())
                            busy=busy
                            error=edit_error
                        />
                    </leptos::portal::Portal>
                })
            }}
            {move || staged.uploading().then(|| view! { <span class="weak" role="status">"写真を上げています…"</span> })}
            {move || staged.error.get().map(|m| view! { <span class="notice notice-error" role="alert">{m}</span> })}
        </div>
    }
}

/// 会話に出す画像1枚。小さく出し、押すと画面いっぱいに広げる（スレッドと会話で同じ部品を使う）。
/// 省データの間は自動では取らず、押してから取る。取れなかったら `failed_note` の文と「もう一度」の
/// ボタンを出す（押すと、ブラウザが持つ失敗をよけて取り直す）。`src` は ID で引く API のパスで、
/// 認証はログインの Cookie で通る。
#[component]
pub fn ConversationImage(
    src: String,
    /// 画像の大きさが分かっていれば、読み込む前から場所を取る。
    #[prop(optional)]
    size: Option<(u32, u32)>,
    /// 読み上げの文（[`image_alt`]）。
    alt: String,
    /// 省データの間に出す、押して取りに行くボタンの文。
    load_label: String,
    /// 取れなかったときの文。
    failed_note: String,
    #[prop(into)] saver: Signal<bool>,
) -> impl IntoView {
    let asked = RwSignal::new(false);
    let failed = RwSignal::new(false);
    // 取り直した回数。0 でなければ、パスに付けてブラウザの持つ結果を使わない。
    let attempt = RwSignal::new(0_u32);
    let zoomed = RwSignal::new(false);
    let opener = NodeRef::<leptos::html::A>::new();
    let src = StoredValue::new(src);
    let alt = StoredValue::new(alt);
    let load_label = StoredValue::new(load_label);
    let failed_note = StoredValue::new(failed_note);
    let shown_src = move || {
        let src = src.try_get_value().unwrap_or_default();
        retry_src(&src, attempt.try_get().unwrap_or(0))
    };
    // 閉じたら、開いた画像へ焦点を戻す。
    let close = move || {
        zoomed.try_set(false);
        if let Some(link) = opener.try_get_untracked().flatten() {
            let _ = link.focus();
        }
    };
    move || {
        if failed.try_get().unwrap_or(false) {
            let retry = move |_| {
                attempt.try_update(|n| *n = n.wrapping_add(1));
                failed.try_set(false);
            };
            return view! {
                <span class="attach-failed">
                    <span class="weak">{failed_note.try_get_value().unwrap_or_default()}</span>
                    <button type="button" class="attach-load" on:click=retry>"もう一度"</button>
                </span>
            }
            .into_any();
        }
        if saver.try_get().unwrap_or(true) && !asked.try_get().unwrap_or(false) {
            return view! {
                <button type="button" class="attach-load" on:click=move |_| { asked.try_set(true); }>
                    {load_label.try_get_value().unwrap_or_default()}
                </button>
            }
            .into_any();
        }
        let href = shown_src();
        let link = href.clone();
        let alt_text = alt.try_get_value().unwrap_or_default();
        // 押すと画面いっぱいに広げる。新しいタブで開く操作（長押しや中ボタン）は、リンクのまま使える。
        let open = move |ev: leptos::ev::MouseEvent| {
            if ev.button() == 0 && !(ev.ctrl_key() || ev.meta_key() || ev.shift_key()) {
                ev.prevent_default();
                zoomed.try_set(true);
            }
        };
        view! {
            <a node_ref=opener href=link target="_blank" rel="noopener" class="attach-open" title="押すと大きく出します" on:click=open>
                <img
                    src=href
                    loading="lazy"
                    width=size.map(|(width, _)| width)
                    height=size.map(|(_, height)| height)
                    alt=alt_text
                    on:error=move |_| { failed.try_set(true); }
                />
            </a>
            // 外枠（下から開く欄など）の中でも画面いっぱいに出すよう、body の直下に置く。
            <Show when=move || zoomed.try_get().unwrap_or(false)>
                <leptos::portal::Portal>
                    <ZoomDialog
                        src=shown_src()
                        alt=alt.try_get_value().unwrap_or_default()
                        close=Callback::new(move |()| close())
                    />
                </leptos::portal::Portal>
            </Show>
        }
        .into_any()
    }
}

/// 画像を画面いっぱいに出す欄。開いたら「閉じる」へ焦点を置き、Esc かどこかを押すと閉じる。
#[component]
fn ZoomDialog(src: String, alt: String, close: Callback<()>) -> impl IntoView {
    let close_button = NodeRef::<leptos::html::Button>::new();
    Effect::new(move |_| {
        if let Some(button) = close_button.try_get().flatten() {
            let _ = button.focus();
        }
    });
    let esc = window_event_listener(leptos::ev::keydown, move |event: web_sys::KeyboardEvent| {
        if event.key() == "Escape" && !event.is_composing() {
            event.prevent_default();
            close.run(());
        }
    });
    on_cleanup(move || esc.remove());
    view! {
        <div
            class="attach-zoom"
            role="dialog"
            aria-modal="true"
            aria-label="画像を大きく出しています"
            on:click=move |_| close.run(())
        >
            <img src=src alt=alt />
            <button type="button" class="attach-zoom-close" node_ref=close_button>"閉じる"</button>
        </div>
    }
}

/// 送った発言に添えた写真の小さな表示。押すと大きく出す。
#[component]
pub fn AttachmentThumbs(
    attachments: Vec<AttachmentRef>,
    /// 省データの間は、押すまで取らない。
    #[prop(into, default = Signal::stored(false))]
    saver: Signal<bool>,
) -> impl IntoView {
    (!attachments.is_empty()).then(|| {
        view! {
            <div class="attach-thumbs">
                {attachments
                    .into_iter()
                    .map(|image| {
                        view! {
                            <ConversationImage
                                src=route::api_path(SessionRoute::GetAttachment, &[&image.id.0])
                                size=(image.width, image.height)
                                alt=image_alt("添えた写真", &image.content_type, Some(image.size_bytes))
                                load_label=load_label("写真", Some(image.size_bytes))
                                failed_note="写真を読み込めませんでした。".to_string()
                                saver=saver
                            />
                        }
                    })
                    .collect_view()}
            </div>
        }
    })
}
