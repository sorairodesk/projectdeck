//! 案C の右の欄：企画の bot との会話。看板の右に置き、上で会話・動き・スレッドを切り替える。
//!
//! 会話は bot の画面と同じ [`DotChannel`]、動きは bot の報告欄と「動き」の画面への入口、
//! スレッドはスレッドの一覧。幅が狭いときは CSS で畳み、看板の見出しの bot のボタンで右から開く。

use deck_api::{CoordinatorList, ProjectId};
use leptos::prelude::*;

use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::view::dot::DotPanel;
use crate::view::dot_channel::DotChannel;
use crate::view::icons::{close_icon, expand_icon};
use crate::view::load::{Loaded, load};
use crate::view::session::PaneScroll;
use crate::view::thread_list::ThreadList;
use crate::view::ui_pick::OpenPaneButton;
use crate::view::unread::{self as reads, NewDot};

/// 欄の上のタブ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BotTab {
    Chat,
    Activity,
    Threads,
}

#[component]
pub fn BotPane(shared: Shared, project: ProjectId, open: RwSignal<bool>) -> impl IntoView {
    let tab = RwSignal::new(BotTab::Chat);
    let pane = PaneScroll::new();
    provide_context(pane);
    // 狭い画面では、閉じると欄ごと見えなくなる。開け閉めで、会話が見えているかを確かめ直す（未読）。
    provide_context(reads::PaneShown(Signal::derive(move || {
        open.try_get().unwrap_or(false)
    })));
    let bot_new = Memo::new({
        let project = project.clone();
        move |_| {
            shared
                .snapshot
                .with(|s| s.as_ref().is_some_and(|s| reads::bot_has_new(s, &project)))
        }
    });
    let name = Memo::new({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.name.clone())
                    .unwrap_or_default()
            })
        }
    });
    let dot = route::dot_href(&project);
    let tab_button = move |target: BotTab, key: &'static str, label: &'static str| {
        let on = move || tab.get() == target;
        // 会話のタブには、bot の新着の印を添える（会話を見ているあいだは出ない）。
        let mark = move || (target == BotTab::Chat && bot_new.get()).then(|| view! { <NewDot /> });
        view! {
            <button
                type="button"
                role="tab"
                class="bot-tab"
                class:on=on
                aria-selected=move || on().to_string()
                data-ui="bot-tab"
                data-ui-key=key
                on:click=move |_| tab.set(target)
            >
                {label}
                {mark}
            </button>
        }
    };
    let body = {
        let project = project.clone();
        move || match tab.get() {
            BotTab::Chat => view! { <BotChat shared=shared project=project.clone() /> }.into_any(),
            BotTab::Activity => {
                let activity = route::activity_href(&project);
                view! {
                    <DotPanel shared=shared project=project.clone() />
                    <a class="button bot-open-page" href=activity>"動きを大きく開く"</a>
                }
                .into_any()
            }
            BotTab::Threads => {
                view! { <ThreadList shared=shared project=project.clone() /> }.into_any()
            }
        }
    };
    view! {
        <aside class="bot-pane" class:open=move || open.get() aria-label="企画の bot" data-ui="bot-pane">
            <div class="bot-head">
                <h2 class="bot-title">{move || format!("{} の bot", name.get())}</h2>
                <OpenPaneButton href=dot.clone() />
                <a class="icon-button" href=dot title="bot の画面を大きく開く" aria-label="bot の画面を大きく開く">
                    {expand_icon()}
                </a>
                <button
                    type="button"
                    class="icon-button bot-close"
                    title="閉じる"
                    aria-label="bot の欄を閉じる"
                    on:click=move |_| open.set(false)
                >
                    {close_icon()}
                </button>
            </div>
            <div class="bot-tabs" role="tablist" aria-label="bot の欄">
                {tab_button(BotTab::Chat, "chat", "会話")}
                {tab_button(BotTab::Activity, "activity", "動き")}
                {tab_button(BotTab::Threads, "threads", "スレッド")}
            </div>
            <div class="bot-body" node_ref=pane.node on:scroll=move |_| pane.on_scroll()>
                {body}
            </div>
        </aside>
    }
}

/// 会話のタブ。企画の bot がもういれば会話を出す。まだいなければ、押したときに作る
/// （開いただけで企画ごとに bot を作らないため）。
#[component]
fn BotChat(shared: Shared, project: ProjectId) -> impl IntoView {
    let coordinators: Loaded<CoordinatorList> = load(client::fetch_coordinators);
    let start = RwSignal::new(false);
    let exists = Memo::new({
        let project = project.clone();
        move |_| {
            coordinators.data.with(|list| {
                list.as_ref()
                    .map(|list| list.coordinators.iter().any(|c| c.scope.contains(&project)))
            })
        }
    });
    move || {
        match (exists.get(), start.get()) {
        (Some(true), _) | (_, true) => {
            view! { <DotChannel shared=shared project=project.clone() /> }.into_any()
        }
        (Some(false), false) => view! {
            <div class="bot-empty">
                <p class="weak">"この企画の bot はまだいません。"</p>
                <button type="button" class="primary" on:click=move |_| start.set(true)>
                    "bot と話し始める"
                </button>
            </div>
        }
        .into_any(),
        (None, false) => match coordinators.error.get() {
            Some(error) => view! { <p class="notice notice-error">{format!("bot の一覧を取れません：{error}")}</p> }.into_any(),
            None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
        },
    }
    }
}
