//! ページ（shadow DOM の外）の要素を読む。

use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Document, Element, HtmlElement, Node, Window};

use crate::selector::{self, KEY_ATTR, Level, MARK_ATTR};
use deck_api::{IdempotencyKey, PageContext, PageRect, PickedElement, UiMark, Viewport};

pub fn window() -> Window {
    web_sys::window().expect("ブラウザの中で動かす")
}

pub fn document() -> Document {
    window().document().expect("ブラウザの中で動かす")
}

pub fn href() -> String {
    window().location().href().unwrap_or_default()
}

/// 選ぶ対象にする要素。絵の中の線などは、絵全体を指す。ページ全体は対象にしない。
pub fn target_of(element: Element) -> Option<Element> {
    let element = element.closest("svg").ok().flatten().unwrap_or(element);
    (!matches!(element.local_name().as_str(), "html" | "body")).then_some(element)
}

fn level(element: &Element) -> Level {
    let tag = element.local_name();
    let mut nth = 1;
    let mut sibling = element.previous_element_sibling();
    while let Some(s) = sibling {
        if s.local_name() == tag {
            nth += 1;
        }
        sibling = s.previous_element_sibling();
    }
    let mark = element.get_attribute(MARK_ATTR).map(|name| UiMark {
        name,
        key: element.get_attribute(KEY_ATTR),
    });
    Level { tag, nth, mark }
}

/// 要素から `body` の手前までを、内側から外側へ並べる。
pub fn levels(element: &Element) -> Vec<Level> {
    let mut out = Vec::new();
    let mut current = Some(element.clone());
    while let Some(element) = current {
        if matches!(element.local_name().as_str(), "html" | "body") {
            break;
        }
        out.push(level(&element));
        current = element.parent_element();
    }
    out
}

fn is_unique(selector: &str) -> bool {
    document()
        .query_selector_all(selector)
        .is_ok_and(|list| list.length() == 1)
}

fn text_of(element: &Element) -> String {
    match element.dyn_ref::<HtmlElement>() {
        Some(html) => html.inner_text(),
        None => element.text_content().unwrap_or_default(),
    }
}

fn pixels(value: f64) -> u32 {
    value.max(0.0).floor() as u32
}

/// 要素を送る形にする。
///
/// `band` は選んでいる間だけ出す帯。帯より後ろの要素は帯の高さだけ下がっているので、
/// ふだんの画面の位置に戻して記録する。帯のない欄の画面（`embed`）は `None`。
pub fn describe(element: &Element, band: Option<&HtmlElement>) -> PickedElement {
    let levels = levels(element);
    let rect = element.get_bounding_client_rect();
    let scroll_x = window().scroll_x().unwrap_or(0.0);
    let scroll_y = window().scroll_y().unwrap_or(0.0);
    // 帯は shadow DOM の中にあるので、文書の中の前後は host で比べる。
    let after_band = band.is_some_and(|band| {
        band.get_root_node()
            .dyn_into::<web_sys::ShadowRoot>()
            .is_ok_and(|root| {
                root.host().compare_document_position(element) & Node::DOCUMENT_POSITION_FOLLOWING
                    != 0
            })
    });
    let shift = if let (true, Some(band)) = (after_band, band) {
        f64::from(band.offset_height())
    } else {
        0.0
    };
    let rect = PageRect {
        x: pixels(rect.left() + scroll_x),
        y: pixels(rect.top() + scroll_y - shift),
        width: pixels(rect.width()),
        height: pixels(rect.height()),
    };
    selector::picked_element(&levels, is_unique, &text_of(element), rect)
}

pub fn page_context() -> PageContext {
    let size = |value: Result<JsValue, JsValue>| {
        pixels(value.ok().and_then(|v| v.as_f64()).unwrap_or(0.0))
    };
    PageContext {
        url: href(),
        title: document().title(),
        viewport: Viewport {
            width: size(window().inner_width()),
            height: size(window().inner_height()),
        },
    }
}

/// 二重送信を防ぐキー。http の画面では `crypto.randomUUID` が使えないので、時刻と乱数で作る。
pub fn new_key() -> IdempotencyKey {
    let random = (js_sys::Math::random() * 9.0e15) as u64;
    IdempotencyKey(format!(
        "ui-pick-{:x}-{random:x}",
        js_sys::Date::now() as u64
    ))
}

/// 文をクリップボードに入れる。押した操作の中で呼ぶ。
///
/// `navigator.clipboard` は安全な文脈（https と localhost）にしかない。Tailscale の http で開いた
/// 画面にはないので、そのときは隠した textarea を選んで `execCommand("copy")` で写す。
pub fn copy_text(text: &str) -> Copy {
    use js_sys::{Function, Promise, Reflect};
    let navigator = window().navigator();
    let clipboard = Reflect::get(&navigator, &JsValue::from_str("clipboard")).unwrap_or_default();
    let promise = if clipboard.is_object() {
        Reflect::get(&clipboard, &JsValue::from_str("writeText"))
            .ok()
            .and_then(|f| f.dyn_into::<Function>().ok())
            .and_then(|f| f.call1(&clipboard, &JsValue::from_str(text)).ok())
            .and_then(|p| p.dyn_into::<Promise>().ok())
    } else {
        None
    };
    match promise {
        Some(promise) => Copy::Waiting(promise),
        None => Copy::Done(copy_by_selection(text)),
    }
}

/// [`copy_text`] の結果。
pub enum Copy {
    Done(bool),
    /// `navigator.clipboard.writeText` の結果を待つ。断られたら [`copy_by_selection`] を試す。
    Waiting(js_sys::Promise),
}

/// 隠した textarea を選んで写す。
pub fn copy_by_selection(text: &str) -> bool {
    use js_sys::{Function, Reflect};
    let document = document();
    let Some(body) = document.body() else {
        return false;
    };
    let Some(area) = document
        .create_element("textarea")
        .ok()
        .and_then(|a| a.dyn_into::<web_sys::HtmlTextAreaElement>().ok())
    else {
        return false;
    };
    area.set_value(text);
    let _ = area.set_attribute("readonly", "");
    let _ = area.set_attribute("data-pick-ignore", "");
    let _ = area.set_attribute(
        "style",
        "position:fixed;top:0;left:-9999px;width:1px;height:1px;opacity:0",
    );
    if body.append_child(&area).is_err() {
        return false;
    }
    area.select();
    let _ = area.set_selection_range(0, u32::try_from(text.len()).unwrap_or(u32::MAX));
    let copied = Reflect::get(&document, &JsValue::from_str("execCommand"))
        .ok()
        .and_then(|f| f.dyn_into::<Function>().ok())
        .and_then(|f| f.call1(&document, &JsValue::from_str("copy")).ok())
        .and_then(|r| r.as_bool())
        .unwrap_or(false);
    area.remove();
    copied
}
