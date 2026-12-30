//! bot の一時停止と再開（#773）の画面：上のバーのボタンと、押すと開く欄、止まっている間に本文の上へ出す帯。
//!
//! 最初に読む WASM に置くのは、ボタンと、欄と帯の置き場所だけにする。状態を聞く所、欄と帯の中身は、分けた WASM
//! （[`parts`]）に置いて起動のあとに読む（docs/wasm-size.md）。ここから `Control` の中身を呼ぶと、最初の分に戻る。

mod parts;

use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::bot_control::Control;
use crate::sync::Shared;
use crate::view::lazy_part::Part as LazyPart;
use crate::view::palette::focus_when_shown;
use crate::view::small::{Show, click_fn, effect, spawn_local};

/// 画面で1つだけ持つ状態。`Root` で作る。
#[derive(Clone, Copy)]
pub(super) struct BotControl {
    control: RwSignal<Control>,
    shared: Shared,
    /// 欄を開いているか。
    open: RwSignal<bool>,
    /// 帯のボタンから開いたか（閉じたら帯へ焦点を戻す）。
    from_band: RwSignal<bool>,
    /// 帯を出すか。
    band: RwSignal<bool>,
    /// 上のボタンの名前。今の状態を添える。
    title: RwSignal<String>,
    /// 次に聞く予定の番号。すぐ聞いたら進め、前の予定を捨てる。
    turn: RwSignal<u32>,
    /// 確かめの文を出すボタンか、送るボタンを最後に押した時刻（ミリ秒）。
    pressed_at: RwSignal<f64>,
    /// 状態を聞き始めたか。
    watching: RwSignal<bool>,
    /// `Root` の Owner。状態を聞く所を、画面を移っても続ける。
    root: StoredValue<Owner>,
}

impl BotControl {
    /// 欄を閉じて、開いたボタンへ焦点を戻す。
    fn close(self) {
        self.open.set(false);
        let band = self.from_band.get_untracked();
        if !(band && focus("[data-ui=\"bot-control-band-open\"]")) {
            focus("[data-ui=\"bot-control-button\"]");
        }
    }
}

/// `selector` の要素へ焦点を移す。なければ偽。
fn focus(selector: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(selector).ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        .is_some_and(|e| e.focus().is_ok())
}

/// 分けた WASM に頼むもの。
enum Part {
    /// 状態を聞き始めるだけ。
    Watch,
    Panel,
    Band,
}

/// 状態を作り、聞き始める。画面ごとの Owner の外（`Root`）で一度だけ呼ぶ。
pub fn install(shared: Shared) {
    let Some(root) = Owner::current() else { return };
    let state = BotControl {
        control: RwSignal::new(Control::default()),
        shared,
        open: RwSignal::new(false),
        from_band: RwSignal::new(false),
        band: RwSignal::new(false),
        title: RwSignal::new("bot の一時停止".to_owned()),
        turn: RwSignal::new(0),
        pressed_at: RwSignal::new(0.0),
        watching: RwSignal::new(false),
        root: StoredValue::new(root),
    };
    provide_context(state);
    // 読めなかったら、つながり直したときにまた読む。
    effect(move |_| {
        shared.recovered.track();
        if !state.watching.get_untracked() {
            spawn_local(async move {
                let _ = parts::load(state, Part::Watch).await;
            });
        }
    });
}

/// 上のバーの一時停止のボタンと、押すと開く欄。
#[component]
pub fn BotControlButton() -> impl IntoView {
    let Some(state) = use_context::<BotControl>() else {
        return ().into_any();
    };
    let open = state.open;
    view! {
        <div class="bot-control-host">
            <button
                type="button"
                class="icon-button bot-control-button"
                class:on=move || state.band.get()
                title=move || state.title.get()
                aria-label=move || state.title.get()
                aria-expanded=move || open.get().to_string()
                aria-controls="bot-control-panel"
                on:click=click_fn(move |_| {
                    state.from_band.set(false);
                    open.update(|open| *open = !*open);
                })
                data-ui="bot-control-button"
            >
                {pause_icon()}
            </button>
            <Show when=move || open.get()>
                {LazyPart::new("bot の一時停止の欄")
                    .loading(move || view! {
                        <Waiting state=state busy=true>
                            <p class="weak" role="status">"読み込み中…"</p>
                            <div class="actions">
                                <button type="button" on:click=click_fn(move |_| state.close())>
                                    "閉じる"
                                </button>
                            </div>
                        </Waiting>
                    })
                    // 欄は、狭い画面では開いたボタンを覆う。中身を読めなくても、閉じられるようにする。
                    .close(Callback::new(move |()| state.close()))
                    .frame(move |notice| {
                        view! { <Waiting state=state busy=false>{notice}</Waiting> }.into_any()
                    })
                    .show(move || parts::load(state, Part::Panel))}
            </Show>
        </div>
    }
    .into_any()
}

/// 欄の中身を読めるまでと、読めなかったときの枠。読めた欄（`parts`）と同じく `role="dialog"` にして、後ろの画面の
/// キー（判断待ちの答えなど）を止め、焦点が欄の外へ戻ったあとも Esc で閉じる（#2372）。
#[component]
fn Waiting(state: BotControl, busy: bool, children: Children) -> impl IntoView {
    let frame = NodeRef::<html::Div>::new();
    effect(move |_| {
        if let Some(frame) = frame.get() {
            focus_when_shown(frame.into());
        }
    });
    let esc = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        if ev.key() == "Escape" && !ev.is_composing() && is_ours(&ev) {
            ev.prevent_default();
            state.close();
        }
    });
    on_cleanup(move || esc.remove());
    view! {
        <div
            class="bot-control-panel"
            role="dialog"
            aria-label="bot の一時停止"
            aria-busy=busy.then_some("true")
            tabindex="-1"
            node_ref=frame
        >
            {children()}
        </div>
    }
}

/// 欄や帯の中で押したキーか、焦点がどこにもないときに押したキーか。
fn is_ours(event: &web_sys::KeyboardEvent) -> bool {
    let element: Option<web_sys::Element> = event.target().and_then(|t| t.dyn_into().ok());
    element.is_none_or(|e| {
        matches!(&*e.tag_name().to_ascii_lowercase(), "body" | "html")
            || matches!(
                e.closest(".bot-control-host, .bot-control-band"),
                Ok(Some(_))
            )
    })
}

/// 止まっている間と、確かめられない間に、どの画面でも本文の上に出す帯。
#[component]
pub fn BotControlBand() -> impl IntoView {
    let Some(state) = use_context::<BotControl>() else {
        return ().into_any();
    };
    view! {
        <Show when=move || state.band.get()>
            {LazyPart::new("bot の一時停止の様子")
                .loading(|| ())
                .show(move || parts::load(state, Part::Band))}
        </Show>
    }
    .into_any()
}

/// 丸の中の2本の線（一時停止）。Feather の pause-circle と同じ線画。
fn pause_icon() -> impl IntoView {
    view! {
        <svg class="glyph" viewBox="0 0 24 24" aria-hidden="true">
            <circle cx="12" cy="12" r="10" />
            <path d="M10 15V9M14 15V9" />
        </svg>
    }
}
