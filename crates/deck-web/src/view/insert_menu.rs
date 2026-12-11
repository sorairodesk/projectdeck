//! 入力欄の「挿入」メニュー。iPhone のキーボードでは打ちにくい Markdown の記号（コードの囲み、
//! 引用）を、押すだけで入れる。
//!
//! 入力欄（[`crate::view::composer::Composer`]）の下の道具の列に置く。キーボードには付いて行かず、
//! 画面を狭めないよう、既定では「挿入」の1つだけを出して畳んでおき、開くと1行に並べる。開いたか
//! どうかは、アプリを開いている間だけ覚える（会話を移っても同じ）。入れる操作の置き場所はここ1つに
//! する：定型文（#72）を足すときも、このメニューの列（`.insert-items`）に並べる。
//!
//! 入れる位置と形は [`crate::insert_menu::mark`] が決め、欄へは [`Draft::mark`] で入れる。欄の文を
//! 丸ごと入れ替えるので、ブラウザの「元に戻す」（iOS の取り消しも）の履歴には残らない（引用して
//! 返すと同じ制限。入れた記号を「元に戻す」では消せず、それより前に打った分の履歴も消えることがある）。

use std::cell::Cell;

use leptos::prelude::*;

use crate::insert_menu::Markup;
use crate::view::composer::Draft;

thread_local! {
    /// 「挿入」メニューを開いているか。アプリを開いている間だけ覚える（既定は畳む）。
    static OPEN: Cell<bool> = const { Cell::new(false) };
    /// 次に作るメニューの番号（記号の列の `id` を分ける。1つの画面に欄が2つあることもある）。
    static NEXT: Cell<u32> = const { Cell::new(0) };
}

/// 押し始め（`pointerdown`）に、入力欄に焦点があったかを覚えておき、そのあとの `click` で1度だけ
/// 使う。押すのをやめた（`pointercancel`、押したまま外へ出た）ときは忘れる。キーで押した `click`
/// （`detail` が 0）には使わない（焦点はボタンにある）。
#[derive(Clone, Copy)]
struct Press(StoredValue<bool>);

impl Press {
    fn new() -> Self {
        Self(StoredValue::new(false))
    }

    /// 押し始め。送るボタンと同じく、押しても入力欄から焦点を移さない（スマホでキーボードを閉じない、
    /// 選んだ範囲とカーソルの位置を保つ）。
    fn down(self, draft: Draft, ev: &leptos::ev::PointerEvent) {
        ev.prevent_default();
        self.0.try_set_value(draft.focused());
    }

    /// 押すのをやめた。指で押したときは、離したあと `click` の前に `pointerleave` が来るので、
    /// 押したまま（`buttons` が 0 でない）外へ出たときだけ忘れる。
    fn cancel(self, ev: &leptos::ev::PointerEvent, leave: bool) {
        if !leave || ev.buttons() != 0 {
            self.0.try_set_value(false);
        }
    }

    /// `click` で、押し始めに入力欄へ焦点があったか。覚えた値は1度使ったら捨てる。
    fn take(self, ev: &leptos::ev::MouseEvent) -> bool {
        let remembered = self.0.try_update_value(std::mem::take) == Some(true);
        remembered && ev.detail() > 0
    }
}

/// 「挿入」メニュー。`disabled` は欄に書けないとき（メニューを開けない）、`off` は記号を入れられない
/// とき（書けない、送っている途中、プレビュー中）。送り先が分からないなど、送れないだけのときは
/// 止めない（書くことはできるので）。
#[component]
pub fn InsertMenu(
    draft: Draft,
    #[prop(into)] disabled: Signal<bool>,
    #[prop(into)] off: Signal<bool>,
) -> impl IntoView {
    let open = RwSignal::new(OPEN.get());
    let items_id = format!(
        "insert-items-{}",
        NEXT.with(|next| {
            let id = next.get();
            next.set(id.wrapping_add(1));
            id
        })
    );
    // 「挿入」を押し始めたときと、記号のボタンを押し始めたときに、入力欄に焦点があったか。
    let toggle_press = Press::new();
    let item_press = Press::new();
    let toggle = move |ev: leptos::ev::MouseEvent| {
        let now = !open.try_get_untracked().unwrap_or(false);
        open.try_set(now);
        OPEN.set(now);
        // 送るボタンと同じく、焦点が移ってしまうブラウザでは入力欄へ戻す。
        if toggle_press.take(&ev) {
            draft.refocus();
        }
    };
    let item = move |markup: Markup| {
        let on_click = move |ev: leptos::ev::MouseEvent| {
            // キーで押したとき（押し始めが無い）や、押し始めに欄へ焦点が無かったときは末尾。
            draft.mark(markup, item_press.take(&ev));
        };
        view! {
            <button
                type="button"
                class="insert-item"
                title=markup.hint()
                aria-label=markup.name()
                disabled=move || off.get()
                on:pointerdown=move |ev| item_press.down(draft, &ev)
                on:pointercancel=move |ev| item_press.cancel(&ev, false)
                on:pointerleave=move |ev| item_press.cancel(&ev, true)
                on:click=on_click
            >
                {markup.label()}
            </button>
        }
    };
    let shown = move || open.get() && !disabled.get();
    view! {
        <div class="insert-menu">
            <button
                type="button"
                class="insert-toggle"
                title="コードの囲みや引用の印を入れる"
                aria-expanded=move || shown().to_string()
                aria-controls=items_id.clone()
                disabled=move || disabled.get()
                on:pointerdown=move |ev| toggle_press.down(draft, &ev)
                on:pointercancel=move |ev| toggle_press.cancel(&ev, false)
                on:pointerleave=move |ev| toggle_press.cancel(&ev, true)
                on:click=toggle
            >
                "挿入"
            </button>
            // 畳んでいる間も列は残して隠す（「挿入」の aria-controls が指す先を残す）。
            <div class="insert-items" id=items_id role="group" aria-label="挿入" hidden=move || !shown()>
                {Markup::ALL.into_iter().map(item).collect_view()}
            </div>
        </div>
    }
}
