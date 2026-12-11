//! 配色（#168）の、この端末の設定の欄。決め事は [`crate::theme`]。

use leptos::prelude::*;

use crate::browser;
use crate::theme::{self, ThemeChoice};

/// 「この端末の設定」に置く、配色の選び方。選ぶとすぐに当たり、この端末にだけ残る。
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
    view! {
        <p class="menu-line">
            <span>"配色"</span>
            // 選んでいる肢は <option> の selected で示す（<select> の prop:value は肢が入る前に当たり、
            // 効かない。view/vault.rs のエディタの選び方と同じ形）
            <select aria-label="配色" on:change=pick>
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
    }
}
