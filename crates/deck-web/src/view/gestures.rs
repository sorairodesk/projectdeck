//! 指の操作の一覧と入り切りの、この端末の設定の欄（#264）。決め事は [`crate::gestures`]。

use std::cell::Cell;

use leptos::prelude::*;

use crate::gestures::{self, Gesture, Gestures};

thread_local! {
    /// 保存できなかった設定。ページを開いている間は、保存した値の代わりに使う。
    static UNSAVED: Cell<Option<Gestures>> = const { Cell::new(None) };
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// 今の設定。払ったときや画面を開いたときに読むので、変えるとすぐに効く。
pub fn current() -> Gestures {
    UNSAVED.get().unwrap_or_else(|| {
        let value =
            storage().and_then(|storage| storage.get_item(gestures::STORAGE_KEY).ok().flatten());
        Gestures::from_storage(value.as_deref())
    })
}

/// 設定を変えて保存する。書けない端末でも、切ったものはページを開いている間は切っておく。
fn change(edit: impl FnOnce(&mut Gestures)) -> Gestures {
    // 開いたあとにほかのタブが変えた分を消さないよう、読み直してから変える。
    let mut next = current();
    edit(&mut next);
    let saved = storage().is_some_and(|storage| {
        storage
            .set_item(gestures::STORAGE_KEY, &next.to_stored())
            .is_ok()
    });
    UNSAVED.set((!saved).then_some(next));
    next
}

/// 「この端末の設定」に置く、指の操作の一覧。
#[component]
pub fn GestureSettings() -> impl IntoView {
    let now = RwSignal::new(current());
    view! {
        <details class="fold" data-ui="gestures">
            <summary>"指の操作"</summary>
            {Gesture::ALL
                .into_iter()
                .map(|gesture| {
                    view! {
                        <p class="menu-line">
                            <label class="check">
                                <input
                                    type="checkbox"
                                    prop:checked=move || now.get().is_on(gesture)
                                    on:change=move |ev| {
                                        let on = event_target_checked(&ev);
                                        now.set(change(|g| g.set(gesture, on)));
                                    }
                                    data-ui="gesture"
                                    data-ui-key=gesture.key()
                                />
                                {gesture.label()}
                            </label>
                            <span class="weak">{move || now.get().motion(gesture)}</span>
                        </p>
                    }
                })
                .collect_view()}
            <p class="menu-line">
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || now.get().idea_swapped
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            now.set(change(|g| g.idea_swapped = on));
                        }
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
                "Idea の左右は、トラックパッドの2本指でも同じです。切っても、ボタンとキーは使えます。入れ替えると、←→ のキーとボタンの並びも入れ替わります。"
            </p>
        </details>
    }
}
