//! 判断待ちの欄のうち、開いたときだけ要るもの（あとで見るの選び方、似た判断待ちの組、戻し方の説明、
//! 回答の詳しい入力）を、WASM を分けるビルド（`split` の feature）では別の WASM から読む（#748）。
//! 最初に読む WASM が小さくなる。feature がなければ、ふつうの関数として同じ WASM に入り、すぐ描ける。
//!
//! 欄ごとの関数は [`extra_part!`] で書く。どれも同じ1つの WASM（`attention_extras`）に入るので、
//! 1度読めばほかの欄も待たずに出る。画面ごとの分け方（`view/pages.rs` の `#[lazy]`）と違い、
//! 読み込みに失敗しても WASM 全体は止まらず（`fallible`）、欄に「読み込めませんでした」と
//! 「もう一度読む」を出す（[`LazyPart`]）。失敗は覚えないので、押すと読み直す。
//!
//! 欄の関数を呼ぶ所も、最初の WASM にある。欄の中でだけ使う部品は、欄の関数からだけ呼ぶ
//! （ほかから呼ぶと、その部品は最初の WASM に戻る）。

use std::future::Future;
use std::pin::Pin;

use leptos::prelude::*;
pub(crate) use leptos::wasm_split::SplitLoaderError;

/// 欄の関数が返すもの。読み終えると欄の中身になる。
pub(crate) type Part =
    Pin<Box<dyn Future<Output = Result<AnyView, SplitLoaderError>> + Send + Sync>>;

/// 開いたときだけ要る欄の関数を書く。WASM を分けるビルドでは `attention_extras` の WASM に入る。
/// 引数も戻り値も具体的な型にする（総称型と `impl Trait` は使えない）。中身は `IntoView` を返す塊。
macro_rules! extra_part {
    ($(#[$meta:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $body:block) => {
        $(#[$meta])*
        #[cfg_attr(
            feature = "split",
            ::leptos::wasm_split::wasm_split(
                attention_extras,
                wasm_split_path = ::leptos::wasm_split,
                fallible,
                return_wrapper(
                    let future = _;
                    { future.await }
                    -> ::core::result::Result<
                        ::leptos::prelude::AnyView,
                        ::leptos::wasm_split::SplitLoaderError,
                    >
                )
            )
        )]
        $vis fn $name($($arg: $ty),*) -> $crate::view::attention::lazy_part::Part {
            ::std::boxed::Box::pin(::leptos::__reexports::send_wrapper::SendWrapper::new(
                async move { ::core::result::Result::Ok(::leptos::prelude::IntoAny::into_any($body)) },
            ))
        }
    };
}
pub(crate) use extra_part;

/// 欄を読み、読み終えたら描く。読むあいだは、欄の場所に高さ `height`（rem）の空の枠を出す（文字も動きも
/// 足さない。読み上げにも出さない）。読めなかったら「読み込めませんでした」と「もう一度読む」を出す。
/// 1度読めたあとは、次に呼んでもすぐ描ける（枠は出ない）。
#[component]
pub(crate) fn LazyPart<F, Fut>(
    /// 空の枠の高さ（rem）。描いたあとの欄と同じくらいにして、読み終えたときに下が動かないようにする。
    height: f32,
    /// 欄を読む。押し直したときにもう一度呼ぶ。
    load: F,
) -> impl IntoView
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<AnyView, SplitLoaderError>> + Send + 'static,
{
    let attempt = RwSignal::new(0_u32);
    let style = format!("min-height: {height}rem");
    let wait = move || {
        let style = style.clone();
        view! { <div class="lazy-part-wait" style=style aria-hidden="true"></div> }
    };
    view! {
        <Suspense fallback=wait>
            {move || {
                attempt.track();
                let part = load();
                Suspend::new(async move {
                    match part.await {
                        Ok(view) => view,
                        Err(_) => failed(attempt),
                    }
                })
            }}
        </Suspense>
    }
}

/// 読めなかった欄。押すと読み直す。
fn failed(attempt: RwSignal<u32>) -> AnyView {
    view! {
        <p class="notice notice-error lazy-part-failed" role="alert" data-ui="lazy-part-failed">
            "読み込めませんでした。"
            <button
                type="button"
                class="notice-action"
                data-ui="lazy-part-retry"
                on:click=move |_| attempt.update(|n| *n = n.wrapping_add(1))
            >
                "もう一度読む"
            </button>
        </p>
    }
    .into_any()
}
