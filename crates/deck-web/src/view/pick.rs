//! 「要素を選ぶ」ボタンと、選ぶ部品（`deck-pick`）を取り付ける場所。
//!
//! 帯・枠・指示の欄は `deck-pick` が shadow DOM の中に描く。ここは取り付けと、上の帯のボタンだけを持つ。

use deck_api::ProjectId;
use deck_pick::{Options, Picker, Status};
use leptos::prelude::*;

use crate::route::{self, Page};
use crate::sync::Shared;

/// ボタンと取り付け先で共有する状態。
#[derive(Clone, Copy)]
pub struct Pick {
    status: RwSignal<Status>,
    picker: StoredValue<Option<Picker>, LocalStorage>,
}

impl Pick {
    pub fn new() -> Self {
        Self {
            status: RwSignal::new(Status::default()),
            picker: StoredValue::new_local(None),
        }
    }

    /// mod の設定を変えたあとに呼ぶ。画面を移らなくても、上の帯のボタンが出たり消えたりする。
    pub fn reload(self) {
        self.picker.with_value(|picker| {
            if let Some(picker) = picker {
                picker.reload();
            }
        });
    }
}

/// 上の帯のボタン。この画面で使えるとき（mod が有効な企画の画面）だけ出す。
#[component]
pub fn PickButton(pick: Pick) -> impl IntoView {
    let available = Memo::new(move |_| pick.status.get().available);
    let picking = Memo::new(move |_| pick.status.get().picking);
    let toggle = move |_| {
        pick.picker.with_value(|picker| {
            if let Some(picker) = picker {
                picker.toggle();
            }
        });
    };
    view! {
        <Show when=move || available.get()>
            <button
                type="button"
                class="up-pick-btn"
                class:on=move || picking.get()
                aria-pressed=move || picking.get().to_string()
                title="画面の要素を選んで指示を出す（Alt+Shift+P）"
                data-pick-ignore=""
                on:click=toggle
            >
                <svg viewBox="0 0 20 20" width="16" height="16" aria-hidden="true">
                    <circle cx="10" cy="10" r="6.5" />
                    <path d="M10 1.5V5.5M10 14.5V18.5M1.5 10H5.5M14.5 10H18.5" />
                </svg>
                <span class="up-pick-label">"要素を選ぶ"</span>
            </button>
        </Show>
    }
}

/// 上の帯のすぐ下に置く空の要素。最初に描いたときに、選ぶ部品を取り付ける。
#[component]
pub fn PickHost(shared: Shared, page: RwSignal<Page>, pick: Pick) -> impl IntoView {
    let host = NodeRef::<leptos::html::Div>::new();
    Effect::new(move |_| {
        let Some(element) = host.get() else {
            return;
        };
        if pick.picker.with_value(Option::is_some) {
            return;
        }
        let options = Options {
            host: element.into(),
            stylesheet: page_stylesheet(),
            base_url: String::new(),
            names: Box::new(move |project| project_name(shared, project)),
            viewing: Box::new(move || page.with_untracked(|page| page.project().cloned())),
            // 企画の dot の画面。会話は #132 で入る。
            dot_href: Box::new(route::dot_href),
            session_href: Box::new(route::session_href),
            on_status: Box::new(move |status| pick.status.set(status)),
        };
        match deck_pick::mount(options) {
            Ok(picker) => pick.picker.set_value(Some(picker)),
            Err(error) => web_sys::console::error_1(&error),
        }
    });
    view! { <div class="up-host" node_ref=host></div> }
}

/// このページの CSS の URL。版の印（`?v=`）を含むので、ページの `<link>` から読む。
fn page_stylesheet() -> Option<String> {
    web_sys::window()?
        .document()?
        .query_selector("link[rel=\"stylesheet\"]")
        .ok()??
        .get_attribute("href")
}

fn project_name(shared: Shared, project: &ProjectId) -> String {
    shared
        .snapshot
        .with_untracked(|snapshot| {
            snapshot
                .as_ref()?
                .projects
                .iter()
                .find(|p| &p.id == project)
                .map(|p| p.name.clone())
        })
        .unwrap_or_else(|| project.0.clone())
}
