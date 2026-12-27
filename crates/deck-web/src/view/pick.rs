//! 右上の「要素を選ぶ」ボタン（照準の記号）と、前の UI pick の部品（`deck-pick`）を取り付ける場所。
//!
//! 照準のボタンは、会話の右に画面の欄を開いて要素を選び、bot との会話の入力欄に引用する UI pick
//! （[`crate::view::ui_pick`]、#391 の形）の入口にする（#639）。押すと、いま見ている画面を欄に開いた
//! 状態で企画の bot の画面へ移り、そのまま選び始める。入口はここ1つにし、bot の欄の「画面を開く」は外した。
//!
//! 前の UI pick（その場で選んで指示の欄から送る形）は、`deck-pick` が shadow DOM の中に描く。
//! ボタンからは入らず、Alt+Shift+P だけで出入りする。WASM を分けるビルドでは別の WASM に置き、
//! 最初の画面を出したあとに読んで取り付ける（#520）。

use deck_api::ProjectId;
use deck_pick::{Options, Picker};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsValue;

use crate::route::{self, Page};
use crate::sync::Shared;
use crate::view::lazy_part::{self, PartMissing, split_fn};
use crate::view::small::{Show, click_fn, effect};

/// ボタンと取り付け先、bot の画面で共有する状態。
#[derive(Clone, Copy)]
pub struct Pick {
    picker: StoredValue<Option<Picker>, LocalStorage>,
    /// いま見ている画面の企画。企画の画面にいるときだけ照準のボタンを出す。
    project: RwSignal<Option<ProjectId>>,
    /// 照準のボタンからの頼み：欄に最初に開く画面（`#/projects/p1` など）。bot の画面が受け取って消す。
    request: RwSignal<Option<String>>,
    /// 欄で要素を選んでいるか。照準のボタンの押した状態にも使う。
    pub picking: RwSignal<bool>,
}

impl Pick {
    pub fn new() -> Self {
        Self {
            picker: StoredValue::new_local(None),
            project: RwSignal::new(None),
            request: RwSignal::new(None),
            picking: RwSignal::new(false),
        }
    }

    /// 照準のボタンからの頼みを受け取る（1回で消える）。bot の画面が見張る。
    pub fn take_request(self) -> Option<String> {
        let request = self.request.get();
        if request.is_some() {
            self.request.set(None);
        }
        request
    }

    /// mod の設定を変えたあとに呼ぶ。画面を移らなくても、上の帯のボタンが出たり消えたりする。
    pub fn reload(self) {
        // まだ取り付けていなければ、取り付けるときに読む。
        if self.picker.with_value(Option::is_none) {
            return;
        }
        spawn_local(async move {
            let _ = picker(PickerCall::Reload(self)).await;
        });
    }
}

/// 分けた WASM の選ぶ部品に頼むもの。
enum PickerCall {
    Mount(Pick, Options),
    Reload(Pick),
}

split_fn! {
    /// 選ぶ部品を呼ぶ所は、どれも分けた WASM の中に置く（ここから呼ぶと、部品が最初の WASM に戻る）。取り付けた
    /// あとの頼みごとが読み込みで失敗しないよう、入口も1つにする。
    fn picker(call: PickerCall) -> Result<(), JsValue> {
        match call {
            PickerCall::Mount(pick, options) => {
                let picker = deck_pick::mount(options)?;
                pick.picker.set_value(Some(picker));
            }
            PickerCall::Reload(pick) => pick.picker.with_value(|picker| {
                if let Some(picker) = picker {
                    picker.reload();
                }
            }),
        }
        Ok(())
    }
}

/// 上の帯の照準のボタン。企画の画面にいるときだけ出す。
///
/// 押すと、いま見ている画面を欄に開いて、その企画の bot の画面へ移り、選び始める。bot の画面で
/// 選んでいる最中に押すと、選ぶのを終える。
#[component]
pub fn PickButton(pick: Pick) -> impl IntoView {
    let on = move |_| {
        if pick.picking.get_untracked() {
            pick.picking.set(false);
            return;
        }
        let Some(project) = pick.project.get_untracked() else {
            return;
        };
        let Some(window) = web_sys::window() else {
            return;
        };
        let here = window.location().hash().unwrap_or_default();
        let dot = route::dot_href(&project);
        pick.request
            .set(Some(crate::ui_pick::pane_start(&here, &dot, &project)));
        if here != dot && window.location().set_hash(&dot).is_err() {
            pick.request.set(None);
        }
    };
    view! {
        <Show when=move || pick.project.with(Option::is_some)>
            <button
                type="button"
                class="up-pick-btn"
                class:on=move || pick.picking.get()
                aria-pressed=move || pick.picking.get().to_string()
                title="画面の要素を選んで、bot との会話に引用する"
                data-pick-ignore=""
                data-ui="quote-start"
                on:click=click_fn(on)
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
    // 照準のボタンを出すかを、いま見ている画面の企画で決める。
    effect(move |_| {
        let project = page.with(|page| page.project().cloned());
        pick.project.set(project);
    });
    let host = NodeRef::<leptos::html::Div>::new();
    // 取り付けは1度だけ（読むあいだに、もう一度呼ばれても付けない）。読めなかったときだけ戻す。
    let mounting = StoredValue::new(false);
    // 使おうとしたか。取り付けられるまで覚えておき、読めなければわけを出す。
    let wanted = StoredValue::new(false);
    let missing = RwSignal::new(false);
    let mount = Callback::new(move |asked: bool| {
        if asked {
            wanted.set_value(true);
            missing.set(false);
        }
        let Some(element) = host.get_untracked().filter(|_| !mounting.get_value()) else {
            return;
        };
        mounting.set_value(true);
        let options = Options {
            host: element.into(),
            stylesheet: page_stylesheet(),
            base_url: String::new(),
            names: Box::new(move |project| project_name(shared, project)),
            viewing: Box::new(move || page.with_untracked(|page| page.project().cloned())),
            // 企画の dot の画面。会話もここに入る。
            dot_href: Box::new(route::dot_href),
            session_href: Box::new(route::session_href),
            // 前の UI pick はボタンを持たない（Alt+Shift+P だけ）ので、状態は使わない。
            on_status: Box::new(|_| ()),
        };
        spawn_local(async move {
            match picker(PickerCall::Mount(pick, options)).await {
                Ok(mounted) => {
                    missing.set(false);
                    if let Err(error) = mounted {
                        web_sys::console::error_1(&error);
                    }
                }
                Err(PartMissing) => {
                    mounting.set_value(false);
                    missing.set(wanted.get_value());
                }
            }
        });
    });
    // 最初に描いたときと、つながり直したときに試す。使わない人には、読めなかったことを出さない。
    effect(move |_| {
        shared.recovered.track();
        if host.get().is_some() {
            mount.run(false);
        }
    });
    // 部品がまだないときのショートカットは、ここで受ける（あるときは部品が受ける）。
    let keys = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.alt_key()
            && ev.shift_key()
            && ev.code() == "KeyP"
            && pick.picker.with_value(Option::is_none)
        {
            ev.prevent_default();
            mount.run(true);
        }
    });
    on_cleanup(move || keys.remove());
    view! {
        <div class="up-host" node_ref=host></div>
        <div class="up-missing">
            <Show when=move || missing.get()>
                {lazy_part::missing(
                    "要素を選ぶ部品",
                    Callback::new(move |()| mount.run(true)),
                    Callback::new(move |()| {
                        wanted.set_value(false);
                        missing.set(false);
                    }),
                )}
            </Show>
        </div>
    }
}

/// このページの CSS の URL。版の印（`?v=`）を含むので、ページの `<link>` から読む。色や大きさの変数だけの
/// `tokens.css` が先に並んでいるので、名前で選ぶ（変数は shadow DOM の中へ引き継がれる）。
fn page_stylesheet() -> Option<String> {
    web_sys::window()?
        .document()?
        .query_selector(r#"link[rel="stylesheet"][href*="/style.css"]"#)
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
