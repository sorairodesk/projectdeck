//! 見た目（配色 #168、文字の大きさ・コードのフォント #265、表示の密度 #238）の、この端末の設定の欄。決め事は
//! [`crate::theme`]。下に、指の操作の一覧（#264、[`crate::view::gestures`]）を続ける。

use leptos::prelude::*;

use crate::browser;
use crate::theme::{self, CodeFont, Density, TextSize, ThemeChoice};
use crate::view::gestures::GestureSettings;
use crate::view::small::change_fn;

/// 「この端末の設定」に置く、配色・文字の大きさ・コードのフォント・表示の密度の選び方。選ぶとすぐに当たり、
/// この端末にだけ残る。
#[component]
pub fn ThemeSwitch() -> impl IntoView {
    // 開くたびに保存から読む。ほかのタブで選び直したときの配色は、index.html のスクリプトが付け直す。
    let choice = RwSignal::new(browser::stored_theme());
    let pick = move |ev| {
        if let Some(picked) = ThemeChoice::from_stored(&event_target_value(&ev)) {
            browser::store_theme(picked);
            let _ = choice.try_set(picked);
        }
    };
    let size = RwSignal::new(browser::stored_text_size());
    let pick_size = move |ev| {
        let value = event_target_value(&ev);
        if let Some(picked) = TextSize::ALL.into_iter().find(|s| s.to_stored() == value) {
            browser::store_text_size(picked);
            let _ = size.try_set(picked);
        }
    };
    let font = RwSignal::new(browser::stored_code_font());
    let pick_font = move |ev| {
        let value = event_target_value(&ev);
        if let Some(picked) = CodeFont::ALL.into_iter().find(|f| f.to_stored() == value) {
            browser::store_code_font(picked);
            let _ = font.try_set(picked);
        }
    };
    let density = RwSignal::new(browser::stored_density());
    let pick_density = move |ev| {
        let value = event_target_value(&ev);
        if let Some(picked) = Density::ALL.into_iter().find(|d| d.to_stored() == value) {
            browser::store_density(picked);
            let _ = density.try_set(picked);
        }
    };
    view! {
        <p class="menu-line">
            <span>"配色"</span>
            // 選んでいる肢は <option> の selected で示す（<select> の prop:value は肢が入る前に当たり、
            // 効かない。view/vault.rs のエディタの選び方と同じ形）
            <select aria-label="配色" on:change=change_fn(pick)>
                {theme::ALL
                    .into_iter()
                    .map(|option| {
                        view! {
                            <option
                                value=option.to_stored()
                                selected=move || choice.try_get() == Some(option)
                            >
                                {option.label()}
                            </option>
                        }
                    })
                    .collect_view()}
            </select>
        </p>
        <p class="menu-line">
            <span>"文字の大きさ"</span>
            <select aria-label="文字の大きさ" on:change=change_fn(pick_size)>
                {TextSize::ALL
                    .into_iter()
                    .map(|option| {
                        view! {
                            <option
                                value=option.to_stored()
                                selected=move || size.try_get() == Some(option)
                            >
                                {option.label()}
                            </option>
                        }
                    })
                    .collect_view()}
            </select>
        </p>
        <p class="menu-line">
            <span>"コードのフォント"</span>
            <select aria-label="コードのフォント" on:change=change_fn(pick_font)>
                {CodeFont::ALL
                    .into_iter()
                    .map(|option| {
                        view! {
                            <option
                                value=option.to_stored()
                                selected=move || font.try_get() == Some(option)
                            >
                                {option.label()}
                            </option>
                        }
                    })
                    .collect_view()}
            </select>
        </p>
        <p class="menu-line">
            <span>"表示の密度"</span>
            <select aria-label="表示の密度" on:change=change_fn(pick_density)>
                {Density::ALL
                    .into_iter()
                    .map(|option| {
                        view! {
                            <option
                                value=option.to_stored()
                                selected=move || density.try_get() == Some(option)
                            >
                                {option.label()}
                            </option>
                        }
                    })
                    .collect_view()}
            </select>
        </p>
        <GestureSettings />
    }
}
