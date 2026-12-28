//! 会話の入力欄の上に出す、エージェントが書いた手順の一覧（#1226）。
//!
//! 畳んだときは進みの1行だけを出し、押すと一覧を開く。一覧を書いていないセッションでは何も出さない。

use deck_api::{SessionId, Step};
use leptos::prelude::*;

use crate::steps;
use crate::sync::Shared;
use crate::view::small::{Show, memo};

#[component]
pub fn StepList(shared: Shared, id: StoredValue<SessionId>) -> impl IntoView {
    let list = memo(move |_| {
        shared.snapshot.with(|snapshot| {
            let snapshot = snapshot.as_ref()?;
            id.with_value(|id| steps::of(snapshot, id).cloned())
        })
    });
    view! {
        // 中身が変わっても作り直さない（開いた一覧が、手順が進むたびに閉じないように）。
        <Show when=move || list.with(Option::is_some)>
            <details class="fold steps" data-ui="session-steps">
                <summary title="エージェントが自分で書いた手順です">
                    {move || list.with(|list| list.as_ref().map(|list| format!("手順 {}", steps::line(list))))}
                </summary>
                <ol class="steps-list" tabindex="0" aria-label="手順の一覧">
                    {move || list.with(|list| {
                        let list = list.as_ref()?;
                        Some(list.steps.iter().map(row).collect_view())
                    })}
                </ol>
                {move || list.with(|list| {
                    let note = steps::omitted(list.as_ref()?)?;
                    Some(view! { <p class="weak">{note}</p> })
                })}
            </details>
        </Show>
    }
}

fn row(step: &Step) -> AnyView {
    let (mark, class, name) = steps::mark(step.state);
    view! {
        <li class=class>
            <span class="step-mark" aria-hidden="true">{mark}</span>
            <span class="visually-hidden">{format!("{name}：")}</span>
            <span class="step-text">{step.text.clone()}</span>
        </li>
    }
    .into_any()
}
