//! 企画のプレート1枚。押すと企画の作業の看板を開く。
//! 決めた画面の形のとおり、列ごとの件数と進みの横棒、判断待ちの札を出す。

use leptos::prelude::*;

use crate::cards::ProjectCard;
use crate::view::nav::progress_bar;
use crate::view::parts::{IconSize, ProjectIcon, kind_row, priority_chip};

#[component]
pub fn ProjectCardView(card: ProjectCard, show_icon: Memo<bool>) -> impl IntoView {
    let ProjectCard {
        id,
        name,
        href,
        icon_url,
        priority,
        kinds,
        tone_style,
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
    let has_kinds = tone_style.is_some();
    view! {
        <li class="plate-item" data-project=id.clone()>
            <a
                class="plate project-plate"
                class:has-kinds=has_kinds
                class:is-inactive=!active
                href=href
                style=tone_style.unwrap_or_default()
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
                    {count(columns.review, "Review", "count-review")}
                    {count(columns.done, "Done", "count-done")}
                </span>
                {progress_bar(columns.progress())}
                {kind_row(kinds)}
            </a>
        </li>
    }
}
