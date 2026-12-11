//! 会話の入力欄。セッション・dot・スレッドの3つの会話が、同じこの部品を使う。
//!
//! 入力欄の右下に丸い送るボタンを置き、その下に写真を添えるボタンと、会話ごとの道具（プレビュー、
//! 中断など）を並べる。送るキーは Ctrl+Enter（Mac は Cmd+Enter）で、Enter だけでは改行になる。
//! 欄は書いた量に合わせて伸ばし、上限（CSS の `max-height`）を超えたら欄の中をスクロールさせる。
//! 伸ばすのは、使えるブラウザでは CSS（`field-sizing: content`）に任せ、ほかでは部品が測って決める。
//!
//! 書きかけの文と添える写真は [`Draft`] が持つ。送った文をどう扱うか（順番待ちに入れる、すぐ送る）は
//! 会話ごとに違うので、送る操作は `on_send` で持ち主に任せる。

use std::cell::RefCell;
use std::collections::HashMap;

use leptos::html::Textarea;
use leptos::prelude::*;

use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use web_sys::{HtmlTextAreaElement, ResizeObserver};

use crate::browser;
use crate::composer::{
    Keystroke, Measured, SEND_SHORTCUTS, can_send, fit_height, is_send_key, parse_px, put_back,
    sized_by_css,
};
use crate::draft_store::{self, AfterSend};
use crate::view::attach::{AttachBar, Staged, on_dragover, on_drop, on_paste};
use crate::view::icons::send_icon;
use crate::view::markdown::markdown_view;
use crate::view::session::PaneScroll;

thread_local! {
    /// いま開いている欄（下書きの保存先の名前 → 欄）。送っている間に画面を移って戻ってきたとき、
    /// 送れたら新しい欄の文を確かめるのに使う（[`Sending::done`]）。
    static LIVE_DRAFTS: RefCell<HashMap<String, Draft>> = RefCell::new(HashMap::new());
}

/// いま開いている、その会話の欄。
fn live_draft(saved: &str) -> Option<Draft> {
    LIVE_DRAFTS.with_borrow(|live| live.get(saved).copied())
}

/// 1つの会話の、書きかけの文と添える写真。
///
/// 会話ごとの鍵（[`crate::composer::DraftKey`]）があれば、書きかけの文を会話ごとにブラウザへ残す
/// （下書きの自動保存）：作るとき（[`Draft::new`]）に残した文を読んで欄へ戻し、文が変わったら
/// 少し待ってから残し、送る文を順番待ちに入れて欄を空にしたとき（[`Draft::clear`]）や送れたとき
/// （[`Sending::done`]）に消す。残すのは文だけで、添える写真は残さない。省データモードでも残す。
#[derive(Clone, Copy)]
pub struct Draft {
    text: RwSignal<String>,
    staged: Staged,
    key: StoredValue<Option<String>>,
    /// 戻した下書きが長すぎて、頭の部分だけだった。欄の下に知らせる。
    cut: RwSignal<bool>,
}

impl Draft {
    /// 欄。`key` は会話ごとに下書きを分ける鍵で、残した下書きがあれば、それを入れておく。
    pub fn new(key: Option<String>) -> Self {
        let saved = key.as_deref().map(draft_store::storage_key);
        let restored = saved.as_deref().and_then(browser::stored_draft);
        let cut = RwSignal::new(restored.as_ref().is_some_and(|r| r.cut));
        let restored = restored.map(|r| r.text).unwrap_or_default();
        let text = RwSignal::new(restored.clone());
        let draft = Self {
            text,
            staged: Staged::new(),
            key: StoredValue::new(key),
            cut,
        };
        if let Some(saved) = saved {
            // 文が変わったら残す（打つたびには書かず、止まってから書く）。最初の1回は、いま戻した文と
            // 同じなら書かない（作ってから最初に動くまでに、引用などで文が変わっていれば書く）。
            let name = saved.clone();
            Effect::new(move |first: Option<()>| {
                let now = text.get();
                if first.is_some() || now != restored {
                    browser::save_draft(name.clone(), now);
                }
            });
            LIVE_DRAFTS.with_borrow_mut(|live| live.insert(saved.clone(), draft));
            on_cleanup(move || {
                // 画面を移って欄が片付くときは、待たずに書く。
                browser::flush_drafts();
                // 同じ会話の新しい欄が先にできていたら、そちらは外さない。
                LIVE_DRAFTS.with_borrow_mut(|live| {
                    if live.get(&saved).is_some_and(|other| other.text == text) {
                        live.remove(&saved);
                    }
                });
            });
        }
        draft
    }

    /// いま書いてある文（追わない）。
    pub fn text(self) -> String {
        self.text.get_untracked()
    }

    /// 文の信号。外から文を足すとき（選んだ要素の引用など）に使う。
    pub fn signal(self) -> RwSignal<String> {
        self.text
    }

    /// 添える写真。
    pub fn staged(self) -> Staged {
        self.staged
    }

    /// 送る文を受け取った（順番待ちに入れた）ので、欄と残した下書きを空にする。
    pub fn clear(self) {
        self.text.try_set(String::new());
        self.cut.try_set(false);
        if let Some(saved) = self.saved() {
            browser::forget_draft(&saved);
        }
    }

    /// いまの文を送り始める。送れたら [`Sending::done`] を呼ぶ。送れなかったときは何もしない
    /// （欄の文も残した下書きもそのまま）。
    pub fn sending(self) -> Sending {
        Sending {
            draft: self,
            body: self.text(),
            saved: self.saved(),
        }
    }

    /// 送れなかった文を欄へ戻す。書きかけの文があれば、その前に置く。戻した文は下書きとして残る。
    pub fn put_back(self, back: &str) {
        self.text.try_update(|t| *t = put_back(t, back));
    }

    /// 画面を移って欄が片付くときに、まだ送っていない文（順番待ちに残った文）を、書きかけの文の前に
    /// 置いて下書きとして残す。戻ってきたら欄に戻る。欄が片付く処理（`on_cleanup`）から呼ぶ。
    pub fn keep_unsent(self, unsent: &str) {
        let Some(saved) = self.saved() else {
            return;
        };
        let now = self.text.try_get_untracked().unwrap_or_default();
        browser::save_draft(saved, put_back(&now, unsent));
        browser::flush_drafts();
    }

    /// 文か上げ済みの写真があり、写真を上げている途中でなく、止められていないか（追う）。
    fn ready(self, blocked: bool) -> bool {
        let has_images = self.staged.has_ready();
        let uploading = self.staged.uploading();
        self.text
            .with(|t| can_send(t, has_images, uploading, blocked))
    }

    fn key(self) -> Option<String> {
        self.key.get_value()
    }

    /// 下書きの保存先の名前。欄が片付いていたら `None`。
    fn saved(self) -> Option<String> {
        self.key
            .try_get_value()
            .flatten()
            .map(|key| draft_store::storage_key(&key))
    }
}

/// 送っている途中の文（[`Draft::sending`]）。
pub struct Sending {
    draft: Draft,
    body: String,
    saved: Option<String>,
}

impl Sending {
    /// 送る文。
    pub fn body(&self) -> &str {
        &self.body
    }

    /// 送れた。その会話の欄（送った欄、または送っている間に画面を移って戻ってきたあとの新しい欄）が
    /// 送った文のままなら、欄と残した下書きを空にする。送っている間に改行して書き足した文は、
    /// 書き足した部分だけを残し、書き換えた文はそのままにする（[`draft_store::after_send`]）。
    /// 欄が無ければ、残した下書きが送った文のままなら消す（戻ってきたとき、送った文と下書きが
    /// 二重に見えないように）。
    pub fn done(self) {
        let field = if self.draft.text.try_get_untracked().is_some() {
            Some(self.draft)
        } else {
            self.saved.as_deref().and_then(live_draft)
        };
        let live = field.and_then(|field| field.text.try_get_untracked());
        let stored = match (&live, &self.saved) {
            (None, Some(saved)) => browser::stored_draft(saved).map(|r| r.text),
            _ => None,
        };
        match draft_store::after_send(live.as_deref(), stored.as_deref(), &self.body) {
            AfterSend::Clear => {
                if let Some(field) = field {
                    field.clear();
                }
            }
            AfterSend::Keep(added) => {
                if let Some(field) = field {
                    field.text.try_set(added);
                }
            }
            AfterSend::Forget => {
                if let Some(saved) = &self.saved {
                    browser::forget_draft(saved);
                }
            }
            AfterSend::Leave => {}
        }
    }
}

/// 入力欄と丸い送るボタン、写真を添えるボタン。`children` は写真のボタンの横に並べる道具。
#[component]
pub fn Composer(
    draft: Draft,
    /// 送る。押せるとき（文か写真があり、止められていないとき）だけ呼ぶ。
    on_send: Callback<()>,
    /// 入力欄の読み上げ名。
    label: &'static str,
    placeholder: &'static str,
    /// 何も書いていないときの行数。書くとここから伸びる。
    #[prop(default = 2)]
    rows: u32,
    /// 書くことも送ることもできない（終わったセッションなど）。
    #[prop(into, default = Signal::stored(false))]
    disabled: Signal<bool>,
    /// 書けるが、まだ送れない（送っている途中、送り先が分からないなど）。
    #[prop(into, default = Signal::stored(false))]
    blocked: Signal<bool>,
    /// 送るボタンの読み上げ名と見出し。
    #[prop(into, default = Signal::stored("送る"))]
    send_label: Signal<&'static str>,
    /// あれば、true のあいだ入力欄の代わりに Markdown の見た目を出す。
    #[prop(optional)]
    preview: Option<RwSignal<bool>>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    let staged = draft.staged;
    let input = NodeRef::<Textarea>::new();
    // 会話を欄の中でスクロールしているとき（dot の欄）の、その欄。
    let pane = use_context::<PaneScroll>();

    // 送れるか（追う）。送るボタンとキーの両方がここだけで決める。
    let sendable = move || draft.ready(disabled.get() || blocked.get());
    let send = move || {
        if untrack(sendable) {
            on_send.run(());
        }
    };

    // 書いた量に合わせて欄を伸ばす。上限は CSS の max-height で決め、超えたら中をスクロールさせる。
    // 描画の前（request_animation_frame）や大きさが変わったときにも呼ぶので、画面を移って欄が
    // 片付いたあとでも読み書きで落ちないよう、信号はすべて try_ で触る。
    let measured = StoredValue::new(None::<Measured>);
    let fit = move || {
        let Some(area) = input.try_get_untracked().flatten() else {
            return;
        };
        fit_area(&area, pane, measured);
    };
    // 送って空にしたとき、引用や戻した文が入ったとき、プレビューから戻ったときにも測り直す。
    // 文が欄に入るのを待ってから測る（打ったときは入力の場で測ってあるので、ここでは測り直さない）。
    Effect::new(move |_| {
        draft.text.track();
        input.track();
        request_animation_frame(fit);
    });

    // 欄の大きさが変わったとき。幅が変わって折り返しが変わったとき（画面や欄の幅を変えた、畳んだ欄を
    // 開いた）に測り直し、欄が伸び縮みしたときは、会話の一番下を見ていればそのまま一番下に置く。
    let last_height = StoredValue::new(None::<i32>);
    let on_resize = Closure::<dyn FnMut()>::new(move || {
        let Some(area) = input.try_get_untracked().flatten() else {
            return;
        };
        let height = area.offset_height();
        let previous = last_height.try_get_value().flatten();
        last_height.try_set_value(Some(height));
        if let Some(pane) = pane
            && previous.is_some_and(|previous| previous != height)
        {
            pane.keep_bottom();
        }
        // 大きさを知らせる場の中で欄の高さを変えると、ブラウザが知らせを次へ回して警告を出すので、
        // 測り直しは次の描画の前にする。
        request_animation_frame(fit);
    });
    let observer = ResizeObserver::new(on_resize.as_ref().unchecked_ref()).ok();
    // 欄が片付くときに見張りをやめてから、呼び出し先を捨てる。
    let watch = StoredValue::new_local(observer.map(|observer| (observer, on_resize)));
    Effect::new(move |_| {
        let Some(area) = input.get() else {
            return;
        };
        // 作り直した欄はまだ伸ばしていないので、文と幅が前と同じでも測り直す。
        measured.set_value(None);
        watch.with_value(|watch| {
            if let Some((observer, _)) = watch {
                // プレビューから戻ると欄が作り直されるので、前の欄の見張りはやめる。
                observer.disconnect();
                observer.observe(&area);
            }
        });
    });
    on_cleanup(move || {
        watch.try_update_value(|watch| {
            if let Some((observer, _)) = watch.take() {
                observer.disconnect();
            }
        });
    });

    // 送るボタンを押しても、入力欄から焦点を移さない（スマホでキーボードを閉じない）。
    // 焦点が移ってしまうブラウザでは、送ったあとで入力欄へ戻す。
    let refocus = StoredValue::new(false);
    let on_press = move |ev: leptos::ev::PointerEvent| {
        ev.prevent_default();
        let focused = input.try_get_untracked().flatten().is_some_and(|area| {
            let active = document().active_element();
            area.is_same_node(active.as_ref().map(AsRef::as_ref))
        });
        refocus.try_set_value(focused);
    };
    let on_click = move |_| {
        send();
        if refocus.try_update_value(std::mem::take) == Some(true)
            && let Some(area) = input.try_get_untracked().flatten()
        {
            let _ = area.focus();
        }
    };

    let previewing = move || preview.is_some_and(|p| p.get());
    let field = move || {
        view! {
            <textarea
                node_ref=input
                class="draft-text composer-input"
                rows=rows.to_string()
                // CSS で伸ばすときの、何も書いていないときの行数。
                style=format!("--composer-rows: {rows}")
                aria-label=label
                placeholder=placeholder
                // 書けないとき（終わったセッション）でも、戻した下書きは選んで写せるよう、文があれば
                // 読むだけにする。
                disabled=move || disabled.get() && draft.text.with(|t| t.is_empty())
                readonly=move || disabled.get()
                prop:value=move || draft.text.get()
                on:input=move |ev| {
                    draft.text.set(event_target_value(&ev));
                    fit();
                }
                on:paste=move |ev| {
                    if !disabled.get_untracked() {
                        on_paste(staged, ev);
                    }
                }
                on:dragover=on_dragover
                on:drop=move |ev| {
                    if disabled.get_untracked() {
                        // 読むだけの欄に置いた写真を、ブラウザが開いてしまわないように。
                        ev.prevent_default();
                    } else {
                        on_drop(staged, ev);
                    }
                }
                on:keydown=move |ev| {
                    let key = ev.key();
                    let stroke = Keystroke {
                        key: &key,
                        ctrl: ev.ctrl_key(),
                        meta: ev.meta_key(),
                        composing: ev.is_composing(),
                        key_code: ev.key_code(),
                    };
                    if is_send_key(&stroke) {
                        ev.prevent_default();
                        send();
                    }
                }
            ></textarea>
        }
    };

    view! {
        <div class="composer-field" data-draft-key=draft.key()>
            <Show when=move || draft.cut.get()>
                <p class="notice notice-amber" role="status">
                    "長すぎたので、下書きは先頭の部分だけを残しています。"
                </p>
            </Show>
            <div class="composer-row">
                <Show
                    when=move || !previewing()
                    fallback=move || view! {
                        <div class="card composer-preview">{markdown_view(&draft.text.get())}</div>
                    }
                >
                    {field()}
                </Show>
                <button
                    type="button"
                    class="send-button"
                    title=move || format!("{}（Ctrl+Enter）", send_label.get())
                    aria-label=move || send_label.get()
                    aria-keyshortcuts=SEND_SHORTCUTS
                    disabled=move || !sendable()
                    on:pointerdown=on_press
                    on:click=on_click
                >
                    {send_icon()}
                </button>
            </div>
            <div class="composer-tools">
                <AttachBar staged=staged disabled=disabled />
                {children.map(|children| children())}
            </div>
        </div>
    }
}

/// 欄を内容に合わせた高さにする。CSS で伸ばせるブラウザでは何もしない。
///
/// 中身の高さは、欄を一度縮めて（`height: auto`、`rows` の行数の高さ）測る。縮めた間はページや
/// 会話の欄が短くなり、ブラウザがそのスクロールの位置を詰めてしまう（一番下を追いかけていたのに、
/// 上へ戻ったと見なされる）ので、測る前の位置を覚えておき、高さを書いたあとで戻す。
fn fit_area(
    area: &HtmlTextAreaElement,
    pane: Option<PaneScroll>,
    measured: StoredValue<Option<Measured>>,
) {
    let style = web_sys::HtmlElement::style(area);
    let computed = window().get_computed_style(area).ok().flatten();
    let property = |name: &str| {
        computed
            .as_ref()
            .and_then(|computed| computed.get_property_value(name).ok())
            .unwrap_or_default()
    };
    if sized_by_css(&property("field-sizing")) {
        return;
    }
    // 畳んだ欄の中（狭い画面の bot の欄など）では測れない。開いて幅が付いたら測り直す。
    let width = area.offset_width();
    if width == 0 {
        let _ = style.remove_property("height");
        measured.try_set_value(None);
        return;
    }
    let now = Measured {
        text: area.value(),
        width,
        max: parse_px(&property("max-height")),
    };
    // 同じ文・幅・上限で測ってあれば測り直さない（打つたびに、入力の場と描画の前で2度測らない）。
    // 欄が片付いていたら（`None`）何もしない。
    if measured.try_with_value(|last| now.changed_from(last.as_ref())) != Some(true) {
        return;
    }

    let page = document().scrolling_element();
    let page_top = page.as_ref().map(web_sys::Element::scroll_top);
    let pane_node = pane.and_then(|pane| pane.node.try_get_untracked().flatten());
    let pane_top = pane_node.as_ref().map(|node| node.scroll_top());
    let own_top = area.scroll_top();

    // 欄の中のスクロールバーで幅が狭まり、折り返しが増えて測り違えないよう、隠してから測る。
    let _ = style.set_property("overflow-y", "hidden");
    let _ = style.set_property("height", "auto");
    let content = f64::from(area.scroll_height());
    let frame = f64::from(area.offset_height() - area.client_height());
    let fit = fit_height(content, frame, now.max);
    let _ = style.set_property("height", &format!("{}px", fit.height));
    let _ = style.set_property("overflow-y", fit.overflow());

    area.set_scroll_top(own_top);
    if let (Some(page), Some(top)) = (page, page_top) {
        page.set_scroll_top(top);
    }
    if let (Some(node), Some(top)) = (pane_node, pane_top) {
        node.set_scroll_top(top);
    }
    measured.try_set_value(Some(now));
}
