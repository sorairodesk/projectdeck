//! コマンドパレット（#162、#501）。どの画面でも Cmd+K / Ctrl+K で開き、行き先・企画・判断待ち・
//! Track・Issue・書類・定型文を1つの入口から探して跳ぶ。照合と並びと選ぶ先は `palette`（ブラウザなしで
//! 試せる部分）。
//!
//! 開いている間は入力欄に焦点を置き、↑↓ で選んで Enter で開く。Esc、外の押下、もう一度の
//! Cmd+K で閉じ、閉じたら開く前に焦点のあった所へ戻す。入力欄は一覧（`listbox`）を操る
//! `combobox` で、選んだものを `aria-activedescendant` で伝える（WAI-ARIA の combobox の型）。
//!
//! 跳ばずに済ませる操作：判断待ちと Track は → か Tab で選ぶ先を出し、1〜9 か ↑↓ と Enter で答える・
//! 移す（← か Esc で戻る）。答えは判断待ちの画面と同じ持ち方で、少しのあいだ取り消せる。定型文は Enter
//! で、開く前に書いていた欄へ差し込む。「判断待ちを順にさばく」では j/k で次・前、1〜9 で答え、u で
//! 取り消し、Enter でその判断待ちを開く。

use deck_api::{AttentionId, AttentionItem, SearchSurface};
use leptos::html::Input;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;

use crate::cards::{column_class, column_label};
use crate::client;
use crate::palette::{self, Act, Choice, Choices, Entry, Group, Pick};
use crate::search::{self, KeyAction};
use crate::search_log::SearchTracker;
use crate::sync::Shared;
use crate::view::answer::{hold_choice, is_pending, short_ask, undo_choice};
use crate::view::lazy_part::{Part, split_fn};
use crate::view::quick_reply as quick_replies;
use crate::view::small::{Show, change_fn, click_fn, effect, follow, memo};
use crate::view::snooze as snoozing;
use crate::view::time::now;
use crate::{composer, quick_reply};

/// 一覧の `id`（入力欄の `aria-controls` が指す）。
const LIST_ID: &str = "palette-list";

/// 1行の `id`（入力欄の `aria-activedescendant` が指す）。
fn entry_id(at: usize) -> String {
    format!("palette-entry-{at}")
}

/// 選ぶ先1つの `id`。
fn choice_id(at: usize) -> String {
    format!("palette-choice-{at}")
}

/// パレットの今の段。
#[derive(Debug, Clone, PartialEq)]
enum Mode {
    /// 探して跳ぶ。
    Search,
    /// 判断待ちに答える・Track を移す先を選ぶ。
    Choose(Act),
    /// 判断待ちを順にさばく。
    Triage,
}

/// 済ませたことの知らせ。答えなら、取り消せるよう判断待ちを持つ。
#[derive(Debug, Clone, PartialEq)]
struct Note {
    text: String,
    undo: Option<AttentionId>,
    error: bool,
}

impl Note {
    fn plain(text: String) -> Self {
        Self {
            text,
            undo: None,
            error: false,
        }
    }

    fn error(text: String) -> Self {
        Self {
            text,
            undo: None,
            error: true,
        }
    }
}

/// どの画面の上にも置くパレット。`Root` に1つだけ置く。ここは開く・閉じるだけを持ち、開いたときに
/// 中身（`PaletteBody`）を出す。中身は WASM を分けるビルドでは別の WASM にあり、初めて開くときに読む
/// （起動に要らないので、最初に読む WASM から外す。#520）。
#[component]
pub fn CommandPalette(shared: Shared) -> impl IntoView {
    let open = RwSignal::new(false);
    // 開く前に書いていた欄があれば、定型文を差し込める。
    let can_insert = RwSignal::new(false);
    // 開く前に焦点のあった所。閉じたら戻す。
    let before = StoredValue::new_local(None::<web_sys::HtmlElement>);

    // 検索の質の記録（#218）。開いてから閉じるまでのあいだ、打ちながら変わる語を1回の検索にまとめ、
    // 行を選んだとき・関係のない語に変えたとき・閉じたときに送る。語が空のときの一覧は数えない。
    let search_log = StoredValue::new(SearchTracker::new(SearchSurface::Palette, None, ""));

    let close = move || {
        if !open.get_untracked() {
            return;
        }
        client::report_search(search_log.try_update_value(SearchTracker::finish).flatten());
        open.set(false);
        if let Some(element) = before.get_value() {
            let _ = element.focus();
        }
    };
    let show = move || {
        let focused = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.active_element())
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
        can_insert.set(focused.as_ref().is_some_and(|e| writable_area(e).is_some()));
        before.set_value(focused);
        search_log.set_value(SearchTracker::new(SearchSurface::Palette, None, ""));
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

    let close = Callback::new(move |()| close());
    view! {
        <Show when=move || open.get()>
            {Part::new("コマンドパレット")
                .loading(move || palette_frame(close, true, loading_line()))
                .close(close)
                .frame(move |notice| palette_frame(close, false, notice))
                .show(move || {
                    palette_body(shared, can_insert.get_untracked(), before, search_log, close)
                })}
        </Show>
    }
}

/// 中身の WASM を読んでいる間と、読めなかったときの枠。後ろを押しても閉じる。
fn palette_frame(close: Callback<()>, busy: bool, content: AnyView) -> AnyView {
    view! {
        <div class="palette-backdrop" on:click=click_fn(move |_| close.run(()))></div>
        {dialog_frame("palette", "コマンドパレット", busy, close, content)}
    }
    .into_any()
}

fn loading_line() -> AnyView {
    view! { <p class="weak palette-empty" role="status">"読み込み中…"</p> }.into_any()
}

/// 分けた WASM の中身が出るまでの、前に出す欄の枠。焦点をここへ移し、後ろの画面のキー（判断待ちの答えなど）を
/// 止める（後ろの画面は、出ている `role="dialog"` を見て止まる）。Esc で閉じる。
pub(super) fn dialog_frame(
    class: &'static str,
    label: &'static str,
    busy: bool,
    close: Callback<()>,
    content: AnyView,
) -> AnyView {
    let frame = NodeRef::<leptos::html::Div>::new();
    effect(move |_| {
        if let Some(frame) = frame.get() {
            focus_when_shown(frame.into());
        }
    });
    view! {
        <div
            class=class
            role="dialog"
            aria-modal="true"
            aria-label=label
            aria-busy=busy.then_some("true")
            tabindex="-1"
            node_ref=frame
            on:keydown=move |ev| {
                if ev.key() == "Escape" {
                    ev.prevent_default();
                    close.run(());
                }
            }
        >
            {content}
        </div>
    }
    .into_any()
}

/// 焦点を移す。読み込みをまたぐと、要素が画面に付く前に呼ばれることがあり、そのときは付いてから移す。
pub(super) fn focus_when_shown(element: web_sys::HtmlElement) {
    if element.is_connected() {
        let _ = element.focus();
    } else {
        request_animation_frame(move || {
            let _ = element.focus();
        });
    }
}

split_fn! {
    fn palette_body(
        shared: Shared,
        can_insert: bool,
        before: StoredValue<Option<web_sys::HtmlElement>, LocalStorage>,
        search_log: StoredValue<SearchTracker>,
        close: Callback<()>,
    ) -> AnyView {
        view! {
            <PaletteBody
                shared=shared
                can_insert=can_insert
                before=before
                search_log=search_log
                close=close
            />
        }
        .into_any()
    }
}

/// 開いているパレットの中身。開くたびに作り直すので、語や段は毎回空から始まる。
#[component]
fn PaletteBody(
    shared: Shared,
    can_insert: bool,
    before: StoredValue<Option<web_sys::HtmlElement>, LocalStorage>,
    search_log: StoredValue<SearchTracker>,
    close: Callback<()>,
) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let selected = RwSignal::new(0_usize);
    let mode = RwSignal::new(Mode::Search);
    let chosen = RwSignal::new(0_usize);
    let triage_at = RwSignal::new(0_usize);
    let note = RwSignal::new(None::<Note>);
    let input = NodeRef::<Input>::new();
    let picked = move |at: usize| {
        client::report_search(search_log.try_update_value(|t| t.open(at)).flatten());
    };
    let close = move || close.run(());

    // 開いたら入力欄に焦点を置く。
    effect(move |_| {
        if let Some(field) = input.get() {
            focus_when_shown(field.into());
        }
    });

    let groups = memo(move |_| {
        let text = query.get();
        let snippets = if can_insert {
            quick_replies::items()
        } else {
            Vec::new()
        };
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| palette::groups(s, &snoozing::shown(s), &snippets, &text))
                .unwrap_or_default()
        })
    });
    let shown = memo(move |_| groups.with(|g| palette::ordered(g).count()));
    let active = memo(move |_| {
        let len = shown.get();
        (len > 0).then(|| entry_id(selected.get().min(len - 1)))
    });
    // 結果が変わったら、いちばん上を選び直す。
    effect(move |_| {
        follow(groups);
        selected.try_set(0);
    });
    // 語と出た数が変わったら、記録に見せる（探す段のときだけ）。
    effect(move |_| {
        if mode.get() != Mode::Search {
            return;
        }
        let hits = u32::try_from(shown.get()).unwrap_or(u32::MAX);
        let text = query.get();
        client::report_search(
            search_log
                .try_update_value(|t| t.observe(&text, hits))
                .flatten(),
        );
    });

    // さばく判断待ち：一覧に出すもの（スヌーズ中を除く）のうち、答えを持っていないもの。
    let triage = memo(move |_| {
        if mode.get() != Mode::Triage {
            return Vec::<AttentionItem>::new();
        }
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| {
                    snoozing::shown(s)
                        .into_iter()
                        .filter(|item| !is_pending(&item.id))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        })
    });
    let current = memo(move |_| {
        triage.with(|list| {
            (!list.is_empty()).then(|| list[triage_at.get().min(list.len() - 1)].clone())
        })
    });
    // 選ぶ先：答える・移す段では選んだもの、さばく段では今の判断待ち。閉じた・消えたら `None`。
    let choices = memo(move |_| match mode.get() {
        Mode::Search => None,
        Mode::Choose(act) => shared
            .snapshot
            .with(|s| s.as_ref().and_then(|s| palette::choices(s, &act, now()))),
        Mode::Triage => current
            .get()
            .map(|item| palette::answer_choices(&item, now())),
    });
    // 答える・移す先が消えたら（判断待ちが閉じたなど）、探す段に戻す。
    effect(move |_| {
        if matches!(mode.get(), Mode::Choose(_)) && choices.with(Option::is_none) {
            mode.try_set(Mode::Search);
        }
    });
    // さばく段で次の判断待ちに移ったら、選ぶ先をいちばん上に戻す。
    effect(move |_| {
        follow(current);
        chosen.try_set(0);
    });
    let chosen_id = memo(move |_| {
        let len = choices.with(|c| c.as_ref().map_or(0, |c| c.items.len()));
        (len > 0).then(|| choice_id(chosen.get().min(len - 1)))
    });

    let go = move |href: String| {
        close();
        if let Some(window) = web_sys::window() {
            let _ = window.location().set_hash(&href);
        }
    };
    let undo = move |id: AttentionId| {
        let text = if undo_choice(&id) {
            "答えを取り消しました。"
        } else {
            "もう送り始めたので、取り消せません。"
        };
        note.set(Some(Note::plain(text.to_owned())));
    };
    let pick = move |choice: Choice| match choice.pick {
        Pick::Answer {
            id,
            index,
            label,
            ask,
        } => {
            // 知らせに出す問いは、判断待ちの画面と同じく短い1行にする。
            let ask = shared
                .snapshot
                .with_untracked(|s| {
                    s.as_ref()
                        .and_then(|s| s.attention.iter().find(|a| a.id == id))
                        .map(short_ask)
                })
                .unwrap_or(ask);
            hold_choice(id.clone(), index, label.clone(), ask);
            note.set(Some(Note {
                text: format!("「{label}」と答えます。少しのあいだ取り消せます。"),
                undo: Some(id),
                error: false,
            }));
            if mode.get_untracked() != Mode::Triage {
                mode.set(Mode::Search);
            }
        }
        Pick::Move { track, to } => {
            let title = choices
                .with_untracked(|c| c.as_ref().map(|c| c.title.clone()))
                .unwrap_or_default();
            let column = column_label(to);
            note.set(Some(Note::plain(format!(
                "「{title}」を {column} に移しています…"
            ))));
            mode.set(Mode::Search);
            spawn_local(async move {
                let done = match client::move_track(&track, to).await {
                    Ok(_) => Note::plain(format!("「{title}」を {column} に移しました。")),
                    Err(e) => Note::error(format!("移せません：{e}")),
                };
                note.try_set(Some(done));
            });
        }
        Pick::Open(href) => go(href),
    };
    let insert = move |item: String| {
        let Some(area) = before.get_value().as_ref().and_then(writable_area) else {
            // 差し込めないときは、閉じずに伝える。
            note.set(Some(Note::error(
                "書いていた欄が見つからず、差し込めませんでした。".to_owned(),
            )));
            return;
        };
        close();
        insert_snippet(&area, &item);
    };

    let start_triage = move || {
        triage_at.set(0);
        chosen.set(0);
        note.set(None);
        mode.set(Mode::Triage);
    };
    // 押して選んだ行。`more` は → の印を押したとき（選ぶ先を出す）。跳ぶ行は、リンクのまま跳ぶ。
    let on_entry_act = move |entry: Entry, more: bool| match entry.act {
        Some(act) if more && act.opens_choices() => {
            chosen.set(0);
            mode.set(Mode::Choose(act));
            if let Some(field) = input.get_untracked() {
                let _ = field.focus();
            }
        }
        Some(Act::Snippet(item)) => insert(item),
        Some(Act::Triage) => {
            start_triage();
            if let Some(field) = input.get_untracked() {
                let _ = field.focus();
            }
        }
        _ => close(),
    };

    let on_entry = move |(entry, more): (Entry, bool)| {
        if let Some(at) = groups.with_untracked(|g| palette::ordered(g).position(|e| *e == entry)) {
            picked(at);
        }
        on_entry_act(entry, more)
    };

    let search_key = move |ev: &leptos::ev::KeyboardEvent, key: &str| {
        if key == "Escape" {
            ev.prevent_default();
            close();
            return;
        }
        let entry_at = |at: usize| groups.with_untracked(|g| palette::ordered(g).nth(at).cloned());
        let opens_choices = (key == "Tab" && !ev.shift_key())
            || (key == "ArrowRight" && caret_at_end(input.get_untracked()));
        if opens_choices {
            if let Some(Entry { act: Some(act), .. }) = entry_at(selected.get_untracked())
                && act.opens_choices()
            {
                ev.prevent_default();
                picked(selected.get_untracked());
                chosen.set(0);
                mode.set(Mode::Choose(act));
            }
            return;
        }
        let action = search::key_action(key, ev.is_composing(), ev.key_code());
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
            picked(at);
            match entry_at(at) {
                Some(Entry {
                    act: Some(Act::Snippet(item)),
                    ..
                }) => insert(item),
                Some(Entry {
                    act: Some(Act::Triage),
                    ..
                }) => start_triage(),
                Some(entry) => go(entry.href),
                None => {}
            }
            return;
        }
        selected.set(at);
        scroll_to(&entry_id(at));
    };
    let choose_key = move |ev: &leptos::ev::KeyboardEvent, key: &str| {
        let triaging = mode.get_untracked() == Mode::Triage;
        // 入力欄は読むだけにしているが、文字が入らないよう、修飾のない1文字はすべて止める。
        let plain = !ev.meta_key() && !ev.ctrl_key() && !ev.alt_key();
        if plain && key.chars().count() == 1 {
            ev.prevent_default();
        }
        let list = choices.get_untracked();
        let len = list.as_ref().map_or(0, |c| c.items.len());
        match key {
            "Escape" | "ArrowLeft" | "Backspace" => {
                ev.prevent_default();
                mode.set(Mode::Search);
            }
            "ArrowUp" | "ArrowDown" if !triaging => {
                ev.prevent_default();
                if len > 0 {
                    let action = if key == "ArrowUp" {
                        KeyAction::Prev
                    } else {
                        KeyAction::Next
                    };
                    let at = search::step(chosen.get_untracked(), len, action);
                    chosen.set(at);
                    scroll_to(&choice_id(at));
                }
            }
            "j" | "k" | "ArrowUp" | "ArrowDown" if triaging && plain => {
                ev.prevent_default();
                let forward = key == "j" || key == "ArrowDown";
                let total = triage.with_untracked(Vec::len);
                triage_at.set(palette::triage_step(
                    triage_at.get_untracked(),
                    total,
                    forward,
                ));
            }
            "u" if triaging && plain => {
                if let Some(id) = note.with_untracked(|n| n.as_ref().and_then(|n| n.undo.clone())) {
                    undo(id);
                }
            }
            "Enter" => {
                ev.prevent_default();
                if triaging {
                    if let Some(item) = current.get_untracked() {
                        go(crate::route::attention_href(&item.id));
                    }
                } else if let Some(choice) = list.as_ref().and_then(|c| {
                    c.items
                        .get(chosen.get_untracked().min(len.saturating_sub(1)))
                }) {
                    pick(choice.clone());
                }
            }
            _ if plain => {
                if let Some(choice) = list.as_ref().and_then(|c| palette::by_digit(c, key)) {
                    pick(choice.clone());
                }
            }
            _ => {}
        }
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        if ev.is_composing() {
            return;
        }
        let key = ev.key();
        match mode.get_untracked() {
            Mode::Search => search_key(&ev, &key),
            Mode::Choose(_) | Mode::Triage => choose_key(&ev, &key),
        }
    };

    let placeholder = move || match mode.get() {
        Mode::Search => "行き先・企画・判断待ち・Track・Issue・書類・定型文",
        Mode::Choose(_) => "番号か ↑↓ と Enter で選ぶ・← で戻る",
        Mode::Triage => "j/k で次・前・番号で答える・u で取り消す・Esc で戻る",
    };
    let keys_hint = move || match mode.get() {
        Mode::Search => {
            "↑↓ で選び Enter で開く・判断待ちと Track は → で答える・移す・Esc で閉じる"
        }
        Mode::Choose(_) => "1〜9 で選ぶ・↑↓ と Enter でも選べる・← か Esc で戻る",
        Mode::Triage => "j/k で次・前・1〜9 で答える・u で取り消す・Enter で開く・Esc で戻る",
    };
    let note_view = move || {
        note.get().map(|shown_note| {
            let Note {
                text,
                undo: held,
                error,
            } = shown_note;
            let (class, role) = if error {
                ("notice notice-error palette-note", "alert")
            } else {
                ("notice palette-note", "status")
            };
            let undo_button = held.filter(is_pending).map(|id| {
                view! {
                    <button
                        type="button"
                        class="notice-action"
                        data-ui="palette-undo"
                        on:click=click_fn(move |_| undo(id.clone()))
                    >
                        "取り消す"
                    </button>
                }
            });
            view! {
                <div class=class role=role data-ui="palette-note">
                    <span>{text}</span>
                    {undo_button}
                </div>
            }
        })
    };
    let list_view = move || match mode.get() {
        Mode::Search => {
            let list = groups.get();
            if list.is_empty() {
                view! { <p class="weak palette-empty">"見つかりません。"</p> }.into_any()
            } else {
                view! {
                    <GroupList groups=list selected=selected on_pick=Callback::new(on_entry) />
                }
                .into_any()
            }
        }
        Mode::Choose(_) => match choices.get() {
            None => view! { <p class="weak palette-empty">"もうありません。"</p> }.into_any(),
            Some(list) => {
                view! { <ChoiceList choices=list chosen=chosen on_pick=Callback::new(pick) /> }
                    .into_any()
            }
        },
        Mode::Triage => {
            let total = triage.with(Vec::len);
            match choices.get() {
                None => view! {
                    <p class="weak palette-empty">"さばく判断待ちはもうありません。"</p>
                }
                .into_any(),
                Some(list) => {
                    let at = triage_at.get().min(total.saturating_sub(1)) + 1;
                    view! {
                        <p class="palette-count" data-ui="palette-triage-count">
                            {format!("{at} / {total}")}
                        </p>
                        <ChoiceList choices=list chosen=chosen on_pick=Callback::new(pick) />
                    }
                    .into_any()
                }
            }
        }
    };

    view! {
        <div class="palette-backdrop" on:click=click_fn(move |_| close())></div>
        <div
            class="palette"
            role="dialog"
            aria-modal="true"
            aria-label="コマンドパレット"
            data-ui="palette"
        >
            <input
                type="search"
                class="search-input palette-input"
                node_ref=input
                placeholder=placeholder
                role="combobox"
                aria-label="行き先や Track を探して開く"
                aria-autocomplete="list"
                aria-controls=LIST_ID
                aria-expanded=move || {
                    let any = match mode.get() {
                        Mode::Search => shown.get() > 0,
                        _ => choices.with(Option::is_some),
                    };
                    any.to_string()
                }
                aria-activedescendant=move || match mode.get() {
                    Mode::Search => active.get(),
                    _ => chosen_id.get(),
                }
                autocomplete="off"
                enterkeyhint="go"
                readonly=move || mode.get() != Mode::Search
                prop:value=move || {
                    if mode.get() == Mode::Search { query.get() } else { String::new() }
                }
                on:input=change_fn(move |event| query.set(event_target_value(&event)))
                on:keydown=on_key
                data-ui="palette-input"
            />
            {note_view}
            <div id=LIST_ID class="palette-list" role="listbox" aria-label="開く先">
                {list_view}
            </div>
            <p class="hint palette-keys">{keys_hint}</p>
        </div>
    }
}

/// まとまりごとに並べる。
#[component]
fn GroupList(
    groups: Vec<Group>,
    selected: RwSignal<usize>,
    on_pick: Callback<(Entry, bool)>,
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
                <section
                    class="palette-group"
                    role="group"
                    aria-labelledby=labelled_by
                    data-ui-key=group.kind.key()
                >
                    <h2 class="palette-kind" id=label_id role="presentation">
                        {group.kind.label()}
                    </h2>
                    <ul class="palette-entries" role="none">
                        {entries}
                    </ul>
                </section>
            }
        })
        .collect_view()
}

/// 1行。押すと該当の画面へ跳ぶ（定型文とさばくは、矢印と Enter で済ませる）。
fn entry_line(
    entry: Entry,
    at: usize,
    selected: RwSignal<usize>,
    on_pick: Callback<(Entry, bool)>,
) -> impl IntoView {
    let picked = entry.clone();
    let picked_more = entry.clone();
    let Entry {
        title,
        number,
        detail,
        column,
        href,
        act,
    } = entry;
    let tone = column.map_or("col-plain", column_class);
    let on = move || selected.get() == at;
    // → で選ぶ先を出せる行には、その印を添える。
    let more = act.as_ref().is_some_and(Act::opens_choices);
    // 定型文とさばくは跳ばずに済ませるので、リンクの移動を止める。
    let stays = matches!(act, Some(Act::Snippet(_) | Act::Triage));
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
                on:click=click_fn(move |ev| {
                    if stays {
                        ev.prevent_default();
                    }
                    on_pick.run((picked.clone(), false));
                })
                on:pointermove=move |_| {
                    if selected.get_untracked() != at {
                        selected.set(at);
                    }
                }
            >
                {number.map(|n| view! { <span class="issue">{format!("#{n}")}</span> })}
                <span class="palette-title">{title}</span>
                {detail.map(|d| view! { <span class="palette-detail">{d}</span> })}
                {more
                    .then(|| {
                        view! {
                            // 押して開く近道。キーでは → で同じことをするので、読み上げには出さない（#220）。
                            <span
                                class="palette-more"
                                aria-hidden="true"
                                title="答える・移す（→）"
                                on:click=click_fn(move |ev| {
                                    ev.prevent_default();
                                    ev.stop_propagation();
                                    on_pick.run((picked_more.clone(), true));
                                })
                            >
                                "→"
                            </span>
                        }
                    })}
            </a>
        </li>
    }
}

/// 答える・移す先。番号のキーか、押して選ぶ。
#[component]
fn ChoiceList(
    choices: Choices,
    chosen: RwSignal<usize>,
    on_pick: Callback<Choice>,
) -> impl IntoView {
    let Choices { title, note, items } = choices;
    let rows = items
        .into_iter()
        .enumerate()
        .map(|(at, choice)| {
            let on = move || chosen.get() == at;
            let key = choice.key;
            let label = choice.label.clone();
            let recommended = choice.recommended;
            view! {
                <li role="none">
                    <button
                        type="button"
                        class="palette-entry palette-choice"
                        class:on=on
                        id=choice_id(at)
                        role="option"
                        aria-selected=move || on().to_string()
                        data-ui="palette-choice"
                        on:click=click_fn(move |_| on_pick.run(choice.clone()))
                        on:pointermove=move |_| {
                            if chosen.get_untracked() != at {
                                chosen.set(at);
                            }
                        }
                    >
                        {key.map(|k| view! { <kbd class="palette-key">{k.to_string()}</kbd> })}
                        <span class="palette-title">{label}</span>
                        {recommended.then(|| view! { <span class="palette-detail">"推奨"</span> })}
                    </button>
                </li>
            }
        })
        .collect_view();
    view! {
        <section class="palette-group palette-choose">
            <h2 class="palette-ask">{title}</h2>
            {note.map(|n| view! { <p class="weak palette-choose-note">{n}</p> })}
            <ul class="palette-entries" role="none">
                {rows}
            </ul>
        </section>
    }
}

/// 入力欄のカーソルが文の終わりにあるか（→ で選ぶ先を出してよいか）。
fn caret_at_end(field: Option<web_sys::HtmlInputElement>) -> bool {
    let Some(field) = field else {
        return true;
    };
    let value = field.value();
    let len = value.encode_utf16().count() as u32;
    value.is_empty() || matches!(field.selection_start(), Ok(Some(at)) if at >= len)
}

/// 書き込める複数行の欄なら、その欄。ターミナルも打った文字を見えない `textarea` で受けるが、差し込むとシェルに
/// 打ち込まれるので除く（#1701）。
fn writable_area(element: &web_sys::HtmlElement) -> Option<web_sys::HtmlTextAreaElement> {
    let area = element
        .clone()
        .dyn_into::<web_sys::HtmlTextAreaElement>()
        .ok()?;
    let terminal = matches!(area.closest(".terminal-screen"), Ok(Some(_)));
    (!area.read_only() && !area.disabled() && !terminal).then_some(area)
}

/// 欄に定型文を差し込み、欄の `input` を起こして画面の下書きにも写す。カーソルは入れた文の直後。
fn insert_snippet(area: &web_sys::HtmlTextAreaElement, item: &str) -> bool {
    let current = area.value();
    let selection = area.selection_start().ok().flatten().map(|start| {
        let end = area.selection_end().ok().flatten().unwrap_or(start);
        composer::byte_range(&current, start, end)
    });
    let done = quick_reply::put(&current, selection, item);
    area.set_value(&done.text);
    let caret = composer::utf16_index(&done.text, done.caret);
    let _ = area.set_selection_range(caret, caret);
    let init = web_sys::EventInit::new();
    init.set_bubbles(true);
    match web_sys::Event::new_with_event_init_dict("input", &init) {
        Ok(event) => area.dispatch_event(&event).is_ok(),
        Err(_) => false,
    }
}

/// 矢印で選んだ行が見えるようにする。
fn scroll_to(id: &str) {
    let found = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(id));
    if let Some(element) = found {
        let options = web_sys::ScrollIntoViewOptions::new();
        options.set_block(web_sys::ScrollLogicalPosition::Nearest);
        element.scroll_into_view_with_scroll_into_view_options(&options);
    }
}
