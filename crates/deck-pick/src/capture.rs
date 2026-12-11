//! 画面を1枚撮る。
//!
//! 画面共有の API（`getDisplayMedia`）で、このタブを1枚だけ撮る。撮るたびにブラウザが許可を聞くので、
//! 自動では撮らず、欄の「画面を撮る」を押したときだけ撮る。DOM を絵に描き直す方法は、依存が増えて
//! 実物と見た目がずれるので使わない。
//!
//! `getDisplayMedia` は安全な文脈（https と localhost）にしかなく、スマートフォンのブラウザにもない。
//! 使えない画面ではボタンを出さず、これまでどおり貼るか落とす。

use js_sys::{Function, Object, Promise, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, CanvasRenderingContext2d, Element, File, FilePropertyBag, HtmlCanvasElement, HtmlElement,
    HtmlVideoElement, MediaStream, MediaStreamTrack,
};

use crate::base::{self, Crop};
use crate::dom::{document, window};

/// 欄と枠を隠してから、隠れた絵が届くまで待つ時間（ミリ秒）。
const SETTLE_MS: i32 = 300;

fn media_devices() -> Option<JsValue> {
    Reflect::get(&window().navigator(), &"mediaDevices".into())
        .ok()
        .filter(|devices| devices.is_object())
}

/// この画面で撮れるか。
pub fn available() -> bool {
    window().is_secure_context()
        && media_devices().is_some_and(|devices| {
            Reflect::get(&devices, &"getDisplayMedia".into()).is_ok_and(|f| f.is_function())
        })
}

/// ブラウザに許可を求める。押した操作の中で呼ぶ（そうでないと断られる）。
pub fn request() -> Result<Promise, JsValue> {
    let devices = media_devices().ok_or_else(|| JsValue::from_str("mediaDevices がない"))?;
    let options = Object::new();
    Reflect::set(&options, &"video".into(), &JsValue::TRUE)?;
    Reflect::set(&options, &"audio".into(), &JsValue::FALSE)?;
    // Chrome では、このタブを最初の候補にし、ほかの画面への切り替えを出さない。
    Reflect::set(&options, &"preferCurrentTab".into(), &JsValue::TRUE)?;
    Reflect::set(&options, &"selfBrowserSurface".into(), &"include".into())?;
    Reflect::set(&options, &"surfaceSwitching".into(), &"exclude".into())?;
    let get: Function = Reflect::get(&devices, &"getDisplayMedia".into())?.dyn_into()?;
    get.call1(&devices, &options)?.dyn_into()
}

fn sleep(ms: i32) -> JsFuture {
    let promise = Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    JsFuture::from(promise)
}

fn stop(stream: &MediaStream) {
    for track in stream.get_tracks() {
        if let Ok(track) = track.dyn_into::<MediaStreamTrack>() {
            track.stop();
        }
    }
}

/// 選んだのがタブでなければ（画面全体やウインドウ）、`false`。値がないブラウザは確かめない。
fn is_browser_tab(stream: &MediaStream) -> bool {
    let Some(track) = stream
        .get_video_tracks()
        .get(0)
        .dyn_into::<MediaStreamTrack>()
        .ok()
    else {
        return false;
    };
    let settings = track.get_settings();
    Reflect::get(&settings, &"displaySurface".into())
        .ok()
        .and_then(|surface| surface.as_string())
        .is_none_or(|surface| surface == "browser")
}

/// 許可が出たら、`hidden` を隠して1枚撮り、`elements` を余白ごと切り抜いた PNG にする。
/// 撮り終えたら、許可の結果にかかわらず共有を止め、隠したものを戻す。
pub async fn shoot(
    permission: Promise,
    hidden: &Element,
    elements: &[Element],
) -> Result<File, &'static str> {
    let stream: MediaStream = JsFuture::from(permission)
        .await
        .ok()
        .and_then(|stream| stream.dyn_into().ok())
        .ok_or("画面を撮れませんでした（許可されなかったか、取り消されました）。")?;
    let hidden = hidden.dyn_ref::<HtmlElement>();
    if let Some(hidden) = hidden {
        let _ = hidden.style().set_property("visibility", "hidden");
    }
    let shot = grab(&stream, elements).await;
    stop(&stream);
    if let Some(hidden) = hidden {
        let _ = hidden.style().remove_property("visibility");
    }
    shot
}

async fn grab(stream: &MediaStream, elements: &[Element]) -> Result<File, &'static str> {
    const FAILED: &str = "画面を撮れませんでした。";
    if !is_browser_tab(stream) {
        return Err("このタブを選んで撮ってください。");
    }
    let video: HtmlVideoElement = document()
        .create_element("video")
        .map_err(|_| FAILED)?
        .dyn_into()
        .map_err(|_| FAILED)?;
    video.set_muted(true);
    video.set_src_object(Some(stream));
    if let Ok(playing) = video.play() {
        JsFuture::from(playing).await.map_err(|_| FAILED)?;
    }
    let _ = sleep(SETTLE_MS).await;
    let frame = (video.video_width(), video.video_height());
    let viewport = (
        window()
            .inner_width()
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
        window()
            .inner_height()
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
    );
    if !base::same_surface(viewport, frame) {
        return Err("このタブを選んで撮ってください。");
    }
    let rects: Vec<(f64, f64, f64, f64)> = elements
        .iter()
        .filter(|element| element.is_connected())
        .map(|element| {
            let rect = element.get_bounding_client_rect();
            (rect.left(), rect.top(), rect.width(), rect.height())
        })
        .collect();
    let crop = base::capture_crop(&rects, viewport, frame);
    let blob = draw(&video, crop).await.ok_or(FAILED)?;
    let options = FilePropertyBag::new();
    options.set_type("image/png");
    let parts = js_sys::Array::of1(&blob);
    File::new_with_blob_sequence_and_options(&parts, "画面.png", &options).map_err(|_| FAILED)
}

/// 絵の `crop` の範囲を PNG にする。
async fn draw(video: &HtmlVideoElement, crop: Crop) -> Option<Blob> {
    let canvas: HtmlCanvasElement = document().create_element("canvas").ok()?.dyn_into().ok()?;
    canvas.set_width(crop.width);
    canvas.set_height(crop.height);
    let context: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    context
        .draw_image_with_html_video_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
            video,
            f64::from(crop.x),
            f64::from(crop.y),
            f64::from(crop.width),
            f64::from(crop.height),
            0.0,
            0.0,
            f64::from(crop.width),
            f64::from(crop.height),
        )
        .ok()?;
    let promise = Promise::new(&mut |resolve, _| {
        let fallback = resolve.clone();
        let done = Closure::once_into_js(move |blob: JsValue| {
            let _ = resolve.call1(&JsValue::NULL, &blob);
        });
        // 呼べなかったときは、空の値で終える（待ち続けない）。
        if canvas.to_blob(done.unchecked_ref()).is_err() {
            let _ = fallback.call1(&JsValue::NULL, &JsValue::NULL);
        }
    });
    JsFuture::from(promise).await.ok()?.dyn_into().ok()
}
