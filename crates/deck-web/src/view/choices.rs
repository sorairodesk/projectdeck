//! 押して答える選択肢の描画。
//!
//! [`ChoiceButtons`] は、会話の中の選択肢（ここ）、bot の選択パネル（[`crate::view::dot::ask`]）、
//! 判断待ちの1つ選択（[`crate::view::answer`]）が使う共通の部品。どれも1タップで答え、選んだ肢は
//! 太字と ✓、答えたあとは選ばなかった肢を薄くして押せなくする。
//!
//! 会話の中の選択肢の解析は [`crate::choices`] が行い、本文のほかの部分は Markdown に渡す。

use leptos::prelude::*;

use crate::choices::{self, Choice, Segment};
use crate::view::markdown::markdown_view;
use crate::view::small::click_fn;

/// 会話の中の選択肢を押して答えるための、発言ごとの文脈。
/// 無いところでは、選択肢の囲みも含めてそのまま Markdown として描く。
#[derive(Clone, Copy)]
pub struct ChoiceAnswer {
    /// 答えが送られているか。送り中は押せない。
    pub sending: Signal<bool>,
    /// 答えた発言の本文。まだなら `None`。
    pub answered: Signal<Option<String>>,
    /// 送れなかったときの表示。
    pub error: Signal<Option<String>>,
    pub send: Callback<String>,
}

/// 会話の画面が、発言の本文の描き方を差し替えるための口（bot の会話が使う）。
#[derive(Clone, Copy)]
pub struct BodyView(pub fn(&str) -> AnyView);

/// 会話の発言の本文を描く。選択肢は押せるボタンにする。
pub fn chat_markdown_view(source: &str) -> AnyView {
    if let Some(BodyView(render)) = use_context::<BodyView>() {
        return render(source);
    }
    let Some(ctx) = use_context::<ChoiceAnswer>() else {
        return markdown_view(source).into_any();
    };
    choices::split(source)
        .into_iter()
        .map(|part| match part {
            Segment::Markdown(text) => markdown_view(&text).into_any(),
            Segment::Choices(items) => choices_view(ctx, items),
        })
        .collect_view()
        .into_any()
}

fn choices_view(ctx: ChoiceAnswer, items: Vec<Choice>) -> AnyView {
    let answers: Vec<String> = items.iter().map(Choice::answer).collect();
    let buttons = answers.iter().cloned().map(ChoiceItem::plain).collect();
    let chosen = {
        let answers = answers.clone();
        Signal::derive(move || {
            ctx.answered.with(|answered| {
                let answered = answered.as_deref().map(str::trim)?;
                answers.iter().position(|answer| answer == answered)
            })
        })
    };
    let locked = Signal::derive(move || ctx.sending.get() || ctx.answered.with(Option::is_some));
    let pick = Callback::new(move |index: usize| {
        if let Some(answer) = answers.get(index) {
            ctx.send.run(answer.clone());
        }
    });
    view! {
        <ChoiceButtons items=buttons chosen=chosen locked=locked pick=pick />
        {move || {
            ctx.answered
                .with(Option::is_none)
                .then(|| ctx.error.get())
                .flatten()
                .map(|m| view! { <p class="notice notice-error" role="alert">{m}</p> })
        }}
    }
    .into_any()
}

/// 押して答える肢1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceItem {
    pub label: String,
    /// 推す肢。「推奨」の印を付けて目立たせるだけで、選んではおかない。
    pub recommended: bool,
}

impl ChoiceItem {
    /// 推奨の印のない肢。
    pub fn plain(label: String) -> Self {
        Self {
            label,
            recommended: false,
        }
    }
}

/// 押して答える選択肢の並び。押すと、その肢の位置で `pick` を呼ぶ（すぐ送るか、少し待つかは呼ぶ側が決める）。
#[component]
pub fn ChoiceButtons(
    items: Vec<ChoiceItem>,
    /// 選んだ肢の位置。太字と ✓ で示す。
    #[prop(into)]
    chosen: Signal<Option<usize>>,
    /// 押せないあいだ（送っている・答えた）。選ばなかった肢は薄くなる。
    #[prop(into)]
    locked: Signal<bool>,
    pick: Callback<usize>,
    /// 大きなボタンを幅いっぱいに縦に並べる（選択パネルと判断待ち）。会話の本文の中では文の幅にする。
    #[prop(optional)]
    wide: bool,
) -> impl IntoView {
    let buttons = items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let on = move || chosen.get() == Some(index);
            view! {
                <li>
                    <button
                        type="button"
                        class="choice"
                        class:choice-chosen=on
                        class:choice-recommended=item.recommended
                        aria-pressed=move || on().to_string()
                        disabled=move || locked.get()
                        on:click=click_fn(move |_| pick.run(index))
                    >
                        <span class="choice-label">{item.label}</span>
                        {item.recommended.then(|| view! { <span class="chip">"推奨"</span> })}
                    </button>
                </li>
            }
        })
        .collect_view();
    view! { <ul class="choices" class:choices-wide=wide aria-label="選択肢">{buttons}</ul> }
}
