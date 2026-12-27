//! 企画のプレート1枚。押すと企画の作業の看板を開く。
//! 決めた画面の形のとおり、列ごとの件数と進みの横棒、判断待ちの札を出す。
//!
//! 色は企画の色相（#172）だけを使う：左端の太い棒、アイコンの線画（名前の1文字目）、アイコンの下地と
//! 種類のタグの淡い色。枠は無彩色の細線で、進みの横棒・件数・背景は無彩色のまま。
//! ピン留めのボタンはプレート（リンク）の中に入れられないので、プレートの右上に重ねて置く。

use leptos::prelude::*;

use crate::cards::ProjectCard;
use crate::view::icons::pin_icon;
use crate::view::nav::progress_bar;
use crate::view::parts::{IconSize, ProjectIcon, priority_chip};
use crate::view::pins;
use crate::view::small::{Memo, click_fn};

#[component]
pub fn ProjectCardView(card: ProjectCard, show_icon: Memo<bool>) -> impl IntoView {
    let ProjectCard {
        id,
        name,
        href,
        icon_url,
        priority,
        kinds,
        hue,
        pinned,
        active,
        attention,
        columns,
        ..
    } = card;
    let count = |n: u32, label: &'static str, class: &'static str| {
        view! {
            <span class=format!("plate-count {class}")>
                <b>{n}</b>
                <span>{label}</span>
            </span>
        }
    };
    // 名前は状態で変えない（状態は aria-pressed で伝える）。title は状態ごとに変える。
    let pin_label = format!("{name} をピン留め");
    let pin_name = name.clone();
    let pin_id = id.clone();
    let pin_key = id.clone();
    view! {
        <li class="plate-item has-hue" class:is-pinned=pinned data-project=id.clone() style=format!("--hue: {hue}")>
            <a
                class="plate project-plate"
                class:is-pinned=pinned
                class:is-inactive=!active
                href=href
                data-ui="project-plate"
                data-ui-key=id.clone()
            >
                <span class="plate-head">
                    <ProjectIcon name=name.clone() url=icon_url size=IconSize::Large show_image=show_icon />
                    {priority_chip(priority)}
                    <span class="name">{name}</span>
                    {(attention > 0)
                        .then(|| view! { <span class="chip chip-warn plate-state">{format!("判断待ち {attention}")}</span> })}
                    {(!active).then(|| view! { <span class="chip plate-state">"非アクティブ"</span> })}
                </span>
                <span class="plate-counts">
                    {count(columns.todo, "Todo", "count-todo")}
                    {count(columns.wip, "WIP", "count-wip")}
                    {count(columns.review, "Preview", "count-review")}
                    {count(columns.done, "Done", "count-done")}
                </span>
                {progress_bar(columns.progress())}
                {(!kinds.is_empty()).then(|| view! {
                    <span class="kinds">
                        {kinds.into_iter().map(|label| view! { <span class="kind">{label}</span> }).collect_view()}
                    </span>
                })}
            </a>
            <button
                type="button"
                class="icon-button plate-pin"
                aria-pressed=pinned.to_string()
                aria-label=pin_label
                title=if pinned { "ピン留めを外す" } else { "ピン留めする（一覧の最上部に固定）" }
                data-ui="project-pin"
                data-ui-key=pin_key
                on:click=click_fn(move |_| pins::toggle_from_button(&pin_id, &pin_name, !pinned))
            >
                {pin_icon()}
            </button>
        </li>
    }
}
