//! 会話の右の欄に開いた画面（iframe、`?embed=quote`）の側。
//!
//! 親の画面から「選ぶ」と言われている間だけ、押した要素を選ぶ（ページは動かさない）。選んだ要素は
//! [`FromFrame::Picked`] で親へ送り、続けて選べる。ふだんは何もせず、欄の中の画面はそのまま操作できる。
//! 親からの合図とこちらからの通知は、同じオリジンの親だけとやり取りする。

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AddEventListenerOptions, Element, Event, EventTarget, KeyboardEvent, MessageEvent, MouseEvent,
};

use crate::dom::{self, document, window};
use crate::quote::{FromFrame, ToFrame};

/// 選んでいる間、`<html>` に付けるクラス（カーソルを十字にする）。
const PICKING: &str = "up-picking";
const PAGE_STYLE: &str = ".up-picking, .up-picking * { cursor: crosshair !important; }";
/// カーソルの下の要素の枠。ページの要素には手を入れず、上に重ねる。
const OUTLINE_STYLE: &str = "position: fixed; z-index: 2147483647; pointer-events: none; \
box-sizing: border-box; border: 2px solid #4f8cff; background: rgba(79, 140, 255, 0.12); display: none;";

struct State {
    picking: bool,
    outline: Element,
}

type Shared = Rc<RefCell<State>>;

/// 欄の画面として動く。親の画面がなければ（単独で開いたとき）何もしない。
pub fn start() -> Result<(), JsValue> {
    let window = window();
    if window.parent()?.is_none_or(|parent| parent == window) {
        return Ok(());
    }
    let document = document();
    let body = document
        .body()
        .ok_or_else(|| JsValue::from_str("body がない"))?;
    let style = document.create_element("style")?;
    style.set_text_content(Some(PAGE_STYLE));
    body.append_child(&style)?;
    let outline = document.create_element("div")?;
    outline.set_attribute("style", OUTLINE_STYLE)?;
    outline.set_attribute("data-pick-ignore", "")?;
    body.append_child(&outline)?;
    let state: Shared = Rc::new(RefCell::new(State {
        picking: false,
        outline,
    }));

    for name in [
        "click",
        "dblclick",
        "auxclick",
        "pointerdown",
        "pointerup",
        "mousedown",
        "mouseup",
        "submit",
    ] {
        listen(&window, name, &state, intercept)?;
    }
    listen(&window, "pointermove", &state, hover)?;
    listen(&window, "keydown", &state, key_down)?;
    listen(&window, "scroll", &state, |state, _: Event| {
        hide_outline(state)
    })?;

    let for_message = Rc::clone(&state);
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        on_message(&for_message, &event);
    });
    window.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref())?;
    on_message.forget();

    post(&FromFrame::Ready);
    Ok(())
}

fn listen<E: JsCast + 'static>(
    target: &EventTarget,
    name: &str,
    state: &Shared,
    handler: fn(&Shared, E),
) -> Result<(), JsValue> {
    let state = Rc::clone(state);
    let closure = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
        if let Ok(event) = event.dyn_into::<E>() {
            handler(&state, event);
        }
    });
    let options = AddEventListenerOptions::new();
    // ページの部品より先に受け取る。
    options.set_capture(true);
    target.add_event_listener_with_callback_and_add_event_listener_options(
        name,
        closure.as_ref().unchecked_ref(),
        &options,
    )?;
    closure.forget();
    Ok(())
}

/// 親の画面へ送る。親のオリジンは自分と同じ。
fn post(message: &FromFrame) {
    let window = window();
    let Ok(Some(parent)) = window.parent() else {
        return;
    };
    let Ok(json) = serde_json::to_string(message) else {
        return;
    };
    let origin = window.location().origin().unwrap_or_default();
    let _ = parent.post_message(&JsValue::from_str(&json), &origin);
}

fn on_message(state: &Shared, event: &MessageEvent) {
    let window = window();
    // 同じオリジンの親だけから受ける。
    if event.origin() != window.location().origin().unwrap_or_default() {
        return;
    }
    let from_parent = match (event.source(), window.parent()) {
        (Some(source), Ok(Some(parent))) => JsValue::from(source) == JsValue::from(parent),
        _ => false,
    };
    if !from_parent {
        return;
    }
    let Some(text) = event.data().as_string() else {
        return;
    };
    if let Ok(ToFrame::Picking { on }) = serde_json::from_str::<ToFrame>(&text) {
        set_picking(state, on);
    }
}

fn set_picking(state: &Shared, on: bool) {
    state.borrow_mut().picking = on;
    if let Some(root) = document().document_element() {
        let _ = root.class_list().toggle_with_force(PICKING, on);
    }
    if !on {
        hide_outline(state);
    }
}

fn hide_outline(state: &Shared) {
    let _ = state
        .borrow()
        .outline
        .set_attribute("style", &format!("{OUTLINE_STYLE} display: none;"));
}

fn target_element(event: &Event) -> Option<Element> {
    event.target()?.dyn_into().ok()
}

/// 選んでいる間は、押してもページは動かさない。押した要素を選んで親へ送り、選ぶ状態は続ける。
fn intercept(state: &Shared, event: Event) {
    if !state.borrow().picking {
        return;
    }
    let Some(target) = target_element(&event) else {
        return;
    };
    event.prevent_default();
    event.stop_immediate_propagation();
    // 使えない状態のボタンは click が起きないので、離したときに選ぶ。
    let disabled = target.closest(":disabled").ok().flatten().is_some();
    let chosen = match event.type_().as_str() {
        "click" => !disabled,
        "pointerup" => disabled,
        _ => false,
    };
    // キーボードで押したときの click（detail が 0）は、フォーカスのある要素を選んでしまうので選ばない。
    let by_pointer = event
        .dyn_ref::<MouseEvent>()
        .is_some_and(|e| e.detail() > 0 || e.type_() == "pointerup");
    if chosen && by_pointer {
        let Some(target) = dom::target_of(target) else {
            return;
        };
        post(&FromFrame::Picked {
            page: dom::page_context(),
            element: dom::describe(&target, None),
        });
    }
}

fn hover(state: &Shared, event: MouseEvent) {
    if !state.borrow().picking {
        return;
    }
    let Some(target) = target_element(&event).and_then(dom::target_of) else {
        hide_outline(state);
        return;
    };
    let rect = target.get_bounding_client_rect();
    let _ = state.borrow().outline.set_attribute(
        "style",
        &format!(
            "{OUTLINE_STYLE} display: block; left: {}px; top: {}px; width: {}px; height: {}px;",
            rect.left(),
            rect.top(),
            rect.width(),
            rect.height()
        ),
    );
}

/// Esc で選ぶ状態を終える。終えたことは親へ知らせる。
fn key_down(state: &Shared, event: KeyboardEvent) {
    if state.borrow().picking && event.key() == "Escape" && !event.is_composing() {
        event.prevent_default();
        set_picking(state, false);
        post(&FromFrame::Picking { on: false });
    }
}
