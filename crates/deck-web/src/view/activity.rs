//! 企画の「動き」。企画の出来事を、企画から枝（Track など）、項目（Issue・PR・会話）、出来事へと
//! 左から右に広がるマインドマップで出す。
//!
//! どの枝・どの項目に入れるかと名前はサービスが決める。節の位置は `activity::layout` が決め、
//! ここは受け取った木を描くだけにする。

use std::sync::Arc;

use deck_api::{ActivityBranch, ActivityBranchKind, ActivityItemKind, ProjectActivity, ProjectId};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{FocusOptions, HtmlElement};

use crate::activity::{self, BranchKey, BranchLayout, ItemKey, Layout};
use crate::client;
use crate::outbox::Fetches;
use crate::route;
use crate::sync::Shared;
use crate::view::load::paced;
use crate::view::small::{For, Memo, Show, click_fn, effect, follow, memo, spawn_local};
use crate::view::time::local_time;

/// 項目のリンク。
const ITEM: &str = r#"[data-ui="activity-item"]"#;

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
                    keep_focus();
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
        <Show when=move || tree.with(|tree| tree.as_ref().is_some_and(|tree| !tree.branches.is_empty()))>
            {map_view(tree, name, key.clone())}
        </Show>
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
///
/// 枝と項目は鍵で並べ、取り直しても同じ節を使い回す。上に項目が増えても、焦点は同じ項目に残る。
fn map_view(
    tree: RwSignal<Option<ProjectActivity>>,
    name: Memo<String>,
    key: String,
) -> impl IntoView {
    let map = memo(move |_| {
        tree.with(|tree| {
            let tree = tree.as_ref()?;
            Some(Arc::new((activity::layout(tree), tree.branches.clone())))
        })
    });
    let placed = move |read: fn(&Layout) -> String| {
        move || map.with(|map| map.as_ref().map(|map| read(&map.0)))
    };
    let links = move || {
        map.with(|map| {
            map.iter()
                .flat_map(|map| &map.0.links)
                .map(|link| {
                    let class = format!("map-link {}", tone(link.branch));
                    view! { <path class=class d=link.d.clone() /> }
                })
                .collect_view()
        })
    };
    let branches = move || {
        map.with(|map| {
            map.iter()
                .flat_map(|map| map.1.iter().map(activity::branch_key))
                .collect::<Vec<_>>()
        })
    };
    view! {
        <div class="map-scroll scroll-x">
            <div
                class="map"
                style=placed(|at| format!("width:{}px;height:{}px", at.width, at.height))
                data-ui="activity-map"
                data-ui-key=key
            >
                <svg
                    class="map-links"
                    width=placed(|at| at.width.to_string())
                    height=placed(|at| at.height.to_string())
                    viewBox=placed(|at| format!("0 0 {} {}", at.width, at.height))
                    aria-hidden="true"
                >
                    {links}
                </svg>
                <span class="map-node map-root" style=placed(|at| at.root.style()) title=move || name.get()>
                    <span class="map-label">{move || name.get()}</span>
                </span>
                <ul aria-label="動き">
                    <For each=branches key=Clone::clone children=move |key| branch_view(map, key) />
                </ul>
            </div>
        </div>
    }
}

/// 図にした木（節の位置と、枝）。
type Map = Memo<Option<Arc<(Layout, Vec<ActivityBranch>)>>>;

/// 枝と、その項目。
fn branch_view(map: Map, key: BranchKey) -> impl IntoView {
    let class = tone(key.0);
    let branch = memo(move |_| {
        let map = map.get()?;
        let at = map
            .1
            .iter()
            .position(|branch| branch.kind == key.0 && branch.track == key.1)?;
        Some((map.0.branches.get(at)?.clone(), map.1[at].clone()))
    });
    let label = move || branch.with(|b| b.as_ref().map(|(_, branch)| branch.label.clone()));
    let items = move || {
        branch.with(|b| {
            b.iter()
                .flat_map(|(_, branch)| branch.items.iter().map(activity::item_key))
                .collect::<Vec<_>>()
        })
    };
    view! {
        <li class=class>
            <span
                class="map-node map-branch"
                style=move || branch.with(|b| b.as_ref().map(|(at, _)| at.rect.style()))
                title=label
            >
                <span class="map-label">{label}</span>
            </span>
            <ul>
                <For each=items key=Clone::clone children=move |key| item_view(branch, key) />
            </ul>
        </li>
    }
}

/// 項目（Issue・PR・会話）と、その出来事。項目からは、作業の Issue と PR か、会話へ移れる。
fn item_view(branch: Memo<Option<(BranchLayout, ActivityBranch)>>, key: ItemKey) -> impl IntoView {
    let (kind, work, session) = key;
    let to_session = session.as_ref().map(route::session_href);
    let to_work = work.as_ref().map(route::work_href);
    let item = memo(move |_| {
        branch.with(|b| {
            let (at, branch) = b.as_ref()?;
            let n = branch.items.iter().position(|item| {
                item.kind == kind && item.work == work && item.session == session
            })?;
            Some((at.items.get(n)?.clone(), branch.items[n].clone()))
        })
    });
    let href = match kind {
        ActivityItemKind::Session => to_session.clone(),
        ActivityItemKind::Issue | ActivityItemKind::Pr => None,
    }
    .or(to_work)
    .or(to_session);
    // Issue と PR の名前は番号で種類が分かる。会話の名前は自由なので、種類を札で添える。
    let kind =
        (kind == ActivityItemKind::Session).then(|| view! { <span class="chip">"会話"</span> });
    let name = move || item.with(|i| i.as_ref().map(|(_, item)| item.label.clone()));
    let label = view! { {kind}<span class="map-label">{name}</span> };
    let style = move || item.with(|i| i.as_ref().map(|(at, _)| at.rect.style()));
    let node = match href {
        Some(href) => view! {
            <a class="map-node map-item" href=href style=style title=name data-ui="activity-item">{label}</a>
        }
        .into_any(),
        None => view! { <span class="map-node map-item" style=style title=name>{label}</span> }.into_any(),
    };
    let entries = move || {
        item.with(|i| {
            i.iter()
                .flat_map(|(at, item)| item.entries.iter().zip(&at.entries))
                .map(|(entry, at)| {
                    view! {
                        <li class="map-entry" style=at.style() title=entry.summary.clone()>
                            <span class="map-time">{local_time(entry.at)}</span>
                            <span class="map-text">{entry.summary.clone()}</span>
                        </li>
                    }
                })
                .collect_view()
        })
    };
    view! {
        <li>
            {node}
            <ul>{entries}</ul>
        </li>
    }
}

/// 並びが変わると、動いた節から焦点が落ちることがある。落ちていたら、同じ節へ戻す。
fn keep_focus() {
    let focused = document()
        .active_element()
        .filter(|at| at.matches(ITEM).unwrap_or(false));
    let Some(Ok(focused)) = focused.map(|at| at.dyn_into::<HtmlElement>()) else {
        return;
    };
    request_animation_frame(move || {
        let lost = document()
            .active_element()
            .is_none_or(|at| at.tag_name() == "BODY");
        if lost && focused.is_connected() {
            // 焦点を置いたまま離れた所を読んでいることがあるので、画面は送らない。
            let options = FocusOptions::new();
            options.set_prevent_scroll(true);
            let _ = focused.focus_with_options(&options);
        }
    });
}
