//! Web Share API（`navigator.share`）。確認済みの下書きの文と、取った動画のファイルを OS の共有シートへ渡す。
//!
//! Deck は Slack に直接投稿しない。チャンネルを選んで送るのは利用者が共有シートで行う。
//! web-sys の `Navigator::share` は不安定な API なので、`js_sys::Reflect` で呼ぶ。

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, File, FilePropertyBag};

use crate::threads::SharePlan;

/// 共有できなかった理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareError {
    /// このブラウザは `navigator.share` を持たない、またはこのファイルを渡せない。
    Unsupported,
    /// 利用者が共有シートを閉じた。失敗ではない。
    Cancelled,
    Failed(String),
}

fn navigator() -> Option<JsValue> {
    let window = web_sys::window()?;
    Reflect::get(&window, &"navigator".into()).ok()
}

fn method(object: &JsValue, name: &str) -> Option<Function> {
    Reflect::get(object, &name.into())
        .ok()
        .and_then(|value| value.dyn_into::<Function>().ok())
}

/// `navigator.share` があるか。なければ共有のボタンを出さずに理由を出す。
pub fn supported() -> bool {
    navigator().is_some_and(|nav| method(&nav, "share").is_some())
}

/// 取った動画か画像を、共有で渡すファイルにする。
pub fn make_file(blob: &Blob, name: &str, content_type: &str) -> Result<File, ShareError> {
    let parts = Array::of1(blob);
    let options = FilePropertyBag::new();
    options.set_type(content_type);
    File::new_with_blob_sequence_and_options(&parts, name, &options).map_err(failed)
}

fn failed(error: JsValue) -> ShareError {
    ShareError::Failed(
        Reflect::get(&error, &"message".into())
            .ok()
            .and_then(|message| message.as_string())
            .or_else(|| error.as_string())
            .unwrap_or_else(|| "共有に失敗した".to_owned()),
    )
}

/// 共有シートを開く。**利用者のタップの処理の中で、待たずに呼ぶ**（iOS の Safari は、
/// タップから離れた処理での `share()` を断る）。返した [`Promise`] を [`finish`] で待つ。
pub fn begin(plan: &SharePlan, file: Option<&File>) -> Result<Promise, ShareError> {
    let nav = navigator().ok_or(ShareError::Unsupported)?;
    let share = method(&nav, "share").ok_or(ShareError::Unsupported)?;
    let data = Object::new();
    Reflect::set(&data, &"text".into(), &plan.text.as_str().into()).map_err(failed)?;
    if let Some(file) = file {
        Reflect::set(&data, &"files".into(), &Array::of1(file)).map_err(failed)?;
        // ファイルを渡せない環境（デスクトップの一部のブラウザなど）では、先に断る。
        if let Some(can_share) = method(&nav, "canShare") {
            let allowed = can_share.call1(&nav, &data).map_err(failed)?;
            if allowed.as_bool() == Some(false) {
                return Err(ShareError::Unsupported);
            }
        }
    }
    let promise = share.call1(&nav, &data).map_err(failed)?;
    promise.dyn_into::<Promise>().map_err(failed)
}

/// 共有シートが閉じるまで待つ。
pub async fn finish(promise: Promise) -> Result<(), ShareError> {
    match JsFuture::from(promise).await {
        Ok(_) => Ok(()),
        Err(error) => {
            let name = Reflect::get(&error, &"name".into())
                .ok()
                .and_then(|name| name.as_string());
            Err(match name.as_deref() {
                Some("AbortError") => ShareError::Cancelled,
                _ => failed(error),
            })
        }
    }
}
