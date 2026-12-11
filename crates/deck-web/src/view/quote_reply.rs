//! 発言ごとの小さな操作の列（「引用して返す」「スレッドを作る」）と、引用して返すボタン。
//!
//! 引用して返すは、発言の先頭の数行を Markdown の引用にして、その会話の入力欄へ入れる軽い応答。
//! 腰を据えて別の話に分けるときは、スレッドを作る（[`crate::view::start_thread`]）。

use leptos::prelude::*;

use crate::composer::{InsertAt, InsertShape};
use crate::quote_reply::{quote_reply, source};
use crate::view::composer::ComposerSlot;

/// 発言の本文から引用を作り、引ける行があれば引用して返すボタンを返す（空白やコードの囲みだけの
/// 発言では出さない）。引用は発言を並べるときに1度だけ作り、本文は持たない。
///
/// `speaker` は画面の発言の見出しと同じ発言者（「あなた」「Claude」など）、`at` は時刻。`mine` は
/// 利用者の発言で、引用の印では「私」と書く（エージェントが読むと「あなた」は自分のことになるので）。
pub fn quote_button(
    body: &str,
    speaker: &str,
    mine: bool,
    at: &str,
) -> Option<impl IntoView + use<>> {
    let quote = quote_reply(body, &source(if mine { "私" } else { speaker }, at))?;
    let label = format!("{speaker}（{at}）の発言を引用して返す");
    Some(view! { <QuoteReplyButton quote=quote label=label /> })
}

/// 引用（`quote`）を、その会話の入力欄（[`ComposerSlot`]）へ入れるボタン。
/// 書ける入力欄が無い会話（観測しているだけ、終わったセッションなど）では出さない。
///
/// 入れる場所は、押す直前に入力欄に焦点があればカーソルの所、無ければ末尾（焦点が外れても
/// `selectionStart` は前の位置のまま残るので、前に触った古い位置へ入れないように）。送っている
/// 途中（`blocked`）は押せない：スレッドでは送っている文が欄に残っていて、そこへ入れると送れた
/// あとに欄を空にできず（[`crate::draft_store::after_send`]）、同じ文をもう一度送りかねないため。
#[component]
fn QuoteReplyButton(
    /// 入力欄へ入れる引用（[`quote_reply`] で作ったもの）。
    quote: String,
    /// 読み上げ名（「Claude（12/11 10:32）の発言を引用して返す」）。
    label: String,
) -> impl IntoView {
    let slot = use_context::<ComposerSlot>();
    let quote = StoredValue::new(quote);
    let label = StoredValue::new(label);
    // 押し始めたときに、入力欄に焦点があったか。
    let at_cursor = StoredValue::new(false);
    move || {
        let slot = slot.filter(|slot| slot.attached())?;
        // 送るボタンと同じく、押しても入力欄から焦点を移さない（スマホでキーボードを閉じない、
        // カーソルの位置を保つ）。焦点があったかは、ここで覚えておく。
        let on_press = move |ev: leptos::ev::PointerEvent| {
            ev.prevent_default();
            at_cursor.try_set_value(slot.focused());
        };
        let on_click = move |_| {
            // キーで押したとき（押し始めが無い）は末尾。覚えた値は1度使ったら捨てる。
            let at = if at_cursor.try_update_value(std::mem::take) == Some(true) {
                InsertAt::Cursor
            } else {
                InsertAt::End
            };
            if let Some(quote) = quote.try_get_value() {
                slot.insert(&quote, at, InsertShape::Block);
            }
        };
        Some(view! {
            <button
                type="button"
                class="post-action"
                title="この発言の先頭を引用して、下の入力欄に入れる（そのまま続けて返事を書ける）"
                aria-label=move || label.try_get_value().unwrap_or_default()
                disabled=move || slot.blocked()
                on:pointerdown=on_press
                on:click=on_click
            >
                "引用して返す"
            </button>
        })
    }
}
