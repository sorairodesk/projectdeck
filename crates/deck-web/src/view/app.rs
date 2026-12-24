//! Deck の上の層：企画のプレートの一覧（deck-ui の `projects_board`）。

use leptos::prelude::*;

use crate::cards::Board;
use crate::route;
use crate::sync::Shared;
use crate::view::attention::{AttentionBudgetLine, DecisionBand};
use crate::view::parts::Loading;
use crate::view::pins::{self, PinStatus};
use crate::view::project_card::ProjectCardView;
use crate::view::small::{For, Show, memo};

#[component]
pub fn App(shared: Shared) -> impl IntoView {
    let Shared { snapshot, mode, .. } = shared;
    // 省通信の間は、企画のアイコンの画像を取らない。
    let show_icons = memo(move |_| !mode.get().mode.is_saver());
    // 値が変わったプレートだけ描き直すよう、スナップショットからプレートの値を作って比べる。
    // 判断待ちの数は、スヌーズ中のものを除く。
    let board = memo(move |_| snapshot.with(|s| s.as_ref().map(pins::board)));
    let active =
        memo(move |_| board.with(|b| b.as_ref().map(|b| b.active.clone()).unwrap_or_default()));
    let inactive =
        memo(move |_| board.with(|b| b.as_ref().map(|b| b.inactive.clone()).unwrap_or_default()));

    view! {
        <DecisionBand shared=shared />
        {move || match board.get() {
            None => view! { <Loading /> }.into_any(),
            Some(Board { active, inactive }) if active.is_empty() && inactive.is_empty() => {
                view! {
                    <p class="weak">"企画がありません"</p>
                    <p class="hint" data-ui="deck-empty-hint">
                        "GitHub のリポジトリを足すと、ここに企画が並びます。"
                    </p>
                    <div class="actions">
                        <a class="button" href=route::NEW_PROJECT_HREF>"最初の企画を足す"</a>
                    </div>
                }
                .into_any()
            }
            Some(_) => ().into_any(),
        }}
        <Show when=move || board.with(Option::is_some)>
            <div class="page-head deck-head" data-ui="deck-head">
                <h1 class="crumb">"Deck"</h1>
                <span class="weak">{move || format!("企画 {} · Active", active.with(Vec::len))}</span>
                <AttentionBudgetLine shared=shared />
                <a class="button deck-add" href=route::NEW_PROJECT_HREF data-ui="deck-add-project">"企画を足す"</a>
            </div>
        </Show>
        // ピンの付け外しの読み上げ。プレートの一覧の外に置き、並びが変わっても消えないようにする。
        <PinStatus />
        <ul class="plates" aria-label="企画">
            <For
                each=move || active.get()
                key=|card| card.clone()
                children=move |card| view! { <ProjectCardView card=card show_icon=show_icons /> }
            />
        </ul>
        <Show when=move || inactive.with(|v| !v.is_empty())>
            <details class="fold">
                <summary>{move || format!("Inactive の企画 {} 件", inactive.with(Vec::len))}</summary>
                <ul class="plates plates-inactive" aria-label="非アクティブの企画">
                    <For
                        each=move || inactive.get()
                        key=|card| card.clone()
                        children=move |card| view! { <ProjectCardView card=card show_icon=show_icons /> }
                    />
                </ul>
            </details>
        </Show>
    }
}
