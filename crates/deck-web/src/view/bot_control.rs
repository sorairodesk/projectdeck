//! bot の一時停止と再開（#773）の画面：上のバーのボタンと、押すと開く欄、止まっている間に本文の上へ出す帯。
//!
//! 最初に読む WASM に置くのは、ボタンと、欄と帯の置き場所だけにする。状態を聞く所、欄と帯の中身は、分けた WASM
//! （[`parts`]）に置いて起動のあとに読む（docs/wasm-size.md）。ここから `Control` の中身を呼ぶと、最初の分に戻る。

mod parts;

use leptos::prelude::*;

use crate::bot_control::Control;
use crate::sync::Shared;
use crate::view::lazy_part::Part as LazyPart;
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
                    .loading(|| view! {
                        <div class="bot-control-panel" aria-busy="true">
                            <p class="weak" role="status">"読み込み中…"</p>
                        </div>
                    })
                    .frame(|notice| view! { <div class="bot-control-panel">{notice}</div> }.into_any())
                    .show(move || parts::load(state, Part::Panel))}
            </Show>
        </div>
    }
    .into_any()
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
