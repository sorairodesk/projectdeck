//! 作業の会話の入力欄で「/」を打つと出す、技能の一覧（#2431）。
//!
//! 入力欄の部品へは [`Completion`] として渡す。焦点は欄に置いたまま、選んでいる技能は欄の
//! `aria-activedescendant` で伝える。件数と「ない」ことは `role="status"` の1行で読み上げる。

use std::cell::Cell;

use deck_api::{SessionId, SessionSkill, SessionSkillList};
use leptos::html::Div;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::client;
use crate::composer::Keystroke;
use crate::skill_menu::{self, MenuKey, Shown, Trigger};
use crate::view::composer::{Completion, Draft};
use crate::view::small::{click_fn, memo, spawn_local};

thread_local! {
    /// 次に作る一覧の番号（`id` を分ける）。
    static NEXT: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy)]
struct State {
    draft: Draft,
    session: StoredValue<SessionId>,
    trigger: RwSignal<Trigger>,
    loaded: RwSignal<Option<SessionSkillList>>,
    failed: RwSignal<bool>,
    selected: RwSignal<usize>,
    focused: RwSignal<bool>,
    list: NodeRef<Div>,
    id: StoredValue<String>,
}

impl State {
    /// いま出すもの（追う）。欄に焦点がある間だけ出す。
    fn shown(self) -> Shown {
        if !self.focused.get() {
            return Shown::Nothing;
        }
        let text = self.draft.field().get();
        self.trigger.with(|trigger| {
            let query = trigger.query(&text);
            self.loaded
                .with(|loaded| Shown::new(query, loaded.as_ref(), self.failed.get()))
        })
    }

    /// 一覧を取り直す。打ち始めるたびに呼ぶので、あとから届く一覧も拾える。
    fn load(self) {
        let session = self.session.get_value();
        self.failed.set(false);
        spawn_local(async move {
            match client::fetch_session_skills(&session).await {
                Ok(list) => {
                    self.loaded.try_set(Some(list));
                }
                Err(_) => {
                    self.failed.try_set(true);
                }
            }
        });
    }

    fn option_id(self, index: usize) -> String {
        self.id.with_value(|id| format!("{id}-{index}"))
    }

    /// `index` の技能を欄へ入れる。送らない。
    fn accept(self, skills: &[SessionSkill], index: usize) {
        if let Some(skill) = skills.get(index) {
            self.trigger.update(Trigger::dismiss);
            self.draft.complete(skill_menu::completion(&skill.name));
        }
    }

    /// 選び直して、その行が見えるように一覧を送る。
    fn select(self, index: usize) {
        self.selected.set(index);
        let Some(list) = self.list.get_untracked() else {
            return;
        };
        let row = list.children().item(index as u32);
        if let Some(row) = row.and_then(|row| row.dyn_into::<web_sys::HtmlElement>().ok()) {
            list.set_scroll_top(skill_menu::scroll_for(
                row.offset_top(),
                row.offset_height(),
                list.scroll_top(),
                list.client_height(),
            ));
        }
    }

    /// 一覧がキーを受け取ったら `true`。
    fn key(self, ev: &web_sys::KeyboardEvent) -> bool {
        let key = ev.key();
        let stroke = Keystroke {
            key: &key,
            ctrl: ev.ctrl_key(),
            meta: ev.meta_key(),
            composing: ev.is_composing(),
            key_code: ev.key_code(),
        };
        let shown = untrack(|| self.shown());
        let other = ev.shift_key() || ev.alt_key();
        let Some(action) = skill_menu::menu_key(&stroke, other, &shown) else {
            return false;
        };
        ev.prevent_default();
        ev.stop_propagation();
        let len = shown.len();
        let selected = self.selected.get_untracked().min(len.saturating_sub(1));
        match (action, &shown) {
            (MenuKey::Close, _) => self.trigger.update(Trigger::dismiss),
            (MenuKey::Previous, _) => self.select(skill_menu::step(selected, len, false)),
            (MenuKey::Next, _) => self.select(skill_menu::step(selected, len, true)),
            (MenuKey::Accept, Shown::List(skills)) => self.accept(skills, selected),
            (MenuKey::Accept, _) => {}
        }
        true
    }
}

/// `session` の技能の一覧を、`draft` の欄に付ける。
pub fn skill_completion(session: SessionId, draft: Draft) -> Completion {
    let number = NEXT.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1));
        id
    });
    let state = State {
        draft,
        session: StoredValue::new(session),
        trigger: RwSignal::new(Trigger::default()),
        loaded: RwSignal::new(None),
        failed: RwSignal::new(false),
        selected: RwSignal::new(0),
        focused: RwSignal::new(false),
        list: NodeRef::new(),
        id: StoredValue::new(format!("skill-menu-{number}")),
    };
    let shown = memo(move |_| state.shown());
    // 選んでいる番号は、取り直した一覧が短くなっていたら末尾に寄せる。
    let selected = move || {
        let len = shown.with(Shown::len);
        state.selected.get().min(len.saturating_sub(1))
    };
    Completion {
        typed: Callback::new(move |(before, after): (String, String)| {
            state.focused.set(true);
            let started = state.trigger.try_update(|t| t.typed(&before, &after));
            state.selected.set(0);
            if let Some(list) = state.list.get_untracked() {
                list.set_scroll_top(0);
            }
            if started == Some(true) {
                state.load();
            }
        }),
        key: Callback::new(move |ev: web_sys::KeyboardEvent| state.key(&ev)),
        focus: Callback::new(move |focused| {
            state.focused.try_set(focused);
        }),
        controls: Signal::derive(move || {
            (!shown.with(Shown::is_empty)).then(|| state.id.get_value())
        }),
        active: Signal::derive(move || {
            (!shown.with(Shown::is_empty)).then(|| state.option_id(selected()))
        }),
        above: ViewFn::from(move || {
            view! {
                // 読み上げの知らせは、中身が変わる前から置いておく。選べるものがない間だけ目にも見せる。
                <p
                    class=move || if shown.with(|s| matches!(s, Shown::Note(_))) { "skill-menu-note weak" } else { "visually-hidden" }
                    role="status"
                    data-ui="skill-menu-status"
                >
                    {move || shown.with(Shown::status)}
                </p>
                {move || match shown.get() {
                    Shown::List(skills) => {
                        let rows = skills.iter().cloned().enumerate().map(|(index, skill)| {
                            let skills = skills.clone();
                            view! {
                                <button
                                    type="button"
                                    class="skill-option"
                                    role="option"
                                    id=state.option_id(index)
                                    tabindex="-1"
                                    aria-selected=move || (selected() == index).to_string()
                                    on:click=click_fn(move |_| state.accept(&skills, index))
                                >
                                    <span class="skill-name">{format!("/{}", skill.name)}</span>
                                    <span class="skill-description">{skill.description}</span>
                                </button>
                            }
                        }).collect_view();
                        Some(view! {
                            <div
                                node_ref=state.list
                                id=state.id.get_value()
                                class="skill-menu"
                                role="listbox"
                                aria-label="技能"
                                data-ui="skill-menu"
                                // 項目やスクロールのつまみを押しても、欄から焦点を移さない（移ると閉じる）。
                                on:pointerdown=|ev: leptos::ev::PointerEvent| ev.prevent_default()
                            >
                                {rows}
                            </div>
                        })
                    }
                    _ => None,
                }}
            }
        }),
    }
}
