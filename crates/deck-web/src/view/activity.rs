//! 企画の「動き」。企画の出来事を、企画から枝（Track など）、項目（Issue・PR・会話）、出来事へと
//! 左から右に広がるマインドマップで出す。
//!
//! どの枝・どの項目に入れるかと名前はサービスが決める。節の位置は `activity::layout` が決め、
//! ここは受け取った木を描くだけにする。

use deck_api::{ActivityBranchKind, ActivityItem, ActivityItemKind, ProjectActivity, ProjectId};
use leptos::prelude::*;

use crate::activity::{self, ItemLayout};
use crate::client;
use crate::outbox::Fetches;
use crate::route;
use crate::sync::Shared;
use crate::view::load::paced;
use crate::view::small::{Show, click_fn, effect, follow, memo, spawn_local};
use crate::view::time::local_time;

#[component]
pub fn ActivityPage(shared: Shared, project: ProjectId) -> impl IntoView {
    let works = route::works_href(&project);
    let history = route::history_href(&project);
    let key = project.0.clone();
    let project = StoredValue::new(project);
    let tree = RwSignal::new(None::<ProjectActivity>);
    let error = RwSignal::new(None::<String>);
    let loading_first = RwSignal::new(false);
    let loading_older = RwSignal::new(false);
    // 最初のページの取り直しで、どの応答を当てるか。
    let fetches = StoredValue::new(Fetches::default());
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    // 出来事が届くたびに変わる値。全体を取り直すと世代が進む。
    let pulse = memo(move |_| {
        shared
            .timeline
            .with(|live| (live.generation, live.entries.len()))
    });
    let name = memo(move |_| {
        let project = project.get_value();
        shared
            .snapshot
            .with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.name.clone())
            })
            .or_else(|| tree.with(|tree| tree.as_ref().map(|tree| tree.name.clone())))
            .unwrap_or(project.0)
    });

    let load_first = move || {
        let Some(ticket) = fetches.try_update_value(Fetches::ask) else {
            return;
        };
        loading_first.set(true);
        let project = project.get_value();
        spawn_local(async move {
            let result = client::fetch_project_activity(&project, None).await;
            // 画面を離れたか、もっと新しい応答を当てた。
            if fetches.try_update_value(|f| f.accept(ticket)) != Some(true) {
                return;
            }
            loading_first.set(false);
            match result {
                Ok(fresh) => {
                    tree.update(|tree| *tree = Some(activity::refresh(tree.take(), fresh)));
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };
    let load_older = move || {
        let Some(before) = tree.with_untracked(|tree| tree.as_ref().and_then(|t| t.next_before))
        else {
            return;
        };
        loading_older.set(true);
        let project = project.get_value();
        spawn_local(async move {
            let result = client::fetch_project_activity(&project, Some(before)).await;
            if tree.is_disposed() {
                return;
            }
            loading_older.set(false);
            match result {
                Ok(older) => {
                    tree.update(|tree| {
                        // 取る間に木を取り直して起点が変わったら、古い起点のページは足さない。
                        let same_cursor =
                            |tree: &&mut ProjectActivity| tree.next_before == Some(before);
                        if let Some(tree) = tree.as_mut().filter(same_cursor) {
                            activity::append_older(tree, older);
                        }
                    });
                    error.set(None);
                }
                Err(failure) => error.set(Some(failure.to_string())),
            }
        });
    };

    let changed = paced(shared, move || follow(pulse));
    // 出来事が届いたら最初のページを取り直す。省通信の間は、最初の1回のあとは操作を待つ。
    effect(move |_| {
        changed.track();
        if saver.get() && tree.with_untracked(Option::is_some) {
            return;
        }
        load_first();
    });

    view! {
        <div class="page-head">
            <a class="button" href=works>{move || format!("← {}", name.get())}</a>
            <h1>"動き"</h1>
            <a class="button" href=history>"進捗（履歴）"</a>
        </div>
        <p class="weak flow-about">
            "この企画の出来事を、Track・Issue・PR・会話ごとにまとめた図です。時刻の順に読むなら「進捗（履歴）」を開きます。"
        </p>
        {move || error.get().map(|error| view! { <p class="notice notice-error" role="alert">{error}</p> })}
        <Show when=move || saver.get() || error.with(Option::is_some)>
            <div class="actions">
                <button type="button" on:click=click_fn(move |_| load_first()) disabled=move || loading_first.get()>
                    "読み直す"
                </button>
            </div>
        </Show>
        {move || {
            tree.with(|tree| match tree {
                None => error.with(Option::is_none).then_some("読み込み中…"),
                Some(tree) => tree.branches.is_empty().then_some("まだ動きがありません。"),
            })
            .map(|text| view! { <p class="weak">{text}</p> })
        }}
        {move || {
            tree.with(|tree| {
                tree.as_ref()
                    .filter(|tree| !tree.branches.is_empty())
                    .map(|tree| map_view(tree, name.get(), key.clone()))
            })
        }}
        <Show when=move || tree.with(|tree| tree.as_ref().is_some_and(|tree| tree.has_more))>
            <div class="actions">
                <button type="button" on:click=click_fn(move |_| load_older()) disabled=move || loading_older.get()>
                    "前の動きを読み込む"
                </button>
            </div>
        </Show>
    }
}

/// 枝の種類ごとの色の class。線と枝の節の色を決める。
fn tone(kind: ActivityBranchKind) -> &'static str {
    match kind {
        ActivityBranchKind::Track => "map-track",
        ActivityBranchKind::Project => "map-project",
        ActivityBranchKind::Untracked => "map-untracked",
    }
}

/// 木の全体。節は入れ子のリストにして、位置だけを `style` で決める。線は下に敷いた SVG に引く。
fn map_view(tree: &ProjectActivity, name: String, key: String) -> impl IntoView + use<> {
    let placed = activity::layout(tree);
    let size = format!("width:{}px;height:{}px", placed.width, placed.height);
    let view_box = format!("0 0 {} {}", placed.width, placed.height);
    let title = name.clone();
    let links = placed
        .links
        .iter()
        .map(|link| {
            let class = format!("map-link {}", tone(link.branch));
            view! { <path class=class d=link.d.clone() /> }
        })
        .collect_view();
    let branches = tree
        .branches
        .iter()
        .zip(&placed.branches)
        .map(|(branch, at)| {
            let items = branch
                .items
                .iter()
                .zip(&at.items)
                .map(|(item, at)| item_view(item, at))
                .collect_view();
            view! {
                <li class=tone(branch.kind)>
                    <span class="map-node map-branch" style=at.rect.style() title=branch.label.clone()>
                        <span class="map-label">{branch.label.clone()}</span>
                    </span>
                    <ul>{items}</ul>
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="map-scroll scroll-x">
            <div class="map" style=size data-ui="activity-map" data-ui-key=key>
                <svg class="map-links" width=placed.width height=placed.height viewBox=view_box aria-hidden="true">
                    {links}
                </svg>
                <span class="map-node map-root" style=placed.root.style() title=title>
                    <span class="map-label">{name}</span>
                </span>
                <ul aria-label="動き">{branches}</ul>
            </div>
        </div>
    }
}

/// 項目（Issue・PR・会話）と、その出来事。項目からは、作業の Issue と PR か、会話へ移れる。
fn item_view(item: &ActivityItem, at: &ItemLayout) -> impl IntoView + use<> {
    let href = match item.kind {
        ActivityItemKind::Session => item.session.as_ref().map(route::session_href),
        ActivityItemKind::Issue | ActivityItemKind::Pr => None,
    }
    .or_else(|| item.work.as_ref().map(route::work_href))
    .or_else(|| item.session.as_ref().map(route::session_href));
    // Issue と PR の名前は番号で種類が分かる。会話の名前は自由なので、種類を札で添える。
    let kind = (item.kind == ActivityItemKind::Session)
        .then(|| view! { <span class="chip">"会話"</span> });
    let label = view! { {kind}<span class="map-label">{item.label.clone()}</span> };
    let style = at.rect.style();
    let title = item.label.clone();
    let node = match href {
        Some(href) => view! {
            <a class="map-node map-item" href=href style=style title=title data-ui="activity-item">{label}</a>
        }
        .into_any(),
        None => view! { <span class="map-node map-item" style=style title=title>{label}</span> }.into_any(),
    };
    let entries = item
        .entries
        .iter()
        .zip(&at.entries)
        .map(|(entry, at)| {
            view! {
                <li class="map-entry" style=at.style() title=entry.summary.clone()>
                    <span class="map-time">{local_time(entry.at)}</span>
                    <span class="map-text">{entry.summary.clone()}</span>
                </li>
            }
        })
        .collect_view();
    view! {
        <li>
            {node}
            <ul>{entries}</ul>
        </li>
    }
}
