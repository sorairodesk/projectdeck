//! 画面の部品の、WASM が小さいほう。
//!
//! Leptos の `Memo::new`・`Effect::new`・`<Show>`・`<For>` と `on:click` などは、渡すクロージャごとに中の一式
//! （生で 0.4〜4 KB ほど）が作り直される。クロージャの型はどれも違うので使う所の数だけ増え、画面では全体の
//! 約 10% になっていた。ここの関数と部品は、クロージャを `Box` か `Arc` に入れて型をそろえてから渡すので、一式は
//! 1つ（`memo` と `effect` は値の型ごとに1つ）で済む（docs/wasm-size.md）。動きは元と同じ。画面のコードでは
//! こちらを使う。`Show` と `For` は、`use` で名前を挙げると Leptos のものより先に選ばれる。

use std::any::Any;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::Arc;

use leptos::ev::{Event, MouseEvent};
use leptos::prelude::*;

use crate::row_key::RowKey;

/// `Memo::new`。
#[track_caller]
pub fn memo<T: PartialEq + Send + Sync + 'static>(
    fun: impl Fn(Option<&T>) -> T + Send + Sync + 'static,
) -> Memo<T> {
    type Fun<T> = Box<dyn Fn(Option<&T>) -> T + Send + Sync>;
    #[track_caller]
    fn boxed<T: PartialEq + Send + Sync + 'static>(fun: Fun<T>) -> Memo<T> {
        Memo::new(fun)
    }
    boxed(Box::new(fun))
}

/// 値は使わず、`memo` が変わったことだけを追う（取り直しのきっかけなど）。
///
/// `.track()` では追わない。`Memo` は値を読まれるまで計算されず、計算されるまで元の信号とつながらないので、
/// ほかに読む所がないと、元の信号が変わっても届かない。ここでは値を読んで、必ずつなぐ。
#[track_caller]
pub fn follow<T: Send + Sync + 'static>(memo: Memo<T>) {
    memo.with(|_| ());
}

/// `Effect::new`。
#[track_caller]
pub fn effect<T: 'static>(fun: impl FnMut(Option<T>) -> T + 'static) -> Effect<LocalStorage> {
    type Fun<T> = Box<dyn FnMut(Option<T>) -> T>;
    #[track_caller]
    fn boxed<T: 'static>(mut fun: Fun<T>) -> Effect<LocalStorage> {
        Effect::new(move |previous: Option<T>| fun(previous))
    }
    boxed(Box::new(fun))
}

/// `wasm_bindgen_futures::spawn_local`。
pub fn spawn_local(future: impl Future<Output = ()> + 'static) {
    let future: Pin<Box<dyn Future<Output = ()>>> = Box::pin(future);
    wasm_bindgen_futures::spawn_local(future);
}

/// `on:click` に渡すクロージャを包む。
pub fn click_fn(fun: impl FnMut(MouseEvent) + 'static) -> Box<dyn FnMut(MouseEvent)> {
    Box::new(fun)
}

/// `on:change` に渡すクロージャを包む。
pub fn change_fn(fun: impl FnMut(Event) + 'static) -> Box<dyn FnMut(Event)> {
    Box::new(fun)
}

/// `<Show>`。条件と中身を `dyn` にして渡す。
#[component]
pub fn Show(
    children: ChildrenFn,
    #[prop(into)] when: When,
    #[prop(optional, into)] fallback: ViewFn,
) -> impl IntoView {
    view! {
        <leptos::prelude::Show when=move || (when.0)() fallback=fallback>
            {children()}
        </leptos::prelude::Show>
    }
}

/// [`Show`] の `when`。
pub struct When(Box<dyn Fn() -> bool + Send + Sync>);

impl<F: Fn() -> bool + Send + Sync + 'static> From<F> for When {
    fn from(fun: F) -> Self {
        Self(Box::new(fun))
    }
}

/// `<For>`。行の値とキーを `dyn` にして渡すので、行を足す・動かす・消す処理は、値とキーの型によらず1つで済む。
/// どの行が同じかは、元のキーの `==` と `Hash` で決まる。
#[component]
pub fn For<IF, I, T, EF, N, KF, K>(each: IF, key: KF, children: EF) -> impl IntoView
where
    IF: Fn() -> I + Send + 'static,
    I: IntoIterator<Item = T> + 'static,
    T: Send + 'static,
    EF: Fn(T) -> N + Send + Sync + 'static,
    N: IntoView + 'static,
    KF: Fn(&T) -> K + Send + Sync + 'static,
    K: Eq + Hash + 'static,
{
    rows(
        Box::new(move || {
            each()
                .into_iter()
                .map(|item| Box::new(item) as Item)
                .collect()
        }),
        Arc::new(move |item| RowKey::new(key(item.downcast_ref().expect("行の型")))),
        Arc::new(move |item| children(*item.downcast().expect("行の型")).into_any()),
    )
}

type Item = Box<dyn Any + Send>;
type KeyOf = Arc<dyn Fn(&dyn Any) -> RowKey + Send + Sync>;
type ViewOf = Arc<dyn Fn(Item) -> AnyView + Send + Sync>;

fn rows(each: Box<dyn Fn() -> Vec<Item> + Send>, key: KeyOf, children: ViewOf) -> AnyView {
    view! {
        <leptos::prelude::For
            each=each
            key=move |item: &Item| key(&**item)
            children=move |item| children(item)
        />
    }
    .into_any()
}
