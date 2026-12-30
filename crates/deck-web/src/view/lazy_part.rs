//! 分けた WASM（#520）から読む部品の、入口の書き方と見せ方。
//!
//! 読めなかったとき（回線が切れた、開いたあとに Deck が新しくなって前のファイルがない）は、わけと「もう一度」を
//! 出す（#943）。Leptos の `#[lazy]` は読めないと例外で止まり、開いていたほかの部分も動かなくなるので使わない。

use std::pin::Pin;
use std::sync::Arc;

use leptos::children::ViewFn;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{click_fn, effect};

/// 分けた WASM を読めなかった。くわしいわけは、読み込む側がコンソールに出す。失敗は覚えないので、もう一度呼べば
/// 読み直す。
#[derive(Debug, Clone, Copy)]
pub struct PartMissing;

#[cfg(feature = "split")]
impl From<leptos::wasm_split::SplitLoaderError> for PartMissing {
    fn from(_: leptos::wasm_split::SplitLoaderError) -> Self {
        Self
    }
}

/// 分けた WASM に置く関数。`split` のないビルドでは、ふつうの関数として同じ WASM に入る。どちらも、呼ぶ側からは
/// `Result<戻り値, PartMissing>` を返す `async fn` に見える。
///
/// 引数も戻り値も具体的な型にする（総称型と `impl Trait` は使えない）。中では待てない。関数の名前は、分けた WASM の
/// 名前にもなるので、`deck-web` の中で重ねない。
macro_rules! split_fn {
    ($(
        $(#[$meta:meta])*
        $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out:ty $body:block
    )*) => {$(
        #[cfg(feature = "split")]
        $(#[$meta])*
        #[::leptos::wasm_split::wasm_split(
            $name,
            wasm_split_path = ::leptos::wasm_split,
            fallible
        )]
        $vis fn $name($($arg: $ty),*) -> Result<$out, $crate::view::lazy_part::PartMissing> {
            // `?` が、読めなかったほうの `Err` にならないように包む。
            let body = move || -> $out { $body };
            Ok(body())
        }

        #[cfg(not(feature = "split"))]
        $(#[$meta])*
        $vis async fn $name($($arg: $ty),*) -> Result<$out, $crate::view::lazy_part::PartMissing> {
            // `?` が、読めなかったほうの `Err` にならないように包む。
            let body = move || -> $out { $body };
            Ok(body())
        }
    )*};
}
pub(crate) use split_fn;

/// つながり直した回数（`Shared::recovered`）。`Shared` を持たない画面の部品も使うので、`Root` が渡す。
#[derive(Clone, Copy)]
pub struct Recovered(pub RwSignal<u32>);

type Loading = Pin<Box<dyn Future<Output = Result<AnyView, PartMissing>> + Send>>;
type Frame = Arc<dyn Fn(AnyView) -> AnyView + Send + Sync>;

/// 分けた WASM から読んで出す部品。
pub struct Part {
    what: &'static str,
    loading: ViewFn,
    close: Option<Callback<()>>,
    frame: Option<Frame>,
}

impl Part {
    /// `what` は、読めなかったときの文での呼び名（「この画面」など）。読む間は「読み込み中…」を出す。
    pub fn new(what: &'static str) -> Self {
        fn line() -> AnyView {
            view! { <p class="weak">"読み込み中…"</p> }.into_any()
        }
        Self {
            what,
            loading: line.into(),
            close: None,
            frame: None,
        }
    }

    /// 読む間に出すもの。
    pub fn loading(mut self, loading: impl Into<ViewFn>) -> Self {
        self.loading = loading.into();
        self
    }

    /// 読めなかったときに、「閉じる」も出す。
    pub fn close(mut self, close: Callback<()>) -> Self {
        self.close = Some(close);
        self
    }

    /// 読めなかったときの知らせを包む枠。
    pub fn frame(mut self, frame: impl Fn(AnyView) -> AnyView + Send + Sync + 'static) -> Self {
        self.frame = Some(Arc::new(frame));
        self
    }

    /// 読んで出す。`make` は読み直すたびに呼ぶ。
    pub fn show<F>(self, make: impl Fn() -> F + Send + Sync + 'static) -> AnyView
    where
        F: Future<Output = Result<AnyView, PartMissing>> + Send + 'static,
    {
        show(self, Box::new(move || Box::pin(make())))
    }
}

fn show(part: Part, make: Box<dyn Fn() -> Loading + Send>) -> AnyView {
    let Part {
        what,
        loading,
        close,
        frame,
    } = part;
    let recovered = use_context::<Recovered>();
    let again = RwSignal::new(0_u32);
    let retry = Callback::new(move |()| again.update(|n| *n = n.wrapping_add(1)));
    (move || {
        again.track();
        let loading = loading.clone();
        let frame = frame.clone();
        // 部品が作るときに読む信号で、部品ごと作り直さない。
        untrack(|| {
            let seen = recovered.map(|Recovered(count)| count.get());
            let view = make();
            let view = async move {
                match view.await {
                    Ok(view) => view,
                    Err(PartMissing) => {
                        let notice = notice(what, retry, close, seen, frame.is_some(), false);
                        match frame {
                            Some(frame) => frame(notice),
                            None => notice,
                        }
                    }
                }
            };
            view! { <Suspense fallback=move || loading.run()>{Suspend::new(view)}</Suspense> }
        })
    })
    .into_any()
}

/// 読めなかったわけと「もう一度」。[`Part`] を使わない所のためのもの。
pub fn missing(what: &'static str, retry: Callback<()>, close: Callback<()>) -> AnyView {
    notice(what, retry, Some(close), None, false, true)
}

/// `seen` は、読み始めたときの [`Recovered`]。そのあとつながり直したら、押さなくても1度だけ読み直す。`framed` は、
/// 枠に入れて出すか。`outside` は、知らせを出し入れするのが呼ぶ側か（呼ぶ側が消すときも、焦点を移す）。
fn notice(
    what: &'static str,
    retry: Callback<()>,
    close: Option<Callback<()>>,
    seen: Option<u32>,
    framed: bool,
    outside: bool,
) -> AnyView {
    let node = NodeRef::<html::Div>::new();
    // 呼ぶ側が読み直して取り付けられると、押さなくても知らせが消える（#2372）。消える前に焦点を移す。
    if outside {
        on_cleanup(move || keep_focus(node, framed));
    }
    let retry = move || {
        keep_focus(node, framed);
        retry.run(());
    };
    if let (Some(Recovered(count)), Some(seen)) = (use_context::<Recovered>(), seen) {
        effect(move |_| {
            if count.get() != seen {
                retry();
            }
        });
    }
    let reload = move |_| {
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
        }
    };
    view! {
        <div class="part-missing" data-ui="part-missing" node_ref=node>
            <Notice kind=NoticeKind::Error>
                {what}
                "を読み込めません。回線が切れているか、開いたあとに Deck が新しくなっています。つながっているのに開けないときは、画面を読み直してください。"
            </Notice>
            <div class="actions">
                <button type="button" class="primary" on:click=click_fn(move |_| retry())>"もう一度"</button>
                <button type="button" on:click=click_fn(reload)>"画面を読み直す"</button>
                {close.map(|close| view! {
                    <button type="button" on:click=click_fn(move |_| close.run(()))>"閉じる"</button>
                })}
            </div>
        </div>
    }
    .into_any()
}

/// 知らせの中のボタンに焦点があれば、知らせを消す前に、置いてあった所へ移す（消えると、ページの先頭に戻る）。
/// 枠は知らせと一緒に消えるので、枠の外へ移す。
fn keep_focus(node: NodeRef<html::Div>, framed: bool) {
    let Some(notice) = node.try_get_untracked().flatten() else {
        return;
    };
    let inside = document()
        .active_element()
        .is_some_and(|active| notice.contains(Some(&active)));
    let around = notice.parent_element();
    let around = match framed {
        true => around.and_then(|frame| frame.parent_element()),
        false => around,
    };
    let Some(place) = around
        .filter(|_| inside)
        .and_then(|place| place.dyn_into::<web_sys::HtmlElement>().ok())
    else {
        return;
    };
    if !place.has_attribute("tabindex") {
        let _ = place.set_attribute("tabindex", "-1");
    }
    let options = web_sys::FocusOptions::new();
    options.set_prevent_scroll(true);
    let _ = place.focus_with_options(&options);
}
