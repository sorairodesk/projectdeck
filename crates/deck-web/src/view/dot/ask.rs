//! bot の返答の中の問いと選択肢の描画。分け方は [`crate::dot::ask`]。
//!
//! - 「この会話で聞いていること」は、注意の色の枠で「あなたの判断が要る」と示す。
//! - 「Deck の判断待ちに出したこと」は、別の色の枠にして、判断待ちへのリンクを付ける（ここでは答えない）。
//! - 選択肢は本文の中では読むだけの一覧にし、押せるボタンは入力欄の上の選択パネルに出す。
//!
//! 生の HTML は出さない。Markdown は今までどおり [`markdown_view`] で描く。

use leptos::prelude::*;

use crate::choices::Choice;
use crate::dot::ask::{Part, parts};
use crate::route;
use crate::view::choices::ChoiceAnswer;
use crate::view::markdown::markdown_view;

/// 会話の中の bot の発言の本文。`ChoiceAnswer` が文脈にあれば、答えた印も出す。
pub(crate) fn body_view(source: &str) -> AnyView {
    let ctx = use_context::<ChoiceAnswer>();
    parts(source)
        .into_iter()
        .map(|part| match part {
            Part::Plain(text) => markdown_view(&text).into_any(),
            Part::Ask(text) => ask_view(ctx, text),
            Part::DeckWait(text) => deck_view(text),
            Part::Choices(items) => options_view(ctx, items),
        })
        .collect_view()
        .into_any()
}

/// 答えの状態。前のセッションの問いは、答えを入れられないので空の答えが入っている（閉じた扱い）。
fn is_answered(ctx: Option<ChoiceAnswer>) -> bool {
    ctx.is_some_and(|c| c.answered.with(Option::is_some))
}

fn is_closed(ctx: Option<ChoiceAnswer>) -> bool {
    ctx.is_some_and(|c| c.answered.with(|a| a.as_deref() == Some("")))
}

fn ask_view(ctx: Option<ChoiceAnswer>, text: String) -> AnyView {
    let answered = move || is_answered(ctx);
    view! {
        <section class="ask" class:ask-done=answered aria-label="利用者への問い">
            <p class="ask-label">
                {move || {
                    if is_closed(ctx) {
                        "前のセッションの問い（ここでは答えられません）"
                    } else if answered() {
                        "答え済み"
                    } else {
                        "あなたの判断が要る"
                    }
                }}
            </p>
            {markdown_view(&text)}
        </section>
    }
    .into_any()
}

fn deck_view(text: String) -> AnyView {
    view! {
        <section class="ask ask-deck" aria-label="Deck の判断待ちに出したこと">
            <p class="ask-label">
                "Deck の判断待ちに出した（ここでは答えません）"
                <a href=route::ATTENTION_HREF>"判断待ちを開く"</a>
            </p>
            {markdown_view(&text)}
        </section>
    }
    .into_any()
}

/// 本文の中の選択肢は読むだけにする。答えたものには印を付ける。
fn options_view(ctx: Option<ChoiceAnswer>, items: Vec<Choice>) -> AnyView {
    let rows = items
        .into_iter()
        .map(|item| {
            let answer = item.answer();
            let chosen = {
                let answer = answer.clone();
                move || {
                    ctx.is_some_and(|c| {
                        c.answered
                            .with(|a| a.as_deref().map(str::trim) == Some(answer.as_str()))
                    })
                }
            };
            view! { <li class:ask-chosen=chosen>{item.answer()}</li> }
        })
        .collect_view();
    view! { <ul class="ask-options" aria-label="選択肢">{rows}</ul> }.into_any()
}

/// 入力欄の上の選択パネル。最新の未回答の問い1つの選択肢を、大きなボタンで出す。
/// 押すと `ChoiceAnswer` と同じく「1. …」を送る。答えが一覧に入るとパネルは閉じる。
#[component]
pub(crate) fn ChoicePanel(
    /// 未回答の問い。なければ出さない。
    pending: Memo<Option<Vec<Choice>>>,
    /// 送り中・答えの反映待ちのあいだは押せない。
    locked: Signal<bool>,
    error: Signal<Option<String>>,
    send: Callback<String>,
) -> impl IntoView {
    move || {
        pending.get().map(|items| {
            let buttons = items
                .into_iter()
                .map(|item| {
                    let answer = item.answer();
                    let label = answer.clone();
                    view! {
                        <li>
                            <button
                                type="button"
                                class="ask-button"
                                disabled=move || locked.get()
                                on:click=move |_| send.run(answer.clone())
                            >
                                {label}
                            </button>
                        </li>
                    }
                })
                .collect_view();
            view! {
                <section class="ask-panel" aria-label="選択パネル">
                    <p class="ask-label">"あなたの判断が要る：選ぶか、下に自由に書いて送る"</p>
                    <ul class="ask-buttons">{buttons}</ul>
                    {move || error.get().map(|m| view! { <p class="notice notice-error" role="alert">{m}</p> })}
                </section>
            }
        })
    }
}
