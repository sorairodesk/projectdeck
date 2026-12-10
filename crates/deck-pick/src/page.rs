//! 別のオリジンの画面に付ける入口。`page` の feature のときだけ組み込み、単体の bundle
//! として読み込まれたときに呼ばれる。
//!
//! ページの末尾に host 要素を1つ足して [`crate::mount`] し、右下に「要素を選ぶ」ボタンを置く。
//! 画面の持ち主は deck-web と同じく `GET /v2/ui-pick/context` が URL から決め、企画の mod の
//! 画面の指定にあるオリジンにだけ、サービスが CORS を開ける。

use std::cell::RefCell;
use std::rc::Rc;

use deck_api::{ProjectId, SessionId};
use wasm_bindgen::prelude::*;
use web_sys::{Element, Event};

use crate::dom::document;
use crate::picker::{Options, Status, mount};

/// host 要素に直接付ける見た目。ページの CSS より強いよう、属性で付ける。帯を画面の上に出し、
/// ページのどの重なりよりも上に置く。帯がないときは高さがないので、ページの操作を妨げない。
const HOST_STYLE: &str = "position: fixed; top: 0; left: 0; right: 0; z-index: 2147483647;";

/// ページ（shadow DOM の外）に足す見た目。選んでいる間、ページのカーソルを十字にする。
const PAGE_STYLE: &str = ".up-picking, .up-picking * { cursor: crosshair !important; }";

const LAUNCH_ICON: &str = "<svg viewBox=\"0 0 20 20\" width=\"16\" height=\"16\" aria-hidden=\"true\">\
<circle cx=\"10\" cy=\"10\" r=\"6.5\" />\
<path d=\"M10 1.5V5.5M10 14.5V18.5M1.5 10H5.5M14.5 10H18.5\" /></svg>\
<span class=\"up-pick-label\">要素を選ぶ</span>";

/// `base_url` は deck-service の URL（末尾の `/` なし）、`stylesheet` は shadow DOM の中で読む
/// `pick.css` の URL。`theme` が `light` なら明るい配色にする。
#[wasm_bindgen]
pub fn start_pick(
    base_url: String,
    stylesheet: String,
    theme: Option<String>,
) -> Result<(), JsValue> {
    let document = document();
    let body = document
        .body()
        .ok_or_else(|| JsValue::from_str("body がない"))?;
    let style = document.create_element("style")?;
    style.set_text_content(Some(PAGE_STYLE));
    body.append_child(&style)?;
    let host = document.create_element("div")?;
    host.set_attribute("style", HOST_STYLE)?;
    host.set_attribute("data-deck-pick", "")?;
    if theme.as_deref() == Some("light") {
        host.set_attribute("data-theme", "light")?;
    }
    body.append_child(&host)?;

    let launch: Rc<RefCell<Option<Element>>> = Rc::default();
    let on_status = {
        let launch = Rc::clone(&launch);
        move |status: Status| {
            if let Some(button) = launch.borrow().as_ref() {
                draw_launch(button, status);
            }
        }
    };
    let dot_base = base_url.clone();
    let session_base = base_url.clone();
    let picker = mount(Options {
        host: host.clone(),
        stylesheet: Some(stylesheet),
        base_url,
        // 企画の一覧は持たないので、持ち主の名前はサービスが返すものを使う。
        names: Box::new(|_| String::new()),
        viewing: Box::new(|| None),
        dot_href: Box::new(move |project: &ProjectId| {
            format!("{dot_base}/web/#/projects/{}/dot", encode(&project.0))
        }),
        session_href: Box::new(move |session: &SessionId| {
            format!("{session_base}/web/#/sessions/{}", encode(&session.0))
        }),
        on_status: Box::new(on_status),
    })?;

    let root = host
        .shadow_root()
        .ok_or_else(|| JsValue::from_str("shadow root がない"))?;
    let button = document.create_element("button")?;
    button.set_class_name("up-pick-btn up-launch");
    button.set_attribute("type", "button")?;
    button.set_attribute("title", "画面の要素を選んで指示を出す（Alt+Shift+P）")?;
    button.set_inner_html(LAUNCH_ICON);
    draw_launch(&button, Status::default());
    let click = Closure::<dyn FnMut(Event)>::new(move |_: Event| picker.toggle());
    button.add_event_listener_with_callback("click", click.as_ref().unchecked_ref())?;
    // ボタンとページが続く間は残す。
    click.forget();
    root.append_child(&button)?;
    *launch.borrow_mut() = Some(button);
    Ok(())
}

/// この画面で使えるときだけ出し、選んでいる間は押した見た目にする。
fn draw_launch(button: &Element, status: Status) {
    let _ = if status.available {
        button.remove_attribute("hidden")
    } else {
        button.set_attribute("hidden", "")
    };
    let _ = button.class_list().toggle_with_force("on", status.picking);
    let _ = button.set_attribute("aria-pressed", &status.picking.to_string());
}

fn encode(text: &str) -> String {
    js_sys::encode_uri_component(text).into()
}
