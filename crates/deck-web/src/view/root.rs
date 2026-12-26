//! 画面の切り替え。上のバーを出し、URL の `#` 以降を読んで本文の画面を選ぶ。

use leptos::prelude::*;
use leptos::tachys::reactive_graph::OwnedView;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::Closure;

use crate::route::{self, Page};
use crate::sync::Shared;
use crate::view::answer;
use crate::view::app::App;
use crate::view::attention::AttentionPage;
use crate::view::bot_control::{self, BotControlBand};
use crate::view::ideas::IdeasState;
use crate::view::lazy_part::{Part, Recovered};
use crate::view::minute;
use crate::view::nav::{DeckNav, TabBar};
use crate::view::overnight::{self, OvernightBand};
use crate::view::pages::{self, PageState};
use crate::view::palette::CommandPalette;
use crate::view::parts::Loading;
use crate::view::perf;
use crate::view::pick::{Pick, PickHost};
use crate::view::pins;
use crate::view::saver::SaverBand;
use crate::view::side_rail::{RailState, WithSideRail};
use crate::view::snooze;
use crate::view::top::{Notices, Refresh, TopBar};
use crate::view::unread;

/// 今の `location.hash` が指す画面を持つ信号。ブラウザの戻る・進むでも切り替わる。
fn current_page() -> RwSignal<Page> {
    let read = || {
        web_sys::window()
            .and_then(|window| window.location().hash().ok())
            .map(|hash| route::parse(&hash))
            .unwrap_or(Page::Home)
    };
    let page = RwSignal::new(read());
    let on_change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        let next = read();
        perf::page_opened(crate::perf::op_of(&next));
        page.set(next);
        if let Some(window) = web_sys::window() {
            window.scroll_to_with_x_and_y(0.0, 0.0);
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window
            .add_event_listener_with_callback("hashchange", on_change.as_ref().unchecked_ref());
    }
    // 画面を開いている間はずっと要るので、解放しない。
    on_change.forget();
    page
}

#[component]
pub fn Root(shared: Shared) -> impl IntoView {
    let page = current_page();
    let refresh = Refresh::new();
    let pick = Pick::new();
    let ideas = IdeasState::new();
    let rail = RailState::new();
    // 分けた WASM を読めなかった部品が、つながり直したら読み直すきっかけ。
    provide_context(Recovered(shared.recovered));
    // 1タップの答えの送る待ちの見張り。画面ごとの Owner の外（ここ）に付け、どの画面でも動かす。
    answer::install(shared);
    // 相対時刻のための、1分ごとに進む今。画面の外に1つだけ置き、どの画面からも読む。
    minute::install();
    // おやすみモードの状態。上のバーのボタンと本文の上の帯が読む。
    overnight::install();
    // bot の一時停止の状態。同じく、上のバーのボタンと本文の上の帯が読む。
    bot_control::install(shared);
    // 判断待ちのスヌーズの時計と片付け。同じく画面の外に付ける。
    snooze::install(shared);
    // 未読の印の既読の位置の読み直しと片付け。同じく画面の外に付ける。
    unread::install(shared);
    // 企画のピン留めの、ほかのタブの変更の見張り。同じく画面の外に付ける。
    pins::install();
    // 画面の表示時間の測り（#243）。起動の分を測り始め、画面が隠れるときに送る。
    perf::install();
    // 探す語。画面の外に持ち、開いた先から戻っても残す。
    let search_query = RwSignal::new(String::new());
    let state = PageState {
        shared,
        ideas,
        pick,
        search_query,
    };
    // 通信量の帯は、どの画面でも一番上に出す。その下を案C の形にする：左に企画と入口の欄、
    // 右に本文（右上に照準と更新）。スマホ幅では左の欄を畳み、下のタブにする。
    view! {
        <SaverBand shared=shared />
        {(!embedded_frame()).then(|| view! { <PickHost shared=shared page=page pick=pick /> })}
        <div class="shell">
        <DeckNav shared=shared page=Signal::from(page) />
        <div class="shell-main">
        <TopBar shared=shared refresh=refresh pick=pick page=Signal::from(page) />
        <main>
            <Notices shared=shared refresh=refresh />
            <BotControlBand />
            <OvernightBand />
            {move || {
                let current = page.get();
                let rail_beside = current.shows_side_rail();
                // 画面ごとに Owner を分ける。この閉包の Owner は画面を替えても作り直されず（片付けてから
                // 使い回される）、そこへ置いた context は片付けで消えない。画面が自分の Owner に
                // `provide_context` すると、捨てた画面の値（中の信号はもう片付いている）が次の画面に
                // 見えてしまう（#51：bot の画面の `PaneScroll` を次の画面が拾い、読んで異常終了した）。
                // 子の Owner に作り、描くときもその Owner の下で描く（`OwnedView`）。
                let owner = Owner::new();
                let view = owner.with(|| {
                    let body = match current {
                        Page::Home => view! { <App shared=shared /> }.into_any(),
                        Page::Attention => view! { <AttentionPage shared=shared /> }.into_any(),
                        Page::AttentionItem(item) => {
                            view! { <AttentionPage shared=shared focus=item /> }.into_any()
                        }
                        // ほかの画面は、分けた WASM から読むことがある（#520）。読むまでは「読み込み中」。
                        other => {
                            Part::new("この画面")
                                .loading(|| view! { <Loading /> })
                                .show(move || pages::page_view(other.clone(), state))
                        }
                    };
                    if rail_beside {
                        view! { <WithSideRail shared=shared state=rail>{body}</WithSideRail> }.into_any()
                    } else {
                        body
                    }
                });
                OwnedView::new_with_owner(view, owner)
            }}
        </main>
        </div>
        </div>
        <TabBar shared=shared page=Signal::from(page) />
        <CommandPalette shared=shared />
    }
}

/// 会話の右の欄に開かれた画面か（`?embed=quote`）。欄の中では、ふだんの UI pick は出さない。
pub(super) fn embedded_frame() -> bool {
    web_sys::window()
        .and_then(|w| w.location().search().ok())
        .is_some_and(|search| deck_pick::quote::is_embedded(&search))
}
