//! 入力欄の「挿入」メニュー。iPhone のキーボードでは打ちにくい Markdown の記号（コードの囲み、
//! 引用）と、短い返事の定型文（#72、[`crate::view::quick_reply`]）を、押すだけで入れる。
//!
//! 入力欄（[`crate::view::composer::Composer`]）の下の道具の列に置く。キーボードには付いて行かず、
//! 画面を狭めないよう、既定では「挿入」の1つだけを出して畳んでおき、開くと1行に並べる。開いたか
//! どうかは、アプリを開いている間だけ覚える（会話を移っても同じ）。入れる操作の置き場所はここ1つに
//! する：定型文（#72）も、このメニューの列（`.insert-items`）の記号の後ろに札として並べる。定型文は
//! 押してもすぐには送らず、欄のカーソルの所に入れる（押し間違えて送らないよう、送るのはいつもの送る
//! ボタン）。定型文の札の前に、定型文を書き換える画面への入口（「定型文を編集」）を置く（札が多くて
//! 列が横にスクロールしても、狭い画面で見つけやすいよう、札より前）。添える写真があるか上げている
//! 途中は、入口を押せなくする：写真は下書きに残らず、画面を移ると黙って外れてしまうので。
//!
//! 入れる位置と形は [`crate::insert_menu::mark`]（定型文は [`crate::quick_reply::put`]）が決め、
//! 欄へは [`Draft::mark`]（定型文は [`Draft::quick_reply`]）で入れる。欄の文を
//! 丸ごと入れ替えるので、ブラウザの「元に戻す」（iOS の取り消しも）の履歴には残らない（引用して
//! 返すと同じ制限。入れた記号を「元に戻す」では消せず、それより前に打った分の履歴も消えることがある）。

use crate::view::small::click_fn;
use std::cell::Cell;

use leptos::prelude::*;

use crate::insert_menu::Markup;
use crate::quick_reply;
use crate::route;
use crate::view::composer::Draft;
use crate::view::quick_reply::items as quick_replies;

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
                on:click=click_fn(on_click)
            >
                {markup.label()}
            </button>
        }
    };
    // 定型文の札。押すと欄のカーソルの所に入れる（送らない）。
    let reply = move |item: String| {
        let label = quick_reply::label(&item);
        let name = quick_reply::name(&item);
        let title = format!("「{item}」を入力欄に入れる（送らない）");
        let on_click = move |ev: leptos::ev::MouseEvent| {
            draft.quick_reply(&item, item_press.take(&ev));
        };
        view! {
            <button
                type="button"
                class="insert-item quick-reply"
                title=title
                aria-label=name
                disabled=move || off.get()
                on:pointerdown=move |ev| item_press.down(draft, &ev)
                on:pointercancel=move |ev| item_press.cancel(&ev, false)
                on:pointerleave=move |ev| item_press.cancel(&ev, true)
                on:click=click_fn(on_click)
            >
                {label}
            </button>
        }
    };
    let replies = move || quick_replies().into_iter().map(reply).collect_view();
    // 添える写真があるか、上げている途中か。あれば定型文の画面へは移らせない（写真は下書きに
    // 残らず、画面を移ると外れる）。
    let photos = move || draft.staged().has_any();
    let shown = move || open.get() && !disabled.get();
    view! {
        <div class="insert-menu">
            <button
                type="button"
                class="insert-toggle"
                title="コードの囲みや引用の印、定型文を入れる"
                aria-expanded=move || shown().to_string()
                aria-controls=items_id.clone()
                disabled=move || disabled.get()
                on:pointerdown=move |ev| toggle_press.down(draft, &ev)
                on:pointercancel=move |ev| toggle_press.cancel(&ev, false)
                on:pointerleave=move |ev| toggle_press.cancel(&ev, true)
                on:click=click_fn(toggle)
            >
                "挿入"
            </button>
            // 畳んでいる間も列は残して隠す（「挿入」の aria-controls が指す先を残す）。
            <div class="insert-items" id=items_id role="group" aria-label="挿入" hidden=move || !shown()>
                {Markup::ALL.into_iter().map(item).collect_view()}
                <span class="insert-sep" aria-hidden="true"></span>
                // 写真がある間は、移る先（href）を外し、押せないことを aria-disabled と見出しで伝える。
                <a
                    class="button insert-edit"
                    href=move || (!photos()).then_some(route::QUICK_REPLIES_HREF)
                    role=move || photos().then_some("link")
                    tabindex=move || photos().then_some("0")
                    aria-disabled=move || photos().then_some("true")
                    title=move || if photos() {
                        "添えた写真は画面を移ると外れるので、写真を外してから開いてください"
                    } else {
                        "定型文を書き換える（この端末だけ）"
                    }
                    on:click=click_fn(move |ev| {
                        if untrack(photos) {
                            ev.prevent_default();
                        }
                    })
                >
                    "定型文を編集"
                </a>
                {replies}
            </div>
        </div>
    }
}
