//! 企画のピン留め（#172）の画面側。決め事は [`crate::pin`]。
//!
//! ピンの表はアプリが持つ（画面の Owner に属さない）。保存先（localStorage）はほかのタブと分け合い、
//! 書くときはいつも保存先を読み直してその操作だけを当てる（ほかのタブの変更を消さない）。ほかのタブが
//! 書いたら `storage` の出来事で読み直す。保存先が使えない、書けないときは、画面の中の表だけで続ける。

use std::cell::Cell;

use deck_api::StateSnapshot;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::browser;
use crate::cards::{self, Board};
use crate::pin::{self, Pins};
use crate::view::snooze as snoozing;

thread_local! {
    /// この端末でピン留めした企画。アプリが開いている間ずっと持つ。
    static PINS: ArcRwSignal<Pins> = ArcRwSignal::new(browser::stored_pins().unwrap_or_default());
    /// [`install`] を済ませたか。
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    /// 読み上げに渡す、最後に付け外ししたピンの知らせ（[`PinStatus`] が出す）。
    static STATUS: ArcRwSignal<String> = ArcRwSignal::new(String::new());
}

/// ピンの表で読む。読んだところは、表が変わったときに描き直す。
fn with<R>(read: impl FnOnce(&Pins) -> R) -> R {
    PINS.with(|pins| pins.with(read))
}

/// 企画の一覧。判断待ちの数からスヌーズ中を除き、この端末のピン留めを最上部に置く（ほかは色相の順）。
pub fn board(snapshot: &StateSnapshot) -> Board {
    with(|pins| {
        snoozing::with(|snoozes, now| {
            cards::board_except(snapshot, &|item| snoozes.is_snoozed(&item.id, now), &|id| {
                pins.contains(&id.0)
            })
        })
    })
}

/// 画面の中の表を `table` にする（違うときだけ描き直す）。
fn replace(table: Pins) {
    PINS.with(|all| {
        all.try_maybe_update(|pins| {
            let changed = *pins != table;
            if changed {
                *pins = table;
            }
            (changed, ())
        });
    });
}

/// 企画 `id` のピン留めを `on` にする。保存先を読み直して、この操作だけを当てて書く。
pub fn set(id: &str, on: bool) {
    let mut table = browser::stored_pins()
        .or_else(|| PINS.with(|all| all.try_with_untracked(Clone::clone)))
        .unwrap_or_default();
    if table.set(id, on) {
        // 書けなくても、画面の中では続ける（次に読み直すまで）。
        browser::store_pins(&table);
    }
    replace(table);
}

/// 企画のプレートの押しピンのボタンから付け外しする。`set` に加えて、読み上げに知らせ、
/// ボタンに焦点があったら描き直したあとの同じ企画のボタンへ焦点を戻す
/// （一覧の並びが変わり、プレートが作り直されて焦点が消えるため）。
pub fn toggle_from_button(id: &str, name: &str, on: bool) {
    let had_focus = document()
        .active_element()
        .is_some_and(|element| is_pin_button(&element, id));
    set(id, on);
    let note = if on {
        format!("{name} をピン留めしました")
    } else {
        format!("{name} のピン留めを外しました")
    };
    STATUS.with(|status| status.try_set(note));
    if had_focus {
        let id = id.to_owned();
        request_animation_frame(move || focus_pin_button(&id));
    }
}

/// `element` が企画 `id` の押しピンのボタンか。
fn is_pin_button(element: &web_sys::Element, id: &str) -> bool {
    element.get_attribute("data-ui").as_deref() == Some("project-pin")
        && element.get_attribute("data-ui-key").as_deref() == Some(id)
}

/// 企画 `id` の押しピンのボタンへ焦点を置く。ID を CSS の選び方に埋めないよう、ボタンを集めて比べる。
fn focus_pin_button(id: &str) {
    let Ok(buttons) = document().query_selector_all(r#"[data-ui="project-pin"]"#) else {
        return;
    };
    let found = (0..buttons.length())
        .filter_map(|i| buttons.get(i))
        .filter_map(|node| node.dyn_into::<web_sys::HtmlElement>().ok())
        .find(|button| is_pin_button(button, id));
    if let Some(button) = found {
        let _ = button.focus();
    }
}

/// ピンを付け外ししたことを読み上げる欄。目には見えない（`visually-hidden`）。
#[component]
pub fn PinStatus() -> impl IntoView {
    let status = STATUS.with(Clone::clone);
    view! {
        <p class="visually-hidden" role="status" aria-live="polite" data-ui="pin-status">
            {move || status.try_get().unwrap_or_default()}
        </p>
    }
}

/// ほかのタブが書いたピンを読み直す。保存先が読めなければ、画面の中の表をそのまま使う。
fn reload() {
    if let Some(stored) = browser::stored_pins() {
        replace(stored);
    }
}

/// ほかのタブの変更の見張りを付ける。アプリの初めに、画面ごとの Owner より上
/// （[`crate::view::root::Root`]）で1度だけ呼ぶ。
pub fn install() {
    if INSTALLED.replace(true) {
        return;
    }
    browser::watch_storage(pin::STORAGE_KEY, reload);
}
