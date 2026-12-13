//! コマンドパレット（#162）。どの画面でも Cmd+K / Ctrl+K で開き、行き先・企画・判断待ち・
//! Track・Issue・書類を1つの入口から探して跳ぶ。照合と並びは `palette`（ブラウザなしで試せる部分）。
//!
//! 開いている間は入力欄に焦点を置き、↑↓ で選んで Enter で開く。Esc、外の押下、もう一度の
//! Cmd+K で閉じ、閉じたら開く前に焦点のあった所へ戻す。入力欄は一覧（`listbox`）を操る
//! `combobox` で、選んだものを `aria-activedescendant` で伝える（WAI-ARIA の combobox の型）。
//! 書き込みはしない（Track の移動や回答は、跳んだ先の画面で行う）。

use leptos::html::Input;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::cards::column_class;
use crate::palette::{self, Entry, Group};
use crate::search::{self, KeyAction};
use crate::sync::Shared;
use crate::view::snooze as snoozing;

/// 一覧の `id`（入力欄の `aria-controls` が指す）。
const LIST_ID: &str = "palette-list";

/// 1行の `id`（入力欄の `aria-activedescendant` が指す）。
fn entry_id(at: usize) -> String {
    format!("palette-entry-{at}")
}

/// どの画面の上にも置くパレット。`Root` に1つだけ置く。
#[component]
pub fn CommandPalette(shared: Shared) -> impl IntoView {
    let open = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let selected = RwSignal::new(0_usize);
    let input = NodeRef::<Input>::new();
    // 開く前に焦点のあった所。閉じたら戻す。
    let before = StoredValue::new_local(None::<web_sys::HtmlElement>);

    let close = move || {
        if !open.get_untracked() {
            return;
        }
        open.set(false);
        if let Some(element) = before.get_value() {
            let _ = element.focus();
        }
        before.set_value(None);
    };
    let show = move || {
        before.set_value(
            web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.active_element())
                .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()),
        );
        query.set(String::new());
        selected.set(0);
        open.set(true);
    };

    let keys = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        if ev.is_composing() {
            return;
        }
        if palette::opens(
            &ev.key(),
            ev.meta_key(),
            ev.ctrl_key(),
            ev.shift_key(),
            ev.alt_key(),
        ) {
            ev.prevent_default();
            if open.get_untracked() {
                close();
            } else {
                show();
            }
        }
    });
    on_cleanup(move || keys.remove());

    // 開いたら入力欄に焦点を置く。
    Effect::new(move |_| {
        if open.get()
            && let Some(field) = input.get()
        {
            let _ = field.focus();
        }
    });

    let groups = Memo::new(move |_| {
        if !open.get() {
            return Vec::new();
        }
        let text = query.get();
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| palette::groups(s, &snoozing::shown(s), &text))
                .unwrap_or_default()
        })
    });
    let shown = Memo::new(move |_| groups.with(|g| palette::ordered(g).count()));
    let active = Memo::new(move |_| {
        let len = shown.get();
        (len > 0).then(|| entry_id(selected.get().min(len - 1)))
    });
    // 結果が変わったら、いちばん上を選び直す。
    Effect::new(move |_| {
        groups.track();
        selected.try_set(0);
    });

    let go = move |href: String| {
        close();
        if let Some(window) = web_sys::window() {
            let _ = window.location().set_hash(&href);
        }
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        if ev.key() == "Escape" && !ev.is_composing() {
            ev.prevent_default();
            close();
            return;
        }
        let action = search::key_action(&ev.key(), ev.is_composing(), ev.key_code());
        if action == KeyAction::None {
            return;
        }
        ev.prevent_default();
        let len = shown.get_untracked();
        if len == 0 {
            return;
        }
        let at = search::step(selected.get_untracked(), len, action);
        if action == KeyAction::Open {
            let href =
                groups.with_untracked(|g| palette::ordered(g).nth(at).map(|e| e.href.clone()));
            if let Some(href) = href {
                go(href);
            }
            return;
        }
        selected.set(at);
        scroll_to(at);
    };

    view! {
        <Show when=move || open.get()>
            <div class="palette-backdrop" on:click=move |_| close()></div>
            <div class="palette" role="dialog" aria-modal="true" aria-label="コマンドパレット" data-ui="palette">
                <input
                    type="search"
                    class="search-input palette-input"
                    node_ref=input
                    placeholder="行き先・企画・判断待ち・Track・Issue・書類"
                    role="combobox"
                    aria-label="行き先や Track を探して開く"
                    aria-autocomplete="list"
                    aria-controls=LIST_ID
                    aria-expanded=move || (shown.get() > 0).to_string()
                    aria-activedescendant=move || active.get()
                    autocomplete="off"
                    enterkeyhint="go"
                    prop:value=move || query.get()
                    on:input=move |event| query.set(event_target_value(&event))
                    on:keydown=on_key
                    data-ui="palette-input"
                />
                <div id=LIST_ID class="palette-list" role="listbox" aria-label="開く先">
                    {move || {
                        let list = groups.get();
                        if list.is_empty() {
                            view! { <p class="weak palette-empty">"見つかりません。"</p> }.into_any()
                        } else {
                            view! { <GroupList groups=list selected=selected on_pick=Callback::new(move |()| close()) /> }
                                .into_any()
                        }
                    }}
                </div>
                <p class="hint palette-keys">"↑↓ で選び Enter で開く・Esc で閉じる・どの画面でも ⌘K / Ctrl+K"</p>
            </div>
        </Show>
    }
}

/// まとまりごとに並べる。
#[component]
fn GroupList(
    groups: Vec<Group>,
    selected: RwSignal<usize>,
    on_pick: Callback<()>,
) -> impl IntoView {
    let mut index = 0_usize;
    groups
        .into_iter()
        .map(|group| {
            let label_id = format!("palette-kind-{}", group.kind.key());
            let labelled_by = label_id.clone();
            let entries = group
                .entries
                .into_iter()
                .map(|entry| {
                    let at = index;
                    index += 1;
                    entry_line(entry, at, selected, on_pick)
                })
                .collect_view();
            view! {
                <section class="palette-group" role="group" aria-labelledby=labelled_by data-ui-key=group.kind.key()>
                    <h2 class="palette-kind" id=label_id role="presentation">{group.kind.label()}</h2>
                    <ul class="palette-entries" role="none">{entries}</ul>
                </section>
            }
        })
        .collect_view()
}

/// 1行。押すと該当の画面へ跳ぶ。
fn entry_line(
    entry: Entry,
    at: usize,
    selected: RwSignal<usize>,
    on_pick: Callback<()>,
) -> impl IntoView {
    let Entry {
        title,
        number,
        detail,
        column,
        href,
    } = entry;
    let tone = column.map_or("col-plain", column_class);
    let on = move || selected.get() == at;
    view! {
        <li role="none">
            <a
                class=format!("palette-entry {tone}")
                class:on=on
                href=href
                id=entry_id(at)
                role="option"
                aria-selected=move || on().to_string()
                data-ui="palette-entry"
                on:click=move |_| on_pick.run(())
                on:pointermove=move |_| {
                    if selected.get_untracked() != at {
                        selected.set(at);
                    }
                }
            >
                {number.map(|n| view! { <span class="issue">{format!("#{n}")}</span> })}
                <span class="palette-title">{title}</span>
                {detail.map(|d| view! { <span class="palette-detail">{d}</span> })}
            </a>
        </li>
    }
}

/// 矢印で選んだ行が見えるようにする。
fn scroll_to(at: usize) {
    let found = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(&entry_id(at)));
    if let Some(element) = found {
        let options = web_sys::ScrollIntoViewOptions::new();
        options.set_block(web_sys::ScrollLogicalPosition::Nearest);
        element.scroll_into_view_with_scroll_into_view_options(&options);
    }
}
