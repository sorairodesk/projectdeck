//! 看板のカードの、前後の Track とのつながり。カードに待ちの行を出し、畳んだ欄で前の Track と
//! 自動で始める設定を変える。保存した値は `TrackUpdated` の出来事で画面に届く。

use deck_api::TrackId;
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::cards::{self, OrderEntry, OrderLine, OrderSetting};
use crate::client;
use crate::sync::Shared;
use crate::view::parts::{Notice, NoticeKind};

fn names(lines: &[OrderLine]) -> String {
    lines
        .iter()
        .map(|line| {
            if line.done {
                format!("✓{}", line.title)
            } else {
                line.title.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// カードの本体に出す、前後の Track の行。
pub fn order_rows(order: Option<OrderEntry>) -> impl IntoView {
    order.map(|order| {
        let after = (!order.after.is_empty()).then(|| format!("前：{}", names(&order.after)));
        let next = (!order.next.is_empty()).then(|| format!("後：{}", names(&order.next)));
        view! {
            {order.badge.map(|(label, tone)| view! {
                <span class=format!("work-row {tone}")><span class="badge">{label}</span></span>
            })}
            {after.map(|text| view! { <span class="weak">{text}</span> })}
            {next.map(|text| view! { <span class="weak">{text}</span> })}
        }
    })
}

/// 前の Track と自動で始める設定を変える欄。
#[component]
pub fn OrderPanel(
    shared: Shared,
    project: String,
    track: String,
    setting: OrderSetting,
) -> impl IntoView {
    let OrderSetting {
        after,
        auto_start,
        prompt,
    } = setting;
    let count = after.len();
    let selected = RwSignal::new(after);
    let auto = RwSignal::new(auto_start);
    let instruction = RwSignal::new(prompt);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let choices = {
        let track = track.clone();
        Memo::new(move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .map(|s| cards::order_choices(s, &project, &track))
                    .unwrap_or_default()
            })
        })
    };
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));
    let summary = if count == 0 {
        "順番".to_owned()
    } else {
        format!("順番（前 {count}）")
    };

    let save = move |_| {
        let after: Vec<TrackId> = selected.get_untracked().into_iter().map(TrackId).collect();
        let auto_start = auto.get_untracked() && !after.is_empty();
        let text = instruction.get_untracked();
        let prompt = (auto_start && !text.trim().is_empty()).then_some(text);
        let track = track.get_value();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            // 保存できるとカードが作り直され、この欄の信号はなくなる。
            if let Err(failed) = client::set_track_after(&track, after, auto_start, prompt).await {
                error.try_set(Some(failed.to_string()));
            }
            busy.try_set(false);
        });
    };

    view! {
        <details class="fold" data-ui="track-order" data-ui-key=key>
            <summary>{summary}</summary>
            <p class="hint">"前の Track（先に merge するもの）を選ぶ"</p>
            {move || {
                let list = choices.get();
                if list.is_empty() {
                    return view! { <p class="weak">"ほかの Track がありません"</p> }.into_any();
                }
                list.into_iter()
                    .map(|choice| {
                        let id = choice.id.clone();
                        let checked = {
                            let id = id.clone();
                            move || selected.with(|s| s.contains(&id))
                        };
                        view! {
                            <label class="check">
                                <input
                                    type="checkbox"
                                    prop:checked=checked
                                    disabled=move || busy.get()
                                    on:change=move |ev| {
                                        let on = event_target_checked(&ev);
                                        selected.update(|s| {
                                            s.retain(|x| x != &id);
                                            if on {
                                                s.push(id.clone());
                                            }
                                        });
                                    }
                                />
                                {choice.label}
                            </label>
                        }
                    })
                    .collect_view()
                    .into_any()
            }}
            <label class="check">
                <input
                    type="checkbox"
                    prop:checked=move || auto.get()
                    disabled=move || busy.get() || selected.with(Vec::is_empty)
                    on:change=move |ev| auto.set(event_target_checked(&ev))
                />
                "前の Track がすべて merge されたら、作業を自動で始める"
            </label>
            <Show when=move || auto.get() && selected.with(|s| !s.is_empty())>
                <textarea
                    class="draft-text"
                    rows="3"
                    placeholder="最初に送る指示（空なら Issue を実装して Draft PR を作る）"
                    aria-label="自動で始めるときの指示"
                    prop:value=move || instruction.get()
                    on:input=move |ev| instruction.set(event_target_value(&ev))
                ></textarea>
            </Show>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    data-ui="track-order-save"
                    disabled=move || busy.get()
                    on:click=save
                >
                    "保存"
                </button>
            </div>
            <p class="hint">"保存すると、前に自動で始めた結果は消え、条件がそろえばもう一度始める"</p>
            {move || error.get().map(|e| view! {
                <Notice kind=NoticeKind::Error>{format!("保存できません：{e}")}</Notice>
            })}
        </details>
    }
}
