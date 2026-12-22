//! 通信量のモードの表示。省通信の間は画面の上部に帯を出し、手動で通常に戻せる。

use crate::view::small::{Show, click_fn};
use leptos::prelude::*;

use crate::base::{DataMode, ModeState, SaverReason};
use crate::sync::{self, Shared};

fn reason_text(reason: Option<SaverReason>) -> &'static str {
    match reason {
        Some(SaverReason::SaveData) => "ブラウザのデータ節約の設定が入っている",
        Some(SaverReason::SlowLine) => "回線が遅い",
        Some(SaverReason::Chosen) | None => "切り替えて使っている",
    }
}

/// 省データか（画像を押すまで取らない）。読めなくなったら省データとみなす。
pub fn saver_signal(shared: Shared) -> Signal<bool> {
    Signal::derive(move || {
        shared
            .mode
            .try_with(|mode| mode.mode == DataMode::Saver)
            .unwrap_or(true)
    })
}

/// 帯の説明の文。スマホ幅では帯を1行にするので、説明は指したとき（`title`）に回す。
fn detail_text(reason: Option<SaverReason>) -> String {
    format!(
        "{}。途中の文字・長いツール出力・画像は送らない。",
        reason_text(reason)
    )
}

/// 画面の最上部の帯。通常のときは何も出さない。スマホ幅では見出しと「通常に戻す」だけの1行にし、
/// 本文の場所を取りすぎないようにする（#370）。
#[component]
pub fn SaverBand(shared: Shared) -> impl IntoView {
    let mode: RwSignal<ModeState> = shared.mode;
    view! {
        <Show when=move || mode.get().mode.is_saver()>
            <div class="saver-band" role="status">
                <div class="saver-text" title=move || detail_text(mode.get().reason)>
                    <strong>"通信量を抑えて表示中"</strong>
                    <span class="saver-detail">{move || detail_text(mode.get().reason)}</span>
                </div>
                <button
                    type="button"
                    class="saver-button"
                    on:click=click_fn(move |_| sync::choose_mode(shared, DataMode::Normal))
                >
                    "通常に戻す"
                </button>
            </div>
        </Show>
    }
}

/// 通常のときだけ出す、省通信への切り替え。
#[component]
pub fn SaverSwitch(shared: Shared) -> impl IntoView {
    let mode = shared.mode;
    view! {
        <Show when=move || !mode.get().mode.is_saver()>
            <button
                type="button"
                class="saver-button saver-switch"
                on:click=click_fn(move |_| sync::choose_mode(shared, DataMode::Saver))
            >
                "通信量を抑える"
            </button>
        </Show>
    }
}
