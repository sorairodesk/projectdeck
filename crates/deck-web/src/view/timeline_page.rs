//! 「全体の流れ」のタブ。企画をまたぐ出来事を、出す時刻の新しい順に並べる。
//!
//! 新しい行はストリームで届くものを足すので、出来事のたびには取り直さない。全体を取り直した
//! （途中が抜けた）ときだけ取り直し、省通信の間は利用者の操作を待つ。

use deck_api::{ProjectId, TimelineEntry};
use leptos::prelude::*;

use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::timeline::Timeline;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, Show, click_fn, effect, memo, spawn_local};
use crate::view::time::local_time;
use crate::view::weekly_review::WeeklyReviewView;

#[component]
pub fn TimelinePageView(shared: Shared) -> impl IntoView {
    let live = shared.timeline;
    let list = RwSignal::new(None::<Timeline>);
    let error = RwSignal::new(None::<String>);
    // 最初のページを取れた世代。今の世代と違えば、途中の行が抜けていることがある。
    let loaded = RwSignal::new(0_u32);
    let loading_first = RwSignal::new(false);
    let loading_older = RwSignal::new(false);
    let generation = memo(move |_| live.with(|live| live.generation));
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    // 「週の振り返り」を見ているか（#230）。出来事の並びは見えない間も最新に保つ。
    let weekly = RwSignal::new(false);

    let load_first = move || {
        let wanted = live.with_untracked(|live| live.generation);
        loading_first.set(true);
        spawn_local(async move {
            let result = client::fetch_timeline(None).await;
            if list.is_disposed() {
                return;
            }
            loading_first.set(false);
            // 取る間に世代が進んだら使わない。
            if live.with_untracked(|live| live.generation) != wanted {
                return;
            }
            match result {
                Ok(page) => {
                    let mut timeline = Timeline::new(page);
                    live.with_untracked(|live| timeline.merge(&live.entries));
                    list.set(Some(timeline));
                    loaded.set(wanted);
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };
    let load_older = move || {
        let Some(before) = list.with_untracked(|list| list.as_ref().and_then(Timeline::oldest))
        else {
            return;
        };
        let wanted = loaded.get_untracked();
        loading_older.set(true);
        spawn_local(async move {
            let result = client::fetch_timeline(Some(before)).await;
            if list.is_disposed() {
                return;
            }
            loading_older.set(false);
            // 取る間に並びを取り直したら、古い起点のページは足さない。
            if loaded.get_untracked() != wanted {
                return;
            }
            match result {
                Ok(page) => {
                    list.update(|list| {
                        if let Some(list) = list {
                            list.append_older(page);
                        }
                    });
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };

    effect(move |_| {
        let current = generation.get();
        let saver = saver.get();
        if current == 0 || current == loaded.get_untracked() {
            return;
        }
        if saver && list.with_untracked(Option::is_some) {
            return;
        }
        load_first();
    });
    effect(move |_| {
        live.with(|live| {
            list.update(|list| {
                if let Some(list) = list {
                    list.merge(&live.entries);
                }
            });
        });
    });

    let behind = move || list.with(Option::is_some) && generation.get() != loaded.get();
    let entries =
        move || list.with(|list| list.as_ref().map(Timeline::by_time).unwrap_or_default());

    view! {
        <h1 class="board-title">"全体の流れ"</h1>
        <div class="tabs flow-tabs" role="group" aria-label="見せ方">
            <button
                type="button"
                class="tab"
                class:on=move || !weekly.get()
                aria-pressed=move || (!weekly.get()).to_string()
                on:click=click_fn(move |_| weekly.set(false))
            >
                "出来事"
            </button>
            <button
                type="button"
                class="tab"
                class:on=move || weekly.get()
                aria-pressed=move || weekly.get().to_string()
                on:click=click_fn(move |_| weekly.set(true))
            >
                "週の振り返り"
            </button>
        </div>
        <Show when=move || weekly.get()>
            <WeeklyReviewView shared=shared />
        </Show>
        <div class="flow-events" hidden=move || weekly.get()>
        <p class="weak flow-about">
            "すべての企画の出来事を、新しい順に並べます。企画1つの出来事は、看板の「進捗」（時系列の一覧）と「動き」（Track ごとのマップ）で見られます。"
        </p>
        {move || error.get().map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
        <Show when=move || behind() && saver.get()>
            <Notice kind=NoticeKind::Warn>
                "接続し直したため、途中の出来事が抜けていることがあります。"
            </Notice>
        </Show>
        <Show when=move || (behind() && saver.get()) || error.with(Option::is_some)>
            <div class="actions">
                <button type="button" on:click=click_fn(move |_| load_first()) disabled=move || loading_first.get()>
                    "読み直す"
                </button>
            </div>
        </Show>
        {move || {
            list.with(|list| match list {
                None => error.with(Option::is_none).then_some("読み込み中…"),
                Some(list) => list.entries().is_empty().then_some("まだ出来事がありません。"),
            })
            .map(|text| view! { <p class="weak">{text}</p> })
        }}
        <ul class="cards" aria-label="出来事">
            <For
                each=entries
                key=|entry| entry.rev.0
                children=move |entry| view! { <TimelineRow shared=shared entry=entry /> }
            />
        </ul>
        <Show when=move || list.with(|list| list.as_ref().is_some_and(Timeline::has_more))>
            <div class="actions">
                <button type="button" on:click=click_fn(move |_| load_older()) disabled=move || loading_older.get()>
                    "さらに前を読み込む"
                </button>
            </div>
        </Show>
        </div>
    }
}

/// 出来事1件。作業の出来事なら、企画の看板と、作業の Issue と PR へ移れる。
#[component]
pub(super) fn TimelineRow(shared: Shared, entry: TimelineEntry) -> impl IntoView {
    let TimelineEntry {
        at,
        summary,
        work,
        session,
        ..
    } = entry;
    // 本文を押したときの行き先。作業の出来事なら作業、会話の出来事なら会話（#346）。
    let target = work
        .as_ref()
        .map(route::work_href)
        .or_else(|| session.as_ref().map(route::session_href));
    let body = match target {
        Some(href) => view! { <a class="thread-name flow-link" href=href>{summary}</a> }.into_any(),
        None => view! { <span class="thread-name">{summary}</span> }.into_any(),
    };
    let links = work.map(|work| {
        let project: ProjectId = work.project.clone();
        let name = move || {
            shared.snapshot.with(|snapshot| {
                snapshot
                    .as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map_or_else(|| project.0.clone(), |p| p.name.clone())
            })
        };
        view! {
            <a href=route::works_href(&work.project)>{name}</a>
            <a href=route::work_href(&work)>{format!("作業 #{}", work.issue.0)}</a>
        }
    });
    view! {
        <li class="plate">
            {body}
            <p class="reading-row">
                <span class="weak">{local_time(at)}</span>
                {links}
            </p>
        </li>
    }
}
