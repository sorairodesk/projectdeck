//! 会話の右に開く画面の欄。bot との会話から、Deck の任意の画面を横に開き、押して選んだ要素を
//! 会話の入力欄へ引用として入れる。
//!
//! 欄は同じオリジンの iframe で `/web/?embed=quote` を出す。中の画面の移動はふつうに動き、選ぶ状態に
//! しているあいだだけ、押した要素を選んで親（ここ）へ送る（`deck_pick::embed`）。親は選ばれた要素を
//! Markdown の引用にして、会話の入力欄の末尾に足す。API の型は通さず、ふつうの会話として送る。

use std::cell::Cell;

use deck_pick::quote::{self, EMBED_QUERY, FromFrame, ToFrame};
use leptos::ev;
use leptos::html::Iframe;
use leptos::prelude::*;

use crate::composer::{InsertAt, InsertShape};
use crate::view::composer::Draft;

thread_local! {
    /// 次に開く bot の画面で、欄を最初から開くか。[`OpenPaneButton`] が立て、画面が取り出して下ろす。
    static OPEN_REQUESTED: Cell<bool> = const { Cell::new(false) };
}

/// 欄を開いて始めるように頼まれていれば `true`。頼みは1回で消える。
pub fn take_open_request() -> bool {
    OPEN_REQUESTED.take()
}

/// 欄を持たない会話（看板の右の bot の欄）に置くボタン。bot の画面へ移り、欄を開いた状態にする。
#[component]
pub fn OpenPaneButton(
    /// bot の画面の `href`。
    href: String,
) -> impl IntoView {
    view! {
        <button
            type="button"
            class="primary quote-open"
            title="bot の画面を開き、右に Deck の画面を並べて、要素を選んで引用する"
            data-ui="quote-open"
            on:click=move |_| {
                let Some(window) = web_sys::window() else {
                    return;
                };
                OPEN_REQUESTED.set(true);
                if window.location().set_hash(&href).is_err() {
                    OPEN_REQUESTED.set(false);
                }
            }
        >
            "画面を開く"
        </button>
    }
}

/// 欄から入力欄へ渡す引用の置き場。会話の入力欄が受け取って消す。
#[derive(Clone, Copy)]
pub struct Quotes {
    inbox: RwSignal<Vec<String>>,
    /// 入れた引用の数（欄の見出しに出す）。
    count: RwSignal<u32>,
}

impl Quotes {
    pub fn new() -> Self {
        Self {
            inbox: RwSignal::new(Vec::new()),
            count: RwSignal::new(0),
        }
    }

    fn push(self, text: String) {
        self.inbox.update(|inbox| inbox.push(text));
        self.count.update(|n| *n += 1);
    }

    /// 届いている引用を、入力欄の末尾へ段落として足す（[`Draft::insert_quietly`]。発言の「引用して
    /// 返す」と同じ入れ方）。入力欄が、届いたときに呼ぶ。焦点は移さない（選んでいる途中の欄から
    /// 焦点を奪わないように）。
    pub fn drain_into(self, draft: Draft) {
        let Some(quotes) = self.inbox.try_get_untracked() else {
            return;
        };
        if quotes.is_empty() {
            return;
        }
        self.inbox.try_set(Vec::new());
        for quote in &quotes {
            draft.insert_quietly(quote, InsertAt::End, InsertShape::Block);
        }
    }

    /// 引用が届いたときに変わる値。入力欄の Effect が読む。
    pub fn arrived(self) -> bool {
        self.inbox.with(|inbox| !inbox.is_empty())
    }
}

/// 欄の中の画面を開く URL。いまの画面と同じ場所（`/web/`）に、欄の印と開く先のハッシュを付ける。
fn frame_src(hash: &str) -> String {
    let path = web_sys::window()
        .and_then(|w| w.location().pathname().ok())
        .unwrap_or_else(|| "/web/".to_owned());
    format!("{path}?{EMBED_QUERY}{hash}")
}

fn tell_frame(frame: &NodeRef<Iframe>, message: &ToFrame) {
    let Some(window) = frame.get_untracked().and_then(|f| f.content_window()) else {
        return;
    };
    let Ok(json) = serde_json::to_string(message) else {
        return;
    };
    let origin = web_sys::window()
        .and_then(|w| w.location().origin().ok())
        .unwrap_or_default();
    let _ = window.post_message(&wasm_bindgen::JsValue::from_str(&json), &origin);
}

/// 右の欄。
#[component]
pub fn QuotePane(
    quotes: Quotes,
    /// 欄の中の画面を最初に開く先（`#/projects/p1` など）。
    start: String,
    /// 欄の幅（会話と欄の合計に対する %）。
    width: RwSignal<u32>,
    /// 狭い幅で、会話を前に出す。
    show_chat: Callback<()>,
) -> impl IntoView {
    let frame = NodeRef::<Iframe>::new();
    let picking = RwSignal::new(false);
    let ready = RwSignal::new(false);

    // 選ぶ状態を欄の中の画面に伝える。画面が準備できてから、また読み込み直されたあとにも送る。
    Effect::new(move |_| {
        let on = picking.get();
        ready.track();
        tell_frame(&frame, &ToFrame::Picking { on });
    });

    // 欄の中の画面からの通知。欄の iframe から来たものだけを受ける。
    let handle = window_event_listener(ev::message, move |event: web_sys::MessageEvent| {
        let from_frame = frame
            .get_untracked()
            .and_then(|f| f.content_window())
            .zip(event.source())
            .is_some_and(|(window, source)| {
                wasm_bindgen::JsValue::from(window) == wasm_bindgen::JsValue::from(source)
            });
        let own_origin = web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .unwrap_or_default();
        if !from_frame || event.origin() != own_origin {
            return;
        }
        let Some(text) = event.data().as_string() else {
            return;
        };
        match serde_json::from_str::<FromFrame>(&text) {
            Ok(FromFrame::Picked { page, element }) => {
                quotes.push(quote::quote_markdown(&page, &element));
            }
            Ok(FromFrame::Picking { on }) => picking.set(on),
            Ok(FromFrame::Ready) => ready.update(|n| *n = !*n),
            Err(_) => {}
        }
    });
    on_cleanup(move || handle.remove());
    // 親の側にフォーカスがあるときも、Esc で選ぶ状態を終える。
    let esc = window_event_listener(ev::keydown, move |event: web_sys::KeyboardEvent| {
        if picking.get_untracked() && event.key() == "Escape" && !event.is_composing() {
            picking.set(false);
        }
    });
    on_cleanup(move || esc.remove());

    view! {
        <aside
            class="quote-pane"
            aria-label="画面の欄"
            data-ui="quote-pane"
            style:flex-basis=move || format!("{}%", width.get())
        >
            <div class="quote-bar">
                <button
                    type="button"
                    class="button quote-back"
                    on:click=move |_| show_chat.run(())
                >
                    "← 会話"
                </button>
                <button
                    type="button"
                    class="button quote-pick"
                    class:on=move || picking.get()
                    aria-pressed=move || picking.get().to_string()
                    title="押した要素を会話の入力欄に引用する（Esc で終える）"
                    on:click=move |_| picking.update(|on| *on = !*on)
                >
                    {move || if picking.get() { "選んでいる…（Esc で終える）" } else { "要素を選ぶ" }}
                </button>
                <span class="weak quote-count">
                    {move || {
                        let n = quotes.count.get();
                        if n == 0 { String::new() } else { format!("引用 {n} 件") }
                    }}
                </span>
                <label class="quote-width" title="欄の幅">
                    <span class="weak">"幅"</span>
                    <input
                        type="range"
                        min="25"
                        max="75"
                        step="5"
                        prop:value=move || width.get().to_string()
                        on:input=move |ev| {
                            if let Ok(value) = event_target_value(&ev).parse::<u32>() {
                                width.set(value.clamp(25, 75));
                            }
                        }
                    />
                </label>
            </div>
            <iframe
                node_ref=frame
                class="quote-frame"
                title="Deck の画面"
                src=frame_src(&start)
            ></iframe>
        </aside>
    }
}

/// 会話の見出しの行に置く、欄を開け閉めするボタン。
#[component]
pub fn QuoteToggle(open: RwSignal<bool>) -> impl IntoView {
    view! {
        <button
            type="button"
            class="button quote-toggle"
            class:primary=move || !open.get()
            class:on=move || open.get()
            aria-pressed=move || open.get().to_string()
            title="右に Deck の画面を開いて、要素を選んで引用する"
            on:click=move |_| open.update(|o| *o = !*o)
        >
            {move || if open.get() { "画面を閉じる" } else { "画面を開く" }}
        </button>
    }
}
