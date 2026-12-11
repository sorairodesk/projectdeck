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

use crate::attach::{declared_type, fit, is_accepted, needs_shrink};
use crate::client;
use crate::route;

/// 上げ済みで、まだ送っていない写真。
#[derive(Clone, PartialEq)]
struct StagedImage {
    reference: AttachmentRef,
    /// 見本に使うブラウザの中の URL（捨てるときに解放する）。
    preview: String,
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
                let _ = Url::revoke_object_url(&image.preview);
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
                    let _ = Url::revoke_object_url(&image.preview);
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
    Ok(StagedImage { reference, preview })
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

/// 写真を選ぶボタンと、添えた写真の見本。入力欄の近くに置く。
#[component]
pub fn AttachBar(
    staged: Staged,
    #[prop(into, default = Signal::stored(false))] disabled: Signal<bool>,
) -> impl IntoView {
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
                    view! {
                        <span class="attach-thumb">
                            <img
                                src=image.preview.clone()
                                alt="添える写真"
                            />
                            <button
                                type="button"
                                class="attach-remove"
                                aria-label="この写真を外す"
                                on:click=move |_| staged.remove(&id)
                            >
                                "×"
                            </button>
                        </span>
                    }
                }
            />
            {move || staged.uploading().then(|| view! { <span class="weak" role="status">"写真を上げています…"</span> })}
            {move || staged.error.get().map(|m| view! { <span class="notice notice-error" role="alert">{m}</span> })}
        </div>
    }
}

/// 送った発言に添えた写真の小さな表示。開くと元の大きさで見られる。
#[component]
pub fn AttachmentThumbs(attachments: Vec<AttachmentRef>) -> impl IntoView {
    (!attachments.is_empty()).then(|| {
        view! {
            <div class="attach-thumbs">
                {attachments
                    .into_iter()
                    .map(|image| {
                        let href = route::api_path(SessionRoute::GetAttachment, &[&image.id.0]);
                        let link = href.clone();
                        view! {
                            <a href=link target="_blank" rel="noopener">
                                <img
                                    src=href
                                    loading="lazy"
                                    width=image.width
                                    height=image.height
                                    alt="添えた写真"
                                />
                            </a>
                        }
                    })
                    .collect_view()}
            </div>
        }
    })
}
