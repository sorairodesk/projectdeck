//! 会話の中の選択肢の描画。解析は [`crate::choices`] が行い、本文のほかの部分は Markdown に渡す。

use leptos::prelude::*;

use crate::choices::{self, Choice, Segment};
use crate::view::markdown::markdown_view;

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
    let buttons = items
        .into_iter()
        .map(|item| {
            let answer = item.answer();
            let label = answer.clone();
            let chosen = {
                let answer = answer.clone();
                move || {
                    ctx.answered
                        .with(|a| a.as_deref().map(str::trim) == Some(answer.as_str()))
                }
            };
            let locked = move || ctx.sending.get() || ctx.answered.with(Option::is_some);
            view! {
                <li>
                    <button
                        type="button"
                        class="choice"
                        class:choice-chosen=chosen.clone()
                        aria-pressed=move || chosen().to_string()
                        disabled=locked
                        on:click=move |_| ctx.send.run(answer.clone())
                    >
                        {label}
                    </button>
                </li>
            }
        })
        .collect_view();
    view! {
        <ul class="choices" aria-label="選択肢">{buttons}</ul>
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
