//! 指の操作の一覧と入り切りの、この端末の設定の欄（#264）。決め事は [`crate::gestures`]。
//!
//! 設定は、開いているページで1つだけ持つ（左の欄と「その他」の欄が同時にあっても食い違わない）。保存先は
//! 端末の中（localStorage）で、ほかのタブが変えたら読み直す。保存できない端末でも、ページを開いている
//! 間は効く。

use crate::view::small::change_fn;
use std::cell::Cell;

use leptos::prelude::*;

use crate::browser;
use crate::gestures::{self, Gesture, Gestures};

thread_local! {
    static SETTING: ArcRwSignal<Gestures> = ArcRwSignal::new(stored());
    /// ほかのタブの書き換えを見張り始めたか。
    static WATCHED: Cell<bool> = const { Cell::new(false) };
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn stored() -> Gestures {
    let value =
        storage().and_then(|storage| storage.get_item(gestures::STORAGE_KEY).ok().flatten());
    Gestures::from_storage(value.as_deref())
}

/// 設定の信号。初めて使うときに、ほかのタブの書き換えの見張りを付ける。
fn setting() -> ArcRwSignal<Gestures> {
    if !WATCHED.replace(true) {
        browser::watch_storage(gestures::STORAGE_KEY, || {
            SETTING.with(|setting| setting.set(stored()));
        });
    }
    SETTING.with(Clone::clone)
}

/// 今の設定（追わない）。払ったときや画面を開いたときに読むので、変えるとすぐに効く。
pub fn current() -> Gestures {
    setting().get_untracked()
}

/// 設定を変えて保存する。
fn change(edit: impl FnOnce(&mut Gestures)) {
    let mut next = current();
    edit(&mut next);
    if let Some(storage) = storage() {
        let _ = storage.set_item(gestures::STORAGE_KEY, &next.to_stored());
    }
    setting().set(next);
}

/// 「この端末の設定」に置く、指の操作の一覧。
#[component]
pub fn GestureSettings() -> impl IntoView {
    let now = RwSignal::from(setting());
    view! {
        <details class="fold" data-ui="gestures">
            <summary>"指の操作"</summary>
            {Gesture::ALL
                .into_iter()
                .map(|gesture| {
                    view! {
                        <p class="menu-line">
                            // 指の動きも名前に入れる（読み上げで、どの動きか分かるように）。
                            <label class="check">
                                <input
                                    type="checkbox"
                                    prop:checked=move || now.get().is_on(gesture)
                                    on:change=change_fn(move |ev| {
                                        let on = event_target_checked(&ev);
                                        change(|g| g.set(gesture, on));
                                    })
                                    data-ui="gesture"
                                    data-ui-key=gesture.key()
                                />
                                <span>
                                    {gesture.label()}
                                    " "
                                    <span class="weak">{move || now.get().motion(gesture)}</span>
                                </span>
                            </label>
                        </p>
                    }
                })
                .collect_view()}
            <p class="menu-line">
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || now.get().idea_swapped
                        on:change=change_fn(move |ev| {
                            let on = event_target_checked(&ev);
                            change(|g| g.idea_swapped = on);
                        })
                        data-ui="gesture-swap"
                    />
                    "Idea の採用と見送りの左右を入れ替える"
                </label>
            </p>
            {gestures::FIXED
                .into_iter()
                .map(|(name, motion)| {
                    view! {
                        <p class="menu-line">
                            <span>{name}</span>
                            <span class="weak">{motion}"（切れません）"</span>
                        </p>
                    }
                })
                .collect_view()}
            <p class="hint">
                "Idea の左右は、トラックパッドの2本指でも同じです。切っても、Idea はボタンとキーで、看板は列の見出しを押して操作できます。左右を入れ替えると、←→ のキーとボタンの並びも入れ替わります。"
            </p>
        </details>
    }
}
