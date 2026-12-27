//! 企画の「書類」（Deck の Vault）。左に Track ごとの書類・フォルダの並び・検索、右にタブで開いた
//! 書類のエディタ（VS Code と同じ編集部品の Monaco。読めないときとスマホでは簡易の編集欄）と、
//! リンク先・バックリンク・結んだ Track を出す。
//!
//! 保存のときに他（SMB など）で書き換わっていたら、上書きせずに知らせ、エディタの本文は残す。

use std::collections::BTreeSet;

use deck_api::{
    ApiErrorKind, ProjectId, SearchSurface, TrackCard, TrackId, VaultDocLinks, VaultList,
    VaultSearchResult,
};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::markdown::safe_external;
use crate::route;
use crate::search_log::SearchTracker;
use crate::sync::Shared;
use crate::vault::{self, DocGroup, DocTabs, TabSummary};
use crate::view::small::{For, Memo, Show, change_fn, click_fn, effect, memo, spawn_local};

#[wasm_bindgen(module = "/src/vault/editor.js")]
extern "C" {
    type DocEditor;

    #[wasm_bindgen(js_name = mountDocEditor)]
    fn mount_doc_editor(
        host: &web_sys::HtmlElement,
        prefer: &str,
        on_change: &JsValue,
        on_save: &JsValue,
        on_kind: &JsValue,
    ) -> DocEditor;

    #[wasm_bindgen(method)]
    fn open(this: &DocEditor, path: &str, text: &str, language: &str, readonly: bool);

    #[wasm_bindgen(method)]
    fn replace(this: &DocEditor, path: &str, text: &str);

    #[wasm_bindgen(method)]
    fn close(this: &DocEditor, path: &str);

    #[wasm_bindgen(method)]
    fn dispose(this: &DocEditor);
}

/// 選んだエディタを覚えておく localStorage の鍵。`monaco`・`plain`・なし（自動）。
const EDITOR_KEY: &str = "deck.vault.editor";

fn stored_editor() -> String {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(EDITOR_KEY).ok().flatten())
        .unwrap_or_else(|| "auto".to_owned())
}

fn store_editor(value: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(EDITOR_KEY, value);
    }
}

fn reload_page() {
    if let Some(window) = web_sys::window() {
        let _ = window.location().reload();
    }
}

/// 左の欄の並べ方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Tracks,
    Folders,
}

fn is_conflict(error: &ClientError) -> bool {
    matches!(error, ClientError::Api(e) if e.kind == ApiErrorKind::Conflict)
}

#[component]
pub fn DocsPage(shared: Shared, project: ProjectId, track: Option<TrackId>) -> impl IntoView {
    let works = route::works_href(&project);
    let project = StoredValue::new(project);
    let focus = StoredValue::new(track);
    let name = memo(move |_| {
        let project = project.get_value();
        shared
            .snapshot
            .with(|s| {
                s.as_ref()
                    .and_then(|s| s.projects.iter().find(|p| p.id == project))
                    .map(|p| p.name.clone())
            })
            .unwrap_or(project.0)
    });
    // 看板の順の、企画の Track（ID と題）。
    let cards = memo(move |_| {
        let project = project.get_value();
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.tracks
                        .iter()
                        .filter(|c| c.track.project == project)
                        .cloned()
                        .collect::<Vec<TrackCard>>()
                })
                .unwrap_or_default()
        })
    });

    let list = RwSignal::new(None::<Result<VaultList, String>>);
    let tabs = RwSignal::new(DocTabs::default());
    let side = RwSignal::new(Side::Tracks);
    let collapsed = RwSignal::new(BTreeSet::<String>::new());
    let query = RwSignal::new(String::new());
    let found = RwSignal::new(None::<Result<VaultSearchResult, String>>);
    let links = RwSignal::new(None::<VaultDocLinks>);
    let message = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let kind = RwSignal::new("loading".to_owned());
    let prefer = RwSignal::new(stored_editor());
    // 「書類を作る」の欄を開いている先（`Some(None)` は Track なし）と、入れた名前。
    let creating = RwSignal::new(None::<Option<TrackId>>);
    let new_name = RwSignal::new(String::new());
    let editor = StoredValue::new_local(None::<DocEditor>);
    let host = NodeRef::<html::Div>::new();

    let load_list = move || {
        let project = project.get_value();
        spawn_local(async move {
            let result = client::fetch_vault(&project).await;
            if !list.is_disposed() {
                list.set(Some(result.map_err(|e| e.to_string())));
            }
        });
    };
    let load_links = move |path: String| {
        let project = project.get_value();
        spawn_local(async move {
            let result = client::fetch_vault_links(&project, &path).await;
            if links.is_disposed() || tabs.with_untracked(|t| t.active.as_deref() != Some(&path)) {
                return;
            }
            links.set(result.ok());
        });
    };
    // 書類をエディタで前に出す（開いていなければ model を作る）。
    let show_in_editor = move |path: &str| {
        let shown = tabs.with_untracked(|t| t.get(path).cloned());
        if let Some(tab) = shown {
            editor.with_value(|e| {
                if let Some(e) = e {
                    e.open(
                        &tab.path,
                        &tab.text,
                        vault::editor_language(&tab.path),
                        !tab.editable(),
                    );
                }
            });
        }
    };
    let open_doc = move |path: String| {
        if tabs.with_untracked(|t| t.get(&path).is_some()) {
            tabs.update(|t| t.active = Some(path.clone()));
            show_in_editor(&path);
            links.set(None);
            load_links(path);
            return;
        }
        let project = project.get_value();
        spawn_local(async move {
            match client::fetch_vault_doc(&project, &path).await {
                Ok(doc) => {
                    if tabs.is_disposed() {
                        return;
                    }
                    tabs.update(|t| t.open(&doc));
                    show_in_editor(&doc.path);
                    message.set(None);
                    links.set(None);
                    load_links(doc.path);
                }
                Err(error) => message.set(Some(format!("書類を開けない：{error}"))),
            }
        });
    };
    let close_tab = move |path: String| {
        if tabs.with_untracked(|t| t.get(&path).is_some_and(vault::DocTab::dirty)) {
            let ok = web_sys::window()
                .and_then(|w| {
                    w.confirm_with_message("保存していない変更があります。閉じますか？")
                        .ok()
                })
                .unwrap_or(false);
            if !ok {
                return;
            }
        }
        editor.with_value(|e| {
            if let Some(e) = e {
                e.close(&path);
            }
        });
        tabs.update(|t| t.close(&path));
        links.set(None);
        if let Some(active) = tabs.with_untracked(|t| t.active.clone()) {
            show_in_editor(&active);
            load_links(active);
        }
    };
    let save = move || {
        let Some(tab) = tabs.with_untracked(|t| t.active_tab().cloned()) else {
            return;
        };
        if !tab.editable() || saving.get_untracked() {
            return;
        }
        saving.set(true);
        let project = project.get_value();
        spawn_local(async move {
            let result = client::save_vault_doc(&project, &tab.path, &tab.text, &tab.version).await;
            if tabs.is_disposed() {
                return;
            }
            saving.set(false);
            match result {
                Ok(doc) => {
                    tabs.update(|t| t.saved(&tab.path, &tab.text, &doc));
                    message.set(Some(format!(
                        "{} を保存しました",
                        vault::file_name(&tab.path)
                    )));
                    load_list();
                    load_links(tab.path);
                }
                Err(error) if is_conflict(&error) => {
                    let theirs = client::fetch_vault_doc(&project, &tab.path).await.ok();
                    tabs.update(|t| t.conflicted(&tab.path, theirs.as_ref()));
                    message.set(None);
                }
                Err(error) => message.set(Some(format!("保存できない：{error}"))),
            }
        });
    };
    let take_theirs = move |path: String| {
        tabs.update(|t| t.take_theirs(&path));
        if let Some(text) = tabs.with_untracked(|t| t.get(&path).map(|tab| tab.text.clone())) {
            editor.with_value(|e| {
                if let Some(e) = e {
                    e.replace(&path, &text);
                }
            });
        }
        message.set(Some("他で書き換わった版を読み込みました".to_owned()));
    };
    let keep_mine = move |path: String| {
        let mut ok = false;
        tabs.update(|t| ok = t.keep_mine(&path));
        if ok {
            save();
        }
    };
    let create = move || {
        let Some(track) = creating.get_untracked() else {
            return;
        };
        let typed = new_name.get_untracked();
        let existing: Vec<String> = list.with_untracked(|l| match l {
            Some(Ok(l)) => l.entries.iter().map(|e| e.path.clone()).collect(),
            _ => Vec::new(),
        });
        let Some(path) = vault::new_doc_path(&typed, existing.iter().map(String::as_str)) else {
            message.set(Some("書類の名前を入れてください".to_owned()));
            return;
        };
        let text = vault::new_doc_text(&path);
        let project = project.get_value();
        spawn_local(async move {
            match client::create_vault_doc(&project, &path, &text, track).await {
                Ok(doc) => {
                    if tabs.is_disposed() {
                        return;
                    }
                    creating.set(None);
                    new_name.set(String::new());
                    tabs.update(|t| t.open(&doc));
                    show_in_editor(&doc.path);
                    message.set(Some(format!("{} を作りました", doc.path)));
                    load_list();
                    load_links(doc.path);
                }
                Err(error) => message.set(Some(format!("書類を作れない：{error}"))),
            }
        });
    };

    // 検索。打つたびに問い合わせ、最後に打ったものの結果だけを出す。打ちながら変わる語は1回の検索に
    // まとめて記録する（#218）。
    let latest_query = StoredValue::new(String::new());
    let search_log = StoredValue::new(SearchTracker::new(
        SearchSurface::Vault,
        Some(project.get_value()),
        "",
    ));
    on_cleanup(move || {
        client::report_search(search_log.try_update_value(SearchTracker::finish).flatten());
    });
    effect(move |_| {
        let q = query.get().trim().to_owned();
        latest_query.set_value(q.clone());
        if q.is_empty() {
            found.set(None);
            return;
        }
        let project = project.get_value();
        spawn_local(async move {
            let result = client::search_vault(&project, &q).await;
            if found.is_disposed() || latest_query.get_value() != q {
                return;
            }
            if let Ok(result) = &result {
                let hits = u32::try_from(result.hits.len()).unwrap_or(u32::MAX);
                client::report_search(
                    search_log
                        .try_update_value(|t| t.observe(&result.query, hits))
                        .flatten(),
                );
            }
            found.set(Some(result.map_err(|e| e.to_string())));
        });
    });

    // エディタを1度だけ作る。本文の変更と保存のキー（Ctrl/⌘+S）を受ける。
    effect(move |_| {
        let Some(node) = host.get() else { return };
        if editor.with_value(Option::is_some) {
            return;
        }
        let on_change = Closure::<dyn FnMut(String, String)>::new(move |path: String, text| {
            tabs.try_update(|t| t.edit(&path, text));
        });
        let on_save = Closure::<dyn FnMut()>::new(save);
        let on_kind = Closure::<dyn FnMut(String)>::new(move |value: String| {
            kind.try_set(value);
        });
        let made = mount_doc_editor(
            &node,
            &prefer.get_untracked(),
            on_change.as_ref(),
            on_save.as_ref(),
            on_kind.as_ref(),
        );
        // エディタが呼ぶあいだは要るので、解放しない（画面を閉じるときにエディタを捨てる）。
        on_change.forget();
        on_save.forget();
        on_kind.forget();
        editor.set_value(Some(made));
    });
    on_cleanup(move || {
        editor.with_value(|e| {
            if let Some(e) = e {
                e.dispose();
            }
        });
    });

    load_list();

    let groups = memo(move |_| {
        let tracks: Vec<(TrackId, String)> = cards.with(|c| {
            c.iter()
                .map(|c| (c.track.id.clone(), c.track.title.clone()))
                .collect()
        });
        list.with(|l| match l {
            Some(Ok(l)) => vault::track_groups(l, &tracks, focus.get_value().as_ref()),
            _ => Vec::new(),
        })
    });
    let rows = memo(move |_| {
        let collapsed = collapsed.get();
        list.with(|l| match l {
            Some(Ok(l)) => vault::tree_rows(l.entries.iter().map(|e| e.path.as_str()), &collapsed),
            _ => Vec::new(),
        })
    });
    // 打つたびに変わる本文を含めないので、本文の変更では描き直さない。
    let active = memo(move |_| tabs.with(DocTabs::active_summary));
    let active_path = memo(move |_| tabs.with(|t| t.active.clone()));
    let editing = memo(move |_| active.with(|a| a.as_ref().is_some_and(TabSummary::editable)));

    let doc_button = move |path: String, label: String| {
        let on = {
            let path = path.clone();
            move || tabs.with(|t| t.active.as_deref() == Some(&path))
        };
        view! {
            <li>
                <button
                    type="button"
                    class="vault-doc"
                    class:on=on
                    title=path.clone()
                    data-ui="vault-doc"
                    on:click=click_fn(move |_| open_doc(path.clone()))
                >
                    {label}
                </button>
            </li>
        }
    };
    let create_form = move |target: Option<TrackId>| {
        let open = {
            let target = target.clone();
            move || creating.with(|c| c.as_ref() == Some(&target))
        };
        let target_for_button = target.clone();
        view! {
            <Show
                when=open
                fallback=move || {
                    let target = target_for_button.clone();
                    view! {
                        <button
                            type="button"
                            class="button vault-new"
                            data-ui="vault-new"
                            on:click=click_fn(move |_| {
                                new_name.set(String::new());
                                creating.set(Some(target.clone()));
                            })
                        >
                            "＋ 書類を作る"
                        </button>
                    }
                }
            >
                <form
                    class="vault-new-form"
                    on:submit=move |event| {
                        event.prevent_default();
                        create();
                    }
                >
                    <input
                        type="text"
                        placeholder="名前（フォルダは / で区切る）"
                        aria-label="新しい書類の名前"
                        prop:value=move || new_name.get()
                        on:input=change_fn(move |event| new_name.set(event_target_value(&event)))
                    />
                    <button type="submit" class="button primary">"作る"</button>
                    <button type="button" class="button" on:click=click_fn(move |_| creating.set(None))>"やめる"</button>
                </form>
            </Show>
        }
    };
    let group_view = move |group: DocGroup| {
        let DocGroup {
            track,
            title,
            paths,
            missing,
        } = group;
        view! {
            <section class="vault-group" data-ui="vault-group">
                <h2>{title}</h2>
                <ul>
                    {paths.into_iter().map(|path| {
                        let label = path.clone();
                        doc_button(path, label)
                    }).collect_view()}
                    {missing.into_iter().map(|path| view! {
                        <li class="weak vault-missing" title="Track の link の先にファイルがない">
                            {format!("（ない）{path}")}
                        </li>
                    }).collect_view()}
                </ul>
                {track.map(|track| create_form(Some(track)))}
            </section>
        }
    };

    view! {
        <div class="page-head">
            <a class="button" href=works>{move || format!("← {}", name.get())}</a>
            <h1>"書類"</h1>
            <span class="weak vault-kind" data-ui="vault-kind">
                {move || match kind.get().as_str() {
                    "monaco" => "VS Code 風のエディタ",
                    "plain" => "簡易の編集欄",
                    _ => "エディタを読み込み中",
                }}
            </span>
            <select
                class="vault-prefer"
                aria-label="エディタの選び方"
                on:change=change_fn(move |event| {
                    let value = event_target_value(&event);
                    store_editor(&value);
                    prefer.set(value);
                    if tabs.with_untracked(DocTabs::dirty_count) == 0 {
                        reload_page();
                    } else {
                        message.set(Some("保存してから再読み込みすると、エディタが替わります".to_owned()));
                    }
                })
            >
                <option value="auto" selected=move || prefer.get() == "auto">"自動（スマホは簡易）"</option>
                <option value="monaco" selected=move || prefer.get() == "monaco">"VS Code 風"</option>
                <option value="plain" selected=move || prefer.get() == "plain">"簡易の編集欄"</option>
            </select>
        </div>
        <div class="vault" data-ui="vault">
            <aside class="vault-side">
                <input
                    type="search"
                    class="vault-search"
                    placeholder="書類を検索（本文とパス）"
                    aria-label="書類を検索"
                    prop:value=move || query.get()
                    on:input=change_fn(move |event| query.set(event_target_value(&event)))
                />
                <div class="vault-switch" role="tablist" aria-label="並べ方">
                    <button
                        type="button"
                        role="tab"
                        class:on=move || side.get() == Side::Tracks
                        aria-selected=move || (side.get() == Side::Tracks).to_string()
                        on:click=click_fn(move |_| side.set(Side::Tracks))
                    >
                        "Track ごと"
                    </button>
                    <button
                        type="button"
                        role="tab"
                        class:on=move || side.get() == Side::Folders
                        aria-selected=move || (side.get() == Side::Folders).to_string()
                        on:click=click_fn(move |_| side.set(Side::Folders))
                    >
                        "フォルダ"
                    </button>
                </div>
                {move || {
                    if let Some(result) = found.get() {
                        return match result {
                            Ok(result) if result.hits.is_empty() => {
                                let count = list.with(|l| match l {
                                    Some(Ok(l)) => Some(vault::DocCount::of(l)),
                                    _ => None,
                                });
                                view! { <p class="weak">{vault::no_hits_text(&result.query, count)}</p> }.into_any()
                            }
                            Ok(result) => view! {
                                <p class="weak vault-hit-count" role="status">{vault::hits_text(result.hits.len(), result.truncated)}</p>
                                <ul class="vault-hits" data-ui="vault-hits">
                                    {result.hits.into_iter().enumerate().map(|(rank, hit)| {
                                        let path = hit.path.clone();
                                        view! {
                                            <li>
                                                <button
                                                    type="button"
                                                    class="vault-doc"
                                                    on:click=click_fn(move |_| {
                                                        client::report_search(
                                                            search_log.try_update_value(|t| t.open(rank)).flatten(),
                                                        );
                                                        open_doc(path.clone());
                                                    })
                                                >
                                                    <span class="vault-hit-path">{hit.path}</span>
                                                    {hit.snippet.map(|s| view! { <span class="weak vault-snippet">{s}</span> })}
                                                </button>
                                            </li>
                                        }
                                    }).collect_view()}
                                </ul>
                                {result.truncated.then(|| view! { <p class="weak">"多いので一部だけ出しています。"</p> })}
                            }
                            .into_any(),
                            Err(error) => view! { <p class="weak">{format!("検索できない：{error}")}</p> }.into_any(),
                        };
                    }
                    match list.get() {
                        None => view! { <p class="weak">"読み込み中…"</p> }.into_any(),
                        Some(Err(error)) => view! { <p class="weak">{format!("一覧を読めない：{error}")}</p> }.into_any(),
                        Some(Ok(l)) => {
                            let truncated = l.truncated.then(|| view! {
                                <p class="weak">"ファイルが多いので一部だけ出しています。"</p>
                            });
                            let body = match side.get() {
                                Side::Tracks => view! {
                                    {create_form(None)}
                                    {groups.get().into_iter().map(group_view).collect_view()}
                                    {groups.with(Vec::is_empty).then(|| view! { <p class="weak">"書類はまだありません。"</p> })}
                                }
                                .into_any(),
                                Side::Folders => view! {
                                    {create_form(None)}
                                    <ul class="vault-tree" data-ui="vault-tree">
                                        {rows.get().into_iter().map(|row| {
                                            let indent = format!("padding-left: {}em", 0.25 + row.depth as f32 * 1.0);
                                            if row.folder {
                                                let path = row.path.clone();
                                                let open = {
                                                    let path = path.clone();
                                                    move || !collapsed.with(|c| c.contains(&path))
                                                };
                                                view! {
                                                    <li>
                                                        <button
                                                            type="button"
                                                            class="vault-folder"
                                                            style=indent
                                                            on:click=click_fn(move |_| collapsed.update(|c| {
                                                                if !c.remove(&path) {
                                                                    c.insert(path.clone());
                                                                }
                                                            }))
                                                        >
                                                            {move || if open() { "▾ " } else { "▸ " }}
                                                            {row.name}
                                                        </button>
                                                    </li>
                                                }
                                                .into_any()
                                            } else {
                                                let path = row.path.clone();
                                                let on = {
                                                    let path = path.clone();
                                                    move || tabs.with(|t| t.active.as_deref() == Some(&path))
                                                };
                                                view! {
                                                    <li>
                                                        <button
                                                            type="button"
                                                            class="vault-doc"
                                                            class:on=on
                                                            style=indent
                                                            title=path.clone()
                                                            on:click=click_fn(move |_| open_doc(path.clone()))
                                                        >
                                                            {row.name}
                                                        </button>
                                                    </li>
                                                }
                                                .into_any()
                                            }
                                        }).collect_view()}
                                    </ul>
                                }
                                .into_any(),
                            };
                            view! { {truncated} {body} }.into_any()
                        }
                    }
                }}
            </aside>
            <section class="vault-main">
                <div class="vault-tabs" role="tablist" aria-label="開いている書類" data-ui="vault-tabs">
                    <For
                        each=move || tabs.with(|t| t.tabs.iter().map(|tab| tab.path.clone()).collect::<Vec<_>>())
                        key=|path| path.clone()
                        children=move |path| {
                            let on = {
                                let path = path.clone();
                                move || tabs.with(|t| t.active.as_deref() == Some(&path))
                            };
                            let dirty = {
                                let path = path.clone();
                                move || tabs.with(|t| t.get(&path).is_some_and(vault::DocTab::dirty))
                            };
                            let open_path = path.clone();
                            let close_path = path.clone();
                            view! {
                                <span class="vault-tab" class:on=on.clone() role="tab" aria-selected=move || on().to_string()>
                                    <button type="button" class="vault-tab-name" title=path.clone() on:click=click_fn(move |_| open_doc(open_path.clone()))>
                                        {vault::file_name(&path).to_owned()}
                                        <Show when=dirty.clone()>
                                            <i class="vault-dirty" title="保存していない変更"></i>
                                        </Show>
                                    </button>
                                    <button type="button" class="vault-tab-close" aria-label="閉じる" on:click=click_fn(move |_| close_tab(close_path.clone()))>"×"</button>
                                </span>
                            }
                        }
                    />
                </div>
                {move || active.get().and_then(|tab| tab.conflict.clone().map(|conflict| {
                    let mine = tab.path.clone();
                    let theirs = tab.path.clone();
                    let can_choose = conflict.theirs.is_some();
                    view! {
                        <div class="vault-conflict" role="alert" data-ui="vault-conflict">
                            <p>
                                <b>"他で書き換わっていたので、保存していません。"</b>
                                " エディタの内容はそのまま残っています。"
                            </p>
                            {if can_choose {
                                view! {
                                    <div class="vault-conflict-actions">
                                        <button type="button" class="button primary" on:click=click_fn(move |_| keep_mine(mine.clone()))>
                                            "自分の内容で上書きする"
                                        </button>
                                        <button type="button" class="button" on:click=click_fn(move |_| take_theirs(theirs.clone()))>
                                            "他の版を読み込む（自分の変更を捨てる）"
                                        </button>
                                    </div>
                                }
                                .into_any()
                            } else {
                                view! {
                                    <p class="weak">
                                        "今の版を読めませんでした（消されたか、通信が切れています）。内容を別の名前で作るか、あとで保存し直してください。"
                                    </p>
                                }
                                .into_any()
                            }}
                        </div>
                    }
                }))}
                <div class="vault-bar">
                    <span class="vault-path weak">{move || active_path.get().unwrap_or_default()}</span>
                    <span class="weak vault-message" role="status">{move || message.get().unwrap_or_default()}</span>
                    <Show when=move || editing.get()>
                        <button
                            type="button"
                            class="button primary"
                            data-ui="vault-save"
                            disabled=move || saving.get() || !active.with(|a| a.as_ref().is_some_and(|a| a.dirty))
                            on:click=click_fn(move |_| save())
                        >
                            {move || if saving.get() { "保存中…" } else { "保存" }}
                        </button>
                    </Show>
                </div>
                <div class="vault-editor" class:hidden=move || !editing.get() node_ref=host></div>
                {move || active.get().filter(|tab| !tab.editable()).map(|tab| {
                    let url = client::vault_file_url(&project.get_value(), &tab.path);
                    match tab.kind {
                        deck_api::VaultFileKind::Image => view! {
                            <div class="vault-preview"><img src=url alt=tab.path /></div>
                        }
                        .into_any(),
                        _ => view! {
                            <div class="vault-preview">
                                <a class="button" href=url target="_blank" rel="noopener">"ファイルを開く"</a>
                            </div>
                        }
                        .into_any(),
                    }
                })}
                <Show when=move || active.with(Option::is_none)>
                    <p class="weak vault-empty">
                        {move || vault::idle_text(list.with(|l| match l {
                            Some(Ok(l)) => Some(vault::DocCount::of(l)),
                            _ => None,
                        }))}
                    </p>
                </Show>
                {move || active_path.get().map(|path| {
                    let tracks: Vec<TrackId> = list.with(|l| match l {
                        Some(Ok(l)) => l
                            .entries
                            .iter()
                            .find(|e| e.path == path)
                            .map(|e| e.tracks.clone())
                            .unwrap_or_default(),
                        _ => Vec::new(),
                    });
                    view! {
                        <div class="vault-related" data-ui="vault-related">
                            <Related links=links tracks=tracks cards=cards open=Callback::new(move |path: String| open_doc(path)) />
                        </div>
                    }
                })}
            </section>
        </div>
    }
}

/// 書類の下の、リンク先・バックリンク・結んだ Track（Issue・PR）。
#[component]
fn Related(
    links: RwSignal<Option<VaultDocLinks>>,
    tracks: Vec<TrackId>,
    cards: Memo<Vec<TrackCard>>,
    open: Callback<String>,
) -> impl IntoView {
    let track_rows = move || {
        let found: Vec<TrackCard> = cards.with(|cards| {
            tracks
                .iter()
                .filter_map(|id| cards.iter().find(|c| &c.track.id == id).cloned())
                .collect()
        });
        if found.is_empty() {
            return view! { <p class="weak">"結んだ Track はありません。"</p> }.into_any();
        }
        view! {
            <ul>
                {found.into_iter().map(|card| {
                    let issue = card.display.issue.clone().map(|issue| {
                        let href = issue.work.as_ref().map_or_else(|| safe_external(issue.url.clone()), route::work_href);
                        let external = issue.work.is_none();
                        view! {
                            <a href=href target=external.then_some("_blank") rel=external.then_some("noopener")>
                                {format!("#{}", issue.number.0)}
                            </a>
                        }
                    });
                    let pr = card.display.pr.clone().map(|pr| view! {
                        <a href=safe_external(pr.url) target="_blank" rel="noopener">{pr.label}</a>
                    });
                    view! { <li>{card.track.title.clone()} " " {issue} " " {pr}</li> }
                }).collect_view()}
            </ul>
        }
        .into_any()
    };
    view! {
        <section>
            <h3>"結んだ Track"</h3>
            {track_rows}
        </section>
        {move || match links.get() {
            None => view! { <p class="weak">"リンクを読み込み中…"</p> }.into_any(),
            Some(links) => {
                let outgoing = links.links;
                let backlinks = links.backlinks;
                let tags = links.tags;
                view! {
                    <section>
                        <h3>"リンク先"</h3>
                        {if outgoing.is_empty() {
                            view! { <p class="weak">"ありません。"</p> }.into_any()
                        } else {
                            view! {
                                <ul>
                                    {outgoing.into_iter().map(|link| match link.target {
                                        Some(target) => {
                                            let path = target.clone();
                                            view! {
                                                <li>
                                                    <button type="button" class="vault-doc" on:click=click_fn(move |_| open.run(path.clone()))>{target}</button>
                                                </li>
                                            }
                                            .into_any()
                                        }
                                        None => view! {
                                            <li class="weak" title="先のファイルがない">{format!("（ない）{}", link.raw)}</li>
                                        }
                                        .into_any(),
                                    }).collect_view()}
                                </ul>
                            }
                            .into_any()
                        }}
                    </section>
                    <section>
                        <h3>"バックリンク"</h3>
                        {if backlinks.is_empty() {
                            view! { <p class="weak">"ありません。"</p> }.into_any()
                        } else {
                            view! {
                                <ul>
                                    {backlinks.into_iter().map(|link| {
                                        let path = link.path.clone();
                                        view! {
                                            <li>
                                                <button type="button" class="vault-doc" on:click=click_fn(move |_| open.run(path.clone()))>
                                                    {link.path}
                                                </button>
                                                <span class="weak vault-snippet">{link.context}</span>
                                            </li>
                                        }
                                    }).collect_view()}
                                </ul>
                            }
                            .into_any()
                        }}
                    </section>
                    {(!tags.is_empty()).then(|| view! {
                        <section>
                            <h3>"タグ"</h3>
                            <p class="vault-tags">
                                {tags.into_iter().map(|tag| view! { <span class="chip">{format!("#{tag}")}</span> }).collect_view()}
                            </p>
                        </section>
                    })}
                }
                .into_any()
            }
        }}
    }
}
