//! 看板のカードの、前後の Track とのつながり。カードに待ちの行を出し、畳んだ欄で前の Track と
//! 自動で始める設定を変える。同じ並びの畳んだ欄で、Track の作業のモデル（#308）も選ぶ。保存した値は
//! `TrackUpdated` の出来事で画面に届く。

use deck_api::{AgentDefaults, TrackId};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::cards::{self, OrderEntry, OrderLine, OrderSetting};
use crate::client;
use crate::models;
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

/// 前後の Track の文（「前：…」「後：…」）。カードには1行で省き、作業の詳細の欄で全文を出す。
pub fn order_texts(order: &OrderEntry) -> Vec<String> {
    let after = (!order.after.is_empty()).then(|| format!("前：{}", names(&order.after)));
    let next = (!order.next.is_empty()).then(|| format!("後：{}", names(&order.next)));
    after.into_iter().chain(next).collect()
}

/// カードの本体に出す、前後の Track の行。どれも1行で省き、全文は `title` と作業の詳細の欄で見る。
pub fn order_rows(order: Option<OrderEntry>) -> impl IntoView {
    order.map(|order| {
        let lines = order_texts(&order);
        view! {
            {order.badge.map(|(label, tone)| {
                let title = label.clone();
                view! {
                    <span class=format!("work-row one-line {tone}")>
                        <span class="badge one-line" title=title data-ui="order-badge">{label}</span>
                    </span>
                }
            })}
            {lines
                .into_iter()
                .map(|text| {
                    let title = text.clone();
                    view! { <span class="weak one-line" title=title data-ui="order-line">{text}</span> }
                })
                .collect_view()}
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

/// Track の作業に使うモデルを選ぶ欄。選べるモデルはサービスの応答（`GET /v2/agent-defaults`）から作り、
/// カードごとに読まないよう、欄を開いたときに初めて読む。選ぶとすぐ保存する。
#[component]
pub fn TrackModelPanel(track: String, model: Option<String>) -> impl IntoView {
    let summary = match &model {
        Some(model) => format!("モデル（{model}）"),
        None => "モデル".to_owned(),
    };
    let current = StoredValue::new(model);
    let defaults = RwSignal::new(None::<AgentDefaults>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));

    let open = move |ev: leptos::ev::Event| {
        let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
        if !details.has_attribute("open") || defaults.with_untracked(Option::is_some) {
            return;
        }
        spawn_local(async move {
            match client::fetch_agent_defaults().await {
                Ok(values) => {
                    defaults.try_set(Some(values));
                }
                Err(failed) => {
                    error.try_set(Some(format!("選べるモデルを取得できません：{failed}")));
                }
            }
        });
    };
    let choose = move |ev: leptos::ev::Event| {
        let value = event_target_value(&ev);
        let model = (!value.is_empty()).then_some(value);
        if model == current.get_value() {
            return;
        }
        let track = track.get_value();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            // 保存できるとカードが作り直され、この欄の信号はなくなる。
            if let Err(failed) = client::set_track_model(&track, model).await {
                error.try_set(Some(format!("保存できません：{failed}")));
            }
            busy.try_set(false);
        });
    };

    view! {
        <details class="fold" data-ui="track-model" data-ui-key=key on:toggle=open>
            <summary>{summary}</summary>
            <p class="hint">"この Track の作業に使うモデル。始めるときに選んだモデルが先"</p>
            {move || match defaults.get() {
                None => error
                    .with(Option::is_none)
                    .then(|| view! { <p class="weak">"読み込み中…"</p> })
                    .into_any(),
                Some(values) => {
                    let selected = current.get_value();
                    let options = models::model_options(&values, selected.as_deref());
                    view! {
                        <select
                            aria-label="この Track の作業のモデル"
                            data-ui="track-model-select"
                            disabled=move || busy.get()
                            on:change=choose
                        >
                            <option value="" selected=selected.is_none()>
                                "継承（企画の設定か既定）"
                            </option>
                            {options
                                .into_iter()
                                .map(|model| {
                                    let on = selected.as_deref() == Some(model.as_str());
                                    let label = model.clone();
                                    view! { <option value=model selected=on>{label}</option> }
                                })
                                .collect_view()}
                        </select>
                    }
                    .into_any()
                }
            }}
            {move || error.get().map(|e| view! {
                <Notice kind=NoticeKind::Error>{e}</Notice>
            })}
        </details>
    }
}
