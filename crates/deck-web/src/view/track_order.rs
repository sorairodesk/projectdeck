//! 看板のカードの、前後の Track とのつながり。カードに待ちの行を出し、畳んだ欄で前の Track と
//! 自動で始める設定を変える。同じ並びの畳んだ欄で、Track の作業のモデル（#308）も選ぶ。保存した値は
//! `TrackUpdated` の出来事で画面に届く。

use deck_api::{AgentDefaults, ProjectId, TrackId};
use leptos::prelude::*;

use crate::cards::{self, OrderEntry, OrderLine, OrderSetting};
use crate::client;
use crate::models;
use crate::sync::Shared;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{Show, change_fn, click_fn, memo, spawn_local};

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
        memo(move |_| {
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
            // 保存できると値が変わってこの欄は作り直され、欄の信号はなくなる。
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
                                    on:change=change_fn(move |ev| {
                                        let on = event_target_checked(&ev);
                                        selected.update(|s| {
                                            s.retain(|x| x != &id);
                                            if on {
                                                s.push(id.clone());
                                            }
                                        });
                                    })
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
                    on:change=change_fn(move |ev| auto.set(event_target_checked(&ev)))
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
                    on:input=change_fn(move |ev| instruction.set(event_target_value(&ev)))
                ></textarea>
            </Show>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    data-ui="track-order-save"
                    disabled=move || busy.get()
                    on:click=click_fn(save)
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
pub fn TrackModelPanel(
    track: String,
    model: Option<String>,
    /// Track の企画（振り分けの提案を企画の実績で聞く）。
    project: String,
    /// 振り分けの提案に使う仕事の種類（[`cards::work_kind`]）。分からなければ `None`。
    kind: Option<&'static str>,
) -> impl IntoView {
    let summary = match &model {
        Some(model) => format!("モデル（{model}）"),
        None => "モデル".to_owned(),
    };
    let current = StoredValue::new(model);
    let defaults = RwSignal::new(None::<AgentDefaults>);
    // 実績からの振り分けの提案（#247 の④）：出す文と、「この提案にする」で選ぶモデル。
    let suggestion = RwSignal::new(None::<(Vec<String>, Option<String>)>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let key = track.clone();
    let track = StoredValue::new(TrackId(track));
    let project = StoredValue::new(ProjectId(project));

    let open = move |ev: leptos::ev::Event| {
        let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
        // 開くたびに読み直す。読めるまでは、前のものを出しておく。
        if !details.has_attribute("open") {
            return;
        }
        error.set(None);
        if let Some(kind) = kind {
            spawn_local(async move {
                if let Some(found) = fetch_suggestion(kind, project.get_value()).await {
                    suggestion.try_set(Some(found));
                }
            });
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
    let save = move |model: Option<String>| {
        if model == current.get_value() {
            return;
        }
        let track = track.get_value();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            // 保存できると値が変わってこの欄は作り直され、欄の信号はなくなる。
            if let Err(failed) = client::set_track_model(&track, model).await {
                error.try_set(Some(format!("保存できません：{failed}")));
            }
            busy.try_set(false);
        });
    };
    let choose = move |ev: leptos::ev::Event| {
        let value = event_target_value(&ev);
        save((!value.is_empty()).then_some(value));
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
                            on:change=change_fn(choose)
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
            // 実績からの振り分けの提案（#247 の④）。押したときだけモデルを変え、自動では変えない。
            <div class="model-suggestion" data-ui="model-suggestion">
                {match kind {
                    None => view! { <p class="hint">"kind:… のタグを付けると提案が出ます"</p> }.into_any(),
                    Some(_) => (move || suggestion.get().map(|(lines, pick)| {
                        let same = pick.is_some() && pick == current.get_value();
                        view! {
                            {lines.into_iter().map(|line| view! { <p class="weak">{line}</p> }).collect_view()}
                            {pick.filter(|_| !same).map(|model| view! {
                                <button
                                    type="button"
                                    data-ui="model-suggestion-apply"
                                    disabled=move || busy.get()
                                    on:click=click_fn(move |_| save(Some(model.clone())))
                                >
                                    "この提案にする"
                                </button>
                            })}
                        }
                    }))
                    .into_any(),
                }}
            </div>
            {move || error.get().map(|e| view! {
                <Notice kind=NoticeKind::Error>{e}</Notice>
            })}
        </details>
    }
}

/// 振り分けの提案を読み、出す文と提案のモデルにする。企画の実績で提案がなければ、企画を外して全部の
/// 企画で聞き直す。読めなければ `None`（提案の段を出さない。モデルの欄のほかの部分は止めない）。
async fn fetch_suggestion(
    kind: &'static str,
    project: ProjectId,
) -> Option<(Vec<String>, Option<String>)> {
    let mut found = client::fetch_model_suggestion(kind, Some(&project))
        .await
        .ok()?;
    let mut all_projects = false;
    if found.pick.is_none()
        && let Ok(everywhere) = client::fetch_model_suggestion(kind, None).await
        && everywhere.pick.is_some()
    {
        found = everywhere;
        all_projects = true;
    }
    let pick = found.pick.as_ref().map(|pick| pick.model.clone());
    Some((cards::model_suggestion_lines(&found, all_projects), pick))
}
